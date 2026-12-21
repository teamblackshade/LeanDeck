//! 单个 profile 的导出 / 导入（`.streamDeckProfile` 风格的 zip 包）。
//!
//! ## 包结构
//!
//! 官方 `.streamDeckProfile` 是「页 + 坐标」结构（读取见 [`crate::migrate`]），
//! 而 LeanDeck 的 [`Profile`] 是「扁平槽位 + 多动作树」。硬套官方清单会丢字段，
//! 所以这里只借用官方包的外形，清单内容是自己的版本化 JSON：
//!
//! ```text
//! LeanDeck.sdProfile/
//!     manifest.json        { "format": "leandeck-profile", "version": 1, "profile": { ... } }
//!     Images/0001-key.png  状态里引用到的本地图片
//! ```
//!
//! `profile` 是 [`Profile`] 的完整 serde 序列化结果：键、旋钮、信息栏、
//! 多动作子动作、`override_state`、`multi_action_delays`、`sequence`、
//! `settings` 以及全部状态覆盖字段原样保留，导出再导入是无损的。
//!
//! ## 图片
//!
//! 导出时，状态里的 `image` / `image_override` 若指向**已存在的绝对文件路径**，
//! 字节会被读入包内并改写为相对引用 `Images/<文件>`；相同内容按哈希去重，
//! 只存一份。`data:` URI、插件资源名（如 `actionDefaultImage`）原样保留。
//!
//! 导入时图片写到 `config_dir()/images/imported/<profile-id>/`，字段改写为
//! 落盘后的绝对路径；包里缺失的引用只记日志、不改原值。
//!
//! ## 安全
//!
//! zip 来自用户，按不可信输入处理：条目名先规范化再校验，拒绝绝对路径、
//! 盘符、`..` 与 NUL；单条目解压上限 64 MiB、总量上限 256 MiB、条目数上限
//! 4096，防止 zip 炸弹；图片只按清洗后的单层文件名落盘。

use std::collections::HashMap;
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::shared::{ActionInstance, ActionState, Profile};

/// 包根目录名，与官方 `<UUID>.sdProfile/` 对齐。
const PACKAGE_ROOT: &str = "LeanDeck.sdProfile";
const MANIFEST_NAME: &str = "manifest.json";
const FORMAT: &str = "leandeck-profile";
const VERSION: u32 = 1;

/// 单个条目解压后的上限（64 MiB）。
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// 整个包解压后的总量上限。
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// 条目数量上限。
const MAX_ENTRIES: usize = 4096;

#[derive(Serialize, Deserialize)]
struct ArchiveManifest {
	format: String,
	version: u32,
	profile: Profile,
}

/// 把单个 profile 导出为自包含的 `.streamDeckProfile` 风格 zip 包。
pub fn export_profile_archive(profile: &Profile, destination: &Path) -> Result<()> {
	let mut portable = profile.clone();
	let mut collector = ImageCollector::default();
	let mut failure: Option<anyhow::Error> = None;
	{
		let mut collect = |value: &mut String| {
			if failure.is_some() {
				return;
			}
			if let Err(error) = collector.collect(value) {
				failure = Some(error);
			}
		};
		visit_states_mut(&mut portable, |state| {
			collect(&mut state.image);
			if let Some(value) = state.image_override.as_mut() {
				collect(value);
			}
		});
	}
	if let Some(error) = failure {
		return Err(error);
	}

	let parent = destination
		.parent()
		.filter(|parent| !parent.as_os_str().is_empty())
		.unwrap_or_else(|| Path::new("."));
	fs::create_dir_all(parent).with_context(|| format!("创建目录 {} 失败", parent.display()))?;

	let file_name = destination
		.file_name()
		.ok_or_else(|| anyhow!("导出目标缺少文件名: {}", destination.display()))?;
	let temp = destination.with_file_name(format!("{}.part", file_name.to_string_lossy()));

	let write_result = (|| -> Result<()> {
		let file = File::create(&temp).with_context(|| format!("创建 {} 失败", temp.display()))?;
		let mut zip = ZipWriter::new(file);
		let json_options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
		let image_options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

		zip.add_directory(format!("{PACKAGE_ROOT}/"), json_options)?;

		let manifest = ArchiveManifest {
			format: FORMAT.to_owned(),
			version: VERSION,
			profile: portable,
		};
		let json = serde_json::to_vec_pretty(&manifest).context("序列化 profile 失败")?;
		zip.start_file(format!("{PACKAGE_ROOT}/{MANIFEST_NAME}"), json_options)?;
		zip.write_all(&json)?;

		for asset in &collector.assets {
			zip.start_file(format!("{PACKAGE_ROOT}/Images/{}", asset.name), image_options)?;
			zip.write_all(&asset.bytes)?;
		}

		let file = zip.finish()?;
		file.sync_all()?;
		Ok(())
	})();

	if let Err(error) = write_result {
		let _ = fs::remove_file(&temp);
		return Err(error);
	}

	fs::rename(&temp, destination).with_context(|| format!("写入 {} 失败", destination.display()))?;
	Ok(())
}

