use super::Error;

use crate::shared::{Action, ActionContext, ActionInstance, ActionState, Context, config_dir};
use crate::store::profiles::{LocksMut, acquire_locks, acquire_locks_mut, get_instance_mut, get_slot, get_slot_mut, mark_profile_stale, save_profile_now};
use tokio::fs::remove_dir_all;
pub async fn create_instance(app: &dyn crate::UiSink, mut action: Action, context: Context) -> Result<Option<ActionInstance>, Error> {
	if !action.controllers.contains(&context.controller) {
		return Ok(None);
	}

	if context.controller == "Encoder" {
		let _ = crate::shared::initialise_encoder_layout(&mut action, None);
	}

	let mut locks = acquire_locks_mut().await;
	let slot = get_slot_mut(&context, &mut locks).await?;

	if let Some(parent) = slot {
		let Some(_) = &parent.children else { return Ok(None) };
		// 官方限制：容器不能嵌套；非 legacy Toggle 还要求动作声明 SupportedInMultiActions。
		if crate::multi_action::is_container(&action.uuid)
			|| (parent.action.uuid != crate::shared::TOGGLE_ACTION_UUID && !action.supported_in_multi_actions)
		{
			return Ok(None);
		}
		let sequence = match crate::multi_action::container_kind(&parent.action.uuid) {
			Some(crate::multi_action::ContainerKind::Switch) => (parent.current_state % 2) as u8,
			_ => 0,
		};
		let children = parent.children.as_mut().unwrap();
		let index = (children.len() + 1) as u16;

		let instance = ActionInstance {
			action: action.clone(),
			context: ActionContext::from_context(context.clone(), index),
			states: action.states.clone(),
			current_state: 0,
			settings: serde_json::Value::Object(serde_json::Map::new()),
			children: None,
			override_state: None,
			multi_action_delays: None,
			sequence,
			auto_exit: None,
		};
		children.push(instance.clone());

		if parent.action.uuid == crate::shared::TOGGLE_ACTION_UUID && parent.states.len() < children.len() {
			parent.states.push(crate::shared::ActionState {
				image: "opendeck/toggle-action.png".to_owned(),
				..Default::default()
			});
			let _ = update_state(app, parent.context.clone(), &mut locks).await;
		}

		save_profile_now(&context.device, &mut locks).await?;
		drop(locks);
		// 子动作不占键面；内置子动作只由父动作执行，不在这里重绘父键。
		if !rendered_by_host(&instance.action.uuid) {
			let _ = crate::events::outbound::will_appear::will_appear(&instance).await;
		}

		let locks = acquire_locks().await;
		let slot = get_slot(&context, &locks).await?.clone();
		Ok(slot)
	} else {
		let instance = ActionInstance {
			action: action.clone(),
			context: ActionContext::from_context(context.clone(), 0),
			states: action.states.clone(),
			current_state: 0,
			settings: serde_json::Value::Object(serde_json::Map::new()),
			children: {
				if crate::multi_action::is_container(&action.uuid) {
					Some(vec![])
				} else {
					None
				}
			},
			override_state: None,
			multi_action_delays: None,
			sequence: 0,
			auto_exit: None,
		};

		*slot = Some(instance.clone());
		let slot = slot.clone();

		save_profile_now(&context.device, &mut locks).await?;
		drop(locks);
		if rendered_by_host(&instance.action.uuid) {
			crate::renderer::render_key(&instance).await;
		} else {
			let _ = crate::events::outbound::will_appear::will_appear(&instance).await;
		}

		Ok(slot)
	}
}

