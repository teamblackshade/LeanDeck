pub mod info_param;
pub mod manifest;
mod webserver;
use crate::built_info::TARGET;
use crate::shared::{CATEGORIES, Category, config_dir, convert_icon, is_flatpak, log_dir, builtin_plugins_dir};

use std::collections::HashMap;
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, mpsc};
use std::{fs, path};

use futures::StreamExt;
use tokio::net::{TcpListener, TcpStream};

use anyhow::anyhow;
use log::{error, warn};
use tokio::sync::{Mutex, RwLock};

/// 已知是「纯 HTML 插件」的 ID——它们依赖 Elgato SDK 的全局 `Action` 类，
/// 零 webview 架构下起不来，永远不会 `setImage`。
///
/// 这些插件的按键要当内置动作处理，由 core 自己合成画面，否则永远是黑键。
const HTML_ONLY_PLUGINS: &[&str] = &[
	"com.elgato.clocks",
	"com.elgato.worldclock",
	"com.elgato.weather",
];

/// 这个插件是不是纯 HTML 插件（跑不起来）。
pub fn is_html_only_plugin(plugin: &str) -> bool {
	HTML_ONLY_PLUGINS.iter().any(|p| plugin == *p || plugin.starts_with(&format!("{p}.")))
}

pub enum PluginChildType {
	Wine,
	Native,
	Node,
}

enum PluginInstance {
	/// HTML 插件。core 不托管窗口，保留此变体是为了让 UI 层接管时能复用枚举。
	#[allow(dead_code)]
	Webview,
	Wine(Child),
	Native(Child),
	Node(Child),
}

pub static DEVICE_NAMESPACES: LazyLock<RwLock<HashMap<String, String>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
static INSTANCES: LazyLock<Mutex<HashMap<String, PluginInstance>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// 已登记清单、但还没起进程的插件：uuid → 安装目录。
///
/// 启动时不把所有插件都拉起来（Companion 的 node 进程常驻 ~30 MB，
/// 四个内置插件 ~17 MB）。只有当前页真的用到某个插件时才 spawn，
/// 切走后停掉——「按需启动」。
static PENDING: LazyLock<RwLock<HashMap<String, path::PathBuf>>> = LazyLock::new(|| RwLock::new(HashMap::new()));

/// 已发出 spawn 请求的插件，防止并发重复拉起。
static STARTING: LazyLock<Mutex<std::collections::HashSet<String>>> = LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

/// GUI 是否在前台可见/聚焦。只有用户正在操作时才预热相邻页的插件；
/// 窗口收进托盘后不预热，并且闲置宽限期缩到 2 秒，保证后台占用尽快降下来。
static UI_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_ui_active(active: bool) {
	UI_ACTIVE.store(active, std::sync::atomic::Ordering::Relaxed);
}

/// 切走后插件保留多久再停。
///
/// 以前一切页立刻 kill：翻到 Companion 页每次都要重新启动 node、重新握手，
/// 会卡几秒。现在给一个宽限期——来回翻页时插件还热着，直接可用；
/// 停在同一页超过宽限期才回收内存。GUI 不在前台（收进托盘）时缩短到 2 秒。
const PLUGIN_IDLE_GRACE_ACTIVE: std::time::Duration = std::time::Duration::from_secs(120);
const PLUGIN_IDLE_GRACE_HIDDEN: std::time::Duration = std::time::Duration::from_secs(2);

/// 切页后延迟多久预热相邻页会用到的插件。
const PREWARM_DELAY: std::time::Duration = std::time::Duration::from_millis(700);

/// 对账代数：每次切页 +1。旧的回收任务发现代数变了就直接退出。
static RECONCILE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 哪些插件的入口是 Node 脚本（冷启动要几百毫秒到几秒，值得预热）。
/// Rust 原生插件启动很快，不预热，省得白占内存。
static NODE_PLUGINS: LazyLock<RwLock<std::collections::HashSet<String>>> =
	LazyLock::new(|| RwLock::new(std::collections::HashSet::new()));

/// 全局 spawn 请求发送端。`initialise_plugins()` 初始化，之后各处共用。
static SPAWNER: std::sync::OnceLock<mpsc::Sender<SpawnRequest>> = std::sync::OnceLock::new();