/// 从 `.streamDeckProfile` 风格 zip 包导入单个 profile。
///
/// 包内图片会写到 `config_dir()/images/imported/<profile-id>/`，
/// 并把 profile 里的引用改写为这些文件的新绝对路径。
pub fn import_profile_archive(source: &Path) -> Result<Profile> {
	import_profile_archive_impl(source, None)
}

fn import_profile_archive_impl(source: &Path, images_root: Option<&Path>) -> Result<Profile> {
	let file = File::open(source).with_context(|| format!("打开 {} 失败", source.display()))?;
	let mut archive =
		ZipArchive::new(BufReader::new(file)).with_context(|| format!("{} 不是有效的 zip 包", source.display()))?;
	ensure!(archive.len() <= MAX_ENTRIES, "压缩包条目过多（{} > {MAX_ENTRIES}）", archive.len());

	struct EntryMeta {
		index: usize,
		name: String,
		is_dir: bool,
	}

	let mut entries = Vec::with_capacity(archive.len());
	let mut total_uncompressed = 0u64;
	for index in 0..archive.len() {
		let entry = archive.by_index(index)?;
		let raw_name = entry.name().to_owned();
		let size = entry.size();
		drop(entry);

		let name = validate_entry_name(&raw_name)?;
		let is_dir = name.ends_with('/');
		if !is_dir {
			total_uncompressed = total_uncompressed.saturating_add(size);
			ensure!(
				size <= MAX_ENTRY_BYTES,
				"zip 条目 {name:?} 解压后 {size} 字节，超过 {} MiB 上限",
				MAX_ENTRY_BYTES / 1024 / 1024
			);
			ensure!(
				total_uncompressed <= MAX_TOTAL_BYTES,
				"压缩包解压后总量超过 {} MiB 上限",
				MAX_TOTAL_BYTES / 1024 / 1024
			);
		}
		entries.push(EntryMeta { index, name, is_dir });
	}

	// 找清单：优先 LeanDeck.sdProfile/manifest.json，其次任意 <x>.sdProfile/manifest.json
	// 或根目录 manifest.json，便于用户手工重命名根目录。
	let mut manifest_entry: Option<&EntryMeta> = None;
	for entry in &entries {
		if entry.is_dir {
			continue;
		}
		let (root, base) = match entry.name.rsplit_once('/') {
			Some((root, base)) => (root, base),
			None => ("", entry.name.as_str()),
		};
		if base != MANIFEST_NAME {
			continue;
		}
		if root == PACKAGE_ROOT {
			manifest_entry = Some(entry);
			break;
		}
		if manifest_entry.is_none() && (root.is_empty() || root.ends_with(".sdProfile")) {
			manifest_entry = Some(entry);
		}
	}
	let manifest_entry = manifest_entry.ok_or_else(|| anyhow!("压缩包里找不到 {MANIFEST_NAME}，不是 profile 包"))?;
	let package_root = manifest_entry.name.rsplit_once('/').map(|(root, _)| root.to_owned()).unwrap_or_default();
	let manifest_name = manifest_entry.name.clone();
	let manifest_bytes = read_entry(&mut archive, manifest_entry.index, MAX_ENTRY_BYTES, &manifest_name)?;

	let manifest_value: serde_json::Value =
		serde_json::from_slice(&manifest_bytes).with_context(|| format!("解析 {manifest_name} 失败（不是有效 JSON）"))?;
	let format = manifest_value.get("format").and_then(|value| value.as_str()).unwrap_or_default();
	ensure!(format == FORMAT, "不支持的 profile 包格式 {format:?}（期望 {FORMAT:?}）");
	let version = manifest_value.get("version").and_then(|value| value.as_u64()).unwrap_or(0);
	ensure!(
		(1..=VERSION as u64).contains(&version),
		"不支持的 profile 包版本 {version}（当前最高支持 {VERSION}）"
	);
	let profile_value = manifest_value
		.get("profile")
		.cloned()
		.ok_or_else(|| anyhow!("{manifest_name} 缺少 profile 字段"))?;
	let mut profile: Profile = serde_json::from_value(profile_value).context("解析 profile 包里的 profile 失败")?;

	let images_prefix = if package_root.is_empty() {
		"Images/".to_owned()
	} else {
		format!("{package_root}/Images/")
	};
	let target_root = match images_root {
		Some(root) => root.to_path_buf(),
		None => default_images_root(&profile.id),
	};

	let mut refs: HashMap<String, String> = HashMap::new();
	let mut used_names: HashMap<String, usize> = HashMap::new();
	for entry in &entries {
		if entry.is_dir {
			continue;
		}
		let Some(rel) = entry.name.strip_prefix(&images_prefix) else { continue };
		if rel.is_empty() {
			continue;
		}
		let Some(file_name) = rel.rsplit('/').next() else { continue };
		let safe = sanitize_name(file_name, "image");
		let mut target_name = safe.clone();
		let mut attempt = 1usize;
		while used_names.contains_key(&target_name.to_ascii_lowercase()) && used_names.get(&target_name.to_ascii_lowercase()) != Some(&entry.index) {
			attempt += 1;
			target_name = with_numeric_suffix(&safe, attempt);
		}
		used_names.insert(target_name.to_ascii_lowercase(), entry.index);

		let bytes = read_entry(&mut archive, entry.index, MAX_ENTRY_BYTES, &entry.name)?;
		fs::create_dir_all(&target_root).with_context(|| format!("创建 {} 失败", target_root.display()))?;
		let target = target_root.join(&target_name);
		fs::write(&target, &bytes).with_context(|| format!("写入图片 {} 失败", target.display()))?;
		refs.insert(format!("Images/{rel}"), target.to_string_lossy().into_owned());
	}

	rewrite_image_refs(&mut profile, &refs, &package_root);
	Ok(profile)
}

