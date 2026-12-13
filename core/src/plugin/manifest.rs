use std::collections::HashMap;

use crate::shared::Action;

use serde::Deserialize;
use serde_inline_default::serde_inline_default;

#[derive(Deserialize)]
pub struct OS {
	#[serde(alias = "Platform")]
	pub platform: String,
}

#[allow(dead_code)]
#[serde_inline_default]
#[derive(Deserialize)]
pub struct PluginManifest {
	#[serde(alias = "Name")]
	pub name: String,

	#[serde(alias = "Author")]
	pub author: String,

	#[serde(alias = "Version")]
	pub version: String,

	#[serde(alias = "Icon")]
	pub icon: String,

	#[serde_inline_default("Custom".to_owned())]
	#[serde(alias = "Category")]
	pub category: String,

	#[serde(alias = "CategoryIcon")]
	pub category_icon: Option<String>,

	#[serde(alias = "Actions")]
	pub actions: Vec<Action>,

	#[serde(alias = "OS")]
	pub os: Vec<OS>,

	#[serde(alias = "CodePath")]
	pub code_path: Option<String>,

	#[serde(alias = "CodePaths")]
	pub code_paths: Option<HashMap<String, String>>,

	#[serde(alias = "CodePathWin")]
	pub code_path_windows: Option<String>,

	#[serde(alias = "CodePathMac")]
	pub code_path_macos: Option<String>,

	#[serde(alias = "CodePathLin")]
	pub code_path_linux: Option<String>,

	#[serde(alias = "PropertyInspectorPath")]
	pub property_inspector_path: Option<String>,

	#[serde(alias = "DeviceNamespace")]
	pub device_namespace: Option<String>,

	#[serde(alias = "ApplicationsToMonitor")]
	pub applications_to_monitor: Option<HashMap<String, Vec<String>>>,

	#[serde(alias = "HasSettingsInterface")]
	pub has_settings_interface: Option<bool>,
}

/// 加密 manifest 的明文回退文件名。
///
/// Elgato 用 AES-256-GCM 加密了部分第三方插件的 `manifest.json`（文件头
/// `ELGATO`），密钥藏在 `StreamDeck.exe` 里。我们没有合法途径解出它，
/// 也不想把别人的密钥硬编码进来。
///
/// 折中方案：允许插件目录里放一份 `manifest.plain.json`。读取顺序是
///
/// 1. `manifest.json` 是明文 → 直接用
/// 2. 否则读 `manifest.plain.json`
/// 3. 都没有 → 报错
///
/// GUI 的「导入 Elgato 插件」会尽力生成这份明文回退文件。
const PLAIN_MANIFEST: &str = "manifest.plain.json";

/// 判断文件是否被 Elgato 加密（头部魔数 `ELGATO`）。
pub fn is_encrypted_manifest(bytes: &[u8]) -> bool {
	bytes.len() >= 8 && &bytes[0..6] == b"ELGATO"
}

pub fn read_manifest(base_path: &std::path::Path) -> Result<PluginManifest, anyhow::Error> {
	use anyhow::Context;

	let manifest_path = base_path.join("manifest.json");
	let raw = std::fs::read(&manifest_path).context("failed to read manifest")?;

	let text = if is_encrypted_manifest(&raw) {
		// 加密 manifest：找同目录的明文回退文件
		let fallback = base_path.join(PLAIN_MANIFEST);
		let fallback_raw = std::fs::read(&fallback).with_context(|| {
			format!(
				"manifest.json 是 Elgato 加密格式（无法在本应用解密），且没有找到明文回退文件 {}",
				fallback.display()
			)
		})?;
		String::from_utf8(fallback_raw).context("manifest.plain.json 不是合法 UTF-8")?
	} else {
		String::from_utf8(raw).context("manifest.json 不是合法 UTF-8")?
	};

	let mut manifest: serde_json::Value =
		serde_json::from_str(text.trim_start_matches('\u{feff}')).context("failed to parse manifest")?;

	let platform_overrides_path = base_path.join(format!("manifest.{}.json", std::env::consts::OS));
	if platform_overrides_path.exists()
		&& let Ok(Ok(platform_overrides)) = std::fs::read(platform_overrides_path).map(|v| serde_json::from_slice(&v))
	{
		json_patch::merge(&mut manifest, &platform_overrides);
	}

	serde_json::from_value(manifest).context("failed to parse manifest")
}
