use super::Store;

use crate::shared::{ActionInstance, DEVICES, DeviceInfo, Profile, config_dir, copy_dir, initialise_encoder_layout};

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Context, anyhow};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

#[cfg(test)]
mod tests {
	use super::*;
	use crate::shared::{Action, ActionContext, ActionState};

	fn instance(controller: &str, property_inspector: &str) -> ActionInstance {
		let action = Action {
			name: "Weather".to_owned(),
			uuid: "com.test.weather".to_owned(),
			plugin: "com.test".to_owned(),
			tooltip: String::new(),
			icon: String::new(),
			disable_automatic_states: false,
			visible_in_action_list: true,
			supported_in_multi_actions: true,
			property_inspector: property_inspector.to_owned(),
			controllers: vec!["Keypad".to_owned()],
			encoder: None,
			states: vec![ActionState::default()],
		};
		ActionInstance {
			action,
			context: ActionContext {
				device: "sd-test".to_owned(),
				profile: "P".to_owned(),
				controller: controller.to_owned(),
				position: 0,
				index: 0,
			},
			states: vec![ActionState::default()],
			current_state: 0,
			settings: serde_json::json!({}),
			children: None,
			override_state: None,
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
		}
	}

	#[test]
	fn hydrate_fills_missing_property_inspector_and_controller() {
		let mut loaded = instance("Encoder", "");
		let mut template = instance("Keypad", "/plugins/com.test/pi.html");
		template.action.uuid.clone_from(&loaded.action.uuid);
		template.action.plugin.clone_from(&loaded.action.plugin);
		hydrate_manifest_defaults(&mut loaded, &[&template.action]);
		assert_eq!(loaded.action.property_inspector, "/plugins/com.test/pi.html");
		assert!(loaded.action.controllers.iter().any(|c| c == "Encoder"));
	}

	#[test]
	fn hydrate_keeps_explicit_override() {
		let mut loaded = instance("Keypad", "/custom/pi.html");
		let template = instance("Keypad", "/plugins/com.test/pi.html");
		hydrate_manifest_defaults(&mut loaded, &[&template.action]);
		assert_eq!(loaded.action.property_inspector, "/custom/pi.html");
	}
}

/// 旧 profile 里存的 `action` 是创建时的快照；插件升级后新增的
/// `PropertyInspectorPath` 或 `Encoder` 布局不会自动出现在旧动作上。
/// 加载时从当前插件清单补齐空字段，避免旧键的 Property Inspector 打不开。
fn hydrate_manifest_defaults(instance: &mut ActionInstance, actions: &[&crate::shared::Action]) {
	if let Some(template) = actions.iter().find(|action| action.uuid == instance.action.uuid) {
		if instance.action.property_inspector.is_empty() {
			instance.action.property_inspector = template.property_inspector.clone();
		}
		if instance.action.encoder.is_none() {
			instance.action.encoder = template.encoder.clone();
		}
	}
	// 迁移来的动作清单快照只写了 Keypad；按实际槽位补上控制器。
	let controller = &instance.context.controller;
	if !instance.action.controllers.iter().any(|item| item == controller) {
		instance.action.controllers.push(controller.clone());
	}
	if let Some(children) = &mut instance.children {
		for child in children {
			hydrate_manifest_defaults(child, actions);
		}
	}
}

pub struct ProfileStores {
	stores: HashMap<String, Store<Profile>>,
}

impl ProfileStores {
	fn canonical_id(device: &str, id: &str) -> String {
		if cfg!(target_os = "windows") {
			PathBuf::from(device).join(id.replace('/', "\\")).to_str().unwrap().to_owned()
		} else {
			PathBuf::from(device).join(id).to_str().unwrap().to_owned()
		}
	}

	pub fn get_profile_store(&self, device: &DeviceInfo, id: &str) -> Result<&Store<Profile>, anyhow::Error> {
		self.stores.get(&Self::canonical_id(&device.id, id)).ok_or_else(|| anyhow!("profile not found"))
	}

