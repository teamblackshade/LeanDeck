use crate::store::{NotProfile, Store};

use std::collections::HashMap;
use std::sync::LazyLock;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
use tokio::sync::RwLock;

pub type ApplicationProfiles = HashMap<String, HashMap<String, String>>;
impl NotProfile for ApplicationProfiles {}

pub static APPLICATIONS: RwLock<Vec<String>> = RwLock::const_new(Vec::new());
pub static APPLICATION_PROFILES: LazyLock<RwLock<Store<ApplicationProfiles>>> = LazyLock::new(|| RwLock::new(Store::new("applications", &crate::shared::config_dir(), HashMap::new()).unwrap()));

pub static APPLICATION_PROCESSES: LazyLock<RwLock<HashMap<String, Vec<u32>>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
pub static APPLICATION_PLUGINS: LazyLock<RwLock<HashMap<String, Vec<String>>>> = LazyLock::new(|| RwLock::new(HashMap::new()));

#[derive(Clone, serde::Serialize)]
pub struct SwitchProfileEvent {
	device: String,
	profile: String,
}

/// 读取当前前台应用名。
///
/// 旧实现直接调用 `active_win_pos_rs::get_active_window()`：它会先对前台窗口
/// 调用 `GetWindowTextW` 取标题，而 `GetWindowTextW` 对别的线程窗口会同步发送
/// `WM_GETTEXT`。前台窗口不处理消息（或正好是本进程被 `block_on` 卡住的 GUI
/// 窗口）时，这个调用会无限阻塞。它又跑在只有 2 个 worker 的 Tokio 运行时上，
/// 一个 worker 被永久占住后，任意一次阻塞就可能让整个运行时停摆、切页卡死。
///
/// 这里只做不发送窗口消息的查询（前台 HWND → PID → 进程可执行文件 → 版本信息
/// 里的 FileDescription），并放到 blocking 线程池执行，绝不让异步 worker 阻塞。
async fn foreground_app_name() -> Option<String> {
	#[cfg(windows)]
	{
		tokio::task::spawn_blocking(foreground::foreground_app_name).await.ok().flatten()
	}
	#[cfg(not(windows))]
	{
		tokio::task::spawn_blocking(|| active_win_pos_rs::get_active_window().ok().map(|window| window.app_name))
			.await
			.ok()
			.flatten()
	}
}

#[cfg(windows)]
mod foreground {
	use std::collections::HashMap;
	use std::ffi::OsStr;
	use std::os::windows::ffi::OsStrExt;
	use std::path::{Path, PathBuf};
	use std::sync::{LazyLock, Mutex};

