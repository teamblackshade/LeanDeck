use super::Error;

use crate::plugin::{deactivate_plugin, initialise_plugin};
use crate::shared::{config_dir, log_dir, builtin_plugins_dir};
use crate::store::profiles::{acquire_locks, get_instance};

use tokio::fs;

#[derive(serde::Serialize)]
pub struct PluginInfo {
	pub id: String,
	pub name: String,
	pub author: String,
	pub icon: String,
	pub version: String,
	pub has_settings_interface: bool,
	pub builtin: bool,
	pub registered: bool,
}
pub async fn list_plugins(_app: &dyn crate::UiSink) -> Result<Vec<PluginInfo>, Error> {
	let mut plugins = vec![];

	let mut entries = match fs::read_dir(&config_dir().join("plugins")).await {
		Ok(entries) => entries,
		Err(error) => return Err(anyhow::Error::from(error).into()),
	};

	let registered = crate::events::registered_plugins().await;
		let builtins = match builtin_plugins_dir().map(std::fs::read_dir) {
		Some(Ok(entries)) => entries.flatten().map(|x| x.file_name().to_str().unwrap().to_owned()).collect(),
		_ => vec![],
	};

	while let Ok(Some(entry)) = entries.next_entry().await {
		let path = match entry.metadata().await.unwrap().is_symlink() {
			true => fs::read_link(entry.path()).await.unwrap(),
			false => entry.path(),
		};
		let metadata = fs::metadata(&path).await.unwrap();
		if metadata.is_dir() {
			// 与 initialise_plugin 保持一致：id 不带 .sdPlugin 后缀
			let id = path
				.file_name()
				.and_then(|n| n.to_str())
				.map(|n| n.strip_suffix(".sdPlugin").unwrap_or(n).to_owned())
				.unwrap_or_default();			let Ok(manifest) = crate::plugin::manifest::read_manifest(&path) else {
				continue;
			};
			plugins.push(PluginInfo {
				name: manifest.name,
				author: manifest.author,
				icon: crate::shared::convert_icon(path.join(manifest.icon).to_str().unwrap().to_owned()),
				version: manifest.version,
				has_settings_interface: manifest.has_settings_interface.unwrap_or(false),
				builtin: builtins.contains(&id),
				registered: registered.contains(&id),
				id,
			});
		}
	}

	Ok(plugins)
}
pub async fn install_plugin(app: &dyn crate::UiSink, url: Option<String>, file: Option<String>, fallback_id: Option<String>) -> Result<(), Error> {
	let bytes = match file {
		None => {
			let resp = match reqwest::get(url.unwrap()).await {
				Ok(resp) => resp,
				Err(error) => return Err(anyhow::Error::from(error).into()),
			};
			use std::ops::Deref;
			match resp.bytes().await {
				Ok(bytes) => bytes.deref().to_owned(),
				Err(error) => return Err(anyhow::Error::from(error).into()),
			}
		}
		Some(path) => match std::fs::read(path) {
			Ok(bytes) => bytes,
			Err(error) => return Err(anyhow::Error::from(error).into()),
		},
	};

	let id = match crate::zip_extract::dir_name(std::io::Cursor::new(&bytes)) {
		Ok(id) => {
			log::trace!("Found directory with name {id} within archive");
			id
		}
		Err(error) => match fallback_id {
			Some(id) => format!("{id}.sdPlugin"),
			None => return Err(anyhow::Error::from(error).into()),
		},
	};

	let _ = deactivate_plugin(app, &id).await;

	let config_dir = config_dir();
	let actual = config_dir.join("plugins").join(&id);

	if actual.exists() {
		let _ = fs::create_dir_all(config_dir.join("temp")).await;
	}
	let temp = config_dir.join("temp").join(&id);
	let _ = fs::rename(&actual, &temp).await;

	let tx = crate::plugin::spawner_tx();
	if let Err(error) = crate::zip_extract::extract(std::io::Cursor::new(bytes), &config_dir.join("plugins"), Some(&id)) {
		log::error!("Failed to unzip file: {}", error);
		let _ = fs::rename(&temp, &actual).await;
		let _ = initialise_plugin(actual, tx, true).await;
		return Err(anyhow::Error::from(error).into());
	}
	if let Err(error) = initialise_plugin(actual.clone(), tx.clone(), true).await {
		log::warn!("Failed to initialise plugin at {}: {}", actual.display(), error);
		let _ = fs::remove_dir_all(&actual).await;
		let _ = fs::rename(&temp, &actual).await;
		let _ = initialise_plugin(actual, tx, true).await;
		return Err(error.into());
	}
	let _ = fs::remove_dir_all(config_dir.join("temp")).await;

	Ok(())
}
pub async fn remove_plugin(app: &dyn crate::UiSink, id: String) -> Result<(), Error> {
	let locks = acquire_locks().await;
	let all = locks.profile_stores.all_from_plugin(&id);
	drop(locks);

	for context in all {
		super::instances::remove_instance(context).await?;
	}

	deactivate_plugin(app, &id).await?;
	if let Err(error) = fs::remove_dir_all(config_dir().join("plugins").join(&id)).await {
		return Err(anyhow::Error::from(error).into());
	}

	let mut categories = crate::shared::CATEGORIES.write().await;
	for category in categories.values_mut() {
		category.actions.retain(|v| v.plugin != id);
	}
	categories.retain(|_, v| !v.actions.is_empty());

	let _ = fs::remove_file(log_dir().join("plugins").join(format!("{id}.log"))).await;
	let _ = fs::remove_file(config_dir().join("settings").join(format!("{id}.json"))).await;

	Ok(())
}
pub async fn reload_plugin(app: &dyn crate::UiSink, id: String) {
	let _ = deactivate_plugin(app, &id).await;
	let tx = crate::plugin::spawner_tx();
	let _ = initialise_plugin(config_dir().join("plugins").join(&id), tx, true).await;

	let locks = acquire_locks().await;
	let all = locks.profile_stores.all_from_plugin(&id);

	for context in all {
		if let Ok(Some(instance)) = get_instance(&context, &locks).await {
			let _ = crate::events::outbound::will_appear::will_appear(instance).await;
		}
	}

	crate::ui().emit("plugin_reloaded", serde_json::json!(id));
}
pub async fn show_settings_interface(plugin: String) -> Result<(), Error> {
	crate::events::outbound::settings::show_settings_interface(&plugin).await?;
	Ok(())
}