fn instance_images_dir(context: &ActionContext) -> std::path::PathBuf {
	config_dir()
		.join("images")
		.join(&context.device)
		.join(&context.profile)
		.join(format!("{}.{}.{}", context.controller, context.position, context.index))
}
pub async fn move_instance(source: Context, destination: Context, retain: bool) -> Result<Option<ActionInstance>, Error> {
	if source.controller != destination.controller {
		return Ok(None);
	}

	{
		let locks = crate::store::profiles::acquire_locks().await;
		let dst = crate::store::profiles::get_slot(&destination, &locks).await?;
		if dst.is_some() {
			return Ok(None);
		}
	}

	let mut locks = acquire_locks_mut().await;
	let src = get_slot_mut(&source, &mut locks).await?;

	let Some(mut new) = src.clone() else {
		return Ok(None);
	};
	new.context = ActionContext::from_context(destination.clone(), 0);
	if let Some(children) = &mut new.children {
		for (index, instance) in children.iter_mut().enumerate() {
			instance.context = ActionContext::from_context(destination.clone(), index as u16 + 1);
			for (i, state) in instance.states.iter_mut().enumerate() {
				if !instance.action.states[i].image.is_empty() {
					state.image = instance.action.states[i].image.clone();
				} else {
					state.image = instance.action.icon.clone();
				}
			}
		}
	}

	let old_dir = instance_images_dir(&src.as_ref().unwrap().context);
	let new_dir = instance_images_dir(&new.context);
	let _ = tokio::fs::create_dir_all(&new_dir).await;
	if let Ok(files) = old_dir.read_dir() {
		for file in files.flatten() {
			let _ = tokio::fs::copy(file.path(), new_dir.join(file.file_name())).await;
		}
	}
	for state in new.states.iter_mut() {
		let path = std::path::Path::new(&state.image);
		if path.starts_with(&old_dir) {
			state.image = new_dir.join(path.strip_prefix(&old_dir).unwrap()).to_string_lossy().into_owned();
		}

		if let Some(image_override) = state.image_override.as_mut() {
			let override_path = std::path::Path::new(image_override);
			if override_path.starts_with(&old_dir) {
				*image_override = new_dir.join(override_path.strip_prefix(&old_dir).unwrap()).to_string_lossy().into_owned();
			}
		}
	}

	let dst = get_slot_mut(&destination, &mut locks).await?;
	*dst = Some(new.clone());

	if !retain {
		let src = get_slot_mut(&source, &mut locks).await?;
		if let Some(old) = src {
			let _ = crate::events::outbound::will_appear::will_disappear(old, true).await;
			let _ = remove_dir_all(instance_images_dir(&old.context)).await;
		}
		*src = None;
	}

	if !rendered_by_host(&new.action.uuid) {
		let _ = crate::events::outbound::will_appear::will_appear(&new).await;
	}

	save_profile_now(&destination.device, &mut locks).await?;
	drop(locks);
	if rendered_by_host(&new.action.uuid) {
		crate::renderer::render_key(&new).await;
	}

	Ok(Some(new))
}
pub async fn remove_instance(context: ActionContext) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let slot = get_slot_mut(&(&context).into(), &mut locks).await?;
	let Some(instance) = slot else {
		return Ok(());
	};

	if instance.context == context {
		let _ = crate::events::outbound::will_appear::will_disappear(instance, true).await;
		if let Some(children) = &instance.children {
			for child in children {
				let _ = crate::events::outbound::will_appear::will_disappear(child, true).await;
				let _ = remove_dir_all(instance_images_dir(&child.context)).await;
			}
		}
		let _ = remove_dir_all(instance_images_dir(&instance.context)).await;
		*slot = None;
	} else {
		let Some(children) = instance.children.as_mut() else {
			return Ok(());
		};
		for (index, child) in children.iter().enumerate() {
			if child.context == context {
				let _ = crate::events::outbound::will_appear::will_disappear(child, true).await;
				let _ = remove_dir_all(instance_images_dir(&child.context)).await;
				children.remove(index);

				// 双延迟与子动作一一对应，删子动作时同步删掉对应延迟。
				if let Some(delays) = instance.multi_action_delays.as_mut()
					&& index < delays.len()
				{
					delays.remove(index);
					if delays.is_empty() {
						instance.multi_action_delays = None;
					}
				}

				if instance.action.uuid == "opendeck.multiaction"
					&& let Some(settings) = instance.settings.as_object_mut()
					&& let Some(delays) = settings.get_mut("delays").and_then(|v| v.as_array_mut())
				{
					if index == 0 {
						if !delays.is_empty() {
							delays.remove(0);
						}
					} else if index - 1 < delays.len() {
						delays.remove(index - 1);
					}
				}

				break;
			}
		}
		if instance.action.uuid == crate::shared::TOGGLE_ACTION_UUID {
			if instance.current_state as usize >= children.len() {
				instance.current_state = if children.is_empty() { 0 } else { children.len() as u16 - 1 };
			}
			if !children.is_empty() {
				instance.states.pop();
				let _ = update_state(crate::ui(), instance.context.clone(), &mut locks).await;
			}
		}
	}

	save_profile_now(&context.device, &mut locks).await?;
	drop(locks);

	// 删除/清空后立刻重绘当前 profile，否则设备上还会留着旧图，
	// 直到切页或其他事件碰巧刷新。
	crate::renderer::render_profile(&context.device).await.ok();

	Ok(())
}

