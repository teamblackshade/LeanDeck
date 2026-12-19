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
		let Some(children) = &mut parent.children else { return Ok(None) };
		let index = match children.last() {
			None => 1,
			Some(instance) => instance.context.index + 1,
		};

		let instance = ActionInstance {
			action: action.clone(),
			context: ActionContext::from_context(context.clone(), index),
			states: action.states.clone(),
			current_state: 0,
			settings: serde_json::Value::Object(serde_json::Map::new()),
			children: None,
		};
		children.push(instance.clone());

		if parent.action.uuid == "opendeck.toggleaction" && parent.states.len() < children.len() {
			parent.states.push(crate::shared::ActionState {
				image: "opendeck/toggle-action.png".to_owned(),
				..Default::default()
			});
			let _ = update_state(app, parent.context.clone(), &mut locks).await;
		}

		save_profile_now(&context.device, &mut locks).await?;
		drop(locks);
		if crate::builtin_actions::handles(&instance.action.uuid) {
			crate::renderer::render_key(&instance).await;
		} else {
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
			children: if matches!(action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
				Some(vec![])
			} else {
				None
			},
		};

		*slot = Some(instance.clone());
		let slot = slot.clone();

		save_profile_now(&context.device, &mut locks).await?;
		drop(locks);
		if crate::builtin_actions::handles(&instance.action.uuid) {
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

	if !crate::builtin_actions::handles(&new.action.uuid) {
		let _ = crate::events::outbound::will_appear::will_appear(&new).await;
	}

	save_profile_now(&destination.device, &mut locks).await?;
	drop(locks);
	if crate::builtin_actions::handles(&new.action.uuid) {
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
		let children = instance.children.as_mut().unwrap();
		for (index, child) in children.iter().enumerate() {
			if child.context == context {
				let _ = crate::events::outbound::will_appear::will_disappear(child, true).await;
				let _ = remove_dir_all(instance_images_dir(&child.context)).await;
				children.remove(index);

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
		if instance.action.uuid == "opendeck.toggleaction" {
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

	Ok(())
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
	save_profile_now(&context.device, &mut locks).await?;
	crate::events::outbound::states::title_parameters_did_change(&clone, index).await?;
	Ok(())
}
pub async fn set_child_delay(parent_context: ActionContext, index: usize, delay_ms: u64) -> Result<serde_json::Value, Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(parent) = get_instance_mut(&parent_context, &mut locks).await? else {
		return Ok(serde_json::Value::Null);
	};

	let delays = parent.settings.get_mut("delays").and_then(|v| v.as_array_mut());
	if let Some(arr) = delays {
		if arr.len() <= index {
			arr.resize(index + 1, serde_json::json!(100));
		}
		arr[index] = serde_json::json!(delay_ms);
	} else {
		if !parent.settings.is_object() {
			parent.settings = serde_json::Value::Object(serde_json::Map::new());
		}
		let map = parent.settings.as_object_mut().unwrap();
		let mut arr = vec![serde_json::json!(100); index + 1];
		arr[index] = serde_json::json!(delay_ms);
		map.insert("delays".to_string(), serde_json::Value::Array(arr));
	}
	let parent_settings = parent.settings.clone();

	save_profile_now(&parent_context.device, &mut locks).await?;
	Ok(parent_settings)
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

fn settings_update_target(uuid: &str) -> SettingsUpdateTarget {
	if crate::builtin_actions::handles(uuid) {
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
		mark_profile_stale(&context.device, &mut locks).await?;
		drop(locks);
		match settings_update_target(&clone.action.uuid) {
			SettingsUpdateTarget::RepaintBuiltin => crate::renderer::render_key(&clone).await,
			SettingsUpdateTarget::NotifyPlugin => {
				let _ = crate::events::outbound::settings::did_receive_settings(&clone, false).await;
			}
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

	mark_profile_stale(&context.device, &mut locks).await?;
	drop(locks);

	let _ = crate::events::outbound::states::title_parameters_did_change(&clone, index as u16).await;
	let _ = update_image(Context::from(&context), None).await;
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
	}
}