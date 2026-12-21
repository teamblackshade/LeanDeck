use std::collections::HashMap;
use std::env::var;
use std::path::Path;
use std::sync::LazyLock;

use serde::{Deserialize, Deserializer, Serialize, de::Visitor};
use serde_inline_default::serde_inline_default;

use anyhow::{Result, bail};
use dashmap::DashMap;
use streamdeck_strip_render::{get_incremental_renderer, strip_renderer::StripRenderer};
use tokio::sync::RwLock;

pub const PRODUCT_NAME: &str = include_str!("../../product_name.txt").trim_ascii();

pub fn copy_dir(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<(), std::io::Error> {
	use std::fs;
	fs::create_dir_all(&dst)?;
	for entry in fs::read_dir(src)?.flatten() {
		if entry.file_type()?.is_dir() {
			copy_dir(entry.path(), dst.as_ref().join(entry.file_name()))?;
		} else {
			fs::copy(entry.path(), dst.as_ref().join(entry.file_name()))?;
		}
	}
	Ok(())
}

/// Metadata of a device.
#[serde_inline_default]
#[derive(Clone, Deserialize, Serialize)]
pub struct DeviceInfo {
	pub id: String,
	#[serde_inline_default(String::new())]
	pub plugin: String,
	pub name: String,
	pub rows: u8,
	pub columns: u8,
	pub encoders: u8,
	#[serde_inline_default(0)]
	pub touchpoints: u8,
	#[serde_inline_default(0)]
	pub infobars: u8,
	pub r#type: u8,
}

pub static DEVICES: LazyLock<DashMap<String, DeviceInfo>> = LazyLock::new(DashMap::new);

/// Get the application configuration directory.
pub fn config_dir() -> std::path::PathBuf {
	crate::ui().config_dir()
}

/// Get the application log directory.
pub fn log_dir() -> std::path::PathBuf {
	crate::ui().log_dir()
}

/// 内置插件目录（随可执行文件分发）。
///
/// 原版用 Tauri 的 BaseDirectory::Resource 解析；core 不依赖 Tauri，
/// 改成「可执行文件同级的 plugins/」——打包时把 plugins 放过去即可。
pub fn builtin_plugins_dir() -> Option<std::path::PathBuf> {
	let exe = std::env::current_exe().ok()?;
	let dir = exe.parent()?.join("plugins");
	if dir.is_dir() { Some(dir) } else { None }
}
/// Get whether or not the application is running inside the Flatpak sandbox.
pub fn is_flatpak() -> bool {
	var("FLATPAK_ID").is_ok() || var("container").map(|x| x.to_lowercase().trim() == "flatpak").unwrap_or(false)
}

/// Restart the application.
pub fn restart(_app: &dyn crate::UiSink) -> ! {
	#[cfg(windows)]
	futures::executor::block_on(crate::plugin::deactivate_plugins());

	// core 不负责重启进程；UI 层收到这个调用后自行重启。
	std::process::exit(0)
}

/// Convert an icon specified in a plugin manifest to its full path.
pub fn convert_icon(path: String) -> String {
	if Path::new(&(path.clone() + ".svg")).exists() {
		path + ".svg"
	} else if Path::new(&(path.clone() + "@2x.png")).exists() {
		path + "@2x.png"
	} else {
		path + ".png"
	}
}

#[derive(Clone, Copy, Serialize)]
pub struct FontSize(pub u16);
impl<'de> Deserialize<'de> for FontSize {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: Deserializer<'de>,
	{
		struct MyVisitor;

		impl Visitor<'_> for MyVisitor {
			type Value = FontSize;

			fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
				fmt.write_str("integer or string")
			}

			fn visit_u64<E>(self, val: u64) -> Result<Self::Value, E>
			where
				E: serde::de::Error,
			{
				Ok(FontSize(val as u16))
			}

			fn visit_str<E>(self, val: &str) -> Result<Self::Value, E>
			where
				E: serde::de::Error,
			{
				match val.parse::<u64>() {
					Ok(val) => self.visit_u64(val),
					Err(_) => Err(E::custom("failed to parse integer")),
				}
			}
		}

		deserializer.deserialize_any(MyVisitor)
	}
}