/// 调整多动作 / 切换动作里子动作的顺序（官方可以拖动重排）。
pub async fn move_child(parent_context: ActionContext, from: usize, to: usize) -> Result<serde_json::Value, Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(parent) = get_instance_mut(&parent_context, &mut locks).await? else {
		return Err(Error::new(format!("action instance {parent_context} not found")));
	};
	let Some(children) = parent.children.as_mut() else {
		return Err(Error::new("这个动作没有子动作".to_owned()));
	};
	if from >= children.len() || to >= children.len() || from == to {
		return Ok(parent.settings.clone());
	}

	// 子动作的 index 决定它在父动作里的位置，重排后必须重编号，
	// 否则 remove_instance / keyDown 会按旧位置找错。
	let child = children.remove(from);
	children.insert(to, child);
	renumber_children(children);

	// delays[i] 跟着子动作一起移动（新双延迟与旧 settings.delays 都处理）。
	if let Some(delays) = parent.multi_action_delays.as_mut()
		&& from < delays.len()
		&& to < delays.len()
	{
		let delay = delays.remove(from);
		delays.insert(to, delay);
	}
	if parent.action.uuid == "opendeck.multiaction"
		&& let Some(delays) = parent
			.settings
			.as_object_mut()
			.and_then(|map| map.get_mut("delays"))
			.and_then(|v| v.as_array_mut())
		&& from < delays.len()
		&& to < delays.len()
	{
		let delay = delays.remove(from);
		delays.insert(to, delay);
	}

	let settings = parent.settings.clone();
	save_profile_now(&parent_context.device, &mut locks).await?;
	Ok(settings)
}

/// 重排后让子动作 index 保持 1..=len，`remove_instance` 才能按位置找到。
fn renumber_children(children: &mut [crate::shared::ActionInstance]) {
	for (index, child) in children.iter_mut().enumerate() {
		child.context.index = index as u16 + 1;
	}
}

/// 纯函数版子动作重排，便于单测。
#[cfg(test)]
fn reorder_children(children: &mut Vec<(String, u16)>, from: usize, to: usize) -> Vec<String> {
	if from >= children.len() || to >= children.len() || from == to {
		return children.iter().map(|(name, _)| name.clone()).collect();
	}
	let child = children.remove(from);
	children.insert(to, child);
	for (index, (_, child_index)) in children.iter_mut().enumerate() {
		*child_index = index as u16 + 1;
	}
	children.iter().map(|(name, _)| name.clone()).collect()
}

#[derive(Clone, serde::Serialize)]
struct UpdateStateEvent {
	context: ActionContext,
	contents: Option<ActionInstance>,
}

pub async fn update_state(_app: &dyn crate::UiSink, context: ActionContext, locks: &mut LocksMut<'_>) -> Result<(), anyhow::Error> {
	crate::ui().emit(
		"update_state",
		serde_json::to_value(&UpdateStateEvent {
			contents: get_instance_mut(&context, locks).await?.cloned(),
			context,
		})
		.unwrap_or(serde_json::Value::Null),
	);
	Ok(())
}
pub async fn set_state(context: ActionContext, index: u16, state: ActionState) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let reference = get_instance_mut(&context, &mut locks).await?.unwrap();
	reference.states[index as usize] = state;
	let clone = reference.clone();
	let target = render_target_for(&clone, &mut locks).await;
	save_profile_now(&context.device, &mut locks).await?;
	drop(locks);
	crate::events::outbound::states::title_parameters_did_change(&clone, index).await?;
	if let Some(target) = target {
		crate::renderer::render_key(&target).await;
	}
	Ok(())
}

/// 子动作改设置/外观时不能直接把子动作画到父键上；目标应是父容器。
async fn render_target_for(instance: &ActionInstance, locks: &mut LocksMut<'_>) -> Option<ActionInstance> {
	if instance.context.index == 0 {
		Some(instance.clone())
	} else {
		let parent_context = ActionContext {
			index: 0,
			..instance.context.clone()
		};
		get_instance_mut(&parent_context, locks).await.ok().flatten().cloned()
	}
}
/// 旧单值延迟 API 兼容：只更新 Next Action，Virtual Key Press 保持 100ms。
pub async fn set_child_delay(parent_context: ActionContext, index: usize, delay_ms: u64) -> Result<serde_json::Value, Error> {
	set_child_delays(
		parent_context,
		index,
		crate::shared::ChildDelay {
			press_ms: 100,
			next_ms: delay_ms.max(1),
		},
	)
	.await
}

