use super::{Coordinates, send_to_plugin};

use crate::shared::{ActionContext, ActionInstance};

use serde::Serialize;

#[derive(Serialize)]
#[allow(non_snake_case)]
struct TitleParameters {
	fontFamily: String,
	fontSize: u16,
	fontStyle: String,
	fontUnderline: bool,
	showTitle: bool,
	titleAlignment: String,
	titleColor: String,
}

#[derive(Serialize)]
#[allow(non_snake_case)]
struct TitleParametersDidChangePayload {
	settings: serde_json::Value,
	coordinates: Coordinates,
	state: u16,
	title: String,
	titleParameters: TitleParameters,
}

#[derive(Serialize)]
struct TitleParametersDidChangeEvent {
	event: &'static str,
	action: String,
	context: ActionContext,
	device: String,
	payload: TitleParametersDidChangePayload,
}

/// 把键位换算成插件协议里的行列坐标。
///
/// 不能写死 3 列：只有 Mini 是 3 列，XL 是 8 列、Plus/MK2 是 5 列。
/// 编码器和信息条没有行列，按官方语义给 row 0、column = position。
fn coordinates_for(context: &ActionContext) -> Coordinates {
	let columns = crate::shared::DEVICES
		.get(&context.device)
		.map(|device| device.columns.max(1) as u16)
		.unwrap_or(3);
	if context.controller == "Keypad" {
		Coordinates {
			row: (context.position as u16 / columns) as u8,
			column: (context.position as u16 % columns) as u8,
		}
	} else {
		Coordinates {
			row: 0,
			column: context.position,
		}
	}
}

pub async fn title_parameters_did_change(instance: &ActionInstance, state: u16) -> Result<(), anyhow::Error> {
	let instance = instance.clone();
	if state as usize >= instance.states.len() {
		return Err(anyhow::anyhow!("State index out of bounds ({} > {})", state, instance.states.len() - 1));
	}
	let state = instance.states[state as usize].clone();
	let coordinates = coordinates_for(&instance.context);

	send_to_plugin(
		&instance.action.plugin,
		&TitleParametersDidChangeEvent {
			event: "titleParametersDidChange",
			action: instance.action.uuid,
			context: instance.context.clone(),
			device: instance.context.device,
			payload: TitleParametersDidChangePayload {
				settings: instance.settings,
				// 坐标必须按设备实际列数算。写死 3 只对 Mini 正确，
				// XL/Plus/MK2 的插件会收到错误行列。
				coordinates,
				state: instance.current_state,
				title: state.text_override.filter(|s| !s.is_empty()).unwrap_or(state.text),
				titleParameters: TitleParameters {
					fontFamily: String::new(),
					fontSize: state.size.0,
					fontStyle: state.style,
					fontUnderline: state.underline,
					showTitle: state.show,
					titleAlignment: state.alignment,
					titleColor: state.colour,
				},
			},
		},
	)
	.await
}