/// 取 spawn 请求发送端。未初始化时返回一个永远失败的占位 sender。
pub fn spawner_tx() -> mpsc::Sender<SpawnRequest> {
	SPAWNER.get().cloned().unwrap_or_else(|| {
		// 未初始化时返回一个没有接收端的 sender：调用方 send 会失败，
		// 但不会 panic。正常情况下 initialise_plugins() 早已设置好。
		let (tx, rx) = mpsc::channel::<SpawnRequest>();
		drop(rx);
		tx
	})
}

pub static PORT_BASE: LazyLock<u16> = LazyLock::new(|| {
	let mut base = 57116;
	loop {
		let websocket_result = std::net::TcpListener::bind(format!("127.0.0.1:{}", base));
		let webserver_result = std::net::TcpListener::bind(format!("127.0.0.1:{}", base + 2));
		if websocket_result.is_ok() && webserver_result.is_ok() {
			log::debug!("Using ports {} and {}", base, base + 2);
			break;
		}
		base += 1;
	}
	base
});

/// Attach a kernel-enforced "die when parent dies" signal to a plugin child process.
#[cfg(target_os = "linux")]
fn attach_parent_death_signal(command: &mut Command) {
	use std::os::unix::process::CommandExt;
	// SAFETY: `libc::prctl` is async-signal-safe.
	unsafe {
		command.pre_exec(move || {
			if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) != 0 {
				return Err(std::io::Error::last_os_error());
			}
			Ok(())
		});
	}
}

pub type SpawnRequest = Box<dyn FnOnce() -> Result<(String, PluginChildType, Command), anyhow::Error> + Send>;