/// A state of an action.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionState {
	#[serde(alias = "Image")]
	pub image: String,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "ImageOverride")]
	pub image_override: Option<String>,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "ImageScale")]
	pub image_scale: u8,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "BackgroundColour")]
	pub background_colour: String,
	#[serde(alias = "Name")]
	pub name: String,
	#[serde(alias = "Title")]
	pub text: String,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "TitleOverride")]
	pub text_override: Option<String>,
	#[serde(alias = "ShowTitle")]
	pub show: bool,
	#[serde(alias = "TitleColor")]
	pub colour: String,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "TitleStroke")]
	pub stroke_colour: String,
	#[serde(alias = "TitleAlignment")]
	pub alignment: String,
	#[serde(alias = "FontFamily")]
	pub family: String,
	#[serde(alias = "FontStyle")]
	pub style: String,
	#[serde(alias = "FontSize")]
	pub size: FontSize,
	// Note: this is not a real manifest property; it is only used internally.
	#[serde(alias = "StrokeSize")]
	pub stroke_size: FontSize,
	#[serde(alias = "FontUnderline")]
	pub underline: bool,
}

impl Default for ActionState {
	fn default() -> Self {
		Self {
			image: "actionDefaultImage".to_owned(),
			image_override: None,
			image_scale: 100,
			background_colour: "#000000".to_owned(),
			name: String::new(),
			text: String::new(),
			text_override: None,
			show: true,
			colour: "#FFFFFF".to_owned(),
			stroke_colour: "#000000".to_owned(),
			alignment: "middle".to_owned(),
			family: "Liberation Sans".to_owned(),
			style: "Regular".to_owned(),
			size: FontSize(16),
			stroke_size: FontSize(3),
			underline: false,
		}
	}
}

#[serde_inline_default]
#[derive(Clone, Serialize, Deserialize)]
pub struct Category {
	pub icon: Option<String>,
	pub actions: Vec<Action>,
}

/// An action, deserialised from the plugin manifest.
#[serde_inline_default]
#[derive(Clone, Serialize, Deserialize)]
pub struct Action {
	#[serde(alias = "Name")]
	pub name: String,

	#[serde(alias = "UUID")]
	pub uuid: String,

	#[serde_inline_default(String::new())]
	pub plugin: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "Tooltip")]
	pub tooltip: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "Icon")]
	pub icon: String,

	#[serde_inline_default(false)]
	#[serde(alias = "DisableAutomaticStates")]
	pub disable_automatic_states: bool,

	#[serde_inline_default(true)]
	#[serde(alias = "VisibleInActionsList")]
	pub visible_in_action_list: bool,

	#[serde_inline_default(true)]
	#[serde(alias = "SupportedInMultiActions")]
	pub supported_in_multi_actions: bool,

	#[serde_inline_default(String::new())]
	#[serde(alias = "PropertyInspectorPath")]
	pub property_inspector: String,

	#[serde_inline_default(vec!["Keypad".to_owned()])]
	#[serde(alias = "Controllers")]
	pub controllers: Vec<String>,

	#[serde(default, alias = "Encoder")]
	pub encoder: Option<Encoder>,

	#[serde(alias = "States")]
	pub states: Vec<ActionState>,
}

/// An encoder, deserialised from the plugin manifest.
#[serde_inline_default]
#[derive(Clone, Serialize, Deserialize)]
pub struct Encoder {
	#[serde_inline_default(String::new())]
	#[serde(alias = "Icon")]
	pub icon: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "StackColor")]
	pub stack_color: String,

	#[serde(default, alias = "TriggerDescription")]
	pub trigger_description: TriggerDescription,

	#[serde_inline_default(String::new())]
	pub background: String,

	#[serde_inline_default(String::from("$X1"))]
	pub layout: String,

	// Note: this is not a real manifest property; it is only used internally.
	#[serde(skip)]
	pub layout_parsed: Option<StripRenderer>,
}

