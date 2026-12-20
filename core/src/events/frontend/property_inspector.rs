use super::Error;

use crate::shared::ActionContext;

/// 跟踪当前打开 Property Inspector 的上下文，避免重复发送 appear/disappear。
#[derive(Debug, Default)]
pub struct PropertyInspectorSession {
	current: Option<ActionContext>,
}

impl PropertyInspectorSession {
	pub fn current(&self) -> Option<&ActionContext> {
		self.current.as_ref()
	}

	/// 切换到新上下文；语义未变化时返回 `(None, None)`。
	pub fn transition(&mut self, next: Option<ActionContext>) -> (Option<ActionContext>, Option<ActionContext>) {
		if self.current == next {
			return (None, None);
		}
		let old = self.current.take();
		self.current = next.clone();
		(old, next)
	}
}

pub async fn make_info(plugin: String) -> Result<crate::plugin::info_param::Info, Error> {
	let manifest = crate::plugin::manifest::read_manifest(&crate::shared::config_dir().join("plugins").join(&plugin))?;
	Ok(crate::plugin::info_param::make_info(plugin, manifest.version, false).await)
}
pub async fn switch_property_inspector(old: Option<ActionContext>, new: Option<ActionContext>) {
	if let Some(context) = old {
		let _ = crate::events::outbound::property_inspector::property_inspector_did_appear(context, "propertyInspectorDidDisappear").await;
	}
	if let Some(context) = new {
		let _ = crate::events::outbound::property_inspector::property_inspector_did_appear(context, "propertyInspectorDidAppear").await;
	}
}
/// 返回可在系统浏览器中打开的 Property Inspector 地址。
///
/// 本地 Web 服务会在 `/__leandeck_pi/<context>` 生成一个包装页，内嵌插件自己的
/// PI HTML，并用官方 `connectElgatoStreamDeckSocket` 协议连接宿主 WebSocket。
pub async fn property_inspector_url(context: ActionContext) -> Result<String, Error> {
	let instance = crate::store::profiles::get_instance(&context, &crate::store::profiles::acquire_locks().await)
		.await?
		.cloned()
		.ok_or_else(|| Error::new(format!("action instance {context} not found")))?;
	if instance.action.property_inspector.is_empty() {
		return Err(Error::new("这个动作没有插件 Property Inspector".to_owned()));
	}
	let encoded = urlencoding::encode(&context.to_string()).into_owned();
	Ok(format!(
		"http://127.0.0.1:{}/__leandeck_pi/{}",
		*crate::plugin::PORT_BASE + 2,
		encoded
	))
}

/// 生成 PI 页面需要的 `info` 和 `actionInfo` JSON 字符串。
pub async fn property_inspector_connect_payload(context: ActionContext) -> Result<(String, String), Error> {
	let instance = crate::store::profiles::get_instance(&context, &crate::store::profiles::acquire_locks().await)
		.await?
		.cloned()
		.ok_or_else(|| Error::new(format!("action instance {context} not found")))?;
	let plugin = instance.action.plugin.clone();
	let version = crate::plugin::manifest::read_manifest(&crate::shared::config_dir().join("plugins").join(&plugin))
		.map(|manifest| manifest.version)
		.unwrap_or_else(|_| "1.0.0".to_owned());
	let info = crate::plugin::info_param::make_info(plugin, version, false).await;
	let columns = crate::shared::DEVICES
		.get(&context.device)
		.map(|device| device.columns.max(1))
		.unwrap_or(5);
	let coordinates = if matches!(context.controller.as_str(), "Encoder" | "Infobar") {
		serde_json::json!({ "row": 0, "column": context.position })
	} else {
		serde_json::json!({
			"row": context.position / columns,
			"column": context.position % columns
		})
	};
	let action_info = serde_json::json!({
		"action": instance.action.uuid,
		"context": context,
		"device": context.device,
		"payload": {
			"settings": instance.settings,
			"coordinates": coordinates,
			"controller": instance.context.controller,
			"state": instance.current_state,
			"isInMultiAction": instance.context.index != 0
		}
	});
	Ok((
		serde_json::to_string(&info).map_err(|error| Error::new(error.to_string()))?,
		serde_json::to_string(&action_info).map_err(|error| Error::new(error.to_string()))?,
	))
}

pub async fn open_property_inspector(context: ActionContext) -> Result<(), Error> {
	let url = property_inspector_url(context).await?;
	open_url(url).await
}

pub async fn open_url(url: String) -> Result<(), Error> {
	if let Err(error) = open::that_detached(url) {
		return Err(anyhow::Error::from(error).into());
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn context(index: u16) -> ActionContext {
		ActionContext {
			device: "sd-test".to_owned(),
			profile: "p".to_owned(),
			controller: "Keypad".to_owned(),
			position: 0,
			index,
		}
	}

	#[test]
	fn session_emits_disappear_and_appear_on_selection_change() {
		let mut session = PropertyInspectorSession::default();
		let first = context(0);
		assert_eq!(session.transition(Some(first.clone())), (None, Some(first.clone())));
		assert_eq!(session.transition(Some(first.clone())), (None, None), "same selection is a no-op");
		let second = context(1);
		assert_eq!(
			session.transition(Some(second.clone())),
			(Some(first.clone()), Some(second.clone()))
		);
		assert_eq!(session.transition(None), (Some(second), None));
	}
}
