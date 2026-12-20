use std::path::{Path, PathBuf};

use tiny_http::{Header, Response, Server};

fn mime(extension: &str) -> String {
	match extension {
		"htm" | "html" | "xhtml" => "text/html".to_owned(),
		"js" | "cjs" | "mjs" => "text/javascript".to_owned(),
		"css" => "text/css".to_owned(),
		"png" | "jpeg" | "gif" | "webp" => format!("image/{}", extension),
		"jpg" => "image/jpeg".to_owned(),
		"svg" => "image/svg+xml".to_owned(),
		_ => "application/octet-stream".to_owned(),
	}
}

/// Start a simple webserver to serve files of plugins that run in a browser environment.
pub async fn init_webserver(prefix: PathBuf) {
	let prefix = prefix.canonicalize().unwrap();
	let server = {
		let listener = std::net::TcpListener::bind(format!("127.0.0.1:{}", *super::PORT_BASE + 2)).unwrap();

		#[cfg(windows)]
		{
			use std::os::windows::io::AsRawSocket;
			use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

			unsafe { SetHandleInformation(listener.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0) };
		}

		Server::from_listener(listener, None).unwrap()
	};

	for request in server.incoming_requests() {
		let mut url = urlencoding::decode(request.url()).unwrap().into_owned();

		// 原生 GUI 的「打开插件面板」入口：生成包装页并内嵌插件 PI。
		if let Some(encoded) = url.strip_prefix("/__leandeck_pi/") {
			let context_str = encoded.split('?').next().unwrap_or(encoded);
			if let Some(html) = property_inspector_bridge_html(context_str).await {
				let mut response = Response::from_string(html);
				response.add_header(Header {
					field: "Content-Type".parse().unwrap(),
					value: "text/html; charset=utf-8".parse().unwrap(),
				});
				let _ = request.respond(response);
			} else {
				let _ = request.respond(Response::empty(404));
			}
			continue;
		}

		if url.contains('?') {
			url = url.split_once('?').unwrap().0.to_owned();
		}
		#[cfg(target_os = "windows")]
		let url = url[1..].replace('/', "\\");
		let raw_path = url
			.trim_end_matches("|opendeck_property_inspector")
			.trim_end_matches("|opendeck_property_inspector_child");
		let mut path_buf = PathBuf::from(raw_path);
		let path = if !matches!(tokio::fs::try_exists(&path_buf).await, Ok(true))
			&& path_buf.file_name().is_some_and(|name| name.eq_ignore_ascii_case("pi.html"))
		{
			// 一些 Elgato 插件的清单写 `pi.html`，实际文件是 `index.html`。
			let fallback = path_buf.with_file_name("index.html");
			if matches!(tokio::fs::try_exists(&fallback).await, Ok(true)) {
				path_buf = fallback;
			}
			path_buf.as_path()
		} else {
			path_buf.as_path()
		};

		if !matches!(tokio::fs::try_exists(path).await, Ok(true)) {
			let _ = request.respond(Response::empty(404));
			continue;
		}

		// Ensure the requested path is within the config directory to prevent unrestricted access to the filesystem.
		let developer = crate::store::get_settings().value.developer;
		if !developer && !path.canonicalize().is_ok_and(|p| p.starts_with(&prefix)) {
			let _ = request.respond(Response::empty(403));
			continue;
		}

		let access_control_allow_origin = Header {
			field: "Access-Control-Allow-Origin".parse().unwrap(),
			value: "*".parse().unwrap(),
		};

		// The Svelte frontend cannot call the connectElgatoStreamDeckSocket function on property inspector frames
		// because they are served from a different origin (this webserver on port 57118).
		// Instead, we have to inject a script onto all property inspector frames that receives a message
		// from the Svelte frontend over window.postMessage.

		// Additionally, Tauri cannot support window.open as seperate Tauri windows have seperate JavaScript contexts.
		// However, plugin property inspectors expect access to this function.
		// Instead, we have to inject a replacement window.open implementation that creates an IFrame element
		// and requests the Svelte frontend to maximise the property inspector.

		if url.ends_with("|opendeck_property_inspector") {
			let path = &url[..url.len() - 28];

			let mut content = tokio::fs::read_to_string(path).await.unwrap_or_default();
			content += r#"
				<div id="opendeck_iframe_container" style="position: absolute; z-index: 100; top: 0; left: 0; width: 100%; height: 100%; display: none;"></div>
				<script>
					const opendeck_window_open = window.open;
					const opendeck_iframe_container = document.getElementById("opendeck_iframe_container");

					window.addEventListener("message", (event) => {
						const data = event.data;
						if (data.event == "connect") {
							event.stopImmediatePropagation();
							if (typeof connectOpenActionSocket === "function") connectOpenActionSocket(...data.payload);
							else connectElgatoStreamDeckSocket(...data.payload);
						} else if (data.event == "windowClosed") {
							event.stopImmediatePropagation();
							if (opendeck_iframe_container.firstElementChild) opendeck_iframe_container.firstElementChild.remove();
							opendeck_iframe_container.style.display = "none";
						}
					});

					window.open = (url, target) => {
						if (target && !(target == "_self" || target == "_top")) {
							top.postMessage({ event: "openUrl", payload: url.startsWith("http") ? url : new URL(url, window.location.href).href }, "*");
							return;
						}
						let iframe = document.createElement("iframe");
						iframe.style.flexGrow = "1";
						iframe.onload = () => {
							iframe.contentWindow.opener = window;
							iframe.contentWindow.onbeforeunload = () => top.postMessage({ event: "windowClosed", payload: window.name }, "*");
							iframe.contentWindow.close = () => { iframe.contentWindow.onbeforeunload(); iframe.remove(); };
							iframe.contentWindow.document.body.style.overflowY = "auto";
						};
						iframe.src = url.startsWith("http") ? url : url + "|opendeck_property_inspector_child";
						if (opendeck_iframe_container.firstElementChild) opendeck_iframe_container.firstElementChild.remove();
						opendeck_iframe_container.appendChild(iframe);
						opendeck_iframe_container.style.display = "flex";
						top.postMessage({ event: "windowOpened", payload: window.name }, "*");
						return iframe.contentWindow;
					};

					const opendeck_window_fetch = window.fetch;
					let opendeck_fetch_count = 0;
					let opendeck_fetch_promises = {};
					window.addEventListener("message", (event) => {
						const data = event.data;
						if (data.event == "fetchResponse") {
							event.stopImmediatePropagation();
							const response = new Response(data.payload.response.body, data.payload.response);
							Object.defineProperty(response, "url", { value: data.payload.response.url });
							opendeck_fetch_promises[data.payload.id].resolve(response);
							delete opendeck_fetch_promises[data.payload.id];
						} else if (data.event == "fetchError") {
							event.stopImmediatePropagation();
							opendeck_fetch_promises[data.payload.id].reject(data.payload.error);
							delete opendeck_fetch_promises[data.payload.id];
						}
					});
					window.fetch = (...args) => {
						if (args.length) args[0] = new URL(args[0], window.location.href).href;
						top.postMessage({ event: "fetch", payload: { args, context: window.name, id: ++opendeck_fetch_count }}, "*");
						return new Promise((resolve, reject) => { opendeck_fetch_promises[opendeck_fetch_count] = { resolve, reject }; });
					};
				</script>
			"#;

			let mut response = Response::from_string(content);
			response.add_header(access_control_allow_origin);
			response.add_header(Header {
				field: "Content-Type".parse().unwrap(),
				value: "text/html".parse().unwrap(),
			});
			let _ = request.respond(response);
		} else if url.ends_with("|opendeck_property_inspector_child") {
			let path = &url[..url.len() - 34];

			let mut content = tokio::fs::read_to_string(path).await.unwrap_or_default();
			content = format!("<script>window.opener ??= window.parent;</script>{content}");

			let mut response = Response::from_string(content);
			response.add_header(access_control_allow_origin);
			response.add_header(Header {
				field: "Content-Type".parse().unwrap(),
				value: "text/html".parse().unwrap(),
			});
			let _ = request.respond(response);
		} else {
			let mime_type = mime(&match Path::new(&url).extension() {
				Some(extension) => extension.to_string_lossy().into_owned(),
				None => "html".to_owned(),
			});

			let content_type = Header {
				field: "Content-Type".parse().unwrap(),
				value: mime_type.parse().unwrap(),
			};

			if mime_type.starts_with("text/") || mime_type == "image/svg+xml" {
				let mut response = Response::from_string(tokio::fs::read_to_string(url).await.unwrap_or_default());
				response.add_header(access_control_allow_origin);
				response.add_header(content_type);
				let _ = request.respond(response);
			} else {
				let mut response = Response::from_file(match tokio::fs::File::open(url).await {
					Ok(file) => file.into_std().await,
					Err(_) => continue,
				});
				response.add_header(access_control_allow_origin);
				response.add_header(content_type);
				let _ = request.respond(response);
			}
		}
	}
}