pub fn initialise_encoder_layout(action: &mut Action, layout: Option<String>) -> Result<(), anyhow::Error> {
	let Some(encoder) = action.encoder.as_mut() else { return Ok(()) };

	let load_layout = match layout.unwrap_or_else(|| encoder.layout.clone()) {
		s if s.is_empty() => "$X1".to_string(),
		s => s,
	};

	let layout = if load_layout.starts_with('$') {
		load_layout.clone()
	} else {
		let plugin_dir = config_dir().join("plugins").join(&action.plugin);
		let layout_file = plugin_dir.join(&load_layout);

		let Ok(plugin_dir) = plugin_dir.canonicalize() else {
			bail!("Failed to canonicalize plugin directory: {}", plugin_dir.display());
		};

		match layout_file.canonicalize() {
			Ok(resolved) if resolved.starts_with(&plugin_dir) => resolved.to_string_lossy().into_owned(),
			Ok(_) => {
				encoder.layout_parsed = None;
				bail!("Encoder layout path escapes plugin directory: {}", load_layout);
			}
			Err(error) => {
				encoder.layout_parsed = None;
				bail!("Failed to canonicalize encoder layout path {}: {}", load_layout, error);
			}
		}
	};

	match load_encoder_layout(&layout) {
		Ok(parsed) => encoder.layout_parsed = Some(get_incremental_renderer(parsed, None)?),
		Err(error) => {
			encoder.layout_parsed = None;
			bail!("Failed to load encoder layout {}: {}", load_layout, error)
		}
	}
	Ok(())
}

fn load_encoder_layout(layout: &str) -> Result<serde_json::Value> {
	match layout {
		"$A0" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/A0.json"))?),
		"$A1" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/A1.json"))?),
		"$B1" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/B1.json"))?),
		"$B2" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/B2.json"))?),
		"$C1" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/C1.json"))?),
		"$X1" => Ok(serde_json::from_str(include_str!("../../static/encoder_layouts/X1.json"))?),

		path_str => {
			if path_str.is_empty() {
				bail!("Encoder layout path is blank, ignoring");
			}

			// This doesn't match an existing built-in layout
			if path_str.starts_with('$') {
				bail!("Invalid encoder layout type: {}", path_str);
			}

			let path = Path::new(path_str);
			if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")) {
				bail!("Invalid encoder layout type: {}", path_str);
			}

			let content = std::fs::read_to_string(path)?;
			Ok(serde_json::from_str(&content)?)
		}
	}
}

/// Descriptions of touchstrip interaction response behaviours, to be shown to the user in the PI
#[serde_inline_default]
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct TriggerDescription {
	#[serde_inline_default(String::new())]
	#[serde(alias = "LongTouch")]
	pub long_touch: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "Push")]
	pub push: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "Rotate")]
	pub rotate: String,

	#[serde_inline_default(String::new())]
	#[serde(alias = "Touch")]
	pub touch: String,
}

/// Location metadata of a slot.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
	pub device: String,
	pub profile: String,
	pub controller: String,
	pub position: u8,
}

/// Information about the slot and index an instance is located in.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde_with::SerializeDisplay, serde_with::DeserializeFromStr)]
pub struct ActionContext {
	pub device: String,
	pub profile: String,
	pub controller: String,
	pub position: u8,
	pub index: u16,
}

impl std::fmt::Display for ActionContext {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}.{}.{}.{}.{}", self.device, self.profile, self.controller, self.position, self.index)
	}
}

impl std::str::FromStr for ActionContext {
	type Err = anyhow::Error;
	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let segments: Vec<&str> = s.split('.').collect();
		if segments.len() < 5 {
			return Err(anyhow::anyhow!("not enough segments"));
		}
		let device = segments[0].to_owned();
		let profile = segments[1].to_owned();
		let controller = segments[2].to_owned();
		let position = u8::from_str(segments[3])?;
		let index = u16::from_str(segments[4])?;
		Ok(Self {
			device,
			profile,
			controller,
			position,
			index,
		})
	}
}

impl ActionContext {
	pub fn from_context(context: Context, index: u16) -> Self {
		Self {
			device: context.device,
			profile: context.profile,
			controller: context.controller,
			position: context.position,
			index,
		}
	}
}

