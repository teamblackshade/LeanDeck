//! 官方文件夹（Folder）语义：`Exit` 长按回根、Auto Exit 计时。
//!
//! 官方 6.5 起，每个文件夹可以设置 0–60 秒自动退出；单个动作可以覆盖。
//! LeanDeck 的文件夹是「父 profile + 子 profile」，`Exit` 动作就是
//! `com.elgato.streamdeck.profile.backtoparent`。官方落盘形状是 Exit 动作
//! 对象上与 `Settings` 平级的 `AutoExit = { Delay, Enabled }`；
//! GUI 表单也会把它写进 `settings.AutoExit`，读取时两者都兼容。
//!
//! 这里只放纯函数与计时状态，真正的切 profile 由调用方完成。

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 官方 Auto Exit 上限（0–60 秒）。
pub const AUTO_EXIT_MAX_SECONDS: u64 = 60;

/// 解析 Exit 动作上的 `AutoExit`。
///
/// 兼容 `{ "Delay": 10, "Enabled": true }`、`{ "delay": 10 }` 以及直接写数字。
/// `Enabled` 缺失时视为开启（官方默认在用户设置后写入 Enabled）。
pub fn parse_auto_exit(settings: &serde_json::Value) -> Option<u64> {
	let auto = settings.get("AutoExit").or_else(|| settings.get("autoExit"))?;
	let seconds = match auto {
		serde_json::Value::Number(number) => number.as_u64(),
		serde_json::Value::Object(object) => {
			let enabled = object
				.get("Enabled")
				.or_else(|| object.get("enabled"))
				.and_then(|value| value.as_bool())
				.unwrap_or(true);
			if !enabled {
				return None;
			}
			object
				.get("Delay")
				.or_else(|| object.get("delay"))
				.and_then(|value| {
					value
						.as_u64()
						.or_else(|| value.as_f64().map(|seconds| seconds.max(0.0) as u64))
				})
		}
		_ => None,
	}?;
	(seconds > 0).then(|| seconds.min(AUTO_EXIT_MAX_SECONDS))
}

/// 单个计时器的状态。
#[derive(Debug, Clone)]
struct AutoExitTimer {
	/// 进入的文件夹 profile。
	profile: String,
	/// 上次活动时间 + 延迟。
	deadline: Instant,
	delay: Duration,
}

static TIMERS: LazyLock<Mutex<HashMap<String, AutoExitTimer>>> =
	LazyLock::new(|| Mutex::new(HashMap::new()));

/// 进入文件夹时启动计时。`delay_seconds` 为 0 或 None 时不启动。
pub fn arm(device: &str, profile: &str, delay_seconds: Option<u64>) {
	let mut timers = match TIMERS.lock() {
		Ok(timers) => timers,
		Err(poisoned) => poisoned.into_inner(),
	};
	match delay_seconds.filter(|seconds| *seconds > 0) {
		Some(seconds) => {
			let delay = Duration::from_secs(seconds.min(AUTO_EXIT_MAX_SECONDS));
			timers.insert(
				device.to_owned(),
				AutoExitTimer {
					profile: profile.to_owned(),
					deadline: Instant::now() + delay,
					delay,
				},
			);
		}
		None => {
			timers.remove(device);
		}
	}
}

/// 文件夹内有按键活动：把截止时间往后推。
pub fn note_activity(device: &str) {
	let mut timers = match TIMERS.lock() {
		Ok(timers) => timers,
		Err(poisoned) => poisoned.into_inner(),
	};
	if let Some(timer) = timers.get_mut(device) {
		timer.deadline = Instant::now() + timer.delay;
	}
}

/// 离开文件夹（返回上级 / 切页）时取消计时。
pub fn disarm(device: &str) {
	let mut timers = match TIMERS.lock() {
		Ok(timers) => timers,
		Err(poisoned) => poisoned.into_inner(),
	};
	timers.remove(device);
}

/// 取已到期的设备及其文件夹 profile。调用方负责切回上级并 `disarm`。
pub fn expired(now: Instant) -> Vec<(String, String)> {
	let mut timers = match TIMERS.lock() {
		Ok(timers) => timers,
		Err(poisoned) => poisoned.into_inner(),
	};
	let due = timers
		.iter()
		.filter(|(_, timer)| timer.deadline <= now)
		.map(|(device, timer)| (device.clone(), timer.profile.clone()))
		.collect::<Vec<_>>();
	for (device, _) in &due {
		timers.remove(device);
	}
	due
}

/// 确保 Auto Exit 轮询任务已经启动（进程内只启动一次）。
///
/// 任务每 500ms 检查一次到期计时器；到期时如果设备仍停在那个文件夹
/// profile 上，就沿导航栈返回上级。
pub fn ensure_ticker() {
	use std::sync::Once;
	static START: Once = Once::new();
	// 运行时的判断必须在 `call_once` 外面：如果第一次调用来自非 runtime
	// 线程，`Once` 会被白白消耗掉，Auto Exit 之后永远起不来。
	if tokio::runtime::Handle::try_current().is_err() {
		return;
	}
	START.call_once(|| {
		tokio::spawn(async {
			let mut tick = tokio::time::interval(Duration::from_millis(500));
			tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
			loop {
				tick.tick().await;
				for (device, profile) in expired(Instant::now()) {
					let still_there = crate::store::profiles::remembered_selected_page(&device)
						.as_deref()
						.is_some_and(|current| current == profile);
					if still_there {
						let _ = crate::events::frontend::profiles::back_to_parent_profile(device).await;
					}
				}
			}
		});
	});
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_official_auto_exit_shape() {
		let settings = serde_json::json!({ "AutoExit": { "Delay": 10, "Enabled": true } });
		assert_eq!(parse_auto_exit(&settings), Some(10));
	}

	#[test]
	fn disabled_auto_exit_is_none() {
		let settings = serde_json::json!({ "AutoExit": { "Delay": 10, "Enabled": false } });
		assert_eq!(parse_auto_exit(&settings), None);
	}

	#[test]
	fn zero_and_missing_are_none() {
		assert_eq!(parse_auto_exit(&serde_json::json!({ "AutoExit": { "Delay": 0 } })), None);
		assert_eq!(parse_auto_exit(&serde_json::json!({})), None);
		assert_eq!(parse_auto_exit(&serde_json::json!({ "AutoExit": 5 })), Some(5));
	}

	#[test]
	fn clamps_to_sixty_seconds() {
		assert_eq!(
			parse_auto_exit(&serde_json::json!({ "AutoExit": { "Delay": 600 } })),
			Some(AUTO_EXIT_MAX_SECONDS)
		);
	}

	#[test]
	fn timer_expires_after_delay() {
		arm("sd-test", "Folder", Some(30));
		let now = Instant::now();
		assert!(expired(now).is_empty(), "not due yet");
		let later = now + Duration::from_secs(31);
		let due = expired(later);
		assert_eq!(due, vec![("sd-test".to_owned(), "Folder".to_owned())]);
		assert!(expired(later).is_empty(), "timer is removed after firing");
		disarm("sd-test");
	}

	#[test]
	fn activity_extends_deadline() {
		arm("sd-activity", "Folder", Some(1));
		note_activity("sd-activity");
		let almost = Instant::now() + Duration::from_millis(900);
		assert!(expired(almost).is_empty(), "activity pushed the deadline");
		disarm("sd-activity");
	}
}