/// 构造 Property Inspector 包装页：iframe 载入插件 PI HTML，再通过现有注入桥发送
/// 官方 `connect` 参数数组。浏览器标签页关闭时 WebSocket 自动断开，PI 生命周期完整。
async fn property_inspector_bridge_html(context_str: &str) -> Option<String> {
	let context: crate::shared::ActionContext = context_str.parse().ok()?;
	let (info, action_info) = crate::events::frontend::property_inspector::property_inspector_connect_payload(context.clone())
		.await
		.ok()?;
	let pi_path = {
		let locks = crate::store::profiles::acquire_locks().await;
		let instance = crate::store::profiles::get_instance(&context, &locks).await.ok()??;
		instance.action.property_inspector.clone()
	};
	if pi_path.is_empty() {
		return None;
	}
	let port = *crate::plugin::PORT_BASE;
	let register = "registerPropertyInspector";
	let payload = serde_json::json!([port, context_str, register, info, action_info]);
	let payload_json = serde_json::to_string(&payload).ok()?;
	let iframe_src = format!("/{}|opendeck_property_inspector", pi_path.replace('\\', "/").trim_start_matches('/'));
	let iframe_src_json = serde_json::to_string(&iframe_src).ok()?;
	Some(format!(
		r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8"><title>LeanDeck Property Inspector</title>
<style>html,body{{margin:0;height:100%;background:#2d2d2d;overflow:hidden}}iframe{{border:0;width:100%;height:100%;display:block}}</style>
</head><body><iframe id="pi" title="Property Inspector"></iframe>
<script>
const frame = document.getElementById('pi');
frame.src = {iframe_src_json};
frame.addEventListener('load', () => {{
  frame.contentWindow.postMessage({{ event: 'connect', payload: {payload_json} }}, '*');
}});
window.addEventListener('message', (event) => {{
  if (event.data && event.data.event === 'openUrl') window.open(event.data.payload, '_blank');
}});
</script></body></html>"#,
		iframe_src_json = iframe_src_json,
		payload_json = payload_json,
	))
}