	pub async fn get_profile_store_mut(&mut self, device: &DeviceInfo, id: &str) -> Result<&mut Store<Profile>, anyhow::Error> {
		let canonical_id = Self::canonical_id(&device.id, id);
		if self.stores.contains_key(&canonical_id) {
			Ok(self.stores.get_mut(&canonical_id).unwrap())
		} else {
			let default = Profile {
				id: id.to_owned(),
				keys: Vec::new(),
				sliders: Vec::new(),
				infobars: Vec::new(),

				stale: false,
			};

			let mut store = Store::new(&canonical_id, &config_dir().join("profiles"), default).context(format!("Failed to create store for profile {}", canonical_id))?;
			store.value.keys.resize((device.rows * device.columns + device.touchpoints) as usize, None);
			store.value.sliders.resize(device.encoders as usize, None);
			store.value.infobars.resize(device.infobars as usize, None);

			let categories = crate::shared::CATEGORIES.read().await;
			let actions = categories.values().flat_map(|v| v.actions.iter()).collect::<Vec<_>>();
			let plugins_dir = config_dir().join("plugins");
			let registered = crate::events::registered_plugins().await;
			let keep_instance = |instance: &ActionInstance| -> bool {
				// LeanDeck 自己的内置动作（多动作、切换动作）
				if instance.action.plugin == "opendeck" {
					return true;
				}
				// Elgato 官方内置动作：由 core 的 builtin_actions 直接执行，
				// 没有对应的插件目录。迁移过来的 profile 全靠这条分支保留。
				if instance.action.uuid.starts_with("com.elgato.streamdeck.") {
					return true;
				}
				// 第三方插件：目录存在才算有效。
				// 注意 Elgato 的 plugin id 不带 `.sdPlugin` 后缀，而磁盘目录带，
				// 两种写法都要认。
				let id = instance.action.plugin.as_str();
				let dir = plugins_dir.join(id);
				let dir_with_suffix = plugins_dir.join(format!("{id}.sdPlugin"));
				if !dir.exists() && !dir_with_suffix.exists() {
					return false;
				}
				// 已注册的插件要确认这个 action 还在它的清单里（插件可能升级删了动作）
				!registered.contains(&id.to_owned()) || actions.iter().any(|v| v.uuid == instance.action.uuid)
			};
			for slot in store.value.keys.iter_mut().chain(store.value.sliders.iter_mut()).chain(store.value.infobars.iter_mut()) {
				if let Some(instance) = slot {
					if !keep_instance(instance) {
						*slot = None;
					} else {
						if let Some(children) = &mut instance.children {
							children.retain_mut(|child| keep_instance(child));
						}
						hydrate_manifest_defaults(instance, &actions);
					}
				}
			}

			// We need to populate instances from a profile without encoders or without parsed layouts with them
			for instance in store.value.sliders.iter_mut().flatten() {
				// Populate encoder data using the manifest action if missing
				if instance.action.encoder.is_none()
					&& let Some(action) = actions.iter().find(|a| a.uuid == *instance.action.uuid)
				{
					instance.action.encoder = action.encoder.clone();
				}

				// Load encoder layout if not yet parsed
				let _ = initialise_encoder_layout(&mut instance.action, None);
			}

			store.save()?;

			self.stores.insert(canonical_id.clone(), store);
			Ok(self.stores.get_mut(&canonical_id).unwrap())
		}
	}

	pub fn remove_profile(&mut self, device: &str, id: &str) {
		self.stores.remove(&Self::canonical_id(device, id));
	}

	pub fn delete_profile(&mut self, device: &str, id: &str) {
		self.remove_profile(device, id);
		let config_dir = config_dir();
		#[cfg(target_os = "windows")]
		let id = &id.replace('/', "\\");
		let path = config_dir.join("profiles").join(device).join(format!("{id}.json"));
		let _ = fs::remove_file(&path);
		// This is safe as `remove_dir` errors if the directory is not empty.
		let _ = fs::remove_dir(path.parent().unwrap());
		let images_path = config_dir.join("images").join(device).join(id);
		let _ = fs::remove_dir_all(images_path);
	}