/// Initialise a plugin from a given directory.
///
/// `eager = false` 只登记清单（动作库、类别照常可见），不起进程；
/// 等 [`ensure_plugin_started`] 被调用时才真正 spawn。
pub async fn initialise_plugin(path: path::PathBuf, spawner_tx: mpsc::Sender<SpawnRequest>, eager: bool) -> anyhow::Result<()> {
	// 插件 id 一律**不带** `.sdPlugin` 后缀。
	//
	// 目录名带后缀（`com.teamblackshade.media-keys.sdPlugin`），但 profile 里
	// 存的动作 plugin 字段、插件自己注册时用的 UUID、以及 Elgato 的约定都是
	// 不带后缀的形式。这里统一去掉，否则所有事件（willAppear / keyDown /
	// setImage）都会因为 id 对不上而发不到插件。
	let plugin_uuid = path
		.file_name()
		.and_then(|n| n.to_str())
		.map(|n| n.strip_suffix(".sdPlugin").unwrap_or(n).to_owned())
		.ok_or_else(|| anyhow::anyhow!("插件目录名非法: {}", path.display()))?;
	let plugin_uuid_2 = plugin_uuid.clone();

	let mut manifest = manifest::read_manifest(&path)?;

	if let Some(icon) = manifest.category_icon {
		let category_icon_path = path.join(icon);
		manifest.category_icon = Some(convert_icon(category_icon_path.to_string_lossy().to_string()));
	}

	for action in &mut manifest.actions {
		plugin_uuid.clone_into(&mut action.plugin);

		let action_icon_path = path.join(action.icon.clone());
		action.icon = convert_icon(action_icon_path.to_str().unwrap().to_owned());

		if !action.property_inspector.is_empty() {
			action.property_inspector = path.join(&action.property_inspector).to_string_lossy().to_string();
		} else if let Some(ref property_inspector) = manifest.property_inspector_path {
			action.property_inspector = path.join(property_inspector).to_string_lossy().to_string();
		}

		if let Some(encoder) = &mut action.encoder {
			if !encoder.icon.is_empty() {
				let encoder_icon_path = path.join(encoder.icon.clone());
				encoder.icon = convert_icon(encoder_icon_path.to_str().unwrap().to_owned());
			}

			if !encoder.background.is_empty() {
				let encoder_background_path = path.join(encoder.background.clone());
				encoder.background = convert_icon(encoder_background_path.to_str().unwrap().to_owned());
			}
		}

		for state in &mut action.states {
			if state.image == "actionDefaultImage" {
				state.image.clone_from(&action.icon);
			} else {
				let state_icon = path.join(state.image.clone());
				state.image = convert_icon(state_icon.to_str().unwrap().to_owned());
			}

			match state.family.clone().to_lowercase().trim() {
				"arial" => "Liberation Sans",
				"arial black" => "Archivo Black",
				"comic sans ms" => "Comic Neue",
				"courier" | "Courier New" => "Courier Prime",
				"georgia" => "Tinos",
				"impact" => "Anton",
				"microsoft sans serif" | "Times New Roman" => "Liberation Serif",
				"tahoma" | "Verdana" => "Open Sans",
				"trebuchet ms" => "Fira Sans",
				_ => continue,
			}
			.clone_into(&mut state.family);
		}
	}

	{
		let mut categories = CATEGORIES.write().await;
		if let Some(category) = categories.get_mut(&manifest.category) {
			for action in manifest.actions {
				if let Some(index) = category.actions.iter().position(|v| v.uuid == action.uuid) {
					category.actions.remove(index);
				}
				category.actions.push(action);
			}
		} else {
			let mut category: Category = Category {
				icon: manifest.category_icon,
				actions: vec![],
			};
			for action in manifest.actions {
				category.actions.push(action);
			}
			if !category.actions.is_empty() {
				categories.insert(manifest.category, category);
			}
		}
	}

	if let Some(namespace) = manifest.device_namespace {
		DEVICE_NAMESPACES.write().await.insert(namespace, plugin_uuid.to_owned());
	}

	// 按需启动：只登记，不 spawn。记下目录，真正用到时再走完整的
	// initialise_plugin(..., eager = true)。
	if !eager {
		let lower = manifest
			.code_path
			.as_deref()
			.or(manifest.code_path_windows.as_deref())
			.unwrap_or_default()
			.to_lowercase();
		if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
			NODE_PLUGINS.write().await.insert(plugin_uuid.clone());
		}
		PENDING.write().await.insert(plugin_uuid.clone(), path.clone());
		return Ok(());
	}

	#[cfg(target_os = "windows")]
	let platform = "windows";
	#[cfg(target_os = "macos")]
	let platform = "mac";
	#[cfg(target_os = "linux")]
	let platform = "linux";

	let mut code_path = manifest.code_path;
	let mut use_wine = false;
	let mut supported = false;

	// Determine the method used to run the plugin based on its supported operating systems and the current operating system.
	for os in manifest.os {
		if os.platform == platform {
			#[cfg(target_os = "windows")]
			if manifest.code_path_windows.is_some() {
				code_path = manifest.code_path_windows.clone();
			}
			#[cfg(target_os = "macos")]
			if manifest.code_path_macos.is_some() {
				code_path = manifest.code_path_macos;
			}
			#[cfg(target_os = "linux")]
			if manifest.code_path_linux.is_some() {
				code_path = manifest.code_path_linux;
			}
			code_path = manifest.code_paths.and_then(|p| p.get(TARGET).cloned()).or(code_path);

			use_wine = false;

			supported = true;
			break;
		} else if os.platform == "windows" {
			use_wine = true;
			supported = true;
		}
	}

	if code_path.is_none() && use_wine {
		code_path = manifest.code_path_windows;
	}

	if !supported || code_path.is_none() {
		return Err(anyhow!("unsupported on platform {}", platform));
	}

	let code_path = code_path.unwrap();
	let args = [
		"-port".to_owned(),
		PORT_BASE.to_string(),
		"-pluginUUID".to_owned(),
		plugin_uuid.clone(),
		"-registerEvent".to_owned(),
		"registerPlugin".to_owned(),
		"-info".to_owned(),
	];

	if code_path.to_lowercase().ends_with(".html") || code_path.to_lowercase().ends_with(".htm") || code_path.to_lowercase().ends_with(".xhtml") {
		let url = format!("http://127.0.0.1:{}/", *PORT_BASE + 2) + path.join(code_path).to_str().unwrap();

		// HTML 插件必须在 webview 里跑。core 刻意不依赖任何 webview 引擎
		// （这正是它轻量的原因），所以这里明确拒绝，而不是假装成功。
		// UI 层若需要 HTML 插件，自行用 egui 的 web 控件或外部浏览器托管。
		return Err(anyhow::anyhow!(
			"HTML 插件 `{plugin_uuid}` 需要 webview 宿主，leandeck-core 不提供。url={url}"
		));
	} else if code_path.to_lowercase().ends_with(".js") || code_path.to_lowercase().ends_with(".mjs") || code_path.to_lowercase().ends_with(".cjs") {
		// Check for Node.js installation and version in one go.
		let command = if is_flatpak() { "flatpak-spawn" } else { "node" };
		let extra_args = if is_flatpak() { vec!["--host", "node"] } else { vec![] };
		let version_output = Command::new(command).args(&extra_args).arg("--version").output();
		if version_output.is_err() || String::from_utf8(version_output.unwrap().stdout).unwrap().trim() < "v20.0.0" {
			return Err(anyhow!("Node.js version 20.0.0 or higher is required"));
		}

		let info = info_param::make_info(plugin_uuid.to_owned(), manifest.version, true).await;
		let log_file = fs::File::create(log_dir().join("plugins").join(format!("{plugin_uuid}.log")))?;

		spawner_tx
			.send(Box::new(move || {
				let mut command = Command::new(command);
				// V8 字节码缓存：Companion 的 plugin.js 有 200 KB+，每次冷启动都要
				// 重新解析编译。开持久化编译缓存后，二次启动直接加载字节码。
				let compile_cache = crate::shared::log_dir().join("node-compile-cache");
				let _ = fs::create_dir_all(&compile_cache);
				command
					.current_dir(path)
					.args(extra_args)
					.env("NODE_COMPILE_CACHE", &compile_cache)
					// 小插件不需要 Node 默认的大堆：压低老生代/新生代上限，少提交几 MB 私有内存。
					.arg("--max-old-space-size=96")
					.arg("--max-semi-space-size=2")
					.arg(code_path)
					.args(args)
					.arg(serde_json::to_string(&info)?)
					.stdout(Stdio::from(log_file.try_clone()?))
					.stderr(Stdio::from(log_file));
				#[cfg(target_os = "linux")]
				attach_parent_death_signal(&mut command);
				#[cfg(target_os = "windows")]
				{
					use std::os::windows::process::CommandExt;
					command.creation_flags(0x08000000);
				}
				Ok((plugin_uuid, PluginChildType::Node, command))
			}))
			.map_err(|e| anyhow!(e.to_string()))?;
	} else if use_wine {
		let command = if is_flatpak() { "flatpak-spawn" } else { "wine" };
		let extra_args = if is_flatpak() { vec!["--host", "wine"] } else { vec![] };
		let result = Command::new(command)
			.args(&extra_args)
			.arg("--version")
			.stdout(Stdio::null())
			.stderr(Stdio::null())
			.spawn()
			.and_then(|mut child| child.wait())
			.map(|status| status.success());
		if !matches!(result, Ok(true)) {
			return Err(anyhow!("failed to detect an installation of Wine"));
		}

		let info = info_param::make_info(plugin_uuid.to_owned(), manifest.version, true).await;
		let log_file = fs::File::create(log_dir().join("plugins").join(format!("{plugin_uuid}.log")))?;

		spawner_tx
			.send(Box::new(move || {
				let mut command = Command::new(command);
				command
					.current_dir(&path)
					.args(extra_args)
					.arg(code_path)
					.args(args)
					.arg(serde_json::to_string(&info)?)
					.stdout(Stdio::from(log_file.try_clone()?))
					.stderr(Stdio::from(log_file));
				if crate::store::get_settings().value.separatewine {
					command.env("WINEPREFIX", path.join("wineprefix").to_string_lossy().to_string());
				} else {
					let _ = fs::remove_dir_all(path.join("wineprefix"));
				}
				#[cfg(target_os = "linux")]
				attach_parent_death_signal(&mut command);
				Ok((plugin_uuid, PluginChildType::Wine, command))
			}))
			.map_err(|e| anyhow!(e.to_string()))?;
	} else {
		let info = info_param::make_info(plugin_uuid.to_owned(), manifest.version, false).await;
		let log_file = fs::File::create(log_dir().join("plugins").join(format!("{plugin_uuid}.log")))?;

		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			fs::set_permissions(path.join(&code_path), fs::Permissions::from_mode(0o755))?;
		}

		spawner_tx
			.send(Box::new(move || {
				let mut command = Command::new(path.join(code_path));
				command
					.current_dir(path)
					.args(args)
					.arg(serde_json::to_string(&info)?)
					.stdout(Stdio::from(log_file.try_clone()?))
					.stderr(Stdio::from(log_file));
				#[cfg(target_os = "linux")]
				attach_parent_death_signal(&mut command);
				#[cfg(target_os = "windows")]
				{
					use std::os::windows::process::CommandExt;
					command.creation_flags(0x08000000);
				}
				Ok((plugin_uuid, PluginChildType::Native, command))
			}))
			.map_err(|e| anyhow!(e.to_string()))?;
	}

	if let Some(applications) = manifest.applications_to_monitor
		&& let Some(applications) = applications.get(platform)
	{
		crate::application_watcher::start_monitoring(&plugin_uuid_2, applications).await;
	}

	Ok(())
}