	use windows_sys::Win32::Foundation::{CloseHandle, HWND};
	use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
	use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
	use windows_sys::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId};

	/// 可执行文件路径 → 应用名（FileDescription 或文件名干）。缓存避免每秒读盘。
	static PROCESS_NAMES: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

	fn wide(value: &OsStr) -> Vec<u16> {
		value.encode_wide().chain(std::iter::once(0)).collect()
	}

	fn file_description(path: &Path) -> Option<String> {
		let path_wide = wide(path.as_os_str());
		unsafe {
			let size = GetFileVersionInfoSizeW(path_wide.as_ptr(), std::ptr::null_mut());
			if size == 0 {
				return None;
			}
			let mut data = vec![0u8; size as usize];
			if GetFileVersionInfoW(path_wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0 {
				return None;
			}

			let translation_key: Vec<u16> = "\\VarFileInfo\\Translation".encode_utf16().chain(std::iter::once(0)).collect();
			let mut languages: *mut std::ffi::c_void = std::ptr::null_mut();
			let mut languages_len = 0u32;
			if VerQueryValueW(data.as_ptr().cast(), translation_key.as_ptr(), &mut languages, &mut languages_len) == 0 || languages.is_null() || languages_len < 4 {
				return None;
			}
			let language = *(languages as *const u16);
			let code_page = *((languages as *const u16).add(1));
			let query: Vec<u16> = format!("\\StringFileInfo\\{language:04x}{code_page:04x}\\FileDescription").encode_utf16().chain(std::iter::once(0)).collect();
			let mut description: *mut std::ffi::c_void = std::ptr::null_mut();
			let mut description_len = 0u32;
			if VerQueryValueW(data.as_ptr().cast(), query.as_ptr(), &mut description, &mut description_len) == 0 || description.is_null() || description_len == 0 {
				return None;
			}
			let slice = std::slice::from_raw_parts(description as *const u16, description_len as usize);
			let text = String::from_utf16_lossy(slice);
			let text = text.trim_matches(char::from(0)).to_owned();
			(!text.is_empty()).then_some(text)
		}
	}

	fn process_app_name(path: &Path) -> String {
		if let Ok(cache) = PROCESS_NAMES.lock()
			&& let Some(name) = cache.get(path)
		{
			return name.clone();
		}
		let name = file_description(path).unwrap_or_else(|| path.file_stem().and_then(OsStr::to_str).unwrap_or("").to_owned());
		if let Ok(mut cache) = PROCESS_NAMES.lock() {
			cache.insert(path.to_path_buf(), name.clone());
		}
		name
	}

	fn process_path(pid: u32) -> Option<PathBuf> {
		if pid == 0 {
			return None;
		}
		let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
		if handle.is_null() {
			return None;
		}
		let mut buffer = vec![0u16; 32768];
		let mut length = buffer.len() as u32;
		let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) };
		unsafe { CloseHandle(handle) };
		if ok == 0 || length == 0 {
			return None;
		}
		Some(PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize])))
	}

	fn app_name_for_process(pid: u32) -> Option<String> {
		let path = process_path(pid)?;
		if path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe")) {
			// UWP 应用的顶层窗口属于 ApplicationFrameHost.exe，真正的前台应用在它托管的子窗口里。
			let mut info: GUITHREADINFO = unsafe { std::mem::zeroed() };
			info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
			if unsafe { GetGUIThreadInfo(0, &mut info) } != 0 {
				let mut hwnd = info.hwndFocus;
				if hwnd.is_null() {
					hwnd = info.hwndActive;
				}
				if !hwnd.is_null() {
					let mut hosted_pid = 0u32;
					unsafe { GetWindowThreadProcessId(hwnd, &mut hosted_pid) };
					if hosted_pid != 0 && hosted_pid != pid
						&& let Some(hosted_path) = process_path(hosted_pid)
					{
						return Some(process_app_name(&hosted_path));
					}
				}
			}
		}
		Some(process_app_name(&path))
	}

	/// 根据顶层窗口句柄取应用名。整个过程不调用 `GetWindowText*` / `SendMessage*`，
	/// 因此目标窗口即使线程挂死也不会拖住调用方。
	pub(super) fn app_name_for_window(hwnd: HWND) -> Option<String> {
		if hwnd.is_null() {
			return None;
		}
		let mut pid = 0u32;
		unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
		app_name_for_process(pid)
	}

	pub(super) fn foreground_app_name() -> Option<String> {
		let hwnd = unsafe { GetForegroundWindow() };
		app_name_for_window(hwnd)
	}
}

pub fn init_application_watcher() {
	// 前台窗口变化 → 更新应用列表 → 触发应用联动切页。
	tokio::spawn(async move {
		let mut previous = String::new();
		let app_handle = crate::ui();
		let own_name = crate::shared::PRODUCT_NAME.to_lowercase();
		loop {
			let app_name = match foreground_app_name().await {
				Some(app_name) => {
					if !app_name.trim().is_empty() && !app_name.to_lowercase().starts_with(&own_name) {
						let mut applications = APPLICATIONS.write().await;
						if !applications.contains(&app_name) {
							applications.push(app_name.clone());
							app_handle.emit("applications", serde_json::to_value(&*applications).unwrap_or_default());
						}
					}
					app_name
				}
				None => String::new(),
			};

			if app_name != previous {
				let targets: Vec<(String, String)> = {
					let application_profiles = &APPLICATION_PROFILES.read().await.value;
					let application = application_profiles.get(&app_name);
					let default = application_profiles.get("opendeck_default");
					let mut targets = Vec::new();
					for value in crate::shared::DEVICES.iter() {
						let device = value.key();
						let Some(profile) = application.and_then(|d| d.get(device)).or_else(|| default.and_then(|d| d.get(device))) else {
							continue;
						};
						targets.push((device.clone(), profile.clone()));
					}
					targets
				};
				for (device, profile) in targets {
					let already_selected = {
						let mut stores = crate::store::profiles::DEVICE_STORES.write().await;
						stores.get_selected_profile(&device).ok().as_ref() == Some(&profile)
					};
					if !already_selected {
						app_handle.emit("switch_profile", serde_json::json!({ "device": device, "profile": profile }));
					}
				}
				previous = app_name;
			}

			tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
		}
	});

	// 监听插件声明关注的进程启动/退出，向插件发 applicationDidLaunch/Terminate。
	tokio::spawn(async move {
		let mut system = System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing().without_tasks()));

		loop {
			if !APPLICATION_PLUGINS.read().await.is_empty() {
				system = match tokio::task::spawn_blocking(move || {
					system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().without_tasks());
					system
				})
				.await
				{
					Ok(system) => system,
					Err(error) => {
						log::warn!("刷新应用进程列表失败: {error}");
						System::new_with_specifics(RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing().without_tasks()))
					}
				};

				let watched: Vec<(String, Vec<u32>)> = {
					let processes = APPLICATION_PROCESSES.read().await;
					processes.iter().map(|(application, pids)| (application.clone(), pids.clone())).collect()
				};
				for (application, pids) in watched {
					let dead: Vec<u32> = pids.into_iter().filter(|pid| system.process(Pid::from_u32(*pid)).is_none()).collect();
					if dead.is_empty() {
						continue;
					}
					{
						let mut processes = APPLICATION_PROCESSES.write().await;
						if let Some(current) = processes.get_mut(&application) {
							current.retain(|pid| !dead.contains(pid));
						}
					}
					let plugins = APPLICATION_PLUGINS.read().await.get(&application).cloned().unwrap_or_default();
					for _ in &dead {
						for plugin in &plugins {
							let _ = crate::events::outbound::applications::application_did_terminate(plugin, application.clone()).await;
						}
					}
				}

				let watched_plugins: Vec<(String, Vec<String>)> = {
					let plugins = APPLICATION_PLUGINS.read().await;
					plugins.iter().map(|(application, plugins)| (application.clone(), plugins.clone())).collect()
				};
				for (application, plugins) in watched_plugins {
					let running: Vec<u32> = system.processes_by_exact_name(application.as_ref()).map(|process| process.pid().as_u32()).collect();
					if running.is_empty() {
						continue;
					}
					let mut added = Vec::new();
					{
						let mut processes = APPLICATION_PROCESSES.write().await;
						let pids = processes.entry(application.clone()).or_default();
						for pid in running {
							if !pids.contains(&pid) {
								pids.push(pid);
								added.push(pid);
							}
						}
					}
					for _ in added {
						for plugin in &plugins {
							let _ = crate::events::outbound::applications::application_did_launch(plugin, application.clone()).await;
						}
					}
				}
			}

			tokio::time::sleep(std::time::Duration::from_millis(500)).await;
		}
	});
}