	pub async fn rename_profile(&mut self, device: &DeviceInfo, old_id: &str, new_id: &str, retain: bool) -> Result<(), anyhow::Error> {
		if !retain {
			// Remove from the store but don't delete the file
			self.remove_profile(&device.id, old_id);
		}

		let config_dir = config_dir();

		// Construct old and new paths (handling Windows path separators)
		#[cfg(target_os = "windows")]
		let old_path_id = old_id.replace('/', "\\");
		#[cfg(not(target_os = "windows"))]
		let old_path_id = old_id;

		#[cfg(target_os = "windows")]
		let new_path_id = new_id.replace('/', "\\");
		#[cfg(not(target_os = "windows"))]
		let new_path_id = new_id;

		let old_path = config_dir.join("profiles").join(&device.id).join(format!("{}.json", old_path_id));
		let new_path = config_dir.join("profiles").join(&device.id).join(format!("{}.json", new_path_id));

		// Create parent directory for new path if it doesn't exist
		if let Some(parent) = new_path.parent() {
			fs::create_dir_all(parent)?;
		}

		// Rename the profile file
		if !retain {
			fs::rename(&old_path, &new_path)?;

			// Clean up empty old directory if profile was in a folder
			if let Some(parent) = old_path.parent() {
				// This is safe as `remove_dir` errors if the directory is not empty.
				let _ = fs::remove_dir(parent);
			}
		} else {
			fs::copy(&old_path, &new_path)?;
		}

		// Rename images directory if it exists
		let old_images_path = config_dir.join("images").join(&device.id).join(old_path_id);
		let new_images_path = config_dir.join("images").join(&device.id).join(new_path_id);

		if old_images_path.exists() {
			if let Some(parent) = new_images_path.parent() {
				fs::create_dir_all(parent)?;
			}

			if !retain {
				fs::rename(&old_images_path, &new_images_path)?;

				// Clean up empty old images directory
				if let Some(parent) = old_images_path.parent() {
					// This is safe as `remove_dir` errors if the directory is not empty.
					let _ = fs::remove_dir(parent);
				}
			} else {
				copy_dir(&old_images_path, &new_images_path)?;
			}
		}

		// Reload the new profile
		self.get_profile_store_mut(device, new_id).await?;

		Ok(())
	}

	pub fn all_from_plugin(&self, plugin: &str) -> Vec<crate::shared::ActionContext> {
		let mut all = vec![];
		for store in self.stores.values() {
			for instance in store.value.keys.iter().chain(&store.value.sliders).chain(&store.value.infobars).flatten() {
				if instance.action.plugin == plugin {
					all.push(instance.context.clone());
				} else if let Some(children) = &instance.children {
					for child in children {
						if child.action.plugin == plugin {
							all.push(child.context.clone());
						}
					}
				}
			}
		}
		all
	}
}

#[derive(Serialize, Deserialize)]
pub struct DeviceConfig {
	pub selected_profile: String,
	/// Elgato 的「页」分组。
	///
	/// Elgato 里一个 profile 目录下有多页，`Pages.Pages` 给出翻页次序。
	/// 迁移后每一页是一个独立 profile 文件，所以这里记「页 → 同组页列表」，
	/// `page.next` 才能只在同组内翻，不会串到别的 profile 或文件夹子页。
	#[serde(default)]
	pub page_groups: std::collections::HashMap<String, Vec<String>>,
}

impl super::NotProfile for DeviceConfig {}

pub struct DeviceStores {
	stores: HashMap<String, Store<DeviceConfig>>,
}

impl DeviceStores {
	pub fn get_selected_profile(&mut self, device: &str) -> Result<String, anyhow::Error> {
		if !self.stores.contains_key(device) {
			let default = DeviceConfig {
				selected_profile: "Default".to_owned(),
				page_groups: Default::default(),
			};

			let store = Store::new(device, &config_dir().join("profiles"), default).context(format!("Failed to create store for device config {}", device))?;
			store.save()?;

			self.stores.insert(device.to_owned(), store);
		}

		let from_store = &self.stores.get(device).unwrap().value.selected_profile;
		let all = get_device_profiles(device)?;
		if all.contains(from_store) { Ok(from_store.clone()) } else { Ok(all.first().unwrap().clone()) }
	}