fn default_images_root(profile_id: &str) -> PathBuf {
	crate::shared::config_dir()
		.join("images")
		.join("imported")
		.join(sanitize_name(profile_id, "profile"))
}

/// 读取一个 zip 条目，先看声明大小，再用 `take` 限制实际读出的字节数（声明可伪造）。
fn read_entry<R: Read + std::io::Seek>(
	archive: &mut ZipArchive<R>,
	index: usize,
	limit: u64,
	name: &str,
) -> Result<Vec<u8>> {
	let entry = archive.by_index(index)?;
	let declared = entry.size();
	ensure!(
		declared <= limit,
		"zip 条目 {name:?} 声明大小 {declared} 字节，超过上限 {limit} 字节"
	);
	let mut bytes = Vec::new();
	entry.take(limit + 1).read_to_end(&mut bytes)?;
	ensure!(
		(bytes.len() as u64) <= limit,
		"zip 条目 {name:?} 实际解压超过上限 {limit} 字节"
	);
	Ok(bytes)
}

/// 校验 zip 条目名，返回用 `/` 分隔的规范名；拒绝路径穿越、绝对路径、盘符、NUL。
fn validate_entry_name(raw: &str) -> Result<String> {
	ensure!(!raw.is_empty(), "zip 条目名为空");
	ensure!(!raw.contains('\0'), "zip 条目名包含 NUL 字节");
	let normalized = raw.replace('\\', "/");
	ensure!(!normalized.starts_with('/'), "zip 包含不安全的绝对路径条目: {raw:?}");
	let bytes = normalized.as_bytes();
	if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
		bail!("zip 包含不安全的盘符条目: {raw:?}");
	}
	for component in normalized.split('/') {
		ensure!(component != "..", "zip 包含不安全的路径穿越条目: {raw:?}");
		ensure!(component != ".", "zip 包含不安全的点路径条目: {raw:?}");
	}
	Ok(normalized)
}