pub async fn deactivate_plugin(_app: &dyn crate::UiSink, uuid: &str) -> Result<(), anyhow::Error> {
	{
		let mut namespaces = DEVICE_NAMESPACES.write().await;
		if let Some((namespace, _)) = namespaces.clone().iter().find(|(_, plugin)| uuid == **plugin) {
			namespaces.remove(namespace);
			drop(namespaces);
			let devices = crate::shared::DEVICES.iter().map(|v| v.key().to_owned()).filter(|id| &id[..2] == namespace).collect::<Vec<_>>();
			for device in devices {
				crate::events::inbound::devices::deregister_device("", crate::events::inbound::PayloadEvent { payload: device }).await?;
			}
			crate::events::frontend::update_devices().await;
		}
	}

	crate::application_watcher::stop_monitoring(uuid).await;

	if let Some(instance) = INSTANCES.lock().await.remove(uuid) {
		STARTING.lock().await.remove(uuid);
		match instance {
			PluginInstance::Webview => {
				// core 不托管 webview 窗口，由 UI 层负责关闭。
				log::debug!("webview 插件 {uuid} 已从 core 注销，窗口由 UI 层关闭");
			}
			PluginInstance::Node(mut child) | PluginInstance::Wine(mut child) | PluginInstance::Native(mut child) => {
				child.kill()?;
				child.wait()?;
			}
		}
		Ok(())
	} else {
		Err(anyhow!("instance of plugin {} not found", uuid))
	}
}