	pub fn set_selected_profile(&mut self, device: &str, id: String) -> Result<(), anyhow::Error> {
		if self.stores.contains_key(device) {
			let store = self.stores.get_mut(device).unwrap();
			store.value.selected_profile = id;
			store.save()?;
		} else {
			let default = DeviceConfig {
				selected_profile: id,
				page_groups: Default::default(),
			};

			let store = Store::new(device, &config_dir().join("profiles"), default).context(format!("Failed to create store for device config {}", device))?;
			store.save()?;

			self.stores.insert(device.to_owned(), store);
		}
		Ok(())
	}

	/// 记录页分组（迁移时写入）。
	pub fn set_page_groups(&mut self, device: &str, groups: std::collections::HashMap<String, Vec<String>>) -> Result<(), anyhow::Error> {
		let mut store = match self.stores.remove(device) {
			Some(store) => store,
			None => {
				let default = DeviceConfig {
					selected_profile: "Default".to_owned(),
					page_groups: Default::default(),
				};
				Store::new(device, &config_dir().join("profiles"), default).context(format!("Failed to create store for device config {}", device))?
			}
		};

		store.value.page_groups = groups;
		store.save()?;
		self.stores.insert(device.to_owned(), store);
		Ok(())
	}

	/// 只读地取当前选中 profile 名（不触发 store 初始化）。
	///
	/// 给渲染层的竞态检查用：那里只能拿读锁，不能 `&mut self`。
	pub fn selected_profile_of(&self, device: &str) -> Option<String> {
		self.stores.get(device).map(|s| s.value.selected_profile.clone())
	}

	/// 取某个 profile 所在页组的翻页顺序；没有记录时退回「磁盘上所有 profile」。
	pub fn page_order(&mut self, device: &str, current: &str) -> Result<Vec<String>, anyhow::Error> {
		let _ = self.get_selected_profile(device)?;
		if let Some(pages) = self
			.stores
			.get(device)
			.and_then(|s| s.value.page_groups.get(current))
			.filter(|p| p.len() > 1)
		{
			return Ok(pages.clone());
		}

		Ok(get_device_profiles(device)?)
	}

	/// 只查页组，不 fallback 到「全部 profile」。
	///
	/// GUI 的页切换器用这个：不在任何页组里的 profile（文件夹子页）
	/// 应该返回空，而不是列出全部 profile 让人困惑。
	pub fn page_group(&mut self, device: &str, current: &str) -> Result<Vec<String>, anyhow::Error> {
		let _ = self.get_selected_profile(device)?;
		Ok(self
			.stores
			.get(device)
			.and_then(|s| s.value.page_groups.get(current))
			.cloned()
			.unwrap_or_default())
	}

	/// 只读版页组查询，给渲染路径用（不能拿写锁）。
	pub fn page_group_read(&self, device: &str, current: &str) -> Option<Vec<String>> {
		self.stores
			.get(device)
			.and_then(|store| store.value.page_groups.get(current))
			.filter(|pages| !pages.is_empty())
			.cloned()
	}

	/// 取整个页组映射，供删除 profile 时清理引用用。
	///
	/// 返回的是克隆而不是引用：调用方要在持有写锁的同时改它，
	/// 边遍历边改同一个 map 借不过去。
	pub fn all_page_groups(
		&mut self,
		device: &str,
	) -> Result<std::collections::HashMap<String, Vec<String>>, anyhow::Error> {
		let _ = self.get_selected_profile(device)?;
		Ok(self
			.stores
			.get(device)
			.map(|s| s.value.page_groups.clone())
			.unwrap_or_default())
	}

}