/// 清洗成单层文件/目录名：只保留 ASCII 字母数字与 `-` `_` `.`，去掉开头的点，限长 64。
fn sanitize_name(raw: &str, fallback: &str) -> String {
	let mut out = String::with_capacity(raw.len());
	for ch in raw.chars() {
		if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
			out.push(ch);
		} else {
			out.push('_');
		}
	}
	let trimmed = out.trim_matches(|ch| matches!(ch, '.' | ' ' | '_'));
	let mut result: String = trimmed.chars().take(64).collect();
	if result.is_empty() {
		result.push_str(fallback);
	}
	result
}

fn with_numeric_suffix(name: &str, attempt: usize) -> String {
	match name.rsplit_once('.') {
		Some((stem, ext)) if !stem.is_empty() => format!("{stem}-{attempt}.{ext}"),
		_ => format!("{name}-{attempt}"),
	}
}

/// 导出时把源文件名清洗成 `Images/` 下的安全文件名（保留可用扩展名）。
fn sanitized_archive_file_name(path: &Path) -> String {
	let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("image");
	let mut name = sanitize_name(stem, "image");
	if let Some(ext) = path
		.extension()
		.and_then(|ext| ext.to_str())
		.filter(|ext| !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|ch| ch.is_ascii_alphanumeric()))
	{
		name.push('.');
		name.push_str(&ext.to_ascii_lowercase());
	}
	name
}

struct ImageAsset {
	name: String,
	bytes: Vec<u8>,
}

#[derive(Default)]
struct ImageCollector {
	/// 原始绝对路径 -> 包内相对引用 `Images/<文件>`。
	by_path: HashMap<String, String>,
	/// (内容哈希, 长度) -> assets 下标；写入前会再比对一次字节，防哈希碰撞。
	by_hash: HashMap<(u64, usize), usize>,
	assets: Vec<ImageAsset>,
}

impl ImageCollector {
	fn collect(&mut self, value: &mut String) -> Result<()> {
		let raw = value.trim();
		if raw.is_empty() || raw.starts_with("data:") {
			return Ok(());
		}
		let path = Path::new(raw);
		if !path.is_absolute() || !path.is_file() {
			return Ok(());
		}
		if let Some(existing) = self.by_path.get(raw) {
			*value = existing.clone();
			return Ok(());
		}

		let bytes = fs::read(path).with_context(|| format!("读取图片 {} 失败", path.display()))?;
		ensure!(
			(bytes.len() as u64) <= MAX_ENTRY_BYTES,
			"图片 {} 超过 {} MiB，无法放进 profile 包",
			path.display(),
			MAX_ENTRY_BYTES / 1024 / 1024
		);

		let hash = hash_bytes(&bytes);
		let existing = self.by_hash.get(&hash).copied().filter(|&index| self.assets[index].bytes == bytes);
		let name = match existing {
			Some(index) => self.assets[index].name.clone(),
			None => {
				let index = self.assets.len() + 1;
				let name = format!("{index:04}-{}", sanitized_archive_file_name(path));
				self.assets.push(ImageAsset {
					name: name.clone(),
					bytes,
				});
				self.by_hash.insert(hash, self.assets.len() - 1);
				name
			}
		};

		let reference = format!("Images/{name}");
		self.by_path.insert(raw.to_owned(), reference.clone());
		*value = reference;
		Ok(())
	}
}

fn hash_bytes(bytes: &[u8]) -> (u64, usize) {
	let mut hasher = std::collections::hash_map::DefaultHasher::new();
	bytes.hash(&mut hasher);
	(hasher.finish(), bytes.len())
}

fn visit_states_mut(profile: &mut Profile, mut visit: impl FnMut(&mut ActionState)) {
	for slot in profile
		.keys
		.iter_mut()
		.chain(profile.sliders.iter_mut())
		.chain(profile.infobars.iter_mut())
	{
		if let Some(instance) = slot {
			visit_instance_states(instance, &mut visit);
		}
	}
}

