//! 内置动作：Elgato 官方软件把热键、多媒体、打开网址等动作编译进了
//! `StreamDeck.exe`，插件目录里没有对应文件夹。LeanDeck 必须自己实现，
//! 否则从 Elgato 迁移过来的 profile 会大面积失效。
//!
//! ## 实现范围
//!
//! 只做迁移数据里真正用到的动作（统计自用户现有配置）：
//!
//! | Elgato UUID | 作用 |
//! |---|---|
//! | `com.elgato.streamdeck.system.hotkey` | 发送键盘组合键 |
//! | `com.elgato.streamdeck.system.text` | 输入一段文本 |
//! | `com.elgato.streamdeck.system.open` | 打开文件/目录 |
//! | `com.elgato.streamdeck.system.openapp` | 启动应用 |
//! | `com.elgato.streamdeck.system.website` | 打开网址 |
//! | `com.elgato.streamdeck.system.multimedia` | 媒体键 |
//! | `com.elgato.streamdeck.system.keybrightness` | 屏幕亮度键 |
//! | `com.elgato.streamdeck.system.sleep` | 让设备休眠 |
//! | `com.elgato.streamdeck.profile.openchild` | 进入子 profile |
//! | `com.elgato.streamdeck.profile.backtoparent` | 返回上级 profile |
//! | `com.elgato.streamdeck.page.next` / `.previous` | 翻页 |
//!
//! 每个动作的 `settings` 结构与 Elgato 完全一致，所以迁移过来的 profile
//! 不需要改写数据，直接能用。

use crate::shared::ActionContext;

/// 内置动作执行失败时给用户一个可见提示（GUI 会显示在顶栏）。
fn alert(message: &str) {
	crate::ui().emit(
		"show_alert",
		serde_json::json!({ "title": "LeanDeck", "message": message }),
	);
}

/// 判断一个 UUID 是否由内置动作处理。
pub fn handles(uuid: &str) -> bool {
	uuid.starts_with("com.elgato.streamdeck.")
}

/// 这个动作在官方语义里是否只能作为 Multi Action 的子动作。
pub fn is_multi_action_only(uuid: &str) -> bool {
	uuid == crate::shared::DELAY_ACTION_UUID
}

