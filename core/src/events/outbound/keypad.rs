use super::{GenericInstancePayload, send_to_plugin};

use crate::events::frontend::instances::{key_moved, update_state};
use crate::shared::{ActionContext, Context};
use crate::store::profiles::{acquire_locks_mut, get_slot_mut, mark_profile_stale};

use std::sync::LazyLock;
use std::time::Duration;

use dashmap::DashMap;
use serde::Serialize;

static KEY_DOWN_TARGETS: LazyLock<DashMap<(String, u8), (Context, std::time::Instant)>> = LazyLock::new(DashMap::new);

#[derive(Serialize)]
struct KeyEvent {
	event: &'static str,
	action: String,
	context: ActionContext,
	device: String,
	payload: GenericInstancePayload,
}

pub async fn key_down(device: &str, key: u8) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;
	let selected_profile = locks.device_stores.get_selected_profile(device)?;
	let context = Context {
		device: device.to_owned(),
		profile: selected_profile.to_owned(),
		controller: "Keypad".to_owned(),
		position: key,
	};

	let _ = key_moved(crate::ui(), context.clone(), true).await;
	KEY_DOWN_TARGETS.insert((device.to_owned(), key), (context.clone(), std::time::Instant::now()));

	let Some(instance) = get_slot_mut(&context, &mut locks).await? else { return Ok(()) };
	if instance.action.uuid == "opendeck.multiaction" {
		let children = instance.children.clone().unwrap_or_default();
		let delays: Vec<u64> = instance
			.settings
			.get("delays")
			.and_then(|v| v.as_array())
			.map(|arr| arr.iter().filter_map(|v| v.as_u64()).collect())
			.unwrap_or_default();

		drop(locks);

		for (i, child) in children.iter().enumerate() {
			// 内置动作（hotkey / text / openapp / 翻页…）没有插件进程，
			// 直接由 core 执行；否则事件会永远排在队列里，宏按键看起来没反应。
			if crate::builtin_actions::handles(&child.action.uuid) {
				if !crate::builtin_actions::is_open_app(&child.action.uuid) {
					let clone = child.clone();
					match crate::builtin_actions::execute(&clone).await {
						Ok(true) => {}
						Ok(false) => log::warn!("宏里的内置动作未实现: {}", clone.action.uuid),
						Err(error) => log::warn!("宏里的内置动作失败 {}: {error}", clone.action.uuid),
					}
				}
				let delay = delays.get(i).copied().unwrap_or(100);
				if delay > 0 {
					tokio::time::sleep(Duration::from_millis(delay)).await;
				}
				continue;
			}

			send_to_plugin(
				&child.action.plugin,
				&KeyEvent {
					event: "keyDown",
					action: child.action.uuid.clone(),
					context: child.context.clone(),
					device: child.context.device.clone(),
					payload: GenericInstancePayload::new(child),
				},
			)
			.await?;

			tokio::time::sleep(Duration::from_millis(100)).await;

			send_to_plugin(
				&child.action.plugin,
				&KeyEvent {
					event: "keyUp",
					action: child.action.uuid.clone(),
					context: child.context.clone(),
					device: child.context.device.clone(),
					payload: GenericInstancePayload::new(child),
				},
			)
			.await?;

			let delay = delays.get(i).copied().unwrap_or(100);
			if delay > 0 {
				tokio::time::sleep(Duration::from_millis(delay)).await;
			}
		}

		let mut locks = acquire_locks_mut().await;

		if let Some(instance) = get_slot_mut(&context, &mut locks).await?
			&& let Some(children) = &mut instance.children
		{
			for child in &mut *children {
				if child.states.len() == 2 && !child.action.disable_automatic_states {
					child.current_state = (child.current_state + 1) % (child.states.len() as u16);
				}
			}

			for child in children.iter().map(|x| x.context.clone()).collect::<Vec<_>>() {
				let _ = update_state(crate::ui(), child, &mut locks).await;
			}
		}

		mark_profile_stale(device, &mut locks).await?;
		// 多动作执行后子动作状态可能改变，父键面要跟着重绘。
		if let Some(parent) = get_slot_mut(&context, &mut locks).await? {
			let parent = parent.clone();
			drop(locks);
			crate::renderer::render_key(&parent).await;
			return Ok(());
		}
	} else if instance.action.uuid == "opendeck.toggleaction" {
		let children = instance.children.as_ref().unwrap();
		if children.is_empty() {
			return Ok(());
		}
		let child = &children[instance.current_state as usize];
		send_to_plugin(
			&child.action.plugin,
			&KeyEvent {
				event: "keyDown",
				action: child.action.uuid.clone(),
				context: child.context.clone(),
				device: child.context.device.clone(),
				payload: GenericInstancePayload::new(child),
			},
		)
		.await?;
	} else {
		// 内置动作（Elgato 编译进 exe 的那些）由 core 直接执行，
		// 不经过 WebSocket。这样迁移过来的 profile 立刻可用。
		if crate::builtin_actions::handles(&instance.action.uuid) {
			// 「打开应用」要区分短按/长按：短按启动或切前台，长按退出。
			// 所以按下时不做事，等 `key_up` 拿到按住时长再决定。
			if crate::builtin_actions::is_open_app(&instance.action.uuid) {
				drop(locks);
				return Ok(());
			}

			let clone = instance.clone();
			drop(locks);
			match crate::builtin_actions::execute(&clone).await {
				Ok(true) => return Ok(()),
				Ok(false) => {
					// 不支持的内置动作：落回通用路径（会被排队到不存在的插件）
					log::warn!("未实现的内置动作: {}", clone.action.uuid);
					return Ok(());
				}
				Err(error) => {
					log::warn!("内置动作 {} 执行失败: {error}", clone.action.uuid);
					return Ok(());
				}
			}
		}

		send_to_plugin(
			&instance.action.plugin,
			&KeyEvent {
				event: "keyDown",
				action: instance.action.uuid.clone(),
				context: instance.context.clone(),
				device: instance.context.device.clone(),
				payload: GenericInstancePayload::new(instance),
			},
		)
		.await?;
	}

	Ok(())
}