fn visit_instance_states(instance: &mut ActionInstance, visit: &mut impl FnMut(&mut ActionState)) {
	// action.states 是清单里的默认状态，migrate.rs 也会同步改写，这里保持一致。
	for state in instance.action.states.iter_mut() {
		visit(state);
	}
	for state in instance.states.iter_mut() {
		visit(state);
	}
	if let Some(children) = instance.children.as_mut() {
		for child in children.iter_mut() {
			visit_instance_states(child, visit);
		}
	}
}

fn rewrite_image_refs(profile: &mut Profile, refs: &HashMap<String, String>, package_root: &str) {
	visit_states_mut(profile, |state| {
		rewrite_state_image(&mut state.image, refs, package_root);
		if let Some(value) = state.image_override.as_mut() {
			rewrite_state_image(value, refs, package_root);
		}
	});
}

fn rewrite_state_image(value: &mut String, refs: &HashMap<String, String>, package_root: &str) {
	let raw = value.trim();
	if raw.is_empty() || raw.starts_with("data:") {
		return;
	}
	let Some(key) = archive_relative_key(raw, package_root) else { return };
	if !key.starts_with("Images/") {
		return;
	}
	match refs.get(&key) {
		Some(path) => *value = path.clone(),
		None => log::warn!("profile 包缺少图片 {key}，保留原引用"),
	}
}