pub async fn start_monitoring(plugin: &str, applications: &Vec<String>) {
	let launch_counts: Vec<(String, usize)> = {
		let processes = APPLICATION_PROCESSES.read().await;
		applications.iter().map(|application| (application.clone(), processes.get(application).map_or(0, Vec::len))).collect()
	};

	{
		let mut application_plugins = APPLICATION_PLUGINS.write().await;
		for application in applications {
			application_plugins.entry(application.to_owned()).or_default().push(plugin.to_owned());
		}
	}

	for (application, count) in launch_counts {
		for _ in 0..count {
			let _ = crate::events::outbound::applications::application_did_launch(plugin, application.clone()).await;
		}
	}
}

pub async fn stop_monitoring(plugin: &str) {
	let mut application_plugins = APPLICATION_PLUGINS.write().await;
	for plugins in application_plugins.values_mut() {
		plugins.retain(|p| p != plugin);
	}
	application_plugins.retain(|_, p| !p.is_empty());
}

#[cfg(all(test, windows))]
mod tests {
	use super::foreground;
	use std::sync::mpsc;
	use std::time::Duration;

	use windows_sys::Win32::Foundation::HWND;
	use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
	use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};

	fn wide(value: &str) -> Vec<u16> {
		value.encode_utf16().chain(std::iter::once(0)).collect()
	}

	#[test]
	fn app_name_lookup_does_not_send_messages_to_a_hung_window() {
		let class = wide("STATIC");
		let title = wide("LeanDeck hang probe");
		let (hwnd_tx, hwnd_rx) = mpsc::channel::<usize>();
		std::thread::spawn(move || {
			let hwnd = unsafe {
				CreateWindowExW(
					0,
					class.as_ptr(),
					title.as_ptr(),
					0x8000_0000, // WS_POPUP
					0,
					0,
					16,
					16,
					std::ptr::null_mut(),
					std::ptr::null_mut(),
					unsafe { GetModuleHandleW(std::ptr::null()) },
					std::ptr::null_mut(),
				)
			};
			let _ = hwnd_tx.send(hwnd as usize);
			// 故意不处理任何窗口消息，模拟无响应的前台窗口。
			std::thread::sleep(Duration::from_secs(5));
			if !hwnd.is_null() {
				unsafe { DestroyWindow(hwnd) };
			}
		});

		let raw = hwnd_rx.recv_timeout(Duration::from_secs(2)).expect("window creation timed out");
		let hwnd = raw as HWND;
		assert!(!hwnd.is_null(), "CreateWindowExW failed: {}", std::io::Error::last_os_error());

		let (name_tx, name_rx) = mpsc::channel();
		std::thread::spawn(move || {
			let hwnd = raw as HWND;
			let _ = name_tx.send(foreground::app_name_for_window(hwnd));
		});
		let name = name_rx
			.recv_timeout(Duration::from_secs(2))
			.expect("app_name_for_window blocked on a window that does not pump messages")
			.expect("app name missing");
		assert!(!name.trim().is_empty());
	}
}