pub fn get_device_profiles(device: &str) -> Result<Vec<String>, anyhow::Error> {
	let mut profiles: Vec<String> = vec![];

	let device_path = config_dir().join("profiles").join(device);
	fs::create_dir_all(&device_path)?;
	let entries = fs::read_dir(device_path)?;

	for entry in entries.flatten() {
		if entry.path().is_file() {
			let mut id = entry.file_name().to_string_lossy().into_owned();
			if id.ends_with(".json") {
				id.truncate(id.len() - 5);
			} else if id.ends_with(".json.bak") {
				id.truncate(id.len() - 9);
			} else if id.ends_with(".json.temp") {
				id.truncate(id.len() - 10);
			} else {
				continue;
			}
			profiles.push(id);
		} else if entry.path().is_dir() {
			let entries = fs::read_dir(entry.path())?;
			for subentry in entries.flatten() {
				if subentry.path().is_file() {
					let mut id = format!("{}/{}", entry.file_name().to_string_lossy(), subentry.file_name().to_string_lossy());
					if id.ends_with(".json") {
						id.truncate(id.len() - 5);
					} else if id.ends_with(".json.bak") {
						id.truncate(id.len() - 9);
					} else if id.ends_with(".json.temp") {
						id.truncate(id.len() - 10);
					} else {
						continue;
					}
					profiles.push(id);
				}
			}
		}
	}

	if profiles.is_empty() {
		profiles.push("Default".to_owned());
	}

	Ok(profiles)
}

/// A singleton object to contain all active Store instances that hold a profile.
pub static PROFILE_STORES: LazyLock<RwLock<ProfileStores>> = LazyLock::new(|| RwLock::new(ProfileStores { stores: HashMap::new() }));

/// A singleton object to manage Store instances for device configurations.
pub static DEVICE_STORES: LazyLock<RwLock<DeviceStores>> = LazyLock::new(|| RwLock::new(DeviceStores { stores: HashMap::new() }));

/// 「设备 → 当前选中页」的无锁镜像。
///
/// `still_on_selected_profile` 需要在不拿锁的情况下判断「这格还是当前页的吗」，
/// 因为切页期间 `DEVICE_STORES` 的写锁会被 `set_selected_profile` 长期持有，
/// `try_read()` 必然失败。原来失败就 `return true`（放行），于是旧页插件在
/// 切页瞬间推回来的封面被写到了新页上——表现就是「2↔3 切页后几格残留封面」。
///
/// 这里用独立的 `Mutex<HashMap>` 而不是原子量：值是页名（字符串），
/// 原子量放不下。锁只在读/写这一张小表时短暂持有，不与 profile 存储的
/// 大锁竞争，所以不会造成同样的饥饿。
pub static SELECTED_PAGES: LazyLock<std::sync::RwLock<HashMap<String, String>>> =
	LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));

/// 页码镜像：`设备 → (当前页 1 基, 总页数)`。
///
/// 由 `set_selected_profile` 在已经持有写锁时算好，渲染路径直接读，
/// 不再去抢 `DEVICE_STORES` 的写锁（抢不到会让 Page Indicator 闪 `1/1`）。
pub static PAGE_NUMBERS: LazyLock<std::sync::RwLock<HashMap<String, (usize, usize)>>> =
	LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));

/// 更新页码镜像。切页成功时由 `set_selected_profile` 调用。
pub fn remember_page_number(device: &str, current: usize, total: usize) {
	if let Ok(mut map) = PAGE_NUMBERS.write() {
		map.insert(device.to_owned(), (current, total));
	}
}

/// 读页码镜像。
pub fn remembered_page_number(device: &str) -> Option<(usize, usize)> {
	PAGE_NUMBERS.read().ok()?.get(device).copied()
}

/// 更新无锁镜像。切页成功时由 `set_selected_profile` 调用。
pub fn remember_selected_page(device: &str, profile: &str) {
	if let Ok(mut map) = SELECTED_PAGES.write() {
		map.insert(device.to_owned(), profile.to_owned());
	}
}

/// 读无锁镜像。未记录时返回 `None`。
pub fn remembered_selected_page(device: &str) -> Option<String> {
	SELECTED_PAGES.read().ok()?.get(device).cloned()
}

pub struct Locks<'a> {
	#[allow(dead_code)]
	pub device_stores: RwLockReadGuard<'a, DeviceStores>,
	pub profile_stores: RwLockReadGuard<'a, ProfileStores>,
}