impl From<ActionContext> for Context {
	fn from(value: ActionContext) -> Self {
		Self {
			device: value.device,
			profile: value.profile,
			controller: value.controller,
			position: value.position,
		}
	}
}

impl From<&ActionContext> for Context {
	fn from(value: &ActionContext) -> Self {
		Self::from(value.clone())
	}
}

/// 官方 Multi Action 子里单个动作的两个延迟（毫秒）。
///
/// 官方字段名是 `MultiActionDelays` 里的 `Delay1` / `Delay2`：
/// `Delay1` = Virtual Key Press（按下到松开的等待），
/// `Delay2` = Next Action（动作结束到下一个动作开始）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChildDelay {
	#[serde(default = "default_delay_ms", rename = "Delay1", alias = "VirtualKeyPress", alias = "press_ms")]
	pub press_ms: u64,
	#[serde(default = "default_delay_ms", rename = "Delay2", alias = "NextAction", alias = "next_ms")]
	pub next_ms: u64,
}

fn default_delay_ms() -> u64 {
	100
}

impl Default for ChildDelay {
	fn default() -> Self {
		Self { press_ms: 100, next_ms: 100 }
	}
}

/// An instance of an action.
#[derive(Clone, Serialize, Deserialize)]
pub struct ActionInstance {
	pub action: Action,
	pub context: ActionContext,
	pub states: Vec<ActionState>,
	pub current_state: u16,
	pub settings: serde_json::Value,
	pub children: Option<Vec<ActionInstance>>,
	/// Multi Action 子动作的 `OverrideState`。`None` 在官方语义里等同状态 0。
	#[serde(default, skip_serializing_if = "Option::is_none", alias = "OverrideState")]
	pub override_state: Option<u16>,
	/// 父动作上的双延迟数组（与 `children` 一一对应）。默认值不落盘。
	#[serde(default, skip_serializing_if = "Option::is_none", alias = "MultiActionDelays")]
	pub multi_action_delays: Option<Vec<ChildDelay>>,
	/// Multi Action Switch 的槽位：0 = primary，1 = secondary。
	#[serde(default, skip_serializing_if = "is_zero_u8")]
	pub sequence: u8,
	/// 官方 `AutoExit`：Exit 动作上的文件夹自动退出设置
	/// （`{ "Delay": 10, "Enabled": true }`），与 `Settings` 平级。
	#[serde(default, skip_serializing_if = "Option::is_none", alias = "AutoExit")]
	pub auto_exit: Option<serde_json::Value>,
}

fn is_zero_u8(value: &u8) -> bool {
	*value == 0
}

pub const MULTI_ACTION_UUID: &str = "opendeck.multiaction";
pub const MULTI_ACTION_SWITCH_UUID: &str = "opendeck.multiaction_switch";
pub const RANDOM_ACTION_UUID: &str = "opendeck.randomaction";
pub const TOGGLE_ACTION_UUID: &str = "opendeck.toggleaction";
pub const DELAY_ACTION_UUID: &str = "com.elgato.streamdeck.multiactions.delay";

#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
	pub id: String,
	pub keys: Vec<Option<ActionInstance>>,
	pub sliders: Vec<Option<ActionInstance>>,
	#[serde(default)]
	pub infobars: Vec<Option<ActionInstance>>,

	#[serde(skip)]
	pub stale: bool,
}

