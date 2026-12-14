pub mod frontend;
pub mod inbound;
pub mod outbound;

use inbound::RegisterEvent;

use std::collections::HashMap;
use std::sync::LazyLock;

use futures::{SinkExt, StreamExt, stream::SplitSink};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, RwLock};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

/// 插件 socket：每个 sink 有自己的锁，避免一个慢插件阻塞其他插件。
type PluginSink = std::sync::Arc<tokio::sync::Mutex<SplitSink<WebSocketStream<TcpStream>, Message>>>;
type PluginSockets = LazyLock<Mutex<HashMap<String, PluginSink>>>;

/// Property Inspector socket：保持原来的直接持有，PI 流量低不值得拆锁。
type PiSockets = LazyLock<Mutex<HashMap<String, SplitSink<WebSocketStream<TcpStream>, Message>>>>;

static PLUGIN_SOCKETS: PluginSockets = LazyLock::new(|| Mutex::new(HashMap::new()));
static PROPERTY_INSPECTOR_SOCKETS: PiSockets = LazyLock::new(|| Mutex::new(HashMap::new()));
static PLUGIN_QUEUES: LazyLock<RwLock<HashMap<String, Vec<Message>>>> = LazyLock::new(|| RwLock::new(HashMap::new()));
static PROPERTY_INSPECTOR_QUEUES: LazyLock<RwLock<HashMap<String, Vec<Message>>>> = LazyLock::new(|| RwLock::new(HashMap::new()));

pub async fn registered_plugins() -> Vec<String> {
	PLUGIN_SOCKETS.lock().await.keys().map(|x| x.to_owned()).collect()
}

/// Register a plugin or property inspector to send and receive events with its WebSocket.
pub async fn register_plugin(event: RegisterEvent, stream: WebSocketStream<TcpStream>) {
	let (mut read, write) = stream.split();
	match event {
		RegisterEvent::RegisterPlugin { uuid } => {
			if PLUGIN_SOCKETS.lock().await.contains_key(&uuid) {
				log::error!("Plugin {} is already registered; ignoring duplicate registration", uuid);
				return;
			}
			log::debug!("插件已注册: {uuid}");
			// 投递积压的事件。
			//
			// 设备连接通常早于插件注册完成，这期间的 willAppear 全在队列里。
			// 队列必须**取出并清空**：否则同一个事件会在插件每次重连时重放
			// （上游 #540 修的正是这个）。
			let pending = PLUGIN_QUEUES.write().await.remove(&uuid);
			if let Some(queue) = pending {
				log::debug!("向 {uuid} 补发 {} 条积压事件", queue.len());
				for message in queue {
					let _ = read.feed(message).await;
				}
				let _ = read.flush().await;
			}
			PLUGIN_SOCKETS
				.lock()
				.await
				.insert(uuid.clone(), std::sync::Arc::new(tokio::sync::Mutex::new(read)));
			tokio::spawn(async move {
				let uuid = uuid;
				write.for_each(|event| inbound::process_incoming_message(event, &uuid, false)).await;
				PLUGIN_SOCKETS.lock().await.remove(&uuid);
			});
		}
		RegisterEvent::RegisterPropertyInspector { uuid } => {
			if PROPERTY_INSPECTOR_SOCKETS.lock().await.contains_key(&uuid) {
				return;
			}
			if let Some(queue) = PROPERTY_INSPECTOR_QUEUES.read().await.get(&uuid) {
				for message in queue {
					let _ = read.feed(message.clone()).await;
				}
				let _ = read.flush().await;
			}
			PROPERTY_INSPECTOR_SOCKETS.lock().await.insert(uuid.clone(), read);
			tokio::spawn(async move {
				let uuid = uuid;
				write.for_each(|event| inbound::process_incoming_message_pi(event, &uuid)).await;
				PROPERTY_INSPECTOR_SOCKETS.lock().await.remove(&uuid);
			});
		}
	};
}