pub async fn acquire_locks() -> Locks<'static> {
	let device_stores = DEVICE_STORES.read().await;
	let profile_stores = PROFILE_STORES.read().await;
	Locks { device_stores, profile_stores }
}

pub struct LocksMut<'a> {
	pub device_stores: RwLockWriteGuard<'a, DeviceStores>,
	pub profile_stores: RwLockWriteGuard<'a, ProfileStores>,
}

pub async fn acquire_locks_mut() -> LocksMut<'static> {
	let device_stores = DEVICE_STORES.write().await;
	let profile_stores = PROFILE_STORES.write().await;
	LocksMut { device_stores, profile_stores }
}

pub async fn get_slot<'a>(context: &crate::shared::Context, locks: &'a Locks<'_>) -> Result<&'a Option<crate::shared::ActionInstance>, anyhow::Error> {
	let device = DEVICES.get(&context.device).ok_or_else(|| anyhow!("device not found"))?;
	let store = locks.profile_stores.get_profile_store(&device, &context.profile)?;

	let configured = match &context.controller[..] {
		"Encoder" => store.value.sliders.get(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
		"Infobar" => store.value.infobars.get(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
		_ => store.value.keys.get(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
	};

	Ok(configured)
}

pub async fn get_slot_mut<'a>(context: &crate::shared::Context, locks: &'a mut LocksMut<'_>) -> Result<&'a mut Option<crate::shared::ActionInstance>, anyhow::Error> {
	let device = DEVICES.get(&context.device).ok_or_else(|| anyhow!("device not found"))?;
	let store = locks.profile_stores.get_profile_store_mut(&device, &context.profile).await?;

	let configured = match &context.controller[..] {
		"Encoder" => store.value.sliders.get_mut(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
		"Infobar" => store.value.infobars.get_mut(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
		_ => store.value.keys.get_mut(context.position as usize).ok_or_else(|| anyhow!("index out of bounds"))?,
	};

	Ok(configured)
}

pub async fn get_instance<'a>(context: &crate::shared::ActionContext, locks: &'a Locks<'_>) -> Result<Option<&'a crate::shared::ActionInstance>, anyhow::Error> {
	let slot = get_slot(&(context.into()), locks).await?;
	if let Some(instance) = slot {
		if instance.context == *context {
			return Ok(Some(instance));
		} else if let Some(children) = &instance.children {
			for child in children {
				if child.context == *context {
					return Ok(Some(child));
				}
			}
		}
	}
	Ok(None)
}

pub async fn get_instance_mut<'a>(context: &crate::shared::ActionContext, locks: &'a mut LocksMut<'_>) -> Result<Option<&'a mut crate::shared::ActionInstance>, anyhow::Error> {
	let slot = get_slot_mut(&(context.into()), locks).await?;
	if let Some(instance) = slot {
		if instance.context == *context {
			return Ok(Some(instance));
		} else if let Some(children) = &mut instance.children {
			for child in children {
				if child.context == *context {
					return Ok(Some(child));
				}
			}
		}
	}
	Ok(None)
}

pub async fn mark_profile_stale(device_id: &str, locks: &mut LocksMut<'_>) -> Result<(), anyhow::Error> {
	let selected_profile = locks.device_stores.get_selected_profile(device_id)?;
	let device = DEVICES.get(device_id).ok_or_else(|| anyhow!("device not found"))?;
	let store = locks.profile_stores.get_profile_store_mut(&device, &selected_profile).await?;
	store.value.stale = true;
	Ok(())
}

pub async fn save_profile_now(device_id: &str, locks: &mut LocksMut<'_>) -> Result<(), anyhow::Error> {
	let selected_profile = locks.device_stores.get_selected_profile(device_id)?;
	let device = DEVICES.get(device_id).ok_or_else(|| anyhow!("device not found"))?;
	let store = locks.profile_stores.get_profile_store_mut(&device, &selected_profile).await?;

	store.save()?;
	store.value.stale = false;

	Ok(())
}

pub async fn flush_stale_profiles() -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;
	for store in locks.profile_stores.stores.values_mut() {
		if store.value.stale {
			store.save()?;
			store.value.stale = false;
		}
	}
	Ok(())
}
