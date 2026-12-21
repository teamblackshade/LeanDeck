//! 从 Elgato Stream Deck 官方软件迁移配置。
//!
//! ## 为什么需要专门的转换器
//!
//! 两边的数据模型完全不同：
//!
//! ```text
//! Elgato ProfilesV3/<uuid>.sdProfile/
//!     manifest.json                    ← Pages 列表 + 当前页
//!     Profiles/<page-uuid>/manifest.json  ← 每页的按键
//!     Images/*.png                     ← 键面图
//!
//! LeanDeck profiles/<device>/<name>.json
//!     { id, keys: [...], sliders: [...], infobars: [...] }
//! ```
//!
//! 所以要做三件事：
//!
//! 1. **拍平页结构**：Elgato 的「页」在 LeanDeck 里变成独立的 profile
//! 2. **坐标转索引**：Elgato 用 `"行,列"` 字符串，LeanDeck 用 `row * columns + col`
//! 3. **图片落地**：Elgato 的 `Images/xxx.png` 要复制到 LeanDeck 的 images 目录
//!
//! ## 动作 UUID 不需要改写
//!
//! Elgato 内置动作（`com.elgato.streamdeck.*`）由 [`crate::builtin_actions`]
//! 执行，第三方插件动作由插件自己处理。所以 UUID 原样保留即可。

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use serde::Deserialize;

