use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;

static SLEEP_TIMEOUT_MINUTES: AtomicU16 = AtomicU16::new(0);
static LAST_ACTIVITY: LazyLock<DashMap<String, Instant>> = LazyLock::new(DashMap::new);

static SLEEP_WHEN_COMPUTER_LOCKED: AtomicBool = AtomicBool::new(false);
static COMPUTER_LOCKED: AtomicBool = AtomicBool::new(false);

static SLEEPING_DEVICES: LazyLock<DashMap<String, ()>> = LazyLock::new(DashMap::new);

/// 刚熄屏的「静默期」。
///
/// 按下熄屏键 → 熄屏 → **松手**会触发 `key_up`，而 `key_up` 也会调
/// `note_activity` 唤醒设备。按下和松手只隔几十毫秒，用户看到的就是
/// 「闪一下又亮回来」。
///
/// 这里记下熄屏时刻，静默期内的按键事件全部忽略。
static QUIET_UNTIL: LazyLock<DashMap<String, Instant>> = LazyLock::new(DashMap::new);

/// 熄屏后的静默时长。要盖住「松手」这一次事件。
const SLEEP_QUIET: Duration = Duration::from_millis(700);

pub fn is_device_sleeping(device: &str) -> bool {
	SLEEPING_DEVICES.contains_key(device)
}

pub fn init_device_sleep() {
	SLEEP_TIMEOUT_MINUTES.store(crate::store::get_settings().value.sleep_timeout_minutes, Ordering::Relaxed);
	SLEEP_WHEN_COMPUTER_LOCKED.store(crate::store::get_settings().value.sleep_when_computer_locked, Ordering::Relaxed);

	tokio::spawn(async {
		loop {
			if let Err(error) = sleep_idle_devices().await {
				log::warn!("Failed to update sleeping devices: {error}");
			}
			tokio::time::sleep(Duration::from_secs(2)).await;
		}
	});
}

pub async fn update_sleep_timeout_minutes(minutes: u16) -> Result<(), anyhow::Error> {
	SLEEP_TIMEOUT_MINUTES.store(minutes, Ordering::Relaxed);

	if minutes == 0 && !(SLEEP_WHEN_COMPUTER_LOCKED.load(Ordering::Relaxed) && COMPUTER_LOCKED.load(Ordering::Relaxed)) {
		for device in SLEEPING_DEVICES.iter().map(|entry| entry.key().clone()).collect::<Vec<_>>() {
			wake_device(&device).await?;
		}
	}

	Ok(())
}

pub async fn note_activity(device: &str) -> Result<bool, anyhow::Error> {
	if SLEEP_WHEN_COMPUTER_LOCKED.load(Ordering::Relaxed) && COMPUTER_LOCKED.load(Ordering::Relaxed) {
		return Ok(true);
	}

	// 刚熄屏的静默期内，任何按键事件都忽略。
	//
	// 关键：熄屏键的 `key_up`（松手）也会走到这里。如果不挡，
	// 按下熄屏 → 松手唤醒，屏幕只会闪一下。
	if let Some(until) = QUIET_UNTIL.get(device).map(|t| *t.value())
		&& Instant::now() < until
	{
		return Ok(true);
	}

	LAST_ACTIVITY.insert(device.to_owned(), Instant::now());

	// 返回 true = 「这次按键只用来唤醒，不要触发动作」。
	//
	// Elgato 官方就是这个行为：熄屏状态下按第一下只是把屏幕点亮，
	// 不会顺手把那个键按下去。否则用户想唤醒时反而误触了应用。
	let woke = wake_device(device).await?;
	if woke {
		// 唤醒后必须让插件重画，否则屏幕亮了但插件键还是黑的。
		if let Err(error) = repaint_after_wake(device).await {
			log::warn!("唤醒后重绘失败: {error}");
		}
	}

	Ok(woke)
}

pub fn deregister_device(device: &str) {
	LAST_ACTIVITY.remove(device);
	SLEEPING_DEVICES.remove(device);
}

