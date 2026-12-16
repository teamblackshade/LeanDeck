use super::Error;

use crate::shared::DEVICES;
use crate::store::profiles::{PROFILE_STORES, acquire_locks_mut, get_device_profiles, save_profile_now};
pub fn get_profiles(device: &str) -> Result<Vec<String>, Error> {
	Ok(get_device_profiles(device)?)
}

/// 取某个 profile 所在页组的兄弟页顺序（含自己）。
///
/// GUI 的页切换器用它。不在任何页组里（比如文件夹子页）时返回空。
pub async fn get_page_group(device: &str, profile: &str) -> Vec<String> {
	let mut stores = crate::store::profiles::DEVICE_STORES.write().await;
	stores.page_group(device, profile).unwrap_or_default()
}
pub async fn get_selected_profile(device: String) -> Result<crate::shared::Profile, Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	let selected_profile = locks.device_stores.get_selected_profile(&device)?;
	let profile = locks.profile_stores.get_profile_store(&DEVICES.get(&device).unwrap(), &selected_profile)?;

	Ok(profile.value.clone())
}

#[allow(clippy::flat_map_identity)]
pub async fn set_selected_profile(device: String, id: String) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	// If a profile save is pending for this device, save it immediately to prevent losing profile data
	if let Err(error) = save_profile_now(&device, &mut locks).await {
		log::error!("Failed to save profile for device {device}: {error}");
	}

	let selected_profile = locks.device_stores.get_selected_profile(&device)?;

	if selected_profile != id {
		log::info!("切页开始: {selected_profile} → {id}");

		// 立刻把「当前页」翻到新页，抢在旧页插件的异步 setImage 之前。
		// 镜像一更新，`push_key` 就会丢掉所有带旧页 context 的推送，
		// 不用等下面这把写锁释放。
		crate::store::profiles::remember_selected_page(&device, &id);

		let old_profile = &locks.profile_stores.get_profile_store(&DEVICES.get(&device).unwrap(), &selected_profile)?.value;
		for instance in old_profile
			.keys
			.iter()
			.flatten()
			.chain(&mut old_profile.sliders.iter().flatten())
			.chain(&mut old_profile.infobars.iter().flatten())
		{
			if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
				let _ = crate::events::outbound::will_appear::will_disappear(instance, false).await;
			} else {
				for child in instance.children.as_ref().unwrap() {
					let _ = crate::events::outbound::will_appear::will_disappear(child, false).await;
				}
			}
		}

		// 逐格显式清屏，不能只靠 `clear_screen` 这一次全屏广播。
		//
		// 插件自己缓存「这一格我画过」，收到 willDisappear 未必会去清硬件。
		// 全屏 clear 又是个广播：某些插件会把它当成「设备重置」而忽略，
		// 结果就是切页后零星几格还留着上一页的图（实测是 2×2/3×3 封面组
		// 的那几个成员）。按 position 逐个写黑，任何插件都绕不过去。
		let key_count = (DEVICES.get(&device).map(|d| d.rows as usize * d.columns as usize)).unwrap_or(0);
		for position in 0..key_count {
			let context = crate::shared::Context {
				device: device.clone(),
				profile: selected_profile.clone(),
				controller: "Keypad".to_owned(),
				position: position as u8,
			};
			let _ = crate::events::outbound::devices::update_image(context, None).await;
		}
		log::info!("切页: 旧页 {selected_profile} 已逐格清屏（{key_count} 格）");
	}

	// We must use the mutable version of get_profile_store in order to create the store if it does not exist.
	let store = locks.profile_stores.get_profile_store_mut(&DEVICES.get(&device).unwrap(), &id).await?;
	let new_profile = &store.value;
	for instance in new_profile
		.keys
		.iter()
		.flatten()
		.chain(&mut new_profile.sliders.iter().flatten())
		.chain(&mut new_profile.infobars.iter().flatten())
	{
		if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
			// 失败必须记下来：插件进程不在时 willAppear 会静默失败，
			// 那一格就永远黑着，用户只会看到「切页后某些键不刷新」。
			if let Err(error) = crate::events::outbound::will_appear::will_appear(instance).await {
				log::warn!(
					"willAppear 发送失败（切页）：uuid={} plugin={} position={} err={error}",
					instance.action.uuid,
					instance.action.plugin,
					instance.context.position
				);
			}
		} else {
			for child in instance.children.as_ref().unwrap() {
				let _ = crate::events::outbound::will_appear::will_appear(child).await;
			}
		}
	}
	store.save()?;

	locks.device_stores.set_selected_profile(&device, id.clone())?;
	// 兜底再同步一次：上面的提前更新可能因为 id 与 selected 相同而没走到，
	// 这里保证镜像与存储最终一致。
	crate::store::profiles::remember_selected_page(&device, &id);
	drop(locks);

	// 切换 profile 后必须重新渲染，否则设备会停在上一个 profile 的画面上。
	//
	// 这里不能直接 `render_profile`：它跳过插件键（避免覆盖插件推的图），
	// 而插件此时可能还没收到 `willAppear`，屏幕就停在清屏后的全黑状态。
	// 所以先让插件重画，再补内置动作。
	crate::device_sleep::repaint_after_wake(&device).await.ok();

	// 插件按需启停：新页用到的拉起，不再被任何设备当前页引用的停掉。
	crate::plugin::sync_to_active_profiles().await;

	// 旧页的键面画布不再显示，缓存直接清掉，避免来回翻几页就多占几 MB。
	crate::key_render::clear_render_cache();

	Ok(())
}
pub async fn delete_profile(device: String, profile: String) {
	{
		let mut profile_stores = PROFILE_STORES.write().await;
		profile_stores.delete_profile(&device, &profile);
	}

	// 把这一页从所有页组里摘掉。
	//
	// 不摘的话页切换器会留下一个指向已删文件的按钮：点下去 `set_selected_profile`
	// 找不到 profile，切换静默失败，用户看到的就是「这个按钮坏了」。
	// 组里只剩一页时整组删掉——一页的「页组」没有意义，留着还会让单页设备
	// 误以为有兄弟页。
	let mut stores = crate::store::profiles::DEVICE_STORES.write().await;
	let Ok(groups) = stores.all_page_groups(&device) else {
		return;
	};
	if groups.is_empty() {
		return;
	}

	let mut changed = false;
	let mut next: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
	for (key, mut members) in groups {
		if !members.contains(&profile) {
			next.insert(key, members);
			continue;
		}
		changed = true;
		members.retain(|p| p != &profile);
		if members.len() > 1 {
			// 组还成立：每个成员都要重新指向收窄后的组。
			for member in &members {
				next.insert(member.clone(), members.clone());
			}
		}
	}

	if changed {
		let _ = stores.set_page_groups(&device, next);
	}
}
pub async fn rename_profile(device: String, old_id: String, new_id: String, retain: bool) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	locks.profile_stores.rename_profile(&DEVICES.get(&device).unwrap(), &old_id, &new_id, retain).await?;

	Ok(())
}

