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

/// 判断一个 UUID 是否由内置动作处理。
pub fn handles(uuid: &str) -> bool {
	uuid.starts_with("com.elgato.streamdeck.")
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
			// 宏里的「等待」步骤。`delay` 是毫秒。
			let ms = settings.get("delay").and_then(|v| v.as_u64()).unwrap_or(0);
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
/// enigo 0.5 在 Windows 上把 `Key` 定义成平台专属枚举（`Key::A`、`Key::Num0`
/// 等），所以这里是逐项映射。未识别的返回 `None`（静默跳过，不影响其他键）。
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
		// 标点（迁移配置里常见，enigo 用 OEM 命名）
		0xBA => Key::OEM1,
		0xBB => Key::OEMPlus,
		0xBC => Key::OEMComma,
		0xBD => Key::OEMMinus,
		0xBE => Key::OEMPeriod,
		0xBF => Key::OEM2,
		0xC0 => Key::OEM3,
		0xDB => Key::OEM4,
		0xDC => Key::OEM5,
		0xDD => Key::OEM6,
		0xDE => Key::OEM7,
		// 多媒体
		0xB0 => Key::MediaNextTrack,
		0xB1 => Key::MediaPrevTrack,
		0xB2 => Key::MediaStop,
		0xB3 => Key::MediaPlayPause,
		0xAD => Key::VolumeMute,
		0xAE => Key::VolumeDown,
		0xAF => Key::VolumeUp,
		_ => return None,
	})
}

// ─────────────────────────── 文本 ───────────────────────────

fn text(settings: &serde_json::Value) -> anyhow::Result<()> {
	use enigo::{Enigo, Keyboard, Settings};

	let Some(s) = settings.get("text").and_then(|v| v.as_str()) else {
		return Ok(());
	};
	if s.is_empty() {
		return Ok(());
	}

	let mut enigo = Enigo::new(&Settings::default())?;
	enigo.text(s)?;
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

/// 处理一次「打开应用」按键。
///
/// - 短按：应用没启动就启动；已在运行就切到前台并给焦点
///   （settings 里的 `bring_to_front`，Elgato 默认开启）
/// - 长按：强制退出该应用（settings 里的 `long_press: "quit"`）
///
/// 这两个行为是 Elgato 官方按键的默认交互，用户每天都用。
pub fn open_app_press(instance: &crate::shared::ActionInstance, long_press: bool) -> anyhow::Result<()> {
	let settings = &instance.settings;
	let path = settings
		.get("exec")
		.or_else(|| settings.get("bundle_path"))
		.or_else(|| settings.get("source"))
		.or_else(|| settings.get("path"))
		.or_else(|| settings.get("app"))
		.and_then(|v| v.as_str())
		.map(strip_quotes)
		.filter(|s| !s.is_empty());

	let Some(path) = path else {
		log::warn!("openapp 没有可用的启动路径: {settings}");
		return Ok(());
	};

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

	// 短按：已经在跑就切前台，否则启动。
	if crate::app_running::is_running(path) {
		let bring_to_front = settings.get("bring_to_front").and_then(|v| v.as_bool()).unwrap_or(true);
		if bring_to_front && crate::app_window::activate(path) {
			return Ok(());
		}
		// 切前台失败（窗口还没建好等）就退回「再启动一次」，
		// 对多数应用相当于把自己唤到前台。
	}

	open_app(settings)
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
	let path = settings
		.get("exec")
		.or_else(|| settings.get("bundle_path"))
		.or_else(|| settings.get("source"))
		.or_else(|| settings.get("path"))
		.or_else(|| settings.get("app"))
		.and_then(|v| v.as_str());

	let Some(path) = path else {
		log::warn!("openapp 没有可用的启动路径: {settings}");
		return Ok(());
	};

	let path = strip_quotes(path);
	if path.is_empty() {
		return Ok(());
	}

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
	let Some(uuid) = settings.get("ProfileUUID").and_then(|v| v.as_str()) else {
		return Ok(());
	};
	let uuid = strip_quotes(uuid);
	if uuid.is_empty() {
		return Ok(());
	}

	// 必须走 navigate_to_profile 而不是 set_selected_profile：
	// 前者会把当前 profile 压进导航栈，子页里的「返回上级」才能工作。
	crate::events::frontend::profiles::navigate_to_profile(context.device.clone(), uuid.to_owned()).await?;
	Ok(())
}