/// Elgato V3 profile 的顶层 manifest。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
#[allow(dead_code)]
struct V3Manifest {
	#[serde(default)]
	name: String,
	#[serde(default)]
	device: Option<V3Device>,
	#[serde(default)]
	pages: Option<V3Pages>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
#[allow(dead_code)]
struct V3Device {
	#[serde(default)]
	uuid: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct V3Pages {
	#[serde(default)]
	current: String,
	#[serde(default)]
	pages: Vec<String>,
}

/// 单页 manifest。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct V3Page {
	#[serde(default)]
	controllers: Vec<V3Controller>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct V3Controller {
	#[serde(default, rename = "Type")]
	controller_type: String,
	/// 键是 `"行,列"`。Elgato 对空页会写 `"Actions": null`。
	#[serde(default, deserialize_with = "null_as_empty_map")]
	actions: std::collections::HashMap<String, V3Action>,
}

/// Elgato 对空页写 `"Actions": null`，serde 默认会拒绝。这里当作空表。
fn null_as_empty_map<'de, D>(
	deserializer: D,
) -> Result<std::collections::HashMap<String, V3Action>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	use serde::Deserialize;
	let opt = Option::<std::collections::HashMap<String, V3Action>>::deserialize(deserializer)?;
	Ok(opt.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct V3Action {
	#[serde(default)]
	name: String,
	#[serde(default, rename = "UUID")]
	uuid: String,
	#[serde(default)]
	settings: serde_json::Value,
	#[serde(default)]
	states: Vec<V3State>,
	#[serde(default)]
	state: u16,
	/// 多动作的子动作。
	#[serde(default)]
	actions: Vec<V3SubActionGroup>,
	/// 多动作子动作希望切换到的状态。省略 = 0。
	#[serde(default, rename = "OverrideState")]
	override_state: Option<i64>,
	/// 官方父动作上的双延迟数组（字段形状未文档化，做容错解析）。
	#[serde(default, rename = "MultiActionDelays")]
	multi_action_delays: Option<serde_json::Value>,
	/// 官方 Exit 动作上的 Auto Exit 设置，与 `Settings` 平级。
	#[serde(default, rename = "AutoExit")]
	auto_exit: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct V3SubActionGroup {
	#[serde(default)]
	actions: Vec<V3Action>,
}



#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
#[allow(dead_code)]
struct V3State {
	#[serde(default)]
	image: String,
	#[serde(default)]
	title: String,
	#[serde(default)]
	show_title: bool,
	#[serde(default)]
	title_color: String,
	#[serde(default)]
	title_alignment: String,
	#[serde(default)]
	font_family: String,
	#[serde(default)]
	font_size: u16,
}

/// 迁移结果统计。
#[derive(Debug, Default)]
pub struct MigrationReport {
	pub profiles: Vec<String>,
	/// 该 Elgato profile 的「页」顺序（只含 manifest 声明的页）。
	///
	/// 调用方应把 `(组内任一页 → 整组)` 写进 `DeviceConfig.page_groups`，
	/// 这样 `page.next` 只在同一组内翻。
	pub pages: Vec<String>,
	/// Elgato 里当时选中的那一页对应的 profile 名。
	pub current_profile: Option<String>,
	pub keys_migrated: usize,
	pub keys_skipped: usize,
	pub images_copied: usize,
	pub warnings: Vec<String>,
}

impl MigrationReport {
	pub fn summary(&self) -> String {
		let mut s = format!(
			"迁移 {} 个 profile，{} 个按键",
			self.profiles.len(),
			self.keys_migrated
		);
		if self.keys_skipped > 0 {
			s.push_str(&format!("，跳过 {} 个（插件不存在）", self.keys_skipped));
		}
		if self.images_copied > 0 {
			s.push_str(&format!("，复制 {} 张图", self.images_copied));
		}
		s
	}
}

/// 定位 Elgato 的 ProfilesV3 目录。
pub fn elgato_profiles_dir() -> Option<PathBuf> {
	let appdata = std::env::var_os("APPDATA")?;
	let dir = PathBuf::from(appdata)
		.join("Elgato")
		.join("StreamDeck")
		.join("ProfilesV3");
	dir.is_dir().then_some(dir)
}

/// 列出 Elgato 里所有可迁移的 profile 包。
pub fn list_elgato_profiles() -> Vec<(String, PathBuf)> {
	let Some(dir) = elgato_profiles_dir() else {
		return Vec::new();
	};
	let Ok(entries) = std::fs::read_dir(dir) else {
		return Vec::new();
	};

	let mut out = Vec::new();
	for entry in entries.flatten() {
		let path = entry.path();
		if !path.is_dir() {
			continue;
		}
		if path.extension().and_then(|e| e.to_str()) != Some("sdProfile") {
			continue;
		}
		let name = read_v3_manifest(&path)
			.map(|m| m.name)
			.unwrap_or_else(|_| {
				path.file_stem()
					.map(|s| s.to_string_lossy().into_owned())
					.unwrap_or_default()
			});
		out.push((name, path));
	}
	out.sort_by(|a, b| a.0.cmp(&b.0));
	out
}

fn read_v3_manifest(dir: &Path) -> anyhow::Result<V3Manifest> {
	let text = std::fs::read_to_string(dir.join("manifest.json"))
		.context("读不到 Elgato profile 的 manifest.json")?;
	serde_json::from_str(text.trim_start_matches('\u{feff}'))
		.context("Elgato profile manifest 解析失败")
}

/// 把一个 Elgato profile 包迁移成若干个 LeanDeck profile 文件。
///
/// `device` 是 LeanDeck 的设备 id（`sd-<serial>`），`columns`/`rows` 用于
/// 把 `"行,列"` 坐标换成线性索引。
pub fn migrate_profile(
	elgato_profile: &Path,
	device: &str,
	columns: u8,
	rows: u8,
) -> anyhow::Result<MigrationReport> {
	let manifest = read_v3_manifest(elgato_profile)?;
	let mut report = MigrationReport::default();

	let pages_dir = elgato_profile.join("Profiles");
	if !pages_dir.is_dir() {
		return Err(anyhow!("profile 里没有 Profiles 目录"));
	}

	let base_name = if manifest.name.is_empty() {
		"Migrated".to_owned()
	} else {
		manifest.name.clone()
	};

	// 页列表：manifest 里的 `Pages` 只列**主页面**，Elgato 的子文件夹
	// （Create Folder 动作指向的 profile）是独立的页目录，不在这个列表里。
	// 所以要把目录扫描的结果也并进来，否则会漏掉所有子文件夹的内容。
	let mut page_ids: Vec<String> = manifest
		.pages
		.as_ref()
		.map(|p| p.pages.clone())
		.unwrap_or_default();

	// 扫描目录，补齐 Pages 里没有的（子文件夹）
	let mut on_disk: Vec<String> = Vec::new();
	if let Ok(entries) = std::fs::read_dir(&pages_dir) {
		for entry in entries.flatten() {
			if entry.path().is_dir() {
				if let Some(name) = entry.file_name().to_str() {
					on_disk.push(name.to_owned());
				}
			}
		}
	}
	on_disk.sort();

	// 保持 manifest 里的顺序在前，其余按目录名补在后面
	for id in on_disk {
		if !page_ids.iter().any(|p| p.eq_ignore_ascii_case(&id)) {
			page_ids.push(id);
		}
	}

	let current_page = manifest
		.pages
		.as_ref()
		.map(|p| p.current.to_lowercase())
		.unwrap_or_default();

	// 扫一遍所有页，建「子文件夹 UUID → 文件夹标题」映射。
	//
	// Elgato 的「Create Folder」动作 settings 里存着目标页的 ProfileUUID，
	// 动作的标题就是文件夹名（Apps / Emojis / Links …）。有了这张表，
	// 子文件夹迁移后就有语义化的名字。
	let folder_titles = collect_folder_titles(&pages_dir);

	// ── 第一趟：先把每一页的最终名字定下来 ────────────────────────────
	//
	// 必须两趟：openchild 动作里存的是**目标页的 UUID**，而迁移后 profile
	// 是按文件名寻址的。不知道全部页的最终名字，就没法改写这些引用。
	let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
	let mut planned = 0usize;
	for page_id in page_ids.iter() {
		if !pages_dir.join(page_id).join("manifest.json").is_file() {
			continue;
		}

		let is_declared_page = manifest
			.pages
			.as_ref()
			.map(|p| p.pages.iter().any(|id| id.eq_ignore_ascii_case(page_id)))
			.unwrap_or(false);

		// manifest 里声明的「页」→ 原名 / 原名 + 序号；
		// 子文件夹页（不在 Pages 里）→ 用指向它的文件夹动作标题命名，
		// 这样迁移后叫「Apps」「Emojis」，而不是无意义的「Default Profile 3」。
		let name = if is_declared_page {
			if planned == 0 {
				base_name.clone()
			} else {
				format!("{base_name} {planned}")
			}
		} else {
			folder_titles
				.get(&page_id.to_lowercase())
				.cloned()
				.unwrap_or_else(|| format!("{base_name} {planned}"))
		};

		names.insert(page_id.to_lowercase(), name);
		planned += 1;
	}

	// ── 第二趟：构建 profile 并改写 ProfileUUID 引用 ──────────────────
	let mut emitted = 0usize;

	for page_id in page_ids.iter() {
		let page_path = pages_dir.join(page_id).join("manifest.json");
		if !page_path.is_file() {
			report
				.warnings
				.push(format!("页 {page_id} 缺少 manifest.json"));
			continue;
		}

		let text = match std::fs::read_to_string(&page_path) {
			Ok(t) => t,
			Err(_) => {
				report
					.warnings
					.push(format!("页 {page_id} 读取失败，已跳过"));
				continue;
			}
		};
		let page: V3Page = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
			Ok(p) => p,
			Err(error) => {
				report
					.warnings
					.push(format!("页 {page_id} 解析失败（{error}），已跳过"));
				continue;
			}
		};

		// profile 名：第一趟已经算好，这里直接取。
		let is_declared_page = manifest
			.pages
			.as_ref()
			.map(|p| p.pages.iter().any(|id| id.eq_ignore_ascii_case(page_id)))
			.unwrap_or(false);

		let profile_name = names
			.get(&page_id.to_lowercase())
			.cloned()
			.unwrap_or_else(|| format!("{base_name} {emitted}"));

		let mut profile = build_profile(&page, page_id, &profile_name, device, columns, rows, &mut report)?;

		// 把 openchild 动作里的 Elgato 页 UUID 换成迁移后的 profile 名。
		// 不做这一步，按键会去找一个不存在的 profile，翻页/进文件夹全部失效。
		rewrite_profile_references(&mut profile, &names);

		// 完全空的页（Elgato 会留下这种残留页，Actions 为 null）不值得迁移，
		// 迁过来只会变成一堆没名字的空 profile 干扰用户。
		let is_empty = profile.keys.iter().all(|k| k.is_none())
			&& profile.sliders.iter().all(|s| s.is_none())
			&& profile.infobars.iter().all(|i| i.is_none());
		if is_empty {
			report
				.warnings
				.push(format!("页 {page_id} 是空的，已跳过"));
			continue;
		}

		// 图片：从 Elgato 的页目录复制到 LeanDeck 的 images 目录
		let elgato_images = elgato_profile.join("Profiles").join(page_id).join("Images");
		copy_images(&elgato_images, device, &profile_name, &mut report);

		// 把 `Images/xxx.png` 改写成 LeanDeck 的绝对路径
		rewrite_image_paths(&mut profile, device, &profile_name);

		// 写 profile 文件
		write_profile(device, &profile_name, &profile)?;
		emitted += 1;
		report.profiles.push(profile_name.clone());

		// 只有 manifest 里声明的页才算「翻页顺序」的一员。
		// 子文件夹（Apps / Emojis …）靠 openchild 动作进入，不参与 page.next。
		if is_declared_page {
			report.pages.push(profile_name.clone());
		}

		// 记录哪一页是 Elgato 的当前页（调用方据此设默认选中）
		if page_id.to_lowercase() == current_page {
			report.current_profile = Some(profile_name);
		}
	}

	// 注意：这里**不**自动补翻页键。
	//
	// 之前试过给每页塞 page.previous/next，但有些页 32 格全满（比如
	// Companion XL 2），补键就得覆盖用户自己的键。翻页统一交给 GUI 的
	// 页切换器，profile 内容保持和 Elgato 一致。

	Ok(report)
}

/// 把 profile 里所有 `openchild` 动作的 `ProfileUUID` 换成迁移后的 profile 名。
///
/// Elgato 用页 UUID 寻址，LeanDeck 用 profile 文件名寻址。不改写的话，
/// 「进文件夹」按下后会在找一个不存在的 profile，静默失败。
fn rewrite_profile_references(profile: &mut crate::shared::Profile, names: &std::collections::HashMap<String, String>) {
	fn visit(instance: &mut crate::shared::ActionInstance, names: &std::collections::HashMap<String, String>) {
		if instance.action.uuid == "com.elgato.streamdeck.profile.openchild"
			&& let Some(raw) = instance.settings.get("ProfileUUID").and_then(|v| v.as_str())
		{
			let key = raw.trim().trim_matches('"').to_lowercase();
			if let Some(name) = names.get(&key) {
				instance.settings["ProfileUUID"] = serde_json::Value::String(name.clone());
			}
		}

		if let Some(children) = &mut instance.children {
			for child in children {
				visit(child, names);
			}
		}
	}

	for slot in profile.keys.iter_mut().flatten() {
		visit(slot, names);
	}
	for slot in profile.sliders.iter_mut().flatten() {
		visit(slot, names);
	}
	for slot in profile.infobars.iter_mut().flatten() {
		visit(slot, names);
	}
}
///
/// Elgato 的文件夹动作是 `com.elgato.streamdeck.profile.openchild`，
/// `settings.ProfileUUID` 指向目标页，`States[0].Title` 是用户看到的文件夹名。
fn collect_folder_titles(pages_dir: &Path) -> std::collections::HashMap<String, String> {
	let mut out = std::collections::HashMap::new();

	let Ok(entries) = std::fs::read_dir(pages_dir) else {
		return out;
	};

	for entry in entries.flatten() {
		let manifest_path = entry.path().join("manifest.json");
		let Ok(text) = std::fs::read_to_string(&manifest_path) else {
			continue;
		};
		let Ok(json) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
		else {
			continue;
		};

		// 递归找所有 openchild 动作
		collect_folder_titles_from_value(&json, &mut out);
	}

	out
}

fn collect_folder_titles_from_value(
	value: &serde_json::Value,
	out: &mut std::collections::HashMap<String, String>,
) {
	match value {
		serde_json::Value::Object(map) => {
			// 是 openchild 动作吗？
			if map.get("UUID").and_then(|v| v.as_str())
				== Some("com.elgato.streamdeck.profile.openchild")
			{
				let target = map
					.get("Settings")
					.and_then(|s| s.get("ProfileUUID"))
					.and_then(|v| v.as_str())
					.unwrap_or("")
					.trim()
					.to_lowercase();

				let title = map
					.get("States")
					.and_then(|s| s.as_array())
					.and_then(|a| a.first())
					.and_then(|s| s.get("Title"))
					.and_then(|v| v.as_str())
					.unwrap_or("")
					.trim();

				if !target.is_empty() && !title.is_empty() {
					out.insert(target, title.to_owned());
				}
			}
			for v in map.values() {
				collect_folder_titles_from_value(v, out);
			}
		}
		serde_json::Value::Array(arr) => {
			for v in arr {
				collect_folder_titles_from_value(v, out);
			}
		}
		_ => {}
	}
}

/// 把一页的 actions 转成 LeanDeck 的 Profile。
fn build_profile(
	page: &V3Page,
	page_id: &str,
	profile_name: &str,
	device: &str,
	columns: u8,
	rows: u8,
	report: &mut MigrationReport,
) -> anyhow::Result<crate::shared::Profile> {
	let key_count = (columns as usize) * (rows as usize);

	let mut profile = crate::shared::Profile {
		id: profile_name.to_owned(),
		keys: vec![None; key_count],
		sliders: Vec::new(),
		infobars: Vec::new(),
		stale: false,
	};

	for controller in &page.controllers {
		match controller.controller_type.as_str() {
			"Keypad" => {
				for (position, action) in &controller.actions {
					let Some(index) = position_to_index(position, columns) else {
						report
							.warnings
							.push(format!("无法解析位置 {position}"));
						continue;
					};
					// Neo 的触摸点跟在物理键之后，允许超出 rows×cols。
					if index >= key_count + 2 {
						report.keys_skipped += 1;
						report
							.warnings
							.push(format!("位置 {position} 超出设备范围"));
						continue;
					}
					if profile.keys.len() <= index {
						profile.keys.resize(index + 1, None);
					}

					let Some(instance) = convert_action(action, device, profile_name, index as u8) else {
						report.keys_skipped += 1;
						continue;
					};

					profile.keys[index] = Some(instance);
					report.keys_migrated += 1;
				}
			}
			// Plus / Plus XL 的旋钮 + 触摸屏动作；位置取 `"列,行"` 的第一项。
			"Encoder" => {
				for (position, action) in &controller.actions {
					let Some(index) = encoder_position(position) else {
						report.warnings.push(format!("无法解析旋钮位置 {position}"));
						continue;
					};
					if profile.sliders.len() <= index {
						profile.sliders.resize(index + 1, None);
					}
					if let Some(mut instance) = convert_action(action, device, profile_name, index as u8) {
						set_controller_recursive(&mut instance, "Encoder", index as u8);
						profile.sliders[index] = Some(instance);
						report.keys_migrated += 1;
					}
				}
			}
			// Neo 的信息条。
			"Infobar" | "InfoBar" => {
				for (position, action) in &controller.actions {
					let index = encoder_position(position).unwrap_or(0);
					if profile.infobars.len() <= index {
						profile.infobars.resize(index + 1, None);
					}
					if let Some(mut instance) = convert_action(action, device, profile_name, index as u8) {
						set_controller_recursive(&mut instance, "Infobar", index as u8);
						profile.infobars[index] = Some(instance);
						report.keys_migrated += 1;
					}
				}
			}
			_ => {}
		}
	}

	let _ = page_id;
	Ok(profile)
}

fn encoder_position(position: &str) -> Option<usize> {
	position.split(',').next()?.trim().parse().ok()
}

fn set_controller_recursive(instance: &mut crate::shared::ActionInstance, controller: &str, position: u8) {
	instance.context.controller = controller.to_owned();
	instance.context.position = position;
	if let Some(children) = &mut instance.children {
		for (index, child) in children.iter_mut().enumerate() {
			child.context.controller = controller.to_owned();
			child.context.position = position;
			child.context.index = index as u16 + 1;
		}
	}
}

/// `"a,b"` → 线性索引。
///
/// **Elgato 的键位字符串是 `"列,行"`，不是 `"行,列"`。**
/// 这一点很容易搞错：Stream Deck XL 是 8 列 × 4 行，而 Elgato 的键位
/// 形如 `"7,3"`（第 8 列、第 4 行），如果按「行,列」解读就会算成第 8 行，
/// 超出设备范围。
fn position_to_index(position: &str, columns: u8) -> Option<usize> {
	let (col, row) = position.split_once(',')?;
	let col: usize = col.trim().parse().ok()?;
	let row: usize = row.trim().parse().ok()?;
	Some(row * columns as usize + col)
}

/// 把一个 Elgato action 转成 LeanDeck 的 ActionInstance。
fn convert_action(
	action: &V3Action,
	device: &str,
	profile: &str,
	position: u8,
) -> Option<crate::shared::ActionInstance> {
	if action.uuid.is_empty() {
		return None;
	}

	// 插件 id：Elgato 把插件 UUID 放在 Plugin.UUID；内置动作没有 plugin 字段，
	// 但它们的 UUID 前缀就是 com.elgato.streamdeck
	// 插件 id：不能直接信 Elgato 的 `Plugin.UUID` —— 它在不同动作里语义不一致
	// （有时是插件 id，有时是完整 action UUID）。统一从 action UUID 推导：
	//
	//   com.elgato.streamdeck.system.openapp   → com.elgato.streamdeck.system
	//   com.teamblackshade.media-keys.previous → com.teamblackshade.media-keys
	//   io.bitfocus.companion-plugin.action    → io.bitfocus.companion-plugin
	//
	// 推导结果对内置动作和第三方插件都正确。
	let plugin_id = action
		.uuid
		.rsplit_once('.')
		.map(|(prefix, _)| prefix.to_owned())
		.unwrap_or_else(|| action.uuid.clone());

	let states = if action.states.is_empty() {
		vec![crate::shared::ActionState::default()]
	} else {
		action
			.states
			.iter()
			.map(|s| crate::shared::ActionState {
				image: s.image.clone(),
				image_override: None,
				image_scale: 100,
				background_colour: String::new(),
				name: action.name.clone(),
				text: s.title.clone(),
				text_override: None,
				show: s.show_title,
				colour: if s.title_color.is_empty() {
					"#ffffff".to_owned()
				} else {
					s.title_color.clone()
				},
				alignment: if s.title_alignment.is_empty() {
					"bottom".to_owned()
				} else {
					s.title_alignment.to_lowercase()
				},
				..Default::default()
			})
			.collect()
	};

	// Multi Action 家族：把官方两个槽位（primary / secondary）转成 LeanDeck 容器。
	//
	// 普通 routine 只取槽位 0；routine2 是 Multi Action Switch，两个槽位的子动作都保留，
	// 并用 `sequence` 标记所属序列；random 取主列表。
	let raw_uuid = action.uuid.as_str();
	let switch_uuid = crate::shared::MULTI_ACTION_SWITCH_UUID;
	let sequential_uuid = crate::shared::MULTI_ACTION_UUID;
	let random_uuid = crate::shared::RANDOM_ACTION_UUID;
	let is_routine2 = raw_uuid == "com.elgato.streamdeck.multiactions.routine2" || raw_uuid == switch_uuid;
	let is_random = raw_uuid == "com.elgato.streamdeck.multiactions.random" || raw_uuid == random_uuid;
	let has_secondary = action.actions.get(1).is_some_and(|group| !group.actions.is_empty());
	let (uuid, is_switch, is_sequential) = if is_routine2 {
		(switch_uuid.to_owned(), true, false)
	} else if is_random {
		(random_uuid.to_owned(), false, false)
	} else if raw_uuid == "com.elgato.streamdeck.multiactions.routine" || raw_uuid == sequential_uuid {
		if has_secondary {
			// 迁移数据里把 routine + 副序列写在一起时，升级为 Switch，避免丢掉副序列。
			(switch_uuid.to_owned(), true, true)
		} else {
			(sequential_uuid.to_owned(), false, true)
		}
	} else if raw_uuid == crate::shared::TOGGLE_ACTION_UUID {
		(crate::shared::TOGGLE_ACTION_UUID.to_owned(), false, false)
	} else {
		(raw_uuid.to_owned(), false, false)
	};
	let is_container = is_sequential || is_switch || is_random || raw_uuid == crate::shared::TOGGLE_ACTION_UUID;

	let mut children: Vec<crate::shared::ActionInstance> = Vec::new();
	if is_container {
		for (group_index, group) in action.actions.iter().enumerate() {
			let take_group = if is_sequential || is_random {
				group_index == 0
			} else {
				group_index < 2
			};
			if !take_group {
				continue;
			}
			for child in &group.actions {
				if let Some(mut instance) = convert_action(child, device, profile, position) {
					// 子动作 index 必须从 1 开始：index 0 与父动作的
					// ActionContext 完全相同，删除/改设置会误伤父动作。
					instance.context.index = (children.len() + 1) as u16;
					instance.sequence = if is_switch { group_index.min(1) as u8 } else { 0 };
					children.push(instance);
				}
			}
		}
	}
	let children = is_container.then_some(children);
	let multi_action_delays = if is_container {
		action
			.multi_action_delays
			.as_ref()
			.and_then(parse_multi_action_delays)
	} else {
		None
	};

	Some(crate::shared::ActionInstance {
		action: crate::shared::Action {
			name: if action.name.is_empty() {
				action.uuid.clone()
			} else {
				action.name.clone()
			},
			uuid,
			plugin: plugin_id,
			tooltip: String::new(),
			icon: String::new(),
			disable_automatic_states: false,
			visible_in_action_list: true,
			supported_in_multi_actions: true,
			property_inspector: String::new(),
			controllers: vec!["Keypad".to_owned()],
			encoder: None,
			states: states.clone(),
		},
		context: crate::shared::ActionContext {
			device: device.to_owned(),
			profile: profile.to_owned(),
			controller: "Keypad".to_owned(),
			position,
			index: 0,
		},
		states: states.clone(),
		current_state: action.state,
		settings: action.settings.clone(),
		children,
		override_state: normalize_override_state(action.override_state, states.len()),
		multi_action_delays,
		sequence: 0,
		auto_exit: action.auto_exit.clone(),
	})
}

/// 官方省略 `OverrideState` = 0；负值或越界按文档建议回退到 0。
fn normalize_override_state(raw: Option<i64>, states_len: usize) -> Option<u16> {
	let value = raw?;
	let max = states_len.saturating_sub(1).min(1) as i64;
	if value < 0 || value > max {
		Some(0)
	} else {
		Some(value as u16)
	}
}

/// 容错读取父动作的 `MultiActionDelays`。
///
/// 官方没有给出落盘样本；接受 `[{Delay1, Delay2}]`，并兼容
/// `VirtualKeyPress` / `NextAction` 以及小写字段名。
fn parse_multi_action_delays(value: &serde_json::Value) -> Option<Vec<crate::shared::ChildDelay>> {
	let array = value.as_array()?;
	if array.is_empty() {
		return None;
	}
	let number = |item: &serde_json::Value, keys: &[&str]| -> Option<u64> {
		keys.iter().find_map(|key| {
			item.get(*key).and_then(|v| {
				v.as_u64()
					.or_else(|| v.as_i64().map(|n| n.max(0) as u64))
					.or_else(|| v.as_f64().map(|n| n.max(0.0) as u64))
			})
		})
	};
	let delays = array
		.iter()
		.map(|item| crate::shared::ChildDelay {
			press_ms: number(item, &["Delay1", "VirtualKeyPress", "VirtualKeyPressDuration", "press_ms", "delay1"])
				.unwrap_or(100),
			next_ms: number(item, &["Delay2", "NextAction", "NextActionDelay", "next_ms", "delay2"])
				.unwrap_or(100),
		})
		.collect::<Vec<_>>();
	Some(delays)
}

/// 把 `Images/xxx.png` 改写成 LeanDeck 的绝对路径。
///
/// LeanDeck 的 `ActionState.image` 支持两种值：`data:` URI 或绝对文件路径。
/// Elgato 存的是相对路径（`Images/xxx.png`），必须换成绝对路径，
/// 否则 UI 和设备端都读不到。
fn rewrite_image_paths(profile: &mut crate::shared::Profile, device: &str, profile_name: &str) {
	let images_root = crate::shared::config_dir()
		.join("images")
		.join(device)
		.join(profile_name);

	let rewrite = |state: &mut crate::shared::ActionState| {
		let image = state.image.trim();
		if image.is_empty() || image.starts_with("data:") {
			return;
		}
		// Elgato 的写法是 `Images/<file>`，去掉前缀只留文件名
		let file = image
			.rsplit('/')
			.next()
			.unwrap_or(image)
			.trim();

		let candidate = images_root.join(file);
		if candidate.is_file() {
			state.image = candidate.to_string_lossy().into_owned();
		} else {
			// 图没复制成功：清空，避免 UI 去读不存在的文件
			state.image.clear();
		}
	};

	for slot in profile
		.keys
		.iter_mut()
		.chain(profile.sliders.iter_mut())
		.chain(profile.infobars.iter_mut())
	{
		if let Some(instance) = slot {
			for state in &mut instance.states {
				rewrite(state);
			}
			// 清单里的 states 也要改，否则动作库里显示不出图标
			for state in &mut instance.action.states {
				rewrite(state);
			}
			if let Some(children) = &mut instance.children {
				for child in children {
					for state in &mut child.states {
						rewrite(state);
					}
				}
			}
		}
	}
}

/// 复制键面图到 LeanDeck 的 images 目录。
///
/// LeanDeck 的图片路径格式是 `<config>/images/<device>/<profile>/<file>`。
fn copy_images(elgato_images: &Path, device: &str, profile: &str, report: &mut MigrationReport) {
	if !elgato_images.is_dir() {
		return;
	}

	let target = crate::shared::config_dir()
		.join("images")
		.join(device)
		.join(profile);
	if std::fs::create_dir_all(&target).is_err() {
		return;
	}

	let Ok(entries) = std::fs::read_dir(elgato_images) else {
		return;
	};

	for entry in entries.flatten() {
		let path = entry.path();
		if !path.is_file() {
			continue;
		}
		let Some(name) = path.file_name() else { continue };
		if std::fs::copy(&path, target.join(name)).is_ok() {
			report.images_copied += 1;
		}
	}
}

/// 写 LeanDeck 的 profile 文件。
fn write_profile(device: &str, name: &str, profile: &crate::shared::Profile) -> anyhow::Result<()> {
	let dir = crate::shared::config_dir().join("profiles").join(device);
	std::fs::create_dir_all(&dir)?;
	let path = dir.join(format!("{name}.json"));
	let json = serde_json::to_string_pretty(profile)?;
	std::fs::write(&path, json)
		.with_context(|| format!("写入 {} 失败", path.display()))?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_position_string() {
		// Elgato 的格式是 "列,行"，XL 是 8 列 4 行
		assert_eq!(position_to_index("0,0", 8), Some(0));
		assert_eq!(position_to_index("7,0", 8), Some(7));
		assert_eq!(position_to_index("0,1", 8), Some(8));
		assert_eq!(position_to_index("7,3", 8), Some(31));
		assert_eq!(position_to_index("bad", 8), None);
	}

	#[test]
	fn rejects_out_of_range_position() {
		// 8 列 4 行 = 32 键，行 4 越界（行号是第二个数）
		let idx = position_to_index("0,4", 8).unwrap();
		assert!(idx >= 32);
	}

	#[test]
	fn migration_preserves_override_state_and_dual_delays() {
		let action: V3Action = serde_json::from_value(serde_json::json!({
			"Name": "Multi Action",
			"UUID": "com.elgato.streamdeck.multiactions.routine",
			"Settings": {},
			"States": [{ "Title": "Macro" }],
			"Actions": [
				{ "Actions": [
					{
						"Name": "Mute",
						"UUID": "com.test.mute",
						"Settings": {},
						"State": 0,
						"OverrideState": 1,
						"States": [{ "Title": "On" }, { "Title": "Off" }]
					},
					{
						"Name": "Delay",
						"UUID": "com.elgato.streamdeck.multiactions.delay",
						"Settings": { "delay": 25 },
						"States": [{}]
					}
				]},
				{ "Actions": [] }
			],
			"MultiActionDelays": [{ "Delay1": 40, "Delay2": 75 }]
		}))
		.unwrap();

		let instance = convert_action(&action, "sd-test", "p", 0).expect("macro should convert");
		assert_eq!(instance.action.uuid, "opendeck.multiaction");
		let children = instance.children.expect("children");
		assert_eq!(children.len(), 2, "second empty routine group must not add children");
		assert_eq!(children[0].override_state, Some(1));
		assert_eq!(children[1].action.uuid, "com.elgato.streamdeck.multiactions.delay");
		assert_eq!(children[1].settings["delay"], 25);
		let delays = instance.multi_action_delays.expect("dual delays");
		assert_eq!(delays.len(), 1);
		assert_eq!(delays[0].press_ms, 40);
		assert_eq!(delays[0].next_ms, 75);
	}

	#[test]
	fn migration_maps_multi_action_switch_groups_and_negative_override() {
		let action: V3Action = serde_json::from_value(serde_json::json!({
			"Name": "Start/Stop",
			"UUID": "com.elgato.streamdeck.multiactions.routine2",
			"Settings": {},
			"States": [{ "Title": "Start" }, { "Title": "Stop" }],
			"Actions": [
				{ "Actions": [
					{ "Name": "Start", "UUID": "com.test.start", "States": [{}], "OverrideState": -1 }
				]},
				{ "Actions": [
					{ "Name": "Stop 1", "UUID": "com.test.stop1", "States": [{}], "OverrideState": 0 },
					{ "Name": "Stop 2", "UUID": "com.test.stop2", "States": [{}, {}], "OverrideState": 1 }
				]}
			]
		}))
		.unwrap();

		let instance = convert_action(&action, "sd-test", "p", 0).expect("switch should convert");
		assert_eq!(instance.action.uuid, "opendeck.multiaction_switch");
		let children = instance.children.expect("children");
		assert_eq!(children.len(), 3);
		assert_eq!(children.iter().map(|c| c.sequence).collect::<Vec<_>>(), vec![0, 1, 1]);
		assert_eq!(children[0].override_state, Some(0), "negative OverrideState falls back to 0");
		assert_eq!(children[2].override_state, Some(1));
		assert_eq!(
			children.iter().map(|c| c.context.index).collect::<Vec<_>>(),
			vec![1, 2, 3],
			"child contexts must stay unique and separate from the parent"
		);
	}

	#[test]
	fn migration_preserves_auto_exit_on_exit_action() {
		// 官方落盘：AutoExit 是 Exit 动作对象上与 Settings 平级的字段。
		let action: V3Action = serde_json::from_value(serde_json::json!({
			"Name": "Exit",
			"UUID": "com.elgato.streamdeck.profile.backtoparent",
			"Settings": {},
			"States": [{}],
			"AutoExit": { "Delay": 10, "Enabled": true }
		}))
		.unwrap();
		let instance = convert_action(&action, "sd-test", "p", 0).expect("exit should convert");
		let auto_exit = instance.auto_exit.expect("AutoExit 不能丢");
		assert_eq!(auto_exit["Delay"], 10);
		assert_eq!(auto_exit["Enabled"], true);
		assert_eq!(
			crate::folder_nav::parse_auto_exit(&serde_json::json!({ "AutoExit": auto_exit })),
			Some(10)
		);
	}

	#[test]
	fn migration_maps_encoder_infobar_and_touchpoints() {
		let page: V3Page = serde_json::from_value(serde_json::json!({
			"Controllers": [
				{
					"Type": "Keypad",
					"Actions": {
						"0,0": { "Name": "Key", "UUID": "com.test.key", "States": [{}] },
						"0,2": { "Name": "Touch 1", "UUID": "com.test.touch1", "States": [{}] },
						"1,2": { "Name": "Touch 2", "UUID": "com.test.touch2", "States": [{}] }
					}
				},
				{
					"Type": "Encoder",
					"Actions": {
						"2,0": {
							"Name": "Mute Dial",
							"UUID": "com.test.dial",
							"States": [{}],
							"Settings": { "step": 5 }
						}
					}
				},
				{
					"Type": "Infobar",
					"Actions": {
						"0,0": { "Name": "Now Playing", "UUID": "com.test.infobar", "States": [{}] }
					}
				}
			]
		}))
		.unwrap();
		let mut report = MigrationReport::default();
		let profile = build_profile(&page, "page", "P", "sd-test", 8, 2, &mut report).unwrap();
		assert_eq!(profile.keys.len(), 18, "8x2 keys plus 2 touchpoints");
		assert_eq!(profile.keys[0].as_ref().unwrap().context.position, 0);
		assert_eq!(profile.keys[16].as_ref().unwrap().action.uuid, "com.test.touch1");
		assert_eq!(profile.keys[16].as_ref().unwrap().context.controller, "Keypad");
		assert_eq!(profile.sliders.len(), 3);
		let dial = profile.sliders[2].as_ref().expect("dial at position 2");
		assert_eq!(dial.action.uuid, "com.test.dial");
		assert_eq!(dial.context.controller, "Encoder");
		assert_eq!(dial.context.position, 2);
		assert_eq!(dial.settings["step"], 5);
		let infobar = profile.infobars[0].as_ref().expect("infobar");
		assert_eq!(infobar.action.uuid, "com.test.infobar");
		assert_eq!(infobar.context.controller, "Infobar");
		assert!(report.warnings.is_empty(), "warnings: {:?}", report.warnings);
	}

	#[test]
	fn migration_maps_random_action() {
		let action: V3Action = serde_json::from_value(serde_json::json!({
			"Name": "Random",
			"UUID": "com.elgato.streamdeck.multiactions.random",
			"Settings": {},
			"States": [{}],
			"Actions": [
				{ "Actions": [
					{ "Name": "A", "UUID": "com.test.a", "States": [{}] },
					{ "Name": "B", "UUID": "com.test.b", "States": [{}] }
				]},
				{ "Actions": [] }
			]
		}))
		.unwrap();

		let instance = convert_action(&action, "sd-test", "p", 0).expect("random should convert");
		assert_eq!(instance.action.uuid, "opendeck.randomaction");
		assert_eq!(instance.children.unwrap().len(), 2);
	}
}