#[cfg(windows)]
pub async fn deactivate_plugins() {
	let uuids = {
		let instances = INSTANCES.lock().await;
		instances.keys().cloned().collect::<Vec<_>>()
	};
	for uuid in uuids {
		let _ = deactivate_plugin(crate::ui(), &uuid).await;
	}
}

/// Initialise plugins from the plugins directory.
///
/// 幂等：只有第一次调用真正干活。WebSocket 服务器只能绑一个端口，
/// 插件进程也只能有一份——重复调用会 spawn 出第二个插件实例去抢同一个
/// 端口，注册消息互相覆盖，用户看到的就是「切页后部分键不刷新」。
/// 迁移流程里需要「插件已就绪」时应该等现有的，而不是再初始化一遍。
pub fn initialise_plugins() {
	static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
	if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
		log::debug!("initialise_plugins 已被调用过，跳过重复初始化");
		return;
	}

	tokio::spawn(init_websocket_server());
	tokio::spawn(webserver::init_webserver(config_dir()));

	let plugin_dir = config_dir().join("plugins");
	let _ = fs::create_dir_all(&plugin_dir);
	let _ = fs::create_dir_all(log_dir().join("plugins"));

	if let Some(Ok(entries)) = builtin_plugins_dir().map(fs::read_dir) {
		for entry in entries.flatten() {
			if let Err(error) = (|| -> Result<(), anyhow::Error> {
				let builtin_version = semver::Version::parse(&serde_json::from_slice::<manifest::PluginManifest>(&fs::read(entry.path().join("manifest.json"))?)?.version)?;
				let existing_path = plugin_dir.join(entry.file_name());
				if (|| -> Result<(), anyhow::Error> {
					let existing_version = semver::Version::parse(&serde_json::from_slice::<manifest::PluginManifest>(&fs::read(existing_path.join("manifest.json"))?)?.version)?;
					if existing_version < builtin_version {
						Err(anyhow::anyhow!("builtin version is newer than existing version"))
					} else {
						Ok(())
					}
				})()
				.is_err()
				{
					if existing_path.exists() {
						fs::rename(&existing_path, existing_path.with_extension("old"))?;
					}
					if crate::shared::copy_dir(entry.path(), &existing_path).is_err() && existing_path.with_extension("old").exists() {
						fs::rename(existing_path.with_extension("old"), &existing_path)?;
					}
					let _ = fs::remove_dir_all(existing_path.with_extension("old"));
				}
				Ok(())
			})() {
				error!("Failed to upgrade builtin plugin {}: {}", entry.file_name().to_string_lossy(), error);
			}
		}
	}

	let entries = match fs::read_dir(&plugin_dir) {
		Ok(p) => p,
		Err(error) => {
			error!("Failed to read plugins directory at {}: {}", plugin_dir.display(), error);
			panic!()
		}
	};

	let (tx, rx) = mpsc::channel::<SpawnRequest>();
	let _ = SPAWNER.set(tx.clone());

	// Use a dedicated spawner thread so that plugin processes don't die due to PR_SET_PDEATHSIG when the parent Tokio worker exits
	std::thread::spawn(|| {
		for f in rx {
			match f() {
				Ok((plugin_uuid, child_type, mut command)) => match command.spawn() {
					Ok(child) => {
						INSTANCES.blocking_lock().insert(
							plugin_uuid,
							match child_type {
								PluginChildType::Wine => PluginInstance::Wine(child),
								PluginChildType::Native => PluginInstance::Native(child),
								PluginChildType::Node => PluginInstance::Node(child),
							},
						);
					}
					Err(error) => warn!("Failed to initialise plugin {}: {}", plugin_uuid, error),
				},
				Err(error) => warn!("Failed to initialise plugin: {}", error),
			}
		}
	});

	// Iterate through all directory entries in the plugins folder and initialise them as plugins if appropriate
	for entry in entries {
		if let Ok(entry) = entry {
			let path = match entry.metadata().unwrap().is_symlink() {
				true => entry.path().parent().unwrap_or_else(|| path::Path::new(".")).join(fs::read_link(entry.path()).unwrap()),
				false => entry.path(),
			};
			let metadata = fs::metadata(&path).unwrap();
			if metadata.is_dir() {
				let spawner_tx = tx.clone();
				tokio::spawn(async move {
					if let Err(error) = initialise_plugin(path.clone(), spawner_tx, false).await {
						warn!("Failed to initialise plugin at {}: {:#}", path.display(), error);
					}
				});
			}
		} else if let Err(error) = entry {
			warn!("Failed to read entry of plugins directory: {}", error)
		}
	}

	// On macOS, hidden WKWebView windows suspend JavaScript after ~7s.
	// Periodically eval a no-op to keep them alive.
	#[cfg(target_os = "macos")]
	tokio::spawn(async {
		loop {
			tokio::time::sleep(std::time::Duration::from_secs(3)).await;
			let instances = INSTANCES.lock().await;
			for (uuid, _) in instances.iter().filter(|(_, instance)| matches!(instance, PluginInstance::Webview)) {
				if let Some(window) = app.get_webview_window(&uuid.replace('.', "_")) {
					let _ = window.eval("void(0);");
				}
			}
		}
	});
}