pub async fn rerender_images(_app: &dyn crate::UiSink) -> Result<(), anyhow::Error> {
	crate::ui().emit("rerender_images", serde_json::to_value(&()).unwrap_or(serde_json::Value::Null));
	Ok(())
}

/// 新建一个空 profile（可选从另一个 profile 复制内容）。
///
/// `template` 为 `Some(id)` 时复制该 profile 的键位；为 `None` 时创建全空布局。
pub async fn create_profile(device: String, id: String, template: Option<String>) -> Result<(), Error> {
	if id.trim().is_empty() {
		return Err(Error::new("profile 名不能为空".to_owned()));
	}

	let mut locks = acquire_locks_mut().await;
	let Some(info) = DEVICES.get(&device).map(|d| d.clone()) else {
		return Err(Error::new(format!("device {device} not found")));
	};

	// 已经存在就拒绝，避免覆盖用户数据
	if get_device_profiles(&device).map(|v| v.contains(&id)).unwrap_or(false) {
		return Err(Error::new(format!("profile {id} 已存在")));
	}

	// 模板内容（若给了）
	let template_profile = match &template {
		Some(template_id) => Some(locks.profile_stores.get_profile_store(&info, template_id)?.value.clone()),
		None => None,
	};

	// get_profile_store_mut 在 store 不存在时会自动建一个全空布局，
	// 顺便完成 keys/sliders/infobars 的尺寸初始化。
	let store = locks.profile_stores.get_profile_store_mut(&info, &id).await?;

	if let Some(mut source) = template_profile {
		source.id = id.clone();
		source.stale = false;
		store.value = source;
	}

	store.value.id = id;
	store.value.stale = true;
	store.save()?;
	drop(locks);

	// 通知 UI 刷新 profile 列表
	crate::ui().emit("profiles", serde_json::Value::Null);
	Ok(())
}
/// profile 导航栈：记录从哪个 profile 进来的，供「返回上级」使用。
///
/// Elgato 的 profile 是树形结构（子 profile 有 parent），LeanDeck 存的是
/// 扁平文件列表。用运行时栈来模拟，重启后清空（可接受：用户重新点进去即可）。
static PROFILE_STACK: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>> =
	std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// 切换 profile，并记录导航栈（供「返回上级」）。
pub async fn navigate_to_profile(device: String, target: String) -> Result<(), Error> {
	// 记下当前 profile 作为「上级」
	let current = {
		let mut stores = crate::store::profiles::DEVICE_STORES.write().await;
		stores.get_selected_profile(&device).ok()
	};
	if let Some(current) = current {
		if current != target {
			if let Ok(mut stack) = PROFILE_STACK.lock() {
				stack.entry(device.clone()).or_default().push(current);
			}
		}
	}

	set_selected_profile(device, target).await
}

/// 返回上一个 profile（Elgato 的「返回上级」）。
pub async fn back_to_parent_profile(device: String) -> Result<(), Error> {
	let previous = PROFILE_STACK
		.lock()
		.ok()
		.and_then(|mut stack| stack.get_mut(&device).and_then(|v| v.pop()));

	match previous {
		Some(prev) => set_selected_profile(device, prev).await,
		None => {
			log::debug!("profile 栈为空，无法返回上级");
			Ok(())
		}
	}
}

/// 翻页。
///
/// Elgato 里一个 profile 目录下有多页，`Pages.Pages` 给出翻页次序。
/// 迁移后每页是独立 profile 文件，页组记录在 `DeviceConfig.page_groups`，
/// 这里只在同组内翻，不会串到别的 profile 或文件夹子页。
pub async fn switch_page(device: String, direction: i32) -> Result<(), Error> {
	let (profiles, current) = {
		let mut stores = crate::store::profiles::DEVICE_STORES.write().await;
		let current = stores.get_selected_profile(&device)?;
		(stores.page_order(&device, &current)?, current)
	};

	if profiles.len() < 2 {
		return Ok(());
	}

	let idx = profiles.iter().position(|p| *p == current).unwrap_or(0);
	let next = if direction >= 0 {
		(idx + 1) % profiles.len()
	} else {
		(idx + profiles.len() - 1) % profiles.len()
	};

	set_selected_profile(device, profiles[next].clone()).await
}