/// A map of category names to a list of actions in that category.
pub static CATEGORIES: LazyLock<RwLock<HashMap<String, Category>>> = LazyLock::new(|| {
	let mut hashmap = HashMap::new();
	hashmap.insert(
		PRODUCT_NAME.to_owned(),
		Category {
			icon: None,
			actions: vec![
				serde_json::from_value(serde_json::json!(
					{
						"name": "Multi Action",
						"icon": "opendeck/multi-action.png",
						"plugin": "opendeck",
						"uuid": "opendeck.multiaction",
						"tooltip": "Execute multiple actions",
						"controllers": [ "Keypad" ],
						"states": [ { "image": "opendeck/multi-action.png", "text": "Multi Action", "show": true } ],
						"supported_in_multi_actions": false
					}
				))
				.unwrap(),
				serde_json::from_value(serde_json::json!(
					{
						"name": "Multi Action Switch",
						"icon": "opendeck/toggle-action.png",
						"plugin": "opendeck",
						"uuid": "opendeck.multiaction_switch",
						"tooltip": "Run one of two Multi Action sequences, alternating on each press",
						"controllers": [ "Keypad" ],
						"states": [
							{ "image": "opendeck/toggle-action.png", "text": "Multi Action Switch", "show": true },
							{ "image": "opendeck/toggle-action.png", "text": "Multi Action Switch", "show": true }
						],
						"supported_in_multi_actions": false
					}
				))
				.unwrap(),
				serde_json::from_value(serde_json::json!(
					{
						"name": "Random Action",
						"icon": "opendeck/multi-action.png",
						"plugin": "opendeck",
						"uuid": "opendeck.randomaction",
						"tooltip": "Run one random child action",
						"controllers": [ "Keypad" ],
						"states": [ { "image": "opendeck/multi-action.png", "text": "Random Action", "show": true } ],
						"supported_in_multi_actions": false
					}
				))
				.unwrap(),
				serde_json::from_value(serde_json::json!(
					{
						"name": "Delay",
						"icon": "",
						"plugin": "com.elgato.streamdeck.multiactions",
						"uuid": "com.elgato.streamdeck.multiactions.delay",
						"tooltip": "Wait inside a Multi Action (milliseconds)",
						"controllers": [ "Keypad" ],
						"states": [ { "image": "", "text": "Delay", "show": true } ],
						"supported_in_multi_actions": true
					}
				))
				.unwrap(),
			],
		},
	);

	// Elgato 官方内置动作。原版把它们的实现编译进了 StreamDeck.exe，
	// 插件目录里没有对应文件夹。LeanDeck 在 `builtin_actions` 里重新实现了
	// 这些动作，并在这里登记，这样动作库能列出它们、迁移的 profile 也能通过
	// `create_instance` 的校验。
	hashmap.insert(
		"Elgato 内置".to_owned(),
		Category {
			icon: None,
			actions: vec![
				builtin_action("Hotkey", "com.elgato.streamdeck.system.hotkey", "发送键盘组合键"),
				builtin_action("Text", "com.elgato.streamdeck.system.text", "输入一段文本"),
				builtin_action("Open", "com.elgato.streamdeck.system.open", "打开文件或目录"),
				// 官方 profile 里快捷启动键的标题在底部（图标居中、标题在下），
				// 不能用 `ActionState::default()` 的 `middle`。
				builtin_action_bottom_title("Open Application", "com.elgato.streamdeck.system.openapp", "启动应用"),
				builtin_action("Website", "com.elgato.streamdeck.system.website", "打开网址"),
				builtin_action("Multimedia", "com.elgato.streamdeck.system.multimedia", "媒体键"),
				builtin_action("Brightness", "com.elgato.streamdeck.system.keybrightness", "调整设备背光"),
				builtin_action("Sleep", "com.elgato.streamdeck.system.sleep", "让设备休眠"),
				builtin_action("Switch Profile", "com.elgato.streamdeck.profile.openchild", "进入子 profile"),
				builtin_action("Back", "com.elgato.streamdeck.profile.backtoparent", "返回上级 profile"),
				builtin_action("Next Page", "com.elgato.streamdeck.page.next", "下一个 profile"),
				builtin_action("Previous Page", "com.elgato.streamdeck.page.previous", "上一个 profile"),
				builtin_action("Go to Page", "com.elgato.streamdeck.page.goto", "跳到页组里的指定页"),
				builtin_action("Page Indicator", "com.elgato.streamdeck.page.indicator", "显示当前页码"),
			],
		},
	);

	RwLock::new(hashmap)
});

