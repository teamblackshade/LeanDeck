use super::{GenericInstancePayload, send_to_plugin};

use crate::events::frontend::instances::{key_moved, update_state};
use crate::multi_action::{self, ContainerKind};
use crate::shared::{ActionContext, ActionInstance, ChildDelay, Context};
use crate::store::profiles::{acquire_locks_mut, get_slot_mut, mark_profile_stale, save_profile_now};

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
	// 文件夹里的任何按键活动都会推迟 Auto Exit 倒计时。
	crate::folder_nav::note_activity(device);
	KEY_DOWN_TARGETS.insert((device.to_owned(), key), (context.clone(), std::time::Instant::now()));

	let Some(instance) = get_slot_mut(&context, &mut locks).await? else { return Ok(()) };
	if let Some(kind) = multi_action::container_kind(&instance.action.uuid) {
		match kind {
			ContainerKind::LegacyToggle => {
				let children = instance.children.clone().unwrap_or_default();
				if let Some(child) = children.get(instance.current_state as usize) {
					if !crate::builtin_actions::handles(&child.action.uuid) {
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
					}
				}
			}
			// 官方顺序 / 双序列切换 / 随机动作：异步执行，不阻塞按键松开事件。
			// 子动作的持久 state 绝不在这里翻转，状态由 userDesiredState 指定。
			ContainerKind::Sequential | ContainerKind::Switch | ContainerKind::Random => {
				let parent = instance.clone();
				drop(locks);
				tokio::spawn(async move {
					run_container(parent, kind).await;
				});
				return Ok(());
			}
		}
	} else {
		// 内置动作（Elgato 编译进 exe 的那些）由 core 直接执行，
		// 不经过 WebSocket。这样迁移过来的 profile 立刻可用。
		if crate::builtin_actions::handles(&instance.action.uuid) {
			// 「打开应用」要区分短按/长按：短按启动，长按退出。
			// 「返回上级」也要区分：短按回上级，长按直接回根页。
			// 所以按下时不做事，等 `key_up` 拿到按住时长再决定。
			if crate::builtin_actions::is_open_app(&instance.action.uuid)
				|| instance.action.uuid == "com.elgato.streamdeck.profile.backtoparent"
			{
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

	// 官方 Exit：短按回上级，长按直接回最外层根页。
	if instance.action.uuid == "com.elgato.streamdeck.profile.backtoparent" {
		drop(locks);
		let result = if held >= crate::app_window::LONG_PRESS {
			crate::events::frontend::profiles::back_to_root_profile(device.to_owned()).await
		} else {
			crate::events::frontend::profiles::back_to_parent_profile(device.to_owned()).await
		};
		if let Err(error) = result {
			log::warn!("返回上级失败: {error}");
		}
		return Ok(());
	}

	// 「打开应用」：短按启动（已运行则不抢前台），长按退出。
	if crate::builtin_actions::is_open_app(&instance.action.uuid) {
		let clone = instance.clone();
		drop(locks);

		let long = held >= crate::app_window::LONG_PRESS;
		// 必须立即返回：应用启动/窗口聚焦可能阻塞几百毫秒到几秒，若在设备
		// 读取循环里同步等待，期间硬件按任何键都不会有反应。
		crate::builtin_actions::dispatch_open_app_press(clone, long);

		return Ok(());
	}

	if let Some(kind) = multi_action::container_kind(&instance.action.uuid) {
		match kind {
			ContainerKind::LegacyToggle => {
				let index = instance.current_state as usize;
				let children = instance.children.clone().unwrap_or_default();
				if children.is_empty() {
					return Ok(());
				}
				let child = children[index.min(children.len() - 1)].clone();
				if crate::builtin_actions::handles(&child.action.uuid) {
					match crate::builtin_actions::execute(&child).await {
						Ok(true) => {}
						Ok(false) => log::warn!("切换动作里的内置动作未实现: {}", child.action.uuid),
						Err(error) => log::warn!("切换动作里的内置动作失败 {}: {error}", child.action.uuid),
					}
				} else {
					send_to_plugin(
						&child.action.plugin,
						&KeyEvent {
							event: "keyUp",
							action: child.action.uuid.clone(),
							context: child.context.clone(),
							device: child.context.device.clone(),
							payload: GenericInstancePayload::new(&child),
						},
					)
					.await?;
				}
				instance.current_state = ((index + 1) % children.len()) as u16;
				// 切换后键面要换成新的子动作，否则硬件一直显示旧图标。
				let parent = instance.clone();
				let _ = update_state(crate::ui(), parent.context.clone(), &mut locks).await;
				let _ = save_profile_now(device, &mut locks).await;
				drop(locks);
				crate::renderer::render_key(&parent).await;
				return Ok(());
			}
			// 官方多动作家族在 keyDown 时已经异步启动，keyUp 不重复执行。
			ContainerKind::Sequential | ContainerKind::Switch | ContainerKind::Random => {
				return Ok(());
			}
		}
	}

	// 内置动作没有插件进程：key_down 已经执行完，这里不能再往插件队列里
	// 排一条永远发不出去的 keyUp（每按一次就积压一条消息）。
	if crate::builtin_actions::handles(&instance.action.uuid) {
		let _ = update_state(crate::ui(), instance.context.clone(), &mut locks).await;
		mark_profile_stale(device, &mut locks).await?;
		return Ok(());
	}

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

	let _ = update_state(crate::ui(), instance.context.clone(), &mut locks).await;
	mark_profile_stale(device, &mut locks).await?;

	Ok(())
}

/// 执行一个 Multi Action 家族容器。
///
/// 子动作只执行自己的步骤；`OverrideState` 以 `userDesiredState` 传给插件，
/// 子动作的 `current_state` 保持不变。Switch 在执行完当前序列后切换父动作槽位。
async fn run_container(parent: ActionInstance, kind: ContainerKind) {
	let random_pick = std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map(|duration| duration.subsec_nanos() as usize)
		.unwrap_or(0);
	let plan = multi_action::plan_for(&parent, random_pick);
	let children = parent.children.clone().unwrap_or_default();

	for index in plan {
		let Some(child) = children.get(index) else { continue };
		let delay = multi_action::child_delay(&parent, index);
		run_container_child(child, delay).await;
	}

	if kind == ContainerKind::Switch {
		let context = parent.context.clone();
		let slot_context = Context::from(&context);
		let mut locks = acquire_locks_mut().await;
		if let Ok(Some(slot)) = get_slot_mut(&slot_context, &mut locks).await
			&& slot.context == context
		{
			slot.current_state = if slot.current_state == 0 { 1 } else { 0 };
			let updated = slot.clone();
			let _ = update_state(crate::ui(), context.clone(), &mut locks).await;
			let _ = save_profile_now(&context.device, &mut locks).await;
			drop(locks);
			crate::renderer::render_key(&updated).await;
		}
	}
}

async fn run_container_child(child: &ActionInstance, delay: ChildDelay) {
	if crate::builtin_actions::handles(&child.action.uuid) {
		if crate::builtin_actions::is_open_app(&child.action.uuid) {
			if let Err(error) = crate::builtin_actions::open_app_press(child, false) {
				log::warn!("宏里的打开应用失败 {}: {error}", child.action.uuid);
			}
		} else {
			match crate::builtin_actions::execute(child).await {
				Ok(true) => {}
				Ok(false) => log::warn!("宏里的内置动作未实现: {}", child.action.uuid),
				Err(error) => log::warn!("宏里的内置动作失败 {}: {error}", child.action.uuid),
			}
		}
		tokio::time::sleep(Duration::from_millis(delay.next_ms.max(1))).await;
		return;
	}

	let _ = send_to_plugin(
		&child.action.plugin,
		&KeyEvent {
			event: "keyDown",
			action: child.action.uuid.clone(),
			context: child.context.clone(),
			device: child.context.device.clone(),
			payload: GenericInstancePayload::for_multi(child),
		},
	)
	.await;
	// Virtual Key Press：虚拟按下保持时长。
	tokio::time::sleep(Duration::from_millis(delay.press_ms.max(1))).await;
	let _ = send_to_plugin(
		&child.action.plugin,
		&KeyEvent {
			event: "keyUp",
			action: child.action.uuid.clone(),
			context: child.context.clone(),
			device: child.context.device.clone(),
			payload: GenericInstancePayload::for_multi(child),
		},
	)
	.await;
	// Next Action：到下一个子动作之前的间隔。
	tokio::time::sleep(Duration::from_millis(delay.next_ms.max(1))).await;
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::shared::{Action, ActionState};

	fn child(override_state: Option<u16>) -> ActionInstance {
		ActionInstance {
			action: Action {
				name: "Mute".to_owned(),
				uuid: "com.test.mute".to_owned(),
				plugin: "com.test".to_owned(),
				tooltip: String::new(),
				icon: String::new(),
				disable_automatic_states: false,
				visible_in_action_list: true,
				supported_in_multi_actions: true,
				property_inspector: String::new(),
				controllers: vec!["Keypad".to_owned()],
				encoder: None,
				states: vec![ActionState::default(), ActionState::default()],
			},
			context: ActionContext {
				device: "sd-test".to_owned(),
				profile: "p".to_owned(),
				controller: "Keypad".to_owned(),
				position: 0,
				index: 1,
			},
			states: vec![ActionState::default(), ActionState::default()],
			current_state: 1,
			settings: serde_json::json!({ "x": 1 }),
			children: None,
			override_state,
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
		}
	}

	#[test]
	fn multi_payload_sends_desired_state_without_changing_child_state() {
		let mut c = child(Some(1));
		let before = c.current_state;
		let payload = serde_json::to_value(GenericInstancePayload::for_multi(&c)).unwrap();
		assert_eq!(payload["userDesiredState"], 1);
		assert_eq!(payload["isInMultiAction"], true);
		assert_eq!(payload["state"], before, "actual state stays untouched");
		assert_eq!(c.current_state, before, "building the event must not mutate the child");

		c.override_state = None;
		let payload = serde_json::to_value(GenericInstancePayload::for_multi(&c)).unwrap();
		assert_eq!(payload["userDesiredState"], 0, "omitted OverrideState runs state 0");
		assert_eq!(payload["state"], 1, "child may still be in state 1 internally");
	}

	#[test]
	fn normal_payload_omits_desired_state() {
		let payload = serde_json::to_value(GenericInstancePayload::new(&child(None))).unwrap();
		assert!(payload.get("userDesiredState").is_none());
		assert_eq!(payload["isInMultiAction"], true, "context index 1 marks a legacy child slot");
	}
}
