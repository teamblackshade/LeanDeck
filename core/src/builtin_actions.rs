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
			crate::events::frontend::profiles::switch_page(instance.context.device.clone(), 1).await?;
			Ok(true)
		}
		"com.elgato.streamdeck.page.previous" => {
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

fn open_app(settings: &serde_json::Value) -> anyhow::Result<()> {
	// Elgato 用 "path" 存 exe 路径；有的版本用 "app"
	let path = settings
		.get("path")
		.or_else(|| settings.get("app"))
		.and_then(|v| v.as_str());

	if let Some(path) = path {
		let path = strip_quotes(path);
		if !path.is_empty() {
			let _ = open::that_detached(path);
		}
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
	crate::events::frontend::profiles::set_selected_profile(context.device.clone(), uuid.to_owned()).await?;
	Ok(())
}