pub async fn sleep_device(device: String) -> Result<(), anyhow::Error> {
	// 顺序很重要：**先**标记为休眠，再清屏。
	//
	// 反过来的话，`clear_screen` 和标记之间会有一个窗口期，时钟 ticker
	// 或插件 setImage 可能插进来把屏幕重新点亮。先标记能让所有渲染
	// （push_key / render_profile）立刻短路。
	SLEEPING_DEVICES.insert(device.clone(), ());

	// 静默期：挡住紧接着到来的「松手」事件。
	QUIET_UNTIL.insert(device.clone(), Instant::now() + SLEEP_QUIET);

	crate::events::outbound::devices::clear_screen(device.clone()).await?;
	crate::events::outbound::devices::set_device_brightness(&device, 0).await?;

	log::info!("设备 {device} 已熄屏");
	Ok(())
}

async fn sleep_idle_devices() -> Result<(), anyhow::Error> {
	let timeout = SLEEP_TIMEOUT_MINUTES.load(Ordering::Relaxed);
	if timeout == 0 {
		return Ok(());
	}

	let idle_after = Duration::from_secs(timeout as u64 * 60);
	let now = Instant::now();
	let device_ids = LAST_ACTIVITY.iter().map(|entry| entry.key().clone()).collect::<Vec<_>>();

	for device in device_ids {
		let Some(last_activity) = LAST_ACTIVITY.get(&device).map(|entry| *entry.value()) else { continue };
		if now.duration_since(last_activity) < idle_after || is_device_sleeping(&device) {
			continue;
		}

		sleep_device(device).await?;
	}

	Ok(())
}

pub async fn wake_device(device: &str) -> Result<bool, anyhow::Error> {
	if SLEEPING_DEVICES.remove(device).is_some() {
		let brightness = crate::store::get_settings().value.brightness;
		crate::events::outbound::devices::set_device_brightness(device, brightness).await?;
		return Ok(true);
	}

	Ok(false)
}

/// 唤醒后重绘。
///
/// `render_profile` 本身已经会通知插件重画它们的键，所以这里直接调它。
pub async fn repaint_after_wake(device: &str) -> Result<(), anyhow::Error> {
	crate::renderer::render_profile(device).await
}

pub async fn update_sleep_when_computer_locked(enabled: bool) -> Result<(), anyhow::Error> {
	SLEEP_WHEN_COMPUTER_LOCKED.store(enabled, Ordering::Relaxed);
	if enabled && COMPUTER_LOCKED.load(Ordering::Relaxed) {
		sleep_for_computer_lock().await?;
	} else if !enabled {
		wake_from_computer_lock().await?;
	}
	Ok(())
}

pub async fn sleep_for_computer_lock() -> Result<(), anyhow::Error> {
	COMPUTER_LOCKED.store(true, Ordering::Relaxed);
	if !SLEEP_WHEN_COMPUTER_LOCKED.load(Ordering::Relaxed) {
		return Ok(());
	}
	let device_ids = crate::shared::DEVICES.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>();
	for device in device_ids {
		sleep_device(device).await?;
	}
	Ok(())
}

pub async fn wake_from_computer_lock() -> Result<(), anyhow::Error> {
	COMPUTER_LOCKED.store(false, Ordering::Relaxed);
	let device_ids = SLEEPING_DEVICES.iter().map(|entry| entry.key().clone()).collect::<Vec<_>>();
	for device in device_ids {
		LAST_ACTIVITY.insert(device.to_owned(), Instant::now());
		wake_device(&device).await?;
	}
	Ok(())
}

pub async fn apply_initial_device_sleep(device: &str) -> Result<(), anyhow::Error> {
	LAST_ACTIVITY.insert(device.to_owned(), Instant::now());
	if SLEEP_WHEN_COMPUTER_LOCKED.load(Ordering::Relaxed) && COMPUTER_LOCKED.load(Ordering::Relaxed) {
		sleep_device(device.to_owned()).await?;
	}
	Ok(())
}