/// 写官方双延迟：`press_ms`=Virtual Key Press，`next_ms`=Next Action。
pub async fn set_child_delays(parent_context: ActionContext, index: usize, delay: crate::shared::ChildDelay) -> Result<serde_json::Value, Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(parent) = get_instance_mut(&parent_context, &mut locks).await? else {
		return Ok(serde_json::Value::Null);
	};
	let child_count = parent.children.as_ref().map_or(index + 1, Vec::len).max(index + 1);
	let delays = parent.multi_action_delays.get_or_insert_with(|| vec![crate::shared::ChildDelay::default(); child_count]);
	if delays.len() < child_count {
		delays.resize(child_count, crate::shared::ChildDelay::default());
	}
	delays[index] = crate::shared::ChildDelay {
		press_ms: delay.press_ms.clamp(1, 600_000),
		next_ms: delay.next_ms.clamp(1, 600_000),
	};
	let parent_settings = parent.settings.clone();
	save_profile_now(&parent_context.device, &mut locks).await?;
	Ok(parent_settings)
}

/// 设置 Multi Action 子动作的覆盖状态。`None` 表示省略（官方等同 state 0）。
pub async fn set_child_override_state(child_context: ActionContext, override_state: Option<u16>) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(child) = get_instance_mut(&child_context, &mut locks).await? else {
		return Err(Error::new(format!("action instance {child_context} not found")));
	};
	let max = child.states.len().saturating_sub(1).min(1) as u16;
	child.override_state = override_state.map(|state| state.min(max));
	let device = child_context.device.clone();
	save_profile_now(&device, &mut locks).await?;
	Ok(())
}
pub async fn update_image(context: Context, image: Option<String>) {
	if Some(&context.profile) != crate::store::profiles::DEVICE_STORES.write().await.get_selected_profile(&context.device).ok().as_ref() {
		return;
	}

	if let Err(error) = crate::events::outbound::devices::update_image(context, image).await {
		log::warn!("Failed to update device image: {}", error);
	}
}
pub async fn trigger_virtual_press(context: Context) -> Result<(), Error> {
	let event = || crate::events::inbound::PayloadEvent {
		payload: crate::events::inbound::devices::PressPayload {
			device: context.device.clone(),
			position: context.position,
		},
	};
	match context.controller.as_str() {
		"Keypad" => {
			crate::events::inbound::devices::key_down(event()).await?;
			tokio::time::sleep(std::time::Duration::from_millis(100)).await;
			crate::events::inbound::devices::key_up(event()).await?;
		}
		"Encoder" => {
			crate::events::inbound::devices::encoder_down(event()).await?;
			tokio::time::sleep(std::time::Duration::from_millis(100)).await;
			crate::events::inbound::devices::encoder_up(event()).await?;
		}
		_ => {}
	}

	Ok(())
}

#[derive(Clone, serde::Serialize)]
struct KeyMovedEvent {
	context: Context,
	pressed: bool,
}

pub async fn key_moved(_app: &dyn crate::UiSink, context: Context, pressed: bool) -> Result<(), anyhow::Error> {
	crate::ui().emit("key_moved", serde_json::to_value(&KeyMovedEvent { context, pressed }).unwrap_or(serde_json::Value::Null));
	Ok(())
}

/// 把动作设置写回 profile，并通知插件。
///
/// GUI（原生 Property Inspector）改完表单后调这个。等价于插件自己发
/// `setSettings`，但发起方是宿主而不是插件，所以 `to_property_inspector`
/// 恒为 `false`（我们不用 HTML PI）。
#[derive(Debug, PartialEq, Eq)]
enum SettingsUpdateTarget {
	RepaintBuiltin,
	NotifyPlugin,
}

fn rendered_by_host(uuid: &str) -> bool {
	crate::builtin_actions::handles(uuid) || crate::multi_action::is_container(uuid)
}

fn settings_update_target(uuid: &str) -> SettingsUpdateTarget {
	if rendered_by_host(uuid) {
		SettingsUpdateTarget::RepaintBuiltin
	} else {
		SettingsUpdateTarget::NotifyPlugin
	}
}