/// 返回插件的安装目录（`<config>/plugins/<uuid>`），供 GUI 读取
/// `settings-schema.json`、图标等资源。
///
/// 内置插件在只读目录里，用户装的在配置目录里；两者都查。
pub fn plugin_dir(uuid: &str) -> Option<std::path::PathBuf> {
	// 调用方可能传 `com.x.y` 或 `com.x.y.sdPlugin`，两种都试。
	let with_suffix = if uuid.ends_with(".sdPlugin") {
		uuid.to_owned()
	} else {
		format!("{uuid}.sdPlugin")
	};

	for candidate in [uuid, with_suffix.as_str()] {
		let user = crate::shared::config_dir().join("plugins").join(candidate);
		if user.is_dir() {
			return Some(user);
		}
		if let Some(builtin_root) = crate::shared::builtin_plugins_dir() {
			let builtin = builtin_root.join(candidate);
			if builtin.is_dir() {
				return Some(builtin);
			}
		}
	}
	None
}

/// 列出所有插件（含内置），供 GUI 侧边栏使用。
pub fn all_plugin_dirs() -> Vec<(String, std::path::PathBuf)> {
	let mut out = Vec::new();

	if let Some(Ok(entries)) = crate::shared::builtin_plugins_dir().map(std::fs::read_dir) {
		for entry in entries.flatten() {
			if entry.path().is_dir() {
				if let Some(name) = entry.file_name().to_str() {
					out.push((name.to_owned(), entry.path()));
				}
			}
		}
	}

	let user = crate::shared::config_dir().join("plugins");
	if let Ok(entries) = std::fs::read_dir(&user) {
		for entry in entries.flatten() {
			if entry.path().is_dir() {
				if let Some(name) = entry.file_name().to_str() {
					// 用户版本覆盖内置版本
					out.retain(|(n, _)| n != name);
					out.push((name.to_owned(), entry.path()));
				}
			}
		}
	}

	out.sort_by(|a, b| a.0.cmp(&b.0));
	out
}
/// 从 Elgato Stream Deck 的插件目录导入插件（复制到本应用配置目录）。
///
/// 这样用户不必手动搬文件：装过 Elgato 插件的人可以直接用。
/// 返回成功导入的插件 id 列表。
pub async fn import_from_elgato() -> Result<Vec<String>, Error> {
	let Some(appdata) = std::env::var_os("APPDATA") else {
		return Err(Error::new("APPDATA 不可用".to_owned()));
	};

	let source = std::path::PathBuf::from(appdata)
		.join("Elgato")
		.join("StreamDeck")
		.join("Plugins");

	if !source.is_dir() {
		return Err(Error::new(format!(
			"没有找到 Elgato 插件目录: {}",
			source.display()
		)));
	}

	let target_root = config_dir().join("plugins");
	fs::create_dir_all(&target_root).await?;

	let mut imported = Vec::new();

	let mut entries = fs::read_dir(&source).await?;
	while let Ok(Some(entry)) = entries.next_entry().await {
		let path = entry.path();
		if !path.is_dir() {
			continue;
		}
		let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
			continue;
		};
		if !name.ends_with(".sdPlugin") {
			continue;
		}

		// 已有就跳过，不覆盖用户数据
		let target = target_root.join(name);
		if target.exists() {
			continue;
		}

		if let Err(error) = copy_dir_all(&path, &target) {
			log::warn!("导入 {name} 失败: {error}");
			continue;
		}

		// Elgato 会加密部分第三方插件的 manifest.json（头部 `ELGATO`）。
		// 遇到这种就尝试从插件自己的 JS 里推断出必要字段，写一份明文回退文件，
		// 否则这个插件在本应用里完全无法加载。
		if let Ok(bytes) = std::fs::read(target.join("manifest.json")) {
			if crate::plugin::manifest::is_encrypted_manifest(&bytes) {
				match synthesise_plain_manifest(&target, name) {
					Ok(()) => log::info!("{name}: 已生成明文 manifest 回退"),
					Err(error) => log::warn!("{name}: 无法生成明文 manifest: {error}"),
				}
			}
		}

		imported.push(name.to_owned());
	}

	imported.sort();
	Ok(imported)
}

