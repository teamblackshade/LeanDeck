use super::ContextAndPayloadEvent;

use crate::events::frontend::instances::update_state;
use crate::shared::ActionInstance;
use crate::store::profiles::{acquire_locks_mut, get_instance_mut, mark_profile_stale};

use anyhow::bail;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
pub struct SetTitlePayload {
	title: Option<String>,
	state: Option<u16>,
}

#[derive(Deserialize)]
pub struct SetImagePayload {
	image: Option<String>,
	state: Option<u16>,
}

#[derive(Deserialize)]
pub struct SetStatePayload {
	state: u16,
}

#[derive(Debug, Deserialize)]
pub struct SetFeedbackLayoutPayload {
	layout: String,
}

/// 把插件刚改过的实例重新渲染到物理设备。
///
/// 上游 OpenDeck 靠前端 canvas 在收到 `update_state` 后重绘并回推，
/// LeanDeck 没有 webview，所以这里必须自己补这一步。否则插件发来的
/// `setImage`（媒体封面、资源监视、天气、Companion）只会进内存，
/// 硬件永远是黑的。
async fn repaint(instance: &ActionInstance) {
	crate::renderer::render_key(instance).await;
}

pub async fn set_title(event: ContextAndPayloadEvent<SetTitlePayload>) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;

	let updated = {
		let Some(instance) = get_instance_mut(&event.context, &mut locks).await? else {
			mark_profile_stale(&event.context.device, &mut locks).await?;
			return Ok(());
		};

		let changed = if let Some(state) = event.payload.state {
			if state as usize >= instance.states.len() {
				return Err(anyhow::anyhow!("State index out of bounds ({} > {})", state, instance.states.len() - 1));
			}

			let text = event.payload.title.clone().unwrap_or(instance.action.states[state as usize].text.clone());
			if instance.states[state as usize].text == text {
				false
			} else {
				instance.states[state as usize].text = text;
				true
			}
		} else if instance
			.states
			.iter()
			.enumerate()
			.all(|(index, state)| state.text == event.payload.title.clone().unwrap_or(instance.action.states[index].text.clone()))
		{
			false
		} else {
			for (index, state) in instance.states.iter_mut().enumerate() {
				state.text = event.payload.title.clone().unwrap_or(instance.action.states[index].text.clone());
			}
			true
		};

		if changed {
			Some(instance.clone())
		} else {
			None
		}
	};

	mark_profile_stale(&event.context.device, &mut locks).await?;

	if updated.is_some() {
		update_state(crate::ui(), event.context.clone(), &mut locks).await?;
	}
	drop(locks);

	if let Some(instance) = updated {
		repaint(&instance).await;
	}

	Ok(())
}

pub async fn set_image(mut event: ContextAndPayloadEvent<SetImagePayload>) -> Result<(), anyhow::Error> {

	let mut locks = acquire_locks_mut().await;

	let updated = {
		let Some(instance) = get_instance_mut(&event.context, &mut locks).await? else {
			mark_profile_stale(&event.context.device, &mut locks).await?;
			return Ok(());
		};

		if let Some(image) = &event.payload.image {
			if image.trim().is_empty() {
				event.payload.image = None;
			} else if !image.trim().starts_with("data:") {
				event.payload.image = Some(crate::shared::convert_icon(
					crate::shared::config_dir()
						.join("plugins")
						.join(&instance.action.plugin)
						.join(image.trim())
						.to_str()
						.unwrap()
						.to_owned(),
				));
			}
		}

		if let Some(state) = event.payload.state {
			if state as usize >= instance.states.len() {
				return Err(anyhow::anyhow!("State index out of bounds ({} > {})", state, instance.states.len() - 1));
			}
			instance.states[state as usize].image = event.payload.image.clone().unwrap_or(instance.action.states[state as usize].image.clone());
		} else {
			for (index, state) in instance.states.iter_mut().enumerate() {
				state.image = event.payload.image.clone().unwrap_or(instance.action.states[index].image.clone());
			}
		}

		Some(instance.clone())
	};

	mark_profile_stale(&event.context.device, &mut locks).await?;
	update_state(crate::ui(), event.context.clone(), &mut locks).await?;
	drop(locks);

	if let Some(instance) = updated {
		repaint(&instance).await;
	}

	Ok(())
}

pub async fn set_feedback(event: ContextAndPayloadEvent<Value>) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;

	if let Some(instance) = get_instance_mut(&event.context, &mut locks).await?
		&& let Some(encoder) = &mut instance.action.encoder
	{
		let Some(layout) = &mut encoder.layout_parsed else {
			bail!("Layout is not loaded; cannot set feedback");
		};

		layout.set_feedback(event.payload)?;
		update_state(crate::ui(), instance.context.clone(), &mut locks).await?;
	}

	Ok(())
}

pub async fn set_feedback_layout(event: ContextAndPayloadEvent<SetFeedbackLayoutPayload>) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;
	if let Some(instance) = get_instance_mut(&event.context, &mut locks).await? {
		// We need to replace the existing parsed layout with the new one
		let layout_name = event.payload.layout.clone();
		crate::shared::initialise_encoder_layout(&mut instance.action, Some(layout_name))?;

		// Trigger a state update; should cause a redraw
		update_state(crate::ui(), instance.context.clone(), &mut locks).await?;
	}
	Ok(())
}

pub async fn set_state(event: ContextAndPayloadEvent<SetStatePayload>) -> Result<(), anyhow::Error> {
	let mut locks = acquire_locks_mut().await;

	let updated = {
		let Some(instance) = get_instance_mut(&event.context, &mut locks).await? else {
			mark_profile_stale(&event.context.device, &mut locks).await?;
			return Ok(());
		};

		if event.payload.state >= instance.states.len() as u16 {
			None
		} else {
			instance.current_state = event.payload.state;
			Some(instance.clone())
		}
	};

	mark_profile_stale(&event.context.device, &mut locks).await?;
	if updated.is_some() {
		update_state(crate::ui(), event.context.clone(), &mut locks).await?;
	}
	drop(locks);

	if let Some(instance) = updated {
		repaint(&instance).await;
	}

	Ok(())
}
