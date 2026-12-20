pub mod applications;
pub mod deep_link;
pub mod devices;
pub mod encoder;
pub mod keypad;
pub mod misc;
pub mod property_inspector;
pub mod settings;
pub mod states;
pub mod will_appear;

use futures::SinkExt;
use serde::Serialize;

#[derive(Serialize)]
struct Coordinates {
	row: u8,
	column: u8,
}

#[derive(Serialize)]
#[allow(non_snake_case)]
struct GenericInstancePayload {
	settings: serde_json::Value,
	coordinates: Coordinates,
	controller: String,
	state: u16,
	isInMultiAction: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	userDesiredState: Option<u16>,
}

impl GenericInstancePayload {
	fn new(instance: &crate::shared::ActionInstance) -> Self {
		Self::build(instance, None, instance.context.index != 0)
	}

	/// Multi Action 子动作：不翻转持久 state，用 `userDesiredState` 告诉插件要跑哪个状态。
	fn for_multi(instance: &crate::shared::ActionInstance) -> Self {
		Self::build(
			instance,
			Some(crate::multi_action::desired_state(instance)),
			true,
		)
	}

	fn build(instance: &crate::shared::ActionInstance, desired: Option<u16>, in_multi: bool) -> Self {
		let coordinates = match &instance.context.controller[..] {
			"Encoder" => Coordinates {
				row: 0,
				column: instance.context.position,
			},
			_ => {
				let columns = crate::shared::DEVICES
					.get(&instance.context.device)
					.map(|device| device.columns.max(1))
					.unwrap_or(5);
				Coordinates {
					row: instance.context.position / columns,
					column: instance.context.position % columns,
				}
			}
		};

		Self {
			settings: instance.settings.clone(),
			coordinates,
			controller: instance.context.controller.clone(),
			state: instance.current_state,
			isInMultiAction: in_multi,
			userDesiredState: desired,
		}
	}
}

async fn send_to_plugin(plugin: &str, data: &impl Serialize) -> Result<(), anyhow::Error> {
	let json = serde_json::to_string(data)?;
	let message = tokio_tungstenite::tungstenite::Message::Text(json.into());

	// 先克隆出这个插件的 socket 句柄，然后**释放全局锁**再发送。
	//
	// 每个插件的 sink 有自己的 Mutex，所以慢插件只会阻塞它自己的消息，
	// 不会拖住其他插件。之前持有全局锁跨 await，一个慢插件会把 32 个键的
	// willAppear 全堵住。
	let socket = super::PLUGIN_SOCKETS.lock().await.get(plugin).cloned();

	if let Some(socket) = socket {
		let mut guard = socket.lock().await;
		guard.send(message).await?;
		guard.flush().await?;
	} else {
		super::PLUGIN_QUEUES
			.write()
			.await
			.entry(plugin.to_owned())
			.or_default()
			.push(message);
	}

	Ok(())
}

async fn send_to_all_plugins(data: &impl Serialize) -> Result<(), anyhow::Error> {
	let mut entries = tokio::fs::read_dir(crate::shared::config_dir().join("plugins")).await?;
	while let Ok(Some(entry)) = entries.next_entry().await {
		let path = match entry.metadata().await?.is_symlink() {
			true => tokio::fs::read_link(entry.path()).await?,
			false => entry.path(),
		};
		let metadata = tokio::fs::metadata(&path).await?;
		if metadata.is_dir() {
			// 目录名带 `.sdPlugin` 后缀，但插件注册时用的是去掉后缀的 UUID。
			// 直接拿目录名当 key 会让所有广播事件进死队列。
			let dir = entry.file_name();
			let name = dir.to_str().unwrap_or_default();
			let uuid = name.strip_suffix(".sdPlugin").unwrap_or(name);
			let _ = send_to_plugin(uuid, data).await;
		}
	}
	Ok(())
}

#[allow(clippy::map_entry)]
async fn send_to_property_inspector(context: &crate::shared::ActionContext, data: &impl Serialize) -> Result<(), anyhow::Error> {
	let message = tokio_tungstenite::tungstenite::Message::Text(serde_json::to_string(data)?.into());
	let mut sockets = super::PROPERTY_INSPECTOR_SOCKETS.lock().await;

	if let Some(socket) = sockets.get_mut(&context.to_string()) {
		socket.send(message).await?;
	} else {
		let mut queues = super::PROPERTY_INSPECTOR_QUEUES.write().await;
		if queues.contains_key(&context.to_string()) {
			queues.get_mut(&context.to_string()).unwrap().push(message);
		} else {
			queues.insert(context.to_string(), vec![message]);
		}
	}

	Ok(())
}