/// 执行一个内置动作。
///
/// 返回 `Ok(false)` 表示这个 UUID 不在支持范围内（调用方可以继续兜底）。
pub async fn execute(instance: &crate::shared::ActionInstance) -> anyhow::Result<bool> {
	let uuid = instance.action.uuid.as_str();
	let settings = &instance.settings;

	match uuid {
		"com.elgato.streamdeck.system.hotkey" => {
			hotkey(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.text" => {
			text(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.open" => {
			open_path(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.openapp" => {
			open_app(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.website" => {
			open_website(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.multimedia" => {
			multimedia(settings)?;
			Ok(true)
		}
		"com.elgato.streamdeck.system.keybrightness" => {
			brightness_key(&instance.context, settings).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.multiactions.delay" => {
			// 宏里的独立等待步骤。官方 schema 用小写 `delay`，旧数据里也有 `Delay`。
			let ms = delay_child_ms(settings);
			if ms > 0 {
				tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
			}
			Ok(true)
		}
		"com.elgato.streamdeck.system.sleep" => {
			crate::device_sleep::sleep_device(instance.context.device.clone()).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.profile.openchild" => {
			open_child_profile(&instance.context, settings).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.profile.backtoparent" => {
			crate::events::frontend::profiles::back_to_parent_profile(instance.context.device.clone()).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.page.next" => {
			log::info!("翻页：下一页（设备 {}）", instance.context.device);
			crate::events::frontend::profiles::switch_page(instance.context.device.clone(), 1).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.page.previous" => {
			log::info!("翻页：上一页（设备 {}）", instance.context.device);
			crate::events::frontend::profiles::switch_page(instance.context.device.clone(), -1).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.page.goto" => {
			// 官方 `PageIndex` 是 0 基；越界时给出可见提示，而不是静默跳转。
			let Some(index) = settings.get("PageIndex").and_then(crate::page_nav::parse_page_index) else {
				alert("Go to Page 没有设置目标页");
				return Ok(true);
			};
			if let Err(error) = crate::events::frontend::profiles::goto_page(instance.context.device.clone(), index).await {
				log::warn!("Go to Page 失败（PageIndex {index}）: {error}");
				alert(&format!("Go to Page 失败：{error}"));
			}
			Ok(true)
		}
		"com.elgato.streamdeck.page.indicator" => Ok(true),
		_ => Ok(false),
	}
}

// ─────────────────────────── 热键 ───────────────────────────

/// Elgato 的 `Hotkeys` 数组里每一项描述一个按键。
///
/// 关键字段是 `NativeCode`（虚拟键码）和三个修饰位：
/// `KeyCtrl` / `KeyShift` / `KeyAlt`（`KeyCmd` 是 macOS 的 Cmd，Windows 上
/// 对应 Win 键）。`NativeCode == 146` 是占位项，要跳过。
fn hotkey(settings: &serde_json::Value) -> anyhow::Result<()> {
	use enigo::{Direction, Enigo, Key, Keyboard, Settings};

	let Some(items) = settings.get("Hotkeys").and_then(|v| v.as_array()) else {
		return Ok(());
	};

	let mut enigo = Enigo::new(&Settings::default())?;

	for item in items {
		let code = item.get("NativeCode").and_then(|v| v.as_i64()).unwrap_or(-1);
		// 146 = Elgato 的「空」占位
		if code <= 0 || code == 146 {
			continue;
		}

		let ctrl = item.get("KeyCtrl").and_then(|v| v.as_bool()).unwrap_or(false);
		let shift = item.get("KeyShift").and_then(|v| v.as_bool()).unwrap_or(false);
		let alt = item.get("KeyOption").and_then(|v| v.as_bool()).unwrap_or(false);
		let win = item.get("KeyCmd").and_then(|v| v.as_bool()).unwrap_or(false);

		let modifiers: Vec<Key> = [
			(ctrl, Key::Control),
			(shift, Key::Shift),
			(alt, Key::Alt),
			(win, Key::Meta),
		]
		.iter()
		.filter(|(on, _)| *on)
		.map(|(_, k)| *k)
		.collect();

		for m in &modifiers {
			let _ = enigo.key(*m, Direction::Press);
		}

		if let Some(key) = vk_to_key(code as u16) {
			let _ = enigo.key(key, Direction::Click);
		}

		for m in modifiers.iter().rev() {
			let _ = enigo.key(*m, Direction::Release);
		}
	}

	Ok(())
}

/// Windows 虚拟键码 → enigo 的 Key。
///
/// enigo 0.5 的 `Key` 是逐项枚举（`Key::A`、`Key::Num0` 等），这里按虚拟键码
/// 一一映射。OEM 标点、Pause、PrintScr、Numlock 在 enigo 里是平台专属变体，
/// 用 `#[cfg]` 标注，保证非 Windows 目标也能编译；未识别的返回 `None`
/// （静默跳过，不影响其他键）。
///
/// 覆盖范围必须与 [`crate::hotkey::key_label`] 一致：`hotkey` 报告受支持的
/// 每个 vk，这里都要能映射到 enigo 键（测试会全量核对）。
fn vk_to_key(vk: u16) -> Option<enigo::Key> {
	use enigo::Key;

	// 字母 A-Z
	if (0x41..=0x5A).contains(&vk) {
		return Some(match vk {
			0x41 => Key::A, 0x42 => Key::B, 0x43 => Key::C, 0x44 => Key::D,
			0x45 => Key::E, 0x46 => Key::F, 0x47 => Key::G, 0x48 => Key::H,
			0x49 => Key::I, 0x4A => Key::J, 0x4B => Key::K, 0x4C => Key::L,
			0x4D => Key::M, 0x4E => Key::N, 0x4F => Key::O, 0x50 => Key::P,
			0x51 => Key::Q, 0x52 => Key::R, 0x53 => Key::S, 0x54 => Key::T,
			0x55 => Key::U, 0x56 => Key::V, 0x57 => Key::W, 0x58 => Key::X,
			0x59 => Key::Y, _ => Key::Z,
		});
	}
	// 数字 0-9
	if (0x30..=0x39).contains(&vk) {
		return Some(match vk {
			0x30 => Key::Num0, 0x31 => Key::Num1, 0x32 => Key::Num2,
			0x33 => Key::Num3, 0x34 => Key::Num4, 0x35 => Key::Num5,
			0x36 => Key::Num6, 0x37 => Key::Num7, 0x38 => Key::Num8,
			_ => Key::Num9,
		});
	}
	// F1-F12
	if (0x70..=0x7B).contains(&vk) {
		return Some(match vk {
			0x70 => Key::F1, 0x71 => Key::F2, 0x72 => Key::F3, 0x73 => Key::F4,
			0x74 => Key::F5, 0x75 => Key::F6, 0x76 => Key::F7, 0x77 => Key::F8,
			0x78 => Key::F9, 0x79 => Key::F10, 0x7A => Key::F11, _ => Key::F12,
		});
	}
	// F13-F20（F21-F24 不在 LeanDeck 支持范围，只有老式键盘/宏键盘才有）
	if (0x7C..=0x83).contains(&vk) {
		return Some(match vk {
			0x7C => Key::F13, 0x7D => Key::F14, 0x7E => Key::F15, 0x7F => Key::F16,
			0x80 => Key::F17, 0x81 => Key::F18, 0x82 => Key::F19, _ => Key::F20,
		});
	}

	Some(match vk {
		0x08 => Key::Backspace,
		0x09 => Key::Tab,
		0x0D => Key::Return,
		0x1B => Key::Escape,
		0x20 => Key::Space,
		0x21 => Key::PageUp,
		0x22 => Key::PageDown,
		0x23 => Key::End,
		0x24 => Key::Home,
		0x25 => Key::LeftArrow,
		0x26 => Key::UpArrow,
		0x27 => Key::RightArrow,
		0x28 => Key::DownArrow,
		0x2D => Key::Insert,
		0x2E => Key::Delete,
		// 锁定键与小键盘（enigo 的通用变体，Windows / Linux / macOS 都有）
		0x14 => Key::CapsLock,
		0x60 => Key::Numpad0,
		0x61 => Key::Numpad1,
		0x62 => Key::Numpad2,
		0x63 => Key::Numpad3,
		0x64 => Key::Numpad4,
		0x65 => Key::Numpad5,
		0x66 => Key::Numpad6,
		0x67 => Key::Numpad7,
		0x68 => Key::Numpad8,
		0x69 => Key::Numpad9,
		0x6A => Key::Multiply,
		0x6B => Key::Add,
		0x6D => Key::Subtract,
		0x6E => Key::Decimal,
		0x6F => Key::Divide,
		// 标点（迁移配置里常见，enigo 用 OEM 命名；这些变体只在 Windows 上存在）
		#[cfg(windows)]
		0xBA => Key::OEM1,
		#[cfg(windows)]
		0xBB => Key::OEMPlus,
		#[cfg(windows)]
		0xBC => Key::OEMComma,
		#[cfg(windows)]
		0xBD => Key::OEMMinus,
		#[cfg(windows)]
		0xBE => Key::OEMPeriod,
		#[cfg(windows)]
		0xBF => Key::OEM2,
		#[cfg(windows)]
		0xC0 => Key::OEM3,
		#[cfg(windows)]
		0xDB => Key::OEM4,
		#[cfg(windows)]
		0xDC => Key::OEM5,
		#[cfg(windows)]
		0xDD => Key::OEM6,
		#[cfg(windows)]
		0xDE => Key::OEM7,
		// 系统键：enigo 里 Pause / PrintScr / Numlock 在 Windows 与 Linux 存在，macOS 没有
		#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
		0x13 => Key::Pause,
		#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
		0x2C => Key::PrintScr,
		#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
		0x90 => Key::Numlock,
		// 多媒体
		0xB0 => Key::MediaNextTrack,
		0xB1 => Key::MediaPrevTrack,
		#[cfg(any(windows, all(unix, not(target_os = "macos"))))]
		0xB2 => Key::MediaStop,
		0xB3 => Key::MediaPlayPause,
		0xAD => Key::VolumeMute,
		0xAE => Key::VolumeDown,
		0xAF => Key::VolumeUp,
		_ => return None,
	})
}

// ─────────────────────────── 文本 ───────────────────────────

fn delay_child_ms(settings: &serde_json::Value) -> u64 {
	settings
		.get("delay")
		.or_else(|| settings.get("Delay"))
		.and_then(|value| value.as_u64())
		.unwrap_or(0)
}

/// 官方 Text 动作字段，兼容旧版 `pastedText` / `isTypingMode` / `isSendingEnter`。
#[derive(Debug, Clone, PartialEq, Eq)]
struct TextSettings {
	text: String,
	/// true = 逐字输入；false = 剪贴板粘贴（官方 `typing_mode`）。
	typing_mode: bool,
	send_enter: bool,
}

fn parse_text_settings(settings: &serde_json::Value) -> TextSettings {
	let string = settings
		.get("text")
		.or_else(|| settings.get("pastedText"))
		.and_then(|value| value.as_str())
		.unwrap_or_default()
		.to_owned();
	let boolean = |keys: &[&str], default: bool| {
		keys.iter()
			.find_map(|key| settings.get(*key).and_then(|value| value.as_bool()))
			.unwrap_or(default)
	};
	TextSettings {
		text: string,
		typing_mode: boolean(&["typing_mode", "isTypingMode"], true),
		send_enter: boolean(&["send_enter", "isSendingEnter"], false),
	}
}

fn text(settings: &serde_json::Value) -> anyhow::Result<()> {
	use enigo::{Direction, Enigo, Key, Keyboard, Settings};

	let parsed = parse_text_settings(settings);
	if parsed.text.is_empty() && !parsed.send_enter {
		return Ok(());
	}

	let mut enigo = Enigo::new(&Settings::default())?;
	if !parsed.text.is_empty() {
		if parsed.typing_mode {
			enigo.text(&parsed.text)?;
		} else {
			// 剪贴板粘贴：中文、换行和 emoji 原样进入目标程序，不经过输入法候选。
			let mut clipboard = arboard::Clipboard::new()?;
			clipboard.set_text(parsed.text.clone())?;
			enigo.key(Key::Control, Direction::Press)?;
			let paste = enigo.key(Key::Unicode('v'), Direction::Click);
			let release = enigo.key(Key::Control, Direction::Release);
			paste?;
			release?;
		}
	}
	if parsed.send_enter {
		enigo.key(Key::Return, Direction::Click)?;
	}
	Ok(())
}

// ─────────────────────────── 打开 ───────────────────────────

/// Elgato 把路径存成带引号的字符串（如 `"C:\\Users"`）。
fn strip_quotes(s: &str) -> &str {
	s.trim().trim_matches('"')
}

fn open_path(settings: &serde_json::Value) -> anyhow::Result<()> {
	if let Some(path) = settings.get("path").and_then(|v| v.as_str()) {
		let path = strip_quotes(path);
		if !path.is_empty() {
			let _ = open::that_detached(path);
		}
	}
	Ok(())
}

/// 判断一个 UUID 是否属于「打开应用」。
///
/// 这类动作要区分短按/长按，所以按键时序由 `keypad` 控制，
/// 不能像其他内置动作那样按下即执行。
pub fn is_open_app(uuid: &str) -> bool {
	uuid == "com.elgato.streamdeck.system.openapp"
}

fn open_app_field<'a>(settings: &'a serde_json::Value, key: &str) -> Option<&'a str> {
	settings
		.get(key)
		.and_then(|v| v.as_str())
		.map(strip_quotes)
		.filter(|s| !s.is_empty())
}

/// 解析「打开应用」当前真正应该启动的路径。
///
/// 迁移来的 profile 保存的是安装时的 exe 路径。应用升级后可能改名或移动
/// （例如 OpenCode 从 `OpenCode.exe` 变成 `opencode-desktop.exe`），但同一份
/// `source` 开始菜单快捷方式会被安装器更新。这里先选实际存在的路径字段，
/// 全部失效时从快捷方式读取当前目标；都不可用时返回原路径用于告警。
pub fn resolve_open_app_path(settings: &serde_json::Value) -> Option<String> {
	resolve_open_app_path_with(
		settings,
		&|path| std::path::Path::new(path).exists(),
		&shortcut_target,
	)
}

fn resolve_open_app_path_with(
	settings: &serde_json::Value,
	path_exists: &dyn Fn(&str) -> bool,
	resolve_shortcut: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
	let mut original = None;
	for key in ["exec", "bundle_path", "bundle_id", "path", "app"] {
		let Some(path) = open_app_field(settings, key) else { continue };
		if original.is_none() {
			original = Some(path.to_owned());
		}
		if path_exists(path) {
			// 用户把 .lnk 直接填进 exec/bundle_path 时，解析成真实 exe，
			// 这样进程运行绿点、切前台和长按退出才能按 exe 名工作。
			if path.to_ascii_lowercase().ends_with(".lnk")
				&& let Some(target) = resolve_shortcut(path)
			{
				let target = strip_quotes(&target).trim().to_owned();
				if !target.is_empty() && path_exists(&target) {
					return Some(target);
				}
			}
			return Some(path.to_owned());
		}
	}

	if let Some(source) = open_app_field(settings, "source") {
		if let Some(target) = resolve_shortcut(source) {
			let target = strip_quotes(&target).trim().to_owned();
			if !target.is_empty() && path_exists(&target) {
				return Some(target);
			}
		}
		if path_exists(source) {
			return Some(source.to_owned());
		}
	}

	original
}

/// 读取 Windows `.lnk` 快捷方式当前指向的可执行文件。
#[cfg(windows)]
fn shortcut_target(path: &str) -> Option<String> {
	use std::os::windows::ffi::OsStrExt;

	use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
	use windows::Win32::System::Com::{
		CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
		CoUninitialize, IPersistFile, STGM_READ,
	};
	use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
	use windows::core::{Interface, PCWSTR};

	let path = strip_quotes(path);
	if !path.to_ascii_lowercase().ends_with(".lnk") {
		return None;
	}
	let wide: Vec<u16> = std::ffi::OsStr::new(path)
		.encode_wide()
		.chain(std::iter::once(0))
		.collect();

	unsafe {
		let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
		let initialized = init.is_ok();
		let result = (|| -> windows::core::Result<String> {
			let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
			let persist: IPersistFile = link.cast()?;
			persist.Load(PCWSTR(wide.as_ptr()), STGM_READ)?;
			let mut buf = vec![0u16; 32768];
			let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
			link.GetPath(&mut buf, &mut data, 0)?;
			let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
			Ok(String::from_utf16_lossy(&buf[..len]))
		})();
		if initialized {
			CoUninitialize();
		}
		result.ok().filter(|s| !s.is_empty())
	}
}

#[cfg(not(windows))]
fn shortcut_target(_path: &str) -> Option<String> {
	None
}

/// 处理一次「打开应用」按键。
///
/// - 短按：应用没启动就启动；已经在运行时，如果 `bring_to_front` 为真
///   （官方默认值，也是缺省值）就把主窗口切到前台并给焦点；显式设为
///   `false` 时保持后台、不重复启动。
/// - 长按：强制退出该应用（settings 里的 `long_press: "quit"`）
pub fn open_app_press(instance: &crate::shared::ActionInstance, long_press: bool) -> anyhow::Result<()> {
	let settings = &instance.settings;
	let Some(path) = resolve_open_app_path(settings) else {
		log::warn!("openapp 没有可用的启动路径: {settings}");
		return Ok(());
	};
	let path = path.as_str();

	let want_quit = settings
		.get("long_press")
		.and_then(|v| v.as_str())
		.map(|s| s.eq_ignore_ascii_case("quit"))
		.unwrap_or(true);

	if long_press {
		if want_quit {
			let killed = crate::app_window::force_quit(path);
			if killed == 0 {
				log::debug!("长按退出：{path} 当前没有在运行");
			}
		}
		return Ok(());
	}

	let bring_to_front = settings
		.get("bring_to_front")
		.and_then(|v| v.as_bool())
		.unwrap_or(true);
	let already_running = crate::app_running::is_running(path);
	match short_press_action(already_running, bring_to_front) {
		ShortPressAction::Launch => open_app(settings),
		ShortPressAction::Activate => {
			if !crate::app_window::activate(path) {
				log::warn!("短按：{path} 已在运行，但无法把窗口切到前台");
			}
			Ok(())
		}
		ShortPressAction::Ignore => {
			log::debug!("短按启动：{path} 已经在运行，且 bring_to_front=false，保持现状");
			Ok(())
		}
	}
}

/// 把一次 Open Application 短按/长按处理派发到后台线程。
///
/// 设备读取循环是单线程顺序 await 的：如果在这里同步调用
/// [`open_app_press`]，`ShellExecuteExW` 启动应用、`ShowWindow` 等可能
/// 耗时数百毫秒到数秒，期间 Stream Deck 后续按键全部不会响应。放到
/// blocking 池后，按键松开事件立即返回，硬件在应用启动/切前台期间
/// 仍能马上处理下一次按下。
pub fn dispatch_open_app_press(instance: crate::shared::ActionInstance, long_press: bool) {
	run_detached(move || {
		if let Err(error) = open_app_press(&instance, long_press) {
			log::warn!("打开应用失败: {error}");
		}
	});
}

fn run_detached(work: impl FnOnce() + Send + 'static) {
	match tokio::runtime::Handle::try_current() {
		Ok(handle) => {
			handle.spawn_blocking(work);
		}
		Err(_) => {
			std::thread::spawn(work);
		}
	}
}

/// 短按「打开应用」时该做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortPressAction {
	/// 应用没在运行：启动它。
	Launch,
	/// 应用已在运行且允许切前台：聚焦并恢复它的主窗口。
	Activate,
	/// 应用已在运行但用户关闭了切前台：什么都不做。
	Ignore,
}

fn short_press_action(already_running: bool, bring_to_front: bool) -> ShortPressAction {
	if !already_running {
		ShortPressAction::Launch
	} else if bring_to_front {
		ShortPressAction::Activate
	} else {
		ShortPressAction::Ignore
	}
}

fn open_app(settings: &serde_json::Value) -> anyhow::Result<()> {
	// Elgato 的 `Open Application` 在 Windows 上存的是这几个字段：
	//
	//   exec        —— 真正要启动的 exe
	//   bundle_path —— 同上，但用正斜杠
	//   source      —— 开始菜单里的 .lnk 快捷方式
	//   path / app  —— 老版本或手写配置才会出现
	//
	// 早期实现只读 path/app，而迁移过来的数据一个都没有，于是静默返回
	// Ok(()) 什么也不做——「快捷启动全都没功能」就是这个原因。
	let Some(path) = resolve_open_app_path(settings) else {
		log::warn!("openapp 没有可用的启动路径: {settings}");
		return Ok(());
	};
	let path = path.as_str();

	// 带参数的启动：`args` 是用户填的额外命令行参数。
	let args = settings
		.get("args")
		.and_then(|v| v.as_str())
		.map(strip_quotes)
		.unwrap_or_default();

	let result = if args.is_empty() {
		open::that_detached(path)
	} else {
		std::process::Command::new(path)
			.args(args.split_whitespace())
			.spawn()
			.map(|_| ())
	};

	if let Err(error) = result {
		log::warn!("openapp 启动 {path} 失败: {error}");
	}

	Ok(())
}

fn open_website(settings: &serde_json::Value) -> anyhow::Result<()> {
	if let Some(url) = settings.get("url").and_then(|v| v.as_str()) {
		let url = strip_quotes(url);
		if !url.is_empty() {
			let _ = open::that_detached(url);
		}
	}
	Ok(())
}

// ─────────────────────────── 多媒体 ───────────────────────────

/// Elgato 的 `actionIdx` 映射。
///
/// 0=播放/暂停 1=上一首 2=下一首 3=停止 4=音量+ 5=音量- 6=静音
fn multimedia(settings: &serde_json::Value) -> anyhow::Result<()> {
	use enigo::{Direction, Enigo, Keyboard, Settings};

	let idx = settings.get("actionIdx").and_then(|v| v.as_i64()).unwrap_or(0);

	let mut enigo = Enigo::new(&Settings::default())?;

	// Windows 多媒体键的虚拟键码
	let vk = match idx {
		0 => 0xB3, // VK_MEDIA_PLAY_PAUSE
		1 => 0xB1, // VK_MEDIA_PREV_TRACK
		2 => 0xB0, // VK_MEDIA_NEXT_TRACK
		3 => 0xB2, // VK_MEDIA_STOP
		4 => 0xAF, // VK_VOLUME_UP
		5 => 0xAE, // VK_VOLUME_DOWN
		6 => 0xAD, // VK_VOLUME_MUTE
		_ => return Ok(()),
	};

	if let Some(key) = vk_to_key(vk) {
		let _ = enigo.key(key, Direction::Click);
	}
	Ok(())
}

/// 亮度键。Elgato 的 `actionIdx`：0 = 变亮，1 = 变暗。
///
/// 注意：Windows 没有通用的「屏幕亮度」虚拟键（enigo 的 `BrightnessUp` 是
/// macOS 专属）。这里改成调整 **Stream Deck 自己的背光**，这也是用户实际
/// 想按这两个键达成的效果。
async fn brightness_key(context: &ActionContext, settings: &serde_json::Value) -> anyhow::Result<()> {
	let idx = settings.get("actionIdx").and_then(|v| v.as_i64()).unwrap_or(0);
	let step: i16 = if idx == 0 { 10 } else { -10 };

	let current = crate::store::get_settings().value.brightness as i16;
	let next = (current + step).clamp(0, 100) as u8;

	// 只调整这一个设备，不改全局设置
	crate::events::outbound::devices::set_device_brightness(&context.device, next).await?;
	Ok(())
}

// ─────────────────────────── Profile / 页面导航 ───────────────────────────

async fn open_child_profile(context: &ActionContext, settings: &serde_json::Value) -> anyhow::Result<()> {
	let Some((device, profile, page_index)) = resolve_switch_profile(settings, &context.device) else {
		// 目标设备没连上、或没填 ProfileUUID：给出提示，不要静默失败。
		alert("Switch Profile 的目标设备未连接，或没有设置目标 Profile");
		return Ok(());
	};

	// 必须走 navigate_to_profile 而不是 set_selected_profile：
	// 前者会把当前 profile 压进导航栈，子页里的「返回上级」才能工作。
	crate::events::frontend::profiles::navigate_to_profile(device.clone(), profile).await?;
	// 官方「Switch Profile」可以同时指定 PageIndex（0 基）。
	if let Some(page_index) = page_index
		&& let Err(error) = crate::events::frontend::profiles::goto_page(device, page_index).await
	{
		log::warn!("Switch Profile 的 PageIndex {page_index} 无效: {error}");
		alert(&format!("Switch Profile 失败：{error}"));
	}
	Ok(())
}

/// 解析 Switch Profile / Create Folder 的目标。
///
/// 官方 settings：`ProfileUUID` 必填；`DeviceUUID` 为空表示当前设备
/// （跨设备切换时指定另一台设备的 id）；`PageIndex` 可选，0 基。
fn resolve_switch_profile(settings: &serde_json::Value, current_device: &str) -> Option<(String, String, Option<usize>)> {
	let profile = settings.get("ProfileUUID").and_then(|value| value.as_str()).map(strip_quotes)?;
	if profile.is_empty() {
		return None;
	}
	let configured_device = settings
		.get("DeviceUUID")
		.or_else(|| settings.get("device"))
		.and_then(|value| value.as_str())
		.map(strip_quotes)
		.filter(|device| !device.is_empty());
	let device = match configured_device {
		// 显式指定了设备就必须真的连着，不能静默改成当前设备——
		// 跨设备切换时那会切错板子。
		Some(device) if crate::shared::DEVICES.contains_key(device) => device.to_owned(),
		Some(device) => {
			log::warn!("Switch Profile 的目标设备 {device} 未连接");
			return None;
		}
		None => current_device.to_owned(),
	};
	let page_index = settings.get("PageIndex").and_then(crate::page_nav::parse_page_index);
	Some((device, profile.to_owned(), page_index))
}
#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::json;

	/// `hotkey::key_label` 是 GUI 录制面板与执行层共用的支持清单：它报告的每个 vk，
	/// `vk_to_key` 都必须能映射到 enigo 键，否则录制能成功、执行时却被静默跳过。
	#[test]
	fn vk_to_key_covers_every_key_reported_by_hotkey_key_label() {
		let mut mapped = 0usize;
		for vk in 0..=u16::MAX {
			if crate::hotkey::key_label(vk).is_none() {
				continue;
			}
			#[cfg(windows)]
			{
				assert!(
					vk_to_key(vk).is_some(),
					"hotkey::key_label 报告支持 vk {vk:#04X}，但 vk_to_key 没有映射"
				);
				mapped += 1;
			}
			#[cfg(not(windows))]
			{
				// 非 Windows 上只有 enigo 的跨平台变体可用；OEM 标点与
				// Pause / PrintScr / Numlock / MediaStop 是平台专属变体。
				if vk_to_key(vk).is_some() {
					mapped += 1;
				}
			}
		}
		#[cfg(windows)]
		assert_eq!(mapped, 108, "支持的主键数量变化时同步检查 hotkey::key_label");
		#[cfg(not(windows))]
		assert!(mapped >= 90, "跨平台键至少应全部映射，实际 {mapped}");
	}

	#[test]
	fn vk_to_key_rejects_placeholder_and_unmapped_codes() {
		for vk in [0u16, 1, 0x0A, 146, 0x84, 0x87, 200, 0xE2, u16::MAX] {
			assert!(vk_to_key(vk).is_none(), "vk {vk:#04X} 不应映射到 enigo 键");
		}
	}

	#[test]
	fn switch_profile_resolves_current_device_and_page_index() {
		let settings = json!({ "ProfileUUID": "\"Folder\"", "DeviceUUID": "", "PageIndex": 2 });
		let (device, profile, page) = resolve_switch_profile(&settings, "sd-current").unwrap();
		assert_eq!(device, "sd-current");
		assert_eq!(profile, "Folder");
		assert_eq!(page, Some(2));
	}

	#[test]
	fn switch_profile_rejects_a_disconnected_target_device() {
		// 显式指定了没连着的设备：必须放弃，而不是静默切当前设备。
		let settings = json!({ "ProfileUUID": "Folder", "DeviceUUID": "sd-missing" });
		assert!(resolve_switch_profile(&settings, "sd-current").is_none());
	}

	#[test]
	fn switch_profile_requires_a_target() {
		assert!(resolve_switch_profile(&json!({}), "sd-current").is_none());
		assert!(resolve_switch_profile(&json!({ "ProfileUUID": "" }), "sd-current").is_none());
	}

	#[test]
	fn open_app_prefers_an_existing_later_executable_field() {
		let settings = json!({
			"exec": r"C:\Old\Missing.exe",
			"bundle_path": r"C:\New\App.exe",
			"source": r"C:\Users\me\Start Menu\App.lnk"
		});
		let exists = |p: &str| p == r"C:\New\App.exe";
		let resolve = |_: &str| None;
		assert_eq!(
			resolve_open_app_path_with(&settings, &exists, &resolve).as_deref(),
			Some(r"C:\New\App.exe")
		);
	}

	#[test]
	fn open_app_uses_shortcut_target_when_stored_executable_is_gone() {
		let settings = json!({
			"exec": r"C:\Old\OpenCode.exe",
			"bundle_path": r"C:\Old\OpenCode.exe",
			"source": r"C:\Users\me\Start Menu\OpenCode.lnk"
		});
		let exists = |p: &str| {
			p == r"C:\Users\me\Start Menu\OpenCode.lnk" || p == r"C:\New\opencode-desktop.exe"
		};
		let resolve = |p: &str| {
			(p == r"C:\Users\me\Start Menu\OpenCode.lnk").then(|| r"C:\New\opencode-desktop.exe".to_owned())
		};
		assert_eq!(
			resolve_open_app_path_with(&settings, &exists, &resolve).as_deref(),
			Some(r"C:\New\opencode-desktop.exe")
		);
	}

	#[test]
	fn open_app_resolves_executable_shortcut_used_as_exec() {
		let settings = json!({
			"exec": r"C:\Users\me\Start Menu\OpenCode.lnk",
			"bundle_path": r"C:\Users\me\Start Menu\OpenCode.lnk"
		});
		let exists = |p: &str| {
			p == r"C:\Users\me\Start Menu\OpenCode.lnk" || p == r"C:\Apps\opencode-desktop.exe"
		};
		let resolve = |p: &str| {
			(p == r"C:\Users\me\Start Menu\OpenCode.lnk").then(|| r"C:\Apps\opencode-desktop.exe".to_owned())
		};
		assert_eq!(
			resolve_open_app_path_with(&settings, &exists, &resolve).as_deref(),
			Some(r"C:\Apps\opencode-desktop.exe"),
			"exec 填成 .lnk 时也要解析到真实 exe，进程检测/切前台才有效"
		);
	}

	#[test]
	fn open_app_falls_back_to_existing_shortcut_if_resolution_fails() {
		let settings = json!({
			"exec": r"C:\Old\App.exe",
			"source": r"C:\Users\me\Start Menu\App.lnk"
		});
		let exists = |p: &str| p == r"C:\Users\me\Start Menu\App.lnk";
		let resolve = |_: &str| None;
		assert_eq!(
			resolve_open_app_path_with(&settings, &exists, &resolve).as_deref(),
			Some(r"C:\Users\me\Start Menu\App.lnk")
		);
	}

	#[test]
	fn open_app_keeps_old_path_for_warning_when_nothing_exists() {
		let settings = json!({ "exec": r"C:\Gone\App.exe", "source": r"C:\Gone\App.lnk" });
		let exists = |_: &str| false;
		let resolve = |_: &str| None;
		assert_eq!(
			resolve_open_app_path_with(&settings, &exists, &resolve).as_deref(),
			Some(r"C:\Gone\App.exe")
		);
	}

	#[test]
	fn text_settings_reads_official_fields() {
		let parsed = parse_text_settings(&serde_json::json!({
			"text": "第一行\n第二行",
			"typing_mode": false,
			"send_enter": true
		}));
		assert_eq!(parsed.text, "第一行\n第二行");
		assert!(!parsed.typing_mode, "typing_mode=false selects clipboard paste");
		assert!(parsed.send_enter);
	}

	#[test]
	fn text_settings_reads_legacy_fields() {
		let parsed = parse_text_settings(&serde_json::json!({
			"pastedText": "legacy text",
			"isTypingMode": false,
			"isSendingEnter": true
		}));
		assert_eq!(parsed.text, "legacy text");
		assert!(!parsed.typing_mode);
		assert!(parsed.send_enter);
	}

	#[test]
	fn text_settings_default_to_typing_without_enter() {
		let parsed = parse_text_settings(&serde_json::json!({ "text": "hello" }));
		assert_eq!(parsed.text, "hello");
		assert!(parsed.typing_mode);
		assert!(!parsed.send_enter);
	}

	#[test]
	fn delay_child_accepts_lowercase_and_pascal_case_delay() {
		assert_eq!(delay_child_ms(&serde_json::json!({ "delay": 3000 })), 3000);
		assert_eq!(delay_child_ms(&serde_json::json!({ "Delay": 1500 })), 1500);
		assert_eq!(delay_child_ms(&serde_json::json!({})), 0);
	}

	#[test]
	fn detached_dispatch_returns_before_slow_work_finishes() {
		// 模拟真实设备读取循环：Tokio worker 里派发耗时任务时，调用必须立刻返回，
		// 否则后续硬件按键都会排在它后面。
		let rt = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.expect("runtime");
		rt.block_on(async {
			let (tx, mut rx) = tokio::sync::oneshot::channel();
			let started = std::time::Instant::now();
			run_detached(move || {
				std::thread::sleep(std::time::Duration::from_millis(150));
				let _ = tx.send(());
			});
			assert!(
				started.elapsed() < std::time::Duration::from_millis(60),
				"派发耗时 {} ms，仍在阻塞调用线程",
				started.elapsed().as_millis()
			);
			assert!(rx.try_recv().is_err(), "后台任务不应同步完成");
			tokio::time::timeout(std::time::Duration::from_secs(2), rx)
				.await
				.expect("后台任务应在 2 秒内完成")
				.expect("后台任务结果通道未断开");
		});
	}

	#[test]
	fn detached_dispatch_uses_thread_without_a_runtime() {
		let (tx, rx) = std::sync::mpsc::channel();
		let started = std::time::Instant::now();
		run_detached(move || {
			std::thread::sleep(std::time::Duration::from_millis(120));
			let _ = tx.send(());
		});
		assert!(
			started.elapsed() < std::time::Duration::from_millis(60),
			"无 Tokio runtime 时也必须立即返回"
		);
		rx.recv_timeout(std::time::Duration::from_secs(2))
			.expect("后台线程应执行任务");
	}

	#[test]
	fn short_press_action_follows_running_state_and_bring_to_front() {
		assert_eq!(short_press_action(false, true), ShortPressAction::Launch);
		assert_eq!(short_press_action(false, false), ShortPressAction::Launch);
		assert_eq!(
			short_press_action(true, true),
			ShortPressAction::Activate,
			"官方默认：已在运行时短按把主窗口切到前台并给焦点"
		);
		assert_eq!(
			short_press_action(true, false),
			ShortPressAction::Ignore,
			"bring_to_front=false 时保持后台、不重复启动"
		);
	}

	#[cfg(windows)]
	#[test]
	fn short_press_on_running_app_does_not_spawn_another_process() {
		// 用测试进程自己的 exe 当目标：它必然在运行。这里关闭 bring_to_front，
		// 验证「不切前台」选项确实不会重复 spawn 一个副本，也不会去抢焦点。
		let exe = std::env::current_exe().expect("current exe");
		let name = exe.file_name().unwrap().to_string_lossy().into_owned();
		let instance = crate::shared::ActionInstance {
			action: crate::shared::Action {
				name: "Open Application".to_owned(),
				uuid: "com.elgato.streamdeck.system.openapp".to_owned(),
				plugin: "com.elgato.streamdeck.system".to_owned(),
				tooltip: String::new(),
				icon: String::new(),
				disable_automatic_states: false,
				visible_in_action_list: true,
				supported_in_multi_actions: true,
				property_inspector: String::new(),
				controllers: vec!["Keypad".to_owned()],
				encoder: None,
				states: vec![crate::shared::ActionState::default()],
			},
			context: crate::shared::ActionContext {
				device: "sd-test".to_owned(),
				profile: "P".to_owned(),
				controller: "Keypad".to_owned(),
				position: 0,
				index: 0,
			},
			states: vec![crate::shared::ActionState::default()],
			current_state: 0,
			settings: serde_json::json!({ "exec": exe.to_string_lossy(), "bring_to_front": false }),
			children: None,
			override_state: None,
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
		};

		let before = count_processes(&name);
		open_app_press(&instance, false).expect("短按应直接返回");
		std::thread::sleep(std::time::Duration::from_millis(400));
		let after = count_processes(&name);
		assert_eq!(
			before, after,
			"bring_to_front=false 且应用已在运行时，短按不能再启动副本（before={before} after={after}）"
		);
	}

	#[cfg(windows)]
	fn count_processes(name: &str) -> usize {
		let mut system = sysinfo::System::new_with_specifics(
			sysinfo::RefreshKind::nothing().with_processes(sysinfo::ProcessRefreshKind::nothing()),
		);
		system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
		system.processes_by_exact_name(name.as_ref()).count()
	}

	#[cfg(windows)]
	#[test]
	fn resolves_installed_opencode_shortcut_if_present() {
		let Ok(appdata) = std::env::var("APPDATA") else { return };
		let lnk = std::path::PathBuf::from(appdata)
			.join(r"Microsoft\Windows\Start Menu\Programs\OpenCode.lnk");
		if !lnk.is_file() {
			return;
		}
		let target = shortcut_target(&lnk.to_string_lossy()).expect("应能读取 OpenCode.lnk 的目标");
		assert!(
			std::path::Path::new(&target).is_file(),
			"快捷方式目标应指向当前存在的 exe: {target}"
		);
	}
}