/// 启动 plugins 目录里**尚未运行**的插件。
///
/// 迁移导入 Elgato 插件后调用：那些插件是新落地的，需要起来才能响应
/// `willAppear`。已经在跑的不动——重复 spawn 会让第二个实例抢同一个
/// WebSocket 端口，注册信息互相覆盖。
pub async fn start_plugins_in(dir: &std::path::Path) {
	let Some(tx) = SPAWNER.get().cloned() else {
		warn!("start_plugins_in: 插件系统尚未初始化，忽略");
		return;
	};

	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};

	for entry in entries.flatten() {
		let path = entry.path();
		if !path.is_dir() {
			continue;
		}
		let Some(uuid) = path
			.file_name()
			.and_then(|n| n.to_str())
			.map(|n| n.strip_suffix(".sdPlugin").unwrap_or(n).to_owned())
		else {
			continue;
		};

		// 已经在跑、或已登记清单由按需策略管理的，不在这里抢跑。
		// PENDING 里的插件会在当前页用到它时被 ensure_plugin_started 拉起；
		// 这里若一并 eager spawn，等于导入一次就把所有插件全常驻了。
		if INSTANCES.lock().await.contains_key(&uuid) || PENDING.read().await.contains_key(&uuid) {
			continue;
		}

		let tx = tx.clone();
		let path = path.clone();
		tokio::spawn(async move {
			if let Err(error) = initialise_plugin(path.clone(), tx, true).await {
				warn!("Failed to start imported plugin at {}: {:#}", path.display(), error);
			}
		});
	}
}

/// 把一个实例（含多项操作的子动作）用到的插件 uuid 收进 `out`。
fn collect_instance_plugins(instance: &crate::shared::ActionInstance, out: &mut std::collections::HashSet<String>) {
	let plugin = instance.action.plugin.as_str();
	if !plugin.is_empty()
		&& !plugin.starts_with("com.elgato.streamdeck")
		&& plugin != "opendeck"
		&& !plugin.starts_with("opendeck.")
		&& !is_html_only_plugin(plugin)
	{
		out.insert(plugin.to_owned());
	}
	if let Some(children) = &instance.children {
		for child in children {
			collect_instance_plugins(child, out);
		}
	}
}