pub async fn key_up(device: &str, key: u8) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;
	let selected_profile = locks.device_stores.get_selected_profile(device)?;
	let context = Context {
		device: device.to_owned(),
		profile: selected_profile.to_owned(),
		controller: "Keypad".to_owned(),
		position: key,
	};

	let _ = key_moved(crate::ui(), context.clone(), false).await;
	let Some((_, (expected_context, pressed_at))) = KEY_DOWN_TARGETS.remove(&(device.to_owned(), key)) else {
		return Ok(());
	};
	if context != expected_context {
		return Ok(());
	}

	let held = pressed_at.elapsed();

	let slot = get_slot_mut(&context, &mut locks).await?;
	let Some(instance) = slot else { return Ok(()) };

	// 「打开应用」：短按启动或切前台，长按退出。
	if crate::builtin_actions::is_open_app(&instance.action.uuid) {
		let clone = instance.clone();
		drop(locks);

		let long = held >= crate::app_window::LONG_PRESS;
		match crate::builtin_actions::open_app_press(&clone, long) {
			Ok(()) => {}
			Err(error) => log::warn!("打开应用失败: {error}"),
		}

		return Ok(());
	}

	if instance.action.uuid == "opendeck.toggleaction" {
		let index = instance.current_state as usize;
		let children = instance.children.as_ref().unwrap();
		if children.is_empty() {
			return Ok(());
		}
		let child = &children[index];
		if crate::builtin_actions::handles(&child.action.uuid) {
			let clone = child.clone();
			match crate::builtin_actions::execute(&clone).await {
				Ok(true) => {}
				Ok(false) => log::warn!("切换动作里的内置动作未实现: {}", clone.action.uuid),
				Err(error) => log::warn!("切换动作里的内置动作失败 {}: {error}", clone.action.uuid),
			}
		} else {
			send_to_plugin(
				&child.action.plugin,
				&KeyEvent {
					event: "keyUp",
					action: child.action.uuid.clone(),
					context: child.context.clone(),
					device: child.context.device.clone(),
					payload: GenericInstancePayload::new(child),
				},
			)
			.await?;
		}
		instance.current_state = ((index + 1) % instance.children.as_ref().unwrap().len()) as u16;
		// 切换后键面要换成新的子动作，否则硬件一直显示旧图标。
		let parent = instance.clone();
		let _ = update_state(crate::ui(), parent.context.clone(), &mut locks).await;
		drop(locks);
		crate::renderer::render_key(&parent).await;
		return Ok(());
	} else if instance.action.uuid != "opendeck.multiaction" {
		if instance.states.len() == 2 && !instance.action.disable_automatic_states {
			instance.current_state = (instance.current_state + 1) % (instance.states.len() as u16);
		}
		send_to_plugin(
			&instance.action.plugin,
			&KeyEvent {
				event: "keyUp",
				action: instance.action.uuid.clone(),
				context: instance.context.clone(),
				device: instance.context.device.clone(),
				payload: GenericInstancePayload::new(instance),
			},
		)
		.await?;
	};

	let _ = update_state(crate::ui(), instance.context.clone(), &mut locks).await;
	mark_profile_stale(device, &mut locks).await?;

	Ok(())
}