/// 把状态里的引用规范成相对包根的路径（`Images/<文件>`）。
fn archive_relative_key(raw: &str, package_root: &str) -> Option<String> {
	let mut key = raw.replace('\\', "/");
	loop {
		match key.strip_prefix("./") {
			Some(stripped) => key = stripped.to_owned(),
			None => break,
		}
	}
	if !package_root.is_empty() {
		if let Some(stripped) = key.strip_prefix(package_root) {
			if let Some(stripped) = stripped.strip_prefix('/') {
				key = stripped.to_owned();
			}
		}
	}
	if key.is_empty() { None } else { Some(key) }
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 每次调用都返回一个新的、位于系统临时目录下的唯一目录。
	fn unique_temp_dir(tag: &str) -> PathBuf {
		use std::sync::atomic::{AtomicU64, Ordering};
		static COUNTER: AtomicU64 = AtomicU64::new(0);
		let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
		let nanos = std::time::SystemTime::now()
			.duration_since(std::time::UNIX_EPOCH)
			.map(|d| d.as_nanos())
			.unwrap_or(0);
		let dir = std::env::temp_dir().join(format!(
			"leandeck-profile-archive-{tag}-{}-{unique}-{nanos}",
			std::process::id()
		));
		fs::create_dir_all(&dir).expect("创建临时目录失败");
		dir
	}

	fn write_png(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
		let path = dir.join(name);
		fs::write(&path, bytes).expect("写图片失败");
		path
	}

	fn expect_import_error(source: &Path, message: &str) -> anyhow::Error {
		match import_profile_archive(source) {
			Ok(_) => panic!("{message}"),
			Err(error) => error,
		}
	}

	/// 两份不同内容的伪 PNG 字节，用来验证去重与内容区分。
	const PNG_A: &[u8] = &[
		0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D', b'R',
	];
	const PNG_B: &[u8] = &[
		0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4, b'I', b'H', b'D', b'R',
	];

	fn action(uuid: &str, name: &str) -> crate::shared::Action {
		serde_json::from_value(serde_json::json!({
			"name": name,
			"uuid": uuid,
			"plugin": "opendeck",
			"controllers": ["Keypad"],
			"states": [{ "image": "", "text": name, "show": true }],
		}))
		.expect("动作清单项应可反序列化")
	}

	fn state(image: &str, text: &str) -> ActionState {
		ActionState {
			image: image.to_owned(),
			image_override: Some(format!("{text}-override.png")),
			image_scale: 55,
			background_colour: "#102030".to_owned(),
			name: format!("{text}-state"),
			text: text.to_owned(),
			text_override: Some(format!("{text}-override")),
			show: false,
			colour: "#ABCDEF".to_owned(),
			stroke_colour: "#010203".to_owned(),
			alignment: "bottom".to_owned(),
			family: "Noto Sans".to_owned(),
			style: "Bold".to_owned(),
			size: crate::shared::FontSize(21),
			stroke_size: crate::shared::FontSize(4),
			underline: true,
		}
	}

	fn instance(uuid: &str, name: &str, position: u8, index: u16, states: Vec<ActionState>) -> ActionInstance {
		ActionInstance {
			action: action(uuid, name),
			context: crate::shared::ActionContext {
				device: "device".to_owned(),
				profile: "profile".to_owned(),
				controller: "Keypad".to_owned(),
				position,
				index,
			},
			states,
			current_state: 1,
			settings: serde_json::json!({ "url": "https://example.com", "nested": { "n": 7 } }),
			children: None,
			override_state: None,
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
		}
	}

	/// 构造一个覆盖「键 / 旋钮 / 信息栏 / 多动作父子 / 全部覆盖字段」的 profile。
	fn sample_profile(images: &Path) -> Profile {
		let key_image = write_png(images, "key.png", PNG_A);
		let slider_image = write_png(images, "slider.png", PNG_B);
		let info_image = write_png(images, "info.png", PNG_A); // 与 key.png 同内容，应去重
		let child_image = write_png(images, "child.png", PNG_B);

		let key_image = key_image.to_string_lossy().into_owned();
		let slider_image = slider_image.to_string_lossy().into_owned();
		let info_image = info_image.to_string_lossy().into_owned();
		let child_image = child_image.to_string_lossy().into_owned();

		let mut key = instance("com.test.key", "Key", 3, 0, vec![state(&key_image, "key")]);
		key.sequence = 1;

		let child_a = ActionInstance {
			override_state: Some(1),
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
			..instance("com.test.child", "Child A", 4, 0, vec![state(&child_image, "child-a")])
		};
		let child_b = ActionInstance {
			override_state: Some(0),
			sequence: 1,
			..instance("com.test.child", "Child B", 4, 1, vec![state(&child_image, "child-b")])
		};

		let mut parent = instance(
			crate::shared::MULTI_ACTION_UUID,
			"Multi Action",
			5,
			1,
			vec![state(&key_image, "parent")],
		);
		parent.children = Some(vec![child_a, child_b]);
		parent.multi_action_delays = Some(vec![
			crate::shared::ChildDelay {
				press_ms: 120,
				next_ms: 340,
			},
			crate::shared::ChildDelay {
				press_ms: 500,
				next_ms: 60,
			},
		]);

		let slider = instance("com.test.slider", "Slider", 0, 0, vec![state(&slider_image, "slider")]);
		let infobar = instance("com.test.infobar", "Infobar", 1, 0, vec![state(&info_image, "infobar")]);

		Profile {
			id: "Sample Profile / 2026".to_owned(),
			keys: vec![Some(key), None, Some(parent)],
			sliders: vec![Some(slider)],
			infobars: vec![Some(infobar), None],
			stale: false,
		}
	}

	fn normalized(profile: &Profile) -> serde_json::Value {
		serde_json::to_value(profile).expect("profile 应可序列化")
	}

	/// 把 profile JSON 里的图片引用统一替换成「内容哈希」，这样导出前后的
	/// 绝对路径差异不会干扰字段级比较。
	fn normalize_image_paths(value: &mut serde_json::Value) {
		fn walk(value: &mut serde_json::Value) {
			match value {
				serde_json::Value::Object(map) => {
					for key in ["image", "image_override"] {
						if let Some(serde_json::Value::String(text)) = map.get_mut(key) {
							if let Ok(bytes) = fs::read(text.as_str()) {
								let mut hasher = std::collections::hash_map::DefaultHasher::new();
								bytes.hash(&mut hasher);
								*text = format!("<file:{:016x}>", hasher.finish());
							}
						}
					}
					for (_, child) in map.iter_mut() {
						walk(child);
					}
				}
				serde_json::Value::Array(items) => {
					for item in items.iter_mut() {
						walk(item);
					}
				}
				_ => {}
			}
		}
		walk(value);
	}

	#[test]
	fn round_trip_preserves_every_field() {
		let dir = unique_temp_dir("roundtrip");
		let images = dir.join("src-images");
		fs::create_dir_all(&images).unwrap();

		let original = sample_profile(&images);
		let archive = dir.join("Sample.streamDeckProfile");

		export_profile_archive(&original, &archive).expect("导出应成功");
		assert!(archive.is_file(), "导出后应存在 zip 文件");

		let imported = import_profile_archive(&archive).expect("导入应成功");

		assert_eq!(imported.id, original.id);
		assert_eq!(imported.keys.len(), original.keys.len());
		assert_eq!(imported.sliders.len(), original.sliders.len());
		assert_eq!(imported.infobars.len(), original.infobars.len());

		// 图片引用被改写成 config_dir()/images/imported/<id>/ 下的绝对路径。
		let imported_root = default_images_root(&imported.id);
		let key_state = imported.keys[0].as_ref().unwrap().states[0].clone();
		let key_path = PathBuf::from(&key_state.image);
		assert!(key_path.is_file(), "导入后的图片应已落盘: {}", key_state.image);
		assert!(
			key_path.starts_with(&imported_root),
			"图片应落在 {} 下，实际 {}",
			imported_root.display(),
			key_path.display()
		);
		assert_eq!(fs::read(&key_path).unwrap(), PNG_A);
		assert_eq!(
			key_state.image_override.as_deref(),
			Some("key-override.png"),
			"非文件路径的覆盖值应原样保留"
		);

		// 内容相同的两张图（key / info）去重成一份，内容不同的（slider / child）各一份。
		let imported_files: Vec<_> = fs::read_dir(&imported_root)
			.unwrap()
			.flatten()
			.map(|entry| entry.file_name().to_string_lossy().into_owned())
			.collect();
		assert_eq!(imported_files.len(), 2, "同内容图片应去重，实际文件: {imported_files:?}");

		// 字段级断言：多动作结构、延迟、覆盖字段全部还原。
		let parent = imported.keys[2].as_ref().unwrap();
		let children = parent.children.as_ref().unwrap();
		assert_eq!(children.len(), 2);
		assert_eq!(children[0].override_state, Some(1));
		assert_eq!(children[1].override_state, Some(0));
		assert_eq!(children[0].sequence, 0);
		assert_eq!(children[1].sequence, 1);
		let delays = parent.multi_action_delays.as_ref().unwrap();
		assert_eq!(delays[0].press_ms, 120);
		assert_eq!(delays[0].next_ms, 340);
		assert_eq!(delays[1].press_ms, 500);
		assert_eq!(delays[1].next_ms, 60);
		assert_eq!(imported.keys[0].as_ref().unwrap().sequence, 1);

		let state = &imported.keys[0].as_ref().unwrap().states[0];
		assert_eq!(state.image_scale, 55);
		assert_eq!(state.background_colour, "#102030");
		assert_eq!(state.text_override.as_deref(), Some("key-override"));
		assert_eq!(state.alignment, "bottom");
		assert_eq!(state.size.0, 21);
		assert_eq!(state.stroke_size.0, 4);
		assert!(state.underline);
		assert!(!state.show);
		assert_eq!(imported.keys[0].as_ref().unwrap().current_state, 1);
		assert_eq!(
			imported.keys[0].as_ref().unwrap().settings,
			serde_json::json!({ "url": "https://example.com", "nested": { "n": 7 } })
		);

		// 整体等价：把两边的图片路径归一化后再比较完整 JSON。
		let mut expected = normalized(&original);
		let mut actual = normalized(&imported);
		normalize_image_paths(&mut expected);
		normalize_image_paths(&mut actual);
		assert_eq!(actual, expected, "导入后的 profile 应与导出前完全等价");

		fs::remove_dir_all(&imported_root).ok();
		fs::remove_dir_all(&dir).ok();
	}

	/// 不带本地图片文件的 profile：序列化结果必须逐字节等价（含 id）。
	#[test]
	fn round_trip_json_is_identical_without_local_images() {
		let dir = unique_temp_dir("roundtrip-json");
		let mut profile = sample_profile(&dir);
		// 先把状态里的绝对图片路径换成非文件值，再导出。
		visit_states_mut(&mut profile, |state| {
			state.image = "actionDefaultImage".to_owned();
			state.image_override = Some("Images/not-a-local-file.png".to_owned());
		});
		let archive = dir.join("plain.streamDeckProfile");
		export_profile_archive(&profile, &archive).expect("导出应成功");

		let imported = import_profile_archive(&archive).expect("导入应成功");
		assert_eq!(normalized(&imported), normalized(&profile));
		fs::remove_dir_all(&dir).ok();
	}

	#[test]
	fn rejects_zip_entry_with_parent_traversal() {
		let dir = unique_temp_dir("traversal");
		let archive_path = dir.join("evil.streamDeckProfile");

		{
			let file = File::create(&archive_path).unwrap();
			let mut zip = ZipWriter::new(file);
			let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
			zip.start_file("../evil", options).unwrap();
			zip.write_all(b"pwned").unwrap();
			zip.finish().unwrap();
		}

		let error = expect_import_error(&archive_path, "带路径穿越的包必须被拒绝");
		let message = format!("{error:#}");
		assert!(
			message.contains("路径穿越") || message.contains("不安全"),
			"错误信息应说明路径不安全，实际: {message}"
		);
		assert!(!dir.join("..").join("evil").exists(), "不能把文件写到包外");

		fs::remove_dir_all(&dir).ok();
	}

	#[test]
	fn rejects_traversal_even_with_valid_manifest_first() {
		let dir = unique_temp_dir("traversal-mixed");
		let archive_path = dir.join("mixed.streamDeckProfile");
		let manifest = serde_json::json!({
			"format": FORMAT,
			"version": VERSION,
			"profile": Profile { id: "x".to_owned(), keys: vec![], sliders: vec![], infobars: vec![], stale: false },
		});
		{
			let file = File::create(&archive_path).unwrap();
			let mut zip = ZipWriter::new(file);
			let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
			zip.start_file(format!("{PACKAGE_ROOT}/{MANIFEST_NAME}"), options).unwrap();
			zip.write_all(serde_json::to_string(&manifest).unwrap().as_bytes()).unwrap();
			zip.start_file("LeanDeck.sdProfile/Images/../../../evil.png", options).unwrap();
			zip.write_all(b"pwned").unwrap();
			zip.finish().unwrap();
		}
		let error = expect_import_error(&archive_path, "即使清单合法，嵌套的 ../ 也必须被拒绝");
		let message = format!("{error:#}");
		assert!(message.contains("路径穿越"), "实际: {message}");
		fs::remove_dir_all(&dir).ok();
	}

	#[test]
	fn rejects_absolute_entry_path() {
		let dir = unique_temp_dir("absolute");
		let archive_path = dir.join("absolute.streamDeckProfile");
		{
			let file = File::create(&archive_path).unwrap();
			let mut zip = ZipWriter::new(file);
			let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
			zip.start_file("/etc/passwd", options).unwrap();
			zip.write_all(b"x").unwrap();
			zip.finish().unwrap();
		}
		let error = expect_import_error(&archive_path, "绝对路径条目必须被拒绝");
		assert!(format!("{error:#}").contains("绝对路径"), "实际: {error:#}");
		fs::remove_dir_all(&dir).ok();
	}

	#[test]
	fn rejects_unknown_format() {
		let dir = unique_temp_dir("format");
		let archive_path = dir.join("bad.streamDeckProfile");
		{
			let file = File::create(&archive_path).unwrap();
			let mut zip = ZipWriter::new(file);
			let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
			zip.start_file(format!("{PACKAGE_ROOT}/{MANIFEST_NAME}"), options).unwrap();
			zip.write_all(br#"{"format":"elgato","version":1,"profile":{}}"#).unwrap();
			zip.finish().unwrap();
		}
		let error = expect_import_error(&archive_path, "未知格式必须被拒绝");
		assert!(format!("{error:#}").contains("不支持的 profile 包格式"), "实际: {error:#}");
		fs::remove_dir_all(&dir).ok();
	}

	#[test]
	fn sanitize_name_strips_separators_and_leading_dots() {
		assert_eq!(sanitize_name("../../etc/passwd", "fallback"), "etc_passwd");
		assert_eq!(sanitize_name("a b\\c:d.png", "fallback"), "a_b_c_d.png");
		assert_eq!(sanitize_name("...", "fallback"), "fallback");
		assert_eq!(sanitize_name("", "fallback"), "fallback");
	}

	#[test]
	fn archive_file_name_keeps_short_extension_only() {
		assert_eq!(sanitized_archive_file_name(Path::new("/tmp/My Key.png")), "My_Key.png");
		assert_eq!(sanitized_archive_file_name(Path::new("/tmp/noext")), "noext");
	}
}