/// 收集一个 profile 里全部键/旋钮/信息条用到的插件 uuid。
pub fn profile_plugins(profile: &crate::shared::Profile) -> std::collections::HashSet<String> {
	let mut out = std::collections::HashSet::new();
	for instance in profile
		.keys
		.iter()
		.flatten()
		.chain(profile.sliders.iter().flatten())
		.chain(profile.infobars.iter().flatten())
	{
		collect_instance_plugins(instance, &mut out);
	}
	out
}

/// 启动某个已登记清单的插件进程。
///
/// 幂等：已在跑或正在启动时直接返回 `true`。只登记过清单（PENDING）的
/// 插件在这里才真正 spawn；清单登记是异步的，刚启动那几百毫秒里会
/// 短暂等待它落位。
pub async fn ensure_plugin_started(uuid: &str) -> bool {
	if INSTANCES.lock().await.contains_key(uuid) || STARTING.lock().await.contains(uuid) {
		return true;
	}
	let Some(tx) = SPAWNER.get().cloned() else {
		return false;
	};

	let mut path = None;
	for _ in 0..20 {
		path = PENDING.read().await.get(uuid).cloned();
		if path.is_some() {
			break;
		}
		tokio::time::sleep(std::time::Duration::from_millis(50)).await;
	}
	let Some(path) = path else {
		return false;
	};

	{
		let mut starting = STARTING.lock().await;
		if starting.contains(uuid) || INSTANCES.lock().await.contains_key(uuid) {
			return true;
		}
		starting.insert(uuid.to_owned());
	}

	let started = std::time::Instant::now();
	match initialise_plugin(path, tx, true).await {
		Ok(()) => {
			log::info!("按需启动插件: {uuid} ({} ms)", started.elapsed().as_millis());
			true
		}
		Err(error) => {
			STARTING.lock().await.remove(uuid);
			warn!("按需启动插件失败 {uuid}: {error:#}");
			false
		}
	}
}

/// 当前 profile 用到的插件必须已在跑（willAppear 会排队到注册后再补发）。
pub async fn ensure_for_profile(profile: &crate::shared::Profile) {
	for uuid in profile_plugins(profile) {
		let _ = ensure_plugin_started(&uuid).await;
	}
}

/// 让运行中的插件集合与「所有设备当前选中页用到的插件」对齐：
/// 缺的启动，不再被任何当前页引用的停掉。
///
/// 切页后调用。插件进程只在被用到时存在，闲置页面的插件不占内存。
/// 收集当前所有设备选中页用到的插件 uuid。
async fn active_plugin_set() -> std::collections::HashSet<String> {
	let device_ids: Vec<String> = crate::shared::DEVICES.iter().map(|d| d.id.clone()).collect();
	let mut active = std::collections::HashSet::new();
	for device in device_ids {
		let profile = {
			let mut locks = crate::store::profiles::acquire_locks_mut().await;
			let Some(dev) = crate::shared::DEVICES.get(&device).map(|d| d.clone()) else {
				continue;
			};
			let Ok(selected) = locks.device_stores.get_selected_profile(&device) else {
				continue;
			};
			locks
				.profile_stores
				.get_profile_store(&dev, &selected)
				.ok()
				.map(|store| store.value.clone())
		};
		if let Some(profile) = profile {
			active.extend(profile_plugins(&profile));
		}
	}
	active
}

/// 停掉不在 `active` 里的插件进程。
async fn stop_inactive_plugins(active: &std::collections::HashSet<String>) {
	let running: Vec<String> = INSTANCES.lock().await.keys().cloned().collect();
	for uuid in running {
		if !active.contains(&uuid) {
			match deactivate_plugin(crate::ui(), &uuid).await {
				Ok(()) => log::info!("按需停用插件: {uuid}"),
				Err(error) => warn!("停用闲置插件失败 {uuid}: {error}"),
			}
		}
	}
}

/// 当前页在页组里的前/后相邻页会用到的插件 uuid。
async fn neighbor_plugin_set() -> std::collections::HashSet<String> {
	let device_ids: Vec<String> = crate::shared::DEVICES.iter().map(|d| d.id.clone()).collect();
	let mut out = std::collections::HashSet::new();
	for device in device_ids {
		let Some(dev) = crate::shared::DEVICES.get(&device).map(|d| d.clone()) else {
			continue;
		};
		let mut locks = crate::store::profiles::acquire_locks_mut().await;
		let Ok(selected) = locks.device_stores.get_selected_profile(&device) else {
			continue;
		};
		let Ok(group) = locks.device_stores.page_group(&device, &selected) else {
			continue;
		};
		let Some(pos) = group.iter().position(|p| p == &selected) else {
			continue;
		};
		let mut neighbors = Vec::new();
		if pos > 0 {
			neighbors.push(group[pos - 1].clone());
		}
		if pos + 1 < group.len() {
			neighbors.push(group[pos + 1].clone());
		}
		for name in neighbors {
			if let Ok(store) = locks.profile_stores.get_profile_store(&dev, &name) {
				out.extend(profile_plugins(&store.value));
			}
		}
	}
	out
}