/// 为加密 manifest 的插件合成一份最小可用的明文 manifest。
///
/// 能推断出来的信息：
/// - `Name` / `Author`：从插件目录名和 JS 里的品牌字符串
/// - `CodePath`：目录里唯一的 `.js` 入口（`bin/plugin.js` 之类）
/// - `Actions[].UUID`：从插件目录名派生（Elgato 的惯例是 `<id>.action`）
///
/// 推断不出来的（图标、精确的 action 列表）留空，不影响插件运行。
fn synthesise_plain_manifest(dir: &std::path::Path, uuid: &str) -> anyhow::Result<()> {
	use anyhow::{Context, anyhow};

	// 找入口 JS：优先 bin/plugin.js，否则找任意顶层 .js
	let mut code_path = None;
	for candidate in ["bin/plugin.js", "plugin.js", "bin/index.js", "index.js"] {
		if dir.join(candidate).is_file() {
			code_path = Some(candidate.to_owned());
			break;
		}
	}
	if code_path.is_none() {
		let mut found: Vec<String> = Vec::new();
		if let Ok(entries) = std::fs::read_dir(dir.join("bin")) {
			for entry in entries.flatten() {
				let path = entry.path();
				if path.extension().and_then(|e| e.to_str()) == Some("js") {
					if let Ok(rel) = path.strip_prefix(dir) {
						found.push(rel.to_string_lossy().replace('\\', "/"));
					}
				}
			}
		}
		code_path = found.into_iter().min();
	}
	let code_path = code_path.ok_or_else(|| anyhow!("找不到入口 .js 文件"))?;

	// 显示名：去掉 .sdPlugin 后缀和厂商前缀
	let short = uuid.trim_end_matches(".sdPlugin");
	let display_name = short
		.rsplit('.')
		.next()
		.unwrap_or(short)
		.trim_end_matches("-plugin")
		.trim_end_matches("_plugin");
	let display_name = if display_name.is_empty() { short } else { display_name };

	// 找图标（可选）
	let icon = ["img/pluginIcon", "pluginIcon", "img/actionIcon", "actionIcon"]
		.iter()
		.find(|p| {
			dir.join(format!("{p}.png")).is_file() || dir.join(format!("{p}@2x.png")).is_file()
		})
		.copied()
		.unwrap_or("");

	// 找属性检查器（可选）
	let pi = ["propertyinspector.html", "inspector.html", "ui/index.html"]
		.iter()
		.find(|p| dir.join(p).is_file())
		.copied();

	// 只有一个 action 的插件很常见（Companion 就是），UUID 惯例是 <plugin>.action
	let action_uuid = format!("{short}.action");

	let mut manifest = serde_json::json!({
		"Name": display_name,
		"Version": "0.0.0",
		"Author": "unknown",
		"Category": display_name,
		"Icon": icon,
		"CodePath": code_path,
		"OS": [{ "Platform": "windows", "MinimumVersion": "10" }],
		"Software": { "MinimumVersion": "6.5" },
		"Actions": [{
			"Name": display_name,
			"UUID": action_uuid,
			"Icon": icon,
			"Controllers": ["Keypad"],
			"States": [{ "Image": icon, "TitleAlignment": "middle" }],
			"SupportedInMultiActions": false,
			"VisibleInActionsList": true
		}]
	});

	if let Some(pi) = pi {
		manifest["PropertyInspectorPath"] = serde_json::Value::String(pi.to_owned());
	}

	// 保留原始 manifest 的元数据（如果能在别处找到明文线索，这里不覆盖）
	let out = dir.join("manifest.plain.json");
	std::fs::write(&out, serde_json::to_string_pretty(&manifest)?)
		.with_context(|| format!("写入 {} 失败", out.display()))?;
	Ok(())
}

fn copy_dir_all(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
	std::fs::create_dir_all(to)?;
	for entry in std::fs::read_dir(from)? {
		let entry = entry?;
		let ty = entry.file_type()?;
		let dest = to.join(entry.file_name());
		if ty.is_dir() {
			copy_dir_all(&entry.path(), &dest)?;
		} else {
			std::fs::copy(entry.path(), dest)?;
		}
	}
	Ok(())
}