pub async fn set_instance_settings(context: ActionContext, settings: serde_json::Value) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;

	if let Some(instance) = get_instance_mut(&context, &mut locks).await? {
		instance.settings = settings;
		let clone = instance.clone();
		// 子动作修改时重绘父容器，不能把子动作自己的键面盖到父键上。
		let target = render_target_for(&clone, &mut locks).await;
		mark_profile_stale(&context.device, &mut locks).await?;
		// 立即落盘：插件推来的标题/图片也要在重启后保留，
		// 不能只靠退出时的 flush（崩溃或强杀就丢了）。
		let _ = save_profile_now(&context.device, &mut locks).await;
		drop(locks);
		match settings_update_target(&clone.action.uuid) {
			SettingsUpdateTarget::RepaintBuiltin => {
				if let Some(target) = target {
					crate::renderer::render_key(&target).await;
				}
			}
			SettingsUpdateTarget::NotifyPlugin => {
				let _ = crate::events::outbound::settings::did_receive_settings(&clone, false).await;
			}
		}
		return Ok(());
	}

	Err(Error::new(format!("action instance {context} not found")))
}

/// 把编辑器里的状态（标题覆盖、是否显示标题、背景色、图标覆盖等）写回。
pub async fn set_instance_states(
	context: ActionContext,
	states: Vec<crate::shared::ActionState>,
) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	if let Some(instance) = get_instance_mut(&context, &mut locks).await? {
		if states.len() == instance.states.len() {
			instance.states = states;
		} else if let Some(state) = states.into_iter().next() {
			let index = instance.current_state as usize;
			if index < instance.states.len() {
				instance.states[index] = state;
			}
		}
		let clone = instance.clone();
		let target = render_target_for(&clone, &mut locks).await;
		mark_profile_stale(&context.device, &mut locks).await?;
		let _ = save_profile_now(&context.device, &mut locks).await;
		drop(locks);
		if rendered_by_host(&clone.action.uuid) {
			if let Some(target) = target {
				crate::renderer::render_key(&target).await;
			}
		} else {
			let _ = crate::events::outbound::states::title_parameters_did_change(
				&clone,
				clone.current_state,
			)
			.await;
		}
		return Ok(());
	}
	Err(Error::new(format!("action instance {context} not found")))
}

/// 改动作实例的标题/图片覆盖等状态字段，并立即推到设备。
pub async fn set_instance_state_override(context: ActionContext, image_override: Option<String>, background_colour: Option<String>) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;

	let Some(instance) = get_instance_mut(&context, &mut locks).await? else {
		return Err(Error::new(format!("action instance {context} not found")));
	};

	let index = instance.current_state as usize;
	if let Some(state) = instance.states.get_mut(index) {
		if let Some(image) = image_override {
			state.image_override = if image.is_empty() { None } else { Some(image) };
		}
		if let Some(colour) = background_colour {
			state.background_colour = colour;
		}
	}
	let clone = instance.clone();
	let target = render_target_for(&clone, &mut locks).await;

	mark_profile_stale(&context.device, &mut locks).await?;
	let _ = save_profile_now(&context.device, &mut locks).await;
	drop(locks);

	let _ = crate::events::outbound::states::title_parameters_did_change(&clone, index as u16).await;
	if rendered_by_host(&clone.action.uuid)
		&& let Some(target) = target
	{
		crate::renderer::render_key(&target).await;
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn builtin_settings_apply_repaints_directly() {
		assert_eq!(
			settings_update_target("com.elgato.streamdeck.system.openapp"),
			SettingsUpdateTarget::RepaintBuiltin
		);
		assert_eq!(
			settings_update_target("com.teamblackshade.media-keys.cover"),
			SettingsUpdateTarget::NotifyPlugin
		);
		assert_eq!(
			settings_update_target("opendeck.multiaction"),
			SettingsUpdateTarget::RepaintBuiltin
		);
		assert_eq!(
			settings_update_target("opendeck.toggleaction"),
			SettingsUpdateTarget::RepaintBuiltin
		);
	}

	#[test]
	fn move_child_reorders_and_renumbers_children() {
		// 官方可以拖动重排多动作子动作。重排后子动作 index 必须连续，
		// 否则 remove_instance / keyDown 会按旧位置找错。
		let mut children = vec![
			("A".to_owned(), 1u16),
			("B".to_owned(), 2),
			("C".to_owned(), 3),
		];
		let order = reorder_children(&mut children, 0, 2);
		assert_eq!(order, vec!["B", "C", "A"]);
		assert_eq!(
			children.iter().map(|(_, i)| *i).collect::<Vec<_>>(),
			vec![1, 2, 3]
		);
	}

	#[test]
	fn move_child_keeps_order_when_indices_are_invalid() {
		let mut children = vec![("A".to_owned(), 1u16), ("B".to_owned(), 2)];
		let order = reorder_children(&mut children, 5, 0);
		assert_eq!(order, vec!["A", "B"]);
	}
}