/// 让运行中的插件集合与「所有设备当前选中页用到的插件」对齐。
///
/// 1. 当前页缺的插件立刻拉起；
/// 2. 不再被引用的插件不立刻杀，留宽限期（快速来回翻页时还热着）；
/// 3. 前台停留片刻后，预热相邻页会用到的插件，顺着一页页翻时下一面已就绪。
pub async fn sync_to_active_profiles() {
	let epoch = RECONCILE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
	let active = active_plugin_set().await;
	for uuid in &active {
		let _ = ensure_plugin_started(uuid).await;
	}

	tokio::spawn(async move {
		let started = std::time::Instant::now();
		loop {
			tokio::time::sleep(std::time::Duration::from_secs(1)).await;
			if RECONCILE_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != epoch {
				return;
			}
			let limit = if UI_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
				PLUGIN_IDLE_GRACE_ACTIVE
			} else {
				PLUGIN_IDLE_GRACE_HIDDEN
			};
			if started.elapsed() >= limit {
				break;
			}
		}
		let active = active_plugin_set().await;
		stop_inactive_plugins(&active).await;
	});

	if UI_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
		tokio::spawn(async move {
			tokio::time::sleep(PREWARM_DELAY).await;
			if RECONCILE_EPOCH.load(std::sync::atomic::Ordering::SeqCst) != epoch
				|| !UI_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
			{
				return;
			}
			let node_plugins = NODE_PLUGINS.read().await.clone();
			for uuid in neighbor_plugin_set().await {
				// 只预热 Node 插件：重进程冷启动慢；Rust 插件随用随起足够快。
				if node_plugins.contains(&uuid) {
					let _ = ensure_plugin_started(&uuid).await;
				}
			}
		});
	}
}

/// 让本进程的子插件释放工作集（收进托盘时调用）。私有提交不变，但
/// 物理驻留页还给系统。
#[cfg(windows)]
pub fn trim_child_working_sets() {
	use std::os::windows::io::AsRawHandle;
	use windows_sys::Win32::Foundation::HANDLE;
	use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;

	let Ok(mut instances) = INSTANCES.try_lock() else {
		return;
	};
	for instance in instances.values_mut() {
		let child = match instance {
			PluginInstance::Node(child) | PluginInstance::Native(child) | PluginInstance::Wine(child) => child,
			PluginInstance::Webview => continue,
		};
		let handle = child.as_raw_handle() as HANDLE;
		// SAFETY: handle 是存活的子进程句柄；(-1, -1) 是文档规定的「尽量修剪」写法。
		unsafe {
			SetProcessWorkingSetSizeEx(handle, usize::MAX, usize::MAX, 0);
		}
	}
}

#[cfg(not(windows))]
pub fn trim_child_working_sets() {}

/// Start the WebSocket server that plugins communicate with.
async fn init_websocket_server() {
	let listener = match TcpListener::bind(format!("127.0.0.1:{}", *PORT_BASE)).await {
		Ok(listener) => listener,
		Err(error) => {
			error!("Failed to bind plugin WebSocket server to socket: {}", error);
			return;
		}
	};

	#[cfg(windows)]
	{
		use std::os::windows::io::AsRawSocket;
		use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

		unsafe { SetHandleInformation(listener.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0) };
	}

	while let Ok((stream, _)) = listener.accept().await {
		accept_connection(stream).await;
	}
}

/// Handle incoming data from a WebSocket connection.
async fn accept_connection(stream: TcpStream) {
	let mut socket = match tokio_tungstenite::accept_async(stream).await {
		Ok(socket) => socket,
		Err(error) => {
			warn!("Failed to complete WebSocket handshake: {}", error);
			return;
		}
	};

	let Ok(register_event) = socket.next().await.unwrap() else {
		return;
	};
	match serde_json::from_str(&register_event.clone().into_text().unwrap()) {
		Ok(event) => crate::events::register_plugin(event, socket).await,
		Err(_) => {
			let _ = crate::events::inbound::process_incoming_message(Ok(register_event), "", false).await;
		}
	}
}
