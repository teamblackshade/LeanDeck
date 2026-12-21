//! 内置动作的设置表单描述。
//!
//! Elgato 把内置动作编译进 exe，插件目录里没有 `settings-schema.json`，
//! 所以 GUI 只能退化成原始 JSON。官方属性面板里其实有专门的控件：
//!
//! - `Go to Page`：目标页下拉（`PageIndex`，0 基）
//! - `Exit`（`profile.backtoparent`）：Auto Exit 秒数（0–60）+ 开关
//!
//! 这里给出与官方一致的 schema 子集，GUI 复用现有的 `schema_form` 渲染，
//! 不额外维护一套控件。

use serde_json::{Value, json};

/// 返回内置动作的表单 schema；没有专门表单时返回 `None`。
pub fn settings_schema(uuid: &str) -> Option<Value> {
	match uuid {
		"com.elgato.streamdeck.page.goto" => Some(json!({
			"type": "object",
			"properties": {
				"PageIndex": {
					"type": "integer",
					"title": "目标页（0 基）",
					"description": "页组里的第几页，第一页是 0。",
					"minimum": 0
				}
			}
		})),
		"com.elgato.streamdeck.profile.openchild" => Some(json!({
			"type": "object",
			"properties": {
				"ProfileUUID": {
					"type": "string",
					"title": "目标 Profile",
					"description": "要进入的 Profile 名称。"
				},
				"DeviceUUID": {
					"type": "string",
					"title": "目标设备（留空 = 当前设备）",
					"description": "跨设备切换时填另一台设备的 id。"
				},
				"PageIndex": {
					"type": "integer",
					"title": "目标页（0 基，可留空）",
					"minimum": 0
				}
			}
		})),
		"com.elgato.streamdeck.profile.backtoparent" => Some(json!({
			"type": "object",
			"properties": {
				"AutoExit": {
					"type": "object",
					"title": "自动退出文件夹",
					"properties": {
						"Enabled": {
							"type": "boolean",
							"title": "启用",
							"default": false
						},
						"Delay": {
							"type": "integer",
							"title": "空闲秒数",
							"description": "文件夹内没有按键操作多久后自动返回上级，0–60 秒。",
							"minimum": 0,
							"maximum": 60,
							"default": 10
						}
					}
				}
			}
		})),
		"com.elgato.streamdeck.system.text" => Some(json!({
			"type": "object",
			"properties": {
				"text": {
					"type": "string",
					"title": "文本",
					"description": "要输入或粘贴的内容，支持换行。"
				},
				"typing_mode": {
					"type": "boolean",
					"title": "逐字输入",
					"description": "关闭时用剪贴板粘贴，中文和换行更可靠。",
					"default": true
				},
				"send_enter": {
					"type": "boolean",
					"title": "输入后按回车",
					"default": false
				}
			}
		})),
		"com.elgato.streamdeck.multiactions.delay" => Some(json!({
			"type": "object",
			"properties": {
				"delay": {
					"type": "integer",
					"title": "等待（毫秒）",
					"minimum": 0,
					"maximum": 600000,
					"default": 1000
				}
			}
		})),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn go_to_page_exposes_page_index() {
		let schema = settings_schema("com.elgato.streamdeck.page.goto").unwrap();
		assert_eq!(schema["properties"]["PageIndex"]["type"], "integer");
	}

	#[test]
	fn exit_exposes_auto_exit() {
		let schema = settings_schema("com.elgato.streamdeck.profile.backtoparent").unwrap();
		let auto = &schema["properties"]["AutoExit"]["properties"];
		assert_eq!(auto["Delay"]["maximum"], 60);
		assert_eq!(auto["Enabled"]["type"], "boolean");
	}

	#[test]
	fn text_and_delay_have_forms() {
		assert_eq!(
			settings_schema("com.elgato.streamdeck.system.text").unwrap()["properties"]["typing_mode"]["type"],
			"boolean"
		);
		assert_eq!(
			settings_schema("com.elgato.streamdeck.multiactions.delay").unwrap()["properties"]["delay"]["type"],
			"integer"
		);
	}

	#[test]
	fn unknown_actions_have_no_schema() {
		assert!(settings_schema("com.example.unknown").is_none());
	}
}