/// 构造一个内置动作的清单项。
fn builtin_action(name: &str, uuid: &str, tooltip: &str) -> Action {
	// 导航类动作在官方清单里是 `SupportedInMultiActions: false`：
	// 放进 Multi Action 会在序列中途切页/退出，语义不成立。
	let supported_in_multi_actions = !matches!(
		uuid,
		"com.elgato.streamdeck.page.next"
			| "com.elgato.streamdeck.page.previous"
			| "com.elgato.streamdeck.page.goto"
			| "com.elgato.streamdeck.page.indicator"
			| "com.elgato.streamdeck.profile.backtoparent"
			| "com.elgato.streamdeck.profile.openchild"
	);
	serde_json::from_value(serde_json::json!({
		"name": name,
		"uuid": uuid,
		"plugin": uuid.rsplit_once('.').map(|(p, _)| p).unwrap_or(uuid),
		"tooltip": tooltip,
		"controllers": ["Keypad"],
		"states": [{ "image": "", "text": name, "show": true }],
		"supported_in_multi_actions": supported_in_multi_actions
	}))
	.expect("内置动作清单项格式固定，不会失败")
}

/// 和 [`builtin_action`] 一样，但标题默认贴在键面底部。
///
/// Elgato 官方 profile 里「Open Application」是「图标居中 + 标题在底部」，
/// 而 [`ActionState::default`] 的 `alignment` 是 `middle`。新建动作直接
/// 复制默认状态就会把标题画到中间，和官方布局不一致。
fn builtin_action_bottom_title(name: &str, uuid: &str, tooltip: &str) -> Action {
	let mut action = builtin_action(name, uuid, tooltip);
	for state in &mut action.states {
		state.alignment = "bottom".to_owned();
	}
	action
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn builtin_action_state_has_a_visible_title() {
		let action = builtin_action("Open Application", "com.elgato.streamdeck.system.openapp", "启动应用");
		assert_eq!(action.states.len(), 1);
		assert_eq!(action.states[0].text, "Open Application");
		assert!(action.states[0].show);
	}

	#[test]
	fn open_application_template_defaults_title_to_bottom() {
		let action = builtin_action_bottom_title("Open Application", "com.elgato.streamdeck.system.openapp", "启动应用");
		assert_eq!(action.states[0].alignment, "bottom", "官方布局里快捷启动键标题在底部");
		assert_eq!(action.states[0].text, "Open Application");

		// 其他内置动作仍然用清单默认值，不受影响。
		let hotkey = builtin_action("Hotkey", "com.elgato.streamdeck.system.hotkey", "发送键盘组合键");
		assert_eq!(hotkey.states[0].alignment, ActionState::default().alignment);
	}

	#[test]
	fn navigation_actions_are_not_offered_inside_multi_actions() {
		let next = builtin_action("Next Page", "com.elgato.streamdeck.page.next", "");
		let back = builtin_action("Back", "com.elgato.streamdeck.profile.backtoparent", "");
		let hotkey = builtin_action("Hotkey", "com.elgato.streamdeck.system.hotkey", "");
		assert!(!next.supported_in_multi_actions);
		assert!(!back.supported_in_multi_actions);
		assert!(hotkey.supported_in_multi_actions);
	}

	#[test]
	fn multi_action_family_actions_are_listed_with_official_names() {
		let categories = futures::executor::block_on(CATEGORIES.read());
		let actions = &categories
			.get(PRODUCT_NAME)
			.expect("应该有 LeanDeck 分类")
			.actions;
		let multi = actions
			.iter()
			.find(|a| a.uuid == "opendeck.multiaction")
			.expect("动作库应该列出 Multi Action");
		let switch = actions
			.iter()
			.find(|a| a.uuid == "opendeck.multiaction_switch")
			.expect("动作库应该列出 Multi Action Switch");
		let random = actions
			.iter()
			.find(|a| a.uuid == "opendeck.randomaction")
			.expect("动作库应该列出 Random Action");
		assert_eq!(multi.states[0].text, "Multi Action");
		assert_eq!(switch.states[0].text, "Multi Action Switch");
		assert_eq!(switch.states.len(), 2);
		assert_eq!(random.states[0].text, "Random Action");
		assert!(
			!actions.iter().any(|a| a.name == "Toggle Action"),
			"官方没有独立的 Toggle Action；旧 opendeck.toggleaction 仅作为旧数据兼容保留"
		);
		assert!(multi.visible_in_action_list && switch.visible_in_action_list && random.visible_in_action_list);
	}
}
