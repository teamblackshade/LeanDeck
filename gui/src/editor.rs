//! 动作设置面板（替代 Property Inspector）。
//!
//! ## 数据来源
//!
//! 插件的 `settings-schema.json` 决定表单长什么样：
//!
//! 1. 动作的 `PropertyInspectorPath` 同目录下的 `settings-schema.json`
//! 2. Elgato 官方布局 `ea/<action>/settings-schema.json`
//! 3. 插件根目录的 `settings-schema.json`
//! 4. 都没有 → 原始 JSON 编辑器（不会丢数据）
//!
//! ## 写回
//!
//! 用户点「应用」时调 `set_instance_settings`，它会写 profile 并给插件发
//! `didReceiveSettings`，插件自己重绘键面。

use std::path::PathBuf;

use leandeck_core::shared::ActionInstance;
use serde_json::Value;

use crate::hotkey::{
    HotkeyCaptureEvent, HotkeyForm, HotkeyRecorder, HotkeyUiAction, apply_hotkey_ui_action,
    hotkey_form_ui, modifiers_label,
};

const HOTKEY_ACTION_UUID: &str = "com.elgato.streamdeck.system.hotkey";

/// 一次进行中的快捷键录制。
struct HotkeyRecordSession {
    /// 目标槽位（`HotkeyForm::slots` 下标）。
    slot: usize,
    recorder: HotkeyRecorder,
    /// 已经按下过的修饰键，用于录制中实时提示。
    preview: leandeck_core::hotkey::HotkeyModifiers,
}

/// 用户在面板上做了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorOutcome {
    /// 什么都没点。
    None,
    /// 点了「应用」。
    Apply,
    /// 点了「放弃」。
    Discard,
}

/// 一个动作的可编辑设置。
pub struct ActionEditor {
    /// 当前编辑中的实例（克隆，改完才写回）。
    pub instance: ActionInstance,
    /// 从插件目录读到的 schema。
    pub schema: Option<Value>,
    /// schema 来源（用于调试显示）。
    pub schema_path: Option<PathBuf>,
    /// 是否有未保存的改动。
    pub dirty: bool,
    /// 原始 settings，用于「放弃」时还原。
    original: Value,
    /// 原始 states（标题覆盖、背景色、是否显示标题），用于「放弃」时还原。
    original_states: Vec<leandeck_core::shared::ActionState>,
    /// 原始 JSON 文本框的内容。
    ///
    /// 存字符串而不是 `Value`：用户在编辑过程中会打出非法 JSON（少个括号），
    /// 那一刻不能拿它覆盖 `instance.settings`，否则一次误触就清空了配置。
    json_text: String,
    /// JSON 文本框的解析错误；`Some` 时禁止应用。
    json_error: Option<String>,
    /// 正在进行的 Hotkey 快捷键录制会话（低级键盘钩子）。
    hotkey_session: Option<HotkeyRecordSession>,
    /// 录制失败、组合键重复或按键不支持时显示的错误。
    hotkey_error: Option<String>,
}

/// 把 JSON 文本框的内容解析回 `Value`。
///
/// 抽成独立函数是为了能单测「非法输入不许覆盖设置」这条规则——这是
/// 整个面板里唯一会静默毁掉用户配置的地方。
fn parse_json_text(text: &str) -> Result<Value, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(v) => Ok(v),
        Err(e) => Err(format!("JSON 语法错误：{e}")),
    }
}

/// 「Open Application」动作的常用字段，避免让用户直接手写整段 JSON。
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenAppForm {
    path: String,
    args: String,
    app_name: String,
    bring_to_front: bool,
    quit_on_long_press: bool,
}

fn first_setting_string(settings: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = settings
            .get(*key)
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_matches('"'))
            .filter(|s| !s.is_empty())
        {
            return value.to_owned();
        }
    }
    String::new()
}

fn open_app_form_from_settings(settings: &Value) -> OpenAppForm {
    OpenAppForm {
        path: first_setting_string(settings, &["exec", "bundle_path", "bundle_id", "path", "app", "source"]),
        args: settings
            .get("args")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        app_name: settings
            .get("app_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        // 官方 Open Application 默认把已运行应用的主窗口切到前台。
        // 想让它保持后台时，可以在表单里取消勾选（保存为 false）。
        bring_to_front: settings
            .get("bring_to_front")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        quit_on_long_press: settings
            .get("long_press")
            .and_then(Value::as_str)
            .map(|s| s.eq_ignore_ascii_case("quit"))
            .unwrap_or(true),
    }
}

fn write_open_app_form(settings: &mut Value, form: &OpenAppForm) {
    if !settings.is_object() {
        *settings = Value::Object(Default::default());
    }
    let Some(object) = settings.as_object_mut() else {
        return;
    };
    let path = form.path.trim().trim_matches('"').trim();
    if path.is_empty() {
        object.remove("exec");
        object.remove("bundle_path");
        object.remove("bundle_id");
    } else {
        for key in ["exec", "bundle_path", "bundle_id"] {
            object.insert(key.to_owned(), Value::String(path.to_owned()));
        }
    }
    object.insert("args".to_owned(), Value::String(form.args.trim().to_owned()));
    let derived = if form.app_name.trim().is_empty() && !path.is_empty() {
        std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned()
    } else {
        form.app_name.trim().to_owned()
    };
    if !derived.is_empty() {
        object.insert("app_name".to_owned(), Value::String(derived));
    }
    // 保留用户在表单里的选择：旧 profile 的 `bring_to_front: true` 与新语义一致，
    // 显式设为 false 的键则继续留在后台。
    object.insert(
        "bring_to_front".to_owned(),
        Value::Bool(form.bring_to_front),
    );
    object.insert(
        "long_press".to_owned(),
        Value::String(if form.quit_on_long_press { "quit" } else { "" }.to_owned()),
    );
}

fn open_app_form_ui(ui: &mut egui::Ui, form: &mut OpenAppForm) -> bool {
    let before = form.clone();
    ui.label(
        egui::RichText::new("选择 .exe 或开始菜单 .lnk 快捷方式。应用升级改名后，快捷方式会自动跟随。")
            .small()
            .weak(),
    );
    ui.add_space(4.0);
    egui::Grid::new("open_app_form_grid")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label("应用路径");
            ui.add(
                egui::TextEdit::singleline(&mut form.path)
                    .desired_width(f32::INFINITY)
                    .hint_text(r"C:\...\App.exe 或 .lnk"),
            );
            ui.end_row();

            ui.label("启动参数");
            ui.add(
                egui::TextEdit::singleline(&mut form.args)
                    .desired_width(f32::INFINITY)
                    .hint_text("可选"),
            );
            ui.end_row();

            ui.label("显示名称");
            ui.add(
                egui::TextEdit::singleline(&mut form.app_name)
                    .desired_width(f32::INFINITY)
                    .hint_text("留空时取程序名"),
            );
            ui.end_row();
        });
    ui.add_space(2.0);
    ui.checkbox(
        &mut form.bring_to_front,
        "应用已运行时切到前台并聚焦窗口",
    );
    ui.checkbox(&mut form.quit_on_long_press, "长按退出应用");
    before != *form
}

impl ActionEditor {
    pub fn new(instance: ActionInstance, plugin_dir: Option<&PathBuf>) -> Self {
        let (schema, schema_path) = load_schema(&instance, plugin_dir);
        let original = instance.settings.clone();
        let original_states = instance.states.clone();
        // 文本框和 `instance.settings` 一开始必须一致：面板刚打开时两者若不同步，
        // 用户展开折叠区看到的是旧 JSON，一编辑就把刚在表单里改的内容悄悄覆盖掉。
        let json_text = serde_json::to_string_pretty(&instance.settings).unwrap_or_default();
        Self {
            instance,
            schema,
            schema_path,
            dirty: false,
            original,
            original_states,
            json_text,
            json_error: None,
            hotkey_session: None,
            hotkey_error: None,
        }
    }

    /// 把文本框内容同步进 `instance.settings`。
    ///
    /// 「非法 JSON 不许覆盖设置」这条规则只有这一个落点：两处文本框（有 schema 的
    /// 折叠区、无 schema 的整页）都走它。谁也别在别处自己写一份 `from_str` 再赋值，
    /// 否则漏掉一处就多一个能静默清空配置的入口。
    fn sync_settings_from_json_text(&mut self) {
        match parse_json_text(&self.json_text) {
            Ok(v) => {
                self.instance.settings = v;
                self.json_error = None;
                self.dirty = true;
            }
            // 解析失败时**什么都不动**：`instance.settings` 保持上一次合法值，
            // 只把错误挂出来让「应用」变灰。这里一旦顺手写个兜底（清空、
            // 或者 `unwrap_or_default`），用户打字打到一半少个括号就把整键
            // 配置毁了，而且不会报错——这是整个面板里唯一能静默毁配置的地方。
            Err(e) => {
                self.json_error = Some(e);
            }
        }
    }

    /// 是否正在录制 Hotkey（app 用它跳过 Delete / Ctrl+C 等键格快捷键）。
    pub fn is_recording_hotkey(&self) -> bool {
        self.hotkey_session.is_some()
    }

    /// 取消正在进行的 Hotkey 录制并清掉录制错误。切换页面、打开对话框、
    /// 窗口失焦、应用/放弃、关闭编辑器时都调用它，确保低级键盘钩子不会残留。
    pub fn cancel_hotkey_recording(&mut self) {
        self.hotkey_session = None;
        self.hotkey_error = None;
    }

    fn begin_hotkey_recording(&mut self, slot: usize) {
        self.hotkey_session = None;
        self.hotkey_error = None;
        match HotkeyRecorder::start() {
            Ok(recorder) => {
                self.hotkey_session = Some(HotkeyRecordSession {
                    slot,
                    recorder,
                    preview: leandeck_core::hotkey::HotkeyModifiers::NONE,
                });
            }
            Err(error) => {
                self.hotkey_error = Some(error);
            }
        }
    }

    /// Hotkey 动作的图形化编辑区：快捷键槽位、录制按钮、常用预设，以及
    /// 默认折叠的高级原始 JSON。返回本轮是否改动了 `settings`。
    fn hotkey_form_section(&mut self, ui: &mut egui::Ui, body_height: f32) -> bool {
        let mut settings = self.instance.settings.clone();
        if !settings.is_object() {
            settings = Value::Object(Default::default());
        }
        let mut changed = false;

        if self.hotkey_session.is_some() && !ui.ctx().input(|input| input.focused) {
            self.hotkey_session = None;
            self.hotkey_error = Some("已停止录制：窗口失去了焦点。".to_owned());
        }

        let events = self
            .hotkey_session
            .as_mut()
            .map(|session| session.recorder.poll())
            .unwrap_or_default();
        let mut restart_for_duplicate: Option<usize> = None;
        for event in events {
            match event {
                HotkeyCaptureEvent::Preview(modifiers) => {
                    if let Some(session) = self.hotkey_session.as_mut() {
                        session.preview = modifiers;
                    }
                }
                HotkeyCaptureEvent::Captured(chord) => {
                    let Some(slot) = self.hotkey_session.as_ref().map(|session| session.slot)
                    else {
                        continue;
                    };
                    let mut form = HotkeyForm::from_settings(&settings);
                    match form.set_chord(slot, chord) {
                        Ok(()) => {
                            form.write_settings(&mut settings);
                            changed = true;
                            self.hotkey_session = None;
                            self.hotkey_error = None;
                        }
                        Err(error) => {
                            self.hotkey_session = None;
                            restart_for_duplicate = Some(slot);
                            self.hotkey_error = Some(error);
                        }
                    }
                }
                HotkeyCaptureEvent::Unsupported(vk) => {
                    if let Some(session) = self.hotkey_session.as_ref() {
                        let suffix = if session.preview.any() {
                            format!(
                                "已记录修饰键：{}；请再按一个主键，或取消录制。",
                                modifiers_label(session.preview)
                            )
                        } else {
                            "请再按一个主键，或取消录制。".to_owned()
                        };
                        self.hotkey_error = Some(format!(
                            "暂不支持作为热键的按键（VK 0x{vk:02X}）。{suffix}"
                        ));
                    }
                }
                HotkeyCaptureEvent::Cancelled => {
                    self.hotkey_session = None;
                    self.hotkey_error = None;
                }
            }
        }

        if let Some(slot) = restart_for_duplicate {
            let duplicate_error = self.hotkey_error.take();
            self.begin_hotkey_recording(slot);
            if self.hotkey_session.is_some() {
                // 录制继续，让用户直接换一个组合键；错误提示保留。
                self.hotkey_error = duplicate_error;
            } else if self.hotkey_error.is_none() {
                self.hotkey_error = duplicate_error;
            }
        }

        let form = HotkeyForm::from_settings(&settings);
        let recording_slot = self.hotkey_session.as_ref().map(|session| session.slot);
        let preview = self
            .hotkey_session
            .as_ref()
            .map(|session| session.preview)
            .unwrap_or_else(|| leandeck_core::hotkey::HotkeyModifiers::NONE);
        let error = self.hotkey_error.clone();
        let mut ui_action = HotkeyUiAction::default();

        egui::ScrollArea::vertical()
            .id_salt("editor_hotkey")
            .auto_shrink([false, false])
            .max_height(body_height)
            .show(ui, |ui| {
                self.appearance_ui(ui);
                ui.add_space(4.0);
                ui_action = hotkey_form_ui(ui, &form, recording_slot, preview, error.as_deref());

                ui.add_space(6.0);
                egui::CollapsingHeader::new("原始 JSON")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "高级字段可在这里直接修改；合法 JSON 会与上面的快捷键表单同步。",
                            )
                            .small()
                            .weak(),
                        );
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut self.json_text)
                                .desired_rows(10)
                                .desired_width(f32::INFINITY)
                                .code_editor(),
                        );
                        if resp.changed() {
                            self.sync_settings_from_json_text();
                        }
                        if let Some(err) = &self.json_error {
                            ui.label(
                                egui::RichText::new(err)
                                    .small()
                                    .color(egui::Color32::from_rgb(230, 120, 110)),
                            );
                        }
                    });
            });

        if ui_action.cancel_recording {
            self.hotkey_session = None;
            self.hotkey_error = None;
        }
        if let Some(slot) = ui_action.start_slot
            && self.hotkey_session.is_none()
        {
            self.begin_hotkey_recording(slot);
        }

        let mut form = HotkeyForm::from_settings(&settings);
        match apply_hotkey_ui_action(&mut form, &ui_action) {
            Ok(true) => {
                form.write_settings(&mut settings);
                changed = true;
                self.hotkey_error = None;
            }
            Ok(false) => {}
            Err(error) => {
                self.hotkey_error = Some(error);
            }
        }

        if changed {
            self.instance.settings = settings;
            self.dirty = true;
            if self.json_error.is_none() {
                self.json_text =
                    serde_json::to_string_pretty(&self.instance.settings).unwrap_or_default();
            }
        }
        if self.hotkey_session.is_some() {
            // 低级键盘钩子拦截了按键，egui 不会因这些按键自行重绘；录制期间
            // 以 50ms 的节奏主动轮询 channel，录制完成/取消后停止请求。
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }
        changed
    }

    /// 官方属性面板常用的外观项：状态选择、标题、图标覆盖、颜色、对齐、字号、缩放、背景色。
    ///
    /// 直接改 `instance.states[index]`，Apply 时由 `set_instance_states` 写回并重绘。
    fn appearance_ui(&mut self, ui: &mut egui::Ui) {
        let state_count = self.instance.states.len();
        if state_count == 0 {
            return;
        }
        let mut changed = false;
        if state_count > 1 {
            let mut current = (self.instance.current_state as usize).min(state_count - 1);
            ui.horizontal(|ui| {
                ui.label("编辑状态");
                egui::ComboBox::from_id_salt("action_state_select")
                    .selected_text(format!("状态 {}", current + 1))
                    .show_ui(ui, |ui| {
                        for index in 0..state_count {
                            ui.selectable_value(&mut current, index, format!("状态 {}", index + 1));
                        }
                    });
                ui.label(egui::RichText::new("两态动作可分别设置图标与标题").small().weak());
            });
            if current != self.instance.current_state as usize {
                self.instance.current_state = current as u16;
                self.dirty = true;
            }
        }
        let index = (self.instance.current_state as usize).min(state_count - 1);
        let Some(state) = self.instance.states.get_mut(index) else {
            return;
        };
        egui::Grid::new("action_appearance_grid")
            .num_columns(2)
            .spacing([8.0, 6.0])
            .show(ui, |ui| {
                ui.label("按键标题");
                let mut title = state.text_override.clone().unwrap_or_default();
                let default_title = state.text.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut title)
                            .desired_width(f32::INFINITY)
                            .hint_text(if default_title.is_empty() {
                                "留空使用动作默认标题"
                            } else {
                                &default_title
                            }),
                    )
                    .changed()
                {
                    state.text_override = (!title.trim().is_empty()).then_some(title.trim().to_owned());
                    changed = true;
                }
                ui.end_row();

                ui.label("显示标题");
                if ui.checkbox(&mut state.show, "").changed() {
                    changed = true;
                }
                ui.end_row();

                ui.label("文字颜色");
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut state.colour)
                            .desired_width(f32::INFINITY)
                            .hint_text("#FFFFFF"),
                    )
                    .changed()
                {
                    changed = true;
                }
                ui.end_row();

                ui.label("标题对齐");
                let mut alignment = state.alignment.to_lowercase();
                egui::ComboBox::from_id_salt("action_title_alignment")
                    .selected_text(match alignment.as_str() {
                        "top" => "顶部",
                        "bottom" => "底部",
                        _ => "居中",
                    })
                    .show_ui(ui, |ui| {
                        if ui.selectable_value(&mut alignment, "top".to_owned(), "顶部").changed()
                            || ui.selectable_value(&mut alignment, "middle".to_owned(), "居中").changed()
                            || ui.selectable_value(&mut alignment, "bottom".to_owned(), "底部").changed()
                        {
                            state.alignment = alignment.clone();
                            changed = true;
                        }
                    });
                ui.end_row();

                ui.label("字号");
                let mut size = state.size.0;
                if ui
                    .add(egui::DragValue::new(&mut size).range(6..=96).suffix(" px"))
                    .changed()
                {
                    state.size = leandeck_core::shared::FontSize(size);
                    changed = true;
                }
                ui.end_row();

                ui.label("图标缩放");
                let mut scale = state.image_scale.max(10).min(200);
                if ui
                    .add(egui::DragValue::new(&mut scale).range(10..=200).suffix(" %"))
                    .changed()
                {
                    state.image_scale = scale;
                    changed = true;
                }
                ui.end_row();

                ui.label("背景色");
                let hint = if state.background_colour.is_empty() || state.background_colour == "#000000" {
                    "空或 #000000 表示默认深灰".to_owned()
                } else {
                    state.background_colour.clone()
                };
                let mut colour = state.background_colour.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut colour)
                            .desired_width(f32::INFINITY)
                            .hint_text(hint),
                    )
                    .changed()
                {
                    state.background_colour = colour.trim().to_owned();
                    changed = true;
                }
                ui.end_row();

                ui.label("图标覆盖");
                ui.horizontal(|ui| {
                    let current = state
                        .image_override
                        .as_deref()
                        .and_then(|path| std::path::Path::new(path).file_name())
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "使用动作默认图标".to_owned());
                    ui.label(egui::RichText::new(current).small());
                    if ui.small_button("选择文件…").clicked()
                        && let Some(path) = leandeck_core::ui_sink::ui().pick_file("选择按键图标（PNG / JPEG / GIF / BMP）")
                    {
                        state.image_override = Some(path.to_string_lossy().into_owned());
                        changed = true;
                    }
                    if state.image_override.is_some() && ui.small_button("清除").clicked() {
                        state.image_override = None;
                        changed = true;
                    }
                });
                ui.end_row();
            });
        if changed {
            self.dirty = true;
        }
        ui.add_space(6.0);
        ui.separator();
    }

    /// 渲染表单。
    #[cfg(test)]
    pub fn ui(&mut self, ui: &mut egui::Ui) -> EditorOutcome {
        self.ui_with_bottom_reserve(ui, 0.0)
    }

    /// 渲染表单，并为调用方在面板底部追加的操作行预留 `reserved_bottom` 高度。
    ///
    /// 底部按键设置面板除了「应用 / 放弃」外，还有「测试按下 / 删除此键 /
    /// 打开插件面板」一行。调用方把这一行的高度传进来，正文滚动区就会少占
    /// 对应空间，两行按钮始终留在可见区域内。
    pub fn ui_with_bottom_reserve(&mut self, ui: &mut egui::Ui, reserved_bottom: f32) -> EditorOutcome {
        ui.horizontal(|ui| {
            ui.heading(&self.instance.action.name);
        });
        ui.label(
            egui::RichText::new(&self.instance.action.uuid)
                .small()
                .weak(),
        );
        if !self.instance.action.tooltip.is_empty() {
            ui.label(egui::RichText::new(&self.instance.action.tooltip).small().weak());
        }
        ui.separator();

        // 标题、UUID、说明和分隔线画完后，再按剩余高度给正文滚动区定高。
        // 不能像旧实现那样在画标题前就算 `body_height`：标题和调用方追加的
        // 底部操作行都要占高度，不扣掉就会把「应用 / 放弃」挤出面板下沿。
        let action_row_height = ui.spacing().interact_size.y
            + ui.spacing().item_spacing.y * 3.0
            + 24.0;
        let body_height = (ui.available_height() - reserved_bottom.max(0.0) - action_row_height).max(60.0);

        let mut changed = false;

        // 克隆一份 schema 再匹配：下面的折叠区要调 `&mut self` 的方法，
        // 直接 `match &self.schema` 会让 `self` 在整个分支里被借住，编译器不允许。
        // schema 是几十行的 JSON，每帧克隆一次的代价远小于拆分成两个函数。
        let schema = self.schema.clone();

        match schema {
            Some(schema) => {
                let mut settings = self.instance.settings.clone();
                if !settings.is_object() {
                    settings = Value::Object(Default::default());
                }

                egui::ScrollArea::vertical()
                    .id_salt("editor_scroll")
                    .auto_shrink([false, false])
                    .max_height(body_height)
                    .show(ui, |ui| {
                        self.appearance_ui(ui);
                        if crate::schema_form::render(ui, &schema, &mut settings)
                            == crate::schema_form::Edit::Changed
                        {
                            changed = true;
                        }

                        if changed {
                            self.instance.settings = settings;
                            self.dirty = true;
                            // 表单改完就把文本框重新对齐：否则用户接着去折叠区动一个字符，
                            // 会拿改动前的旧文本把刚在表单里改的内容整份覆盖——这是另一条
                            // 静默丢配置的路。只在没有解析错误时刷新，免得冲掉用户正在敲的
                            // 半截 JSON。
                            if self.json_error.is_none() {
                                self.json_text = serde_json::to_string_pretty(
                                    &self.instance.settings,
                                )
                                .unwrap_or_default();
                            }
                        }

                        // 折叠区放在滚动区**内部**：它在滚动区外面的话，滚动区已经占满
                        // 剩余高度，折叠区会被排到看不见的地方。
                        ui.add_space(6.0);
                        egui::CollapsingHeader::new("原始 JSON")
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "高级字段可在这里直接修改；合法 JSON 会与上面的表单同步。",
                                    )
                                    .small()
                                    .weak(),
                                );
                                let resp = ui.add(
                                    egui::TextEdit::multiline(&mut self.json_text)
                                        .desired_rows(12)
                                        .desired_width(f32::INFINITY)
                                        .code_editor(),
                                );
                                if resp.changed() {
                                    self.sync_settings_from_json_text();
                                }
                                if let Some(err) = &self.json_error {
                                    ui.label(
                                        egui::RichText::new(err)
                                            .small()
                                            .color(egui::Color32::from_rgb(230, 120, 110)),
                                    );
                                }
                            });
                    });
            }
            None if self.instance.action.uuid == HOTKEY_ACTION_UUID => {
                // 录制表单自己维护 settings / dirty / 原始 JSON 同步。
                let _ = self.hotkey_form_section(ui, body_height);
            }
            None if self.instance.action.uuid == "com.elgato.streamdeck.system.openapp" => {
                let mut settings = self.instance.settings.clone();
                if !settings.is_object() {
                    settings = Value::Object(Default::default());
                }
                egui::ScrollArea::vertical()
                    .id_salt("editor_open_app")
                    .auto_shrink([false, false])
                    .max_height(body_height)
                    .show(ui, |ui| {
                        self.appearance_ui(ui);
                        let mut form = open_app_form_from_settings(&settings);
                        if open_app_form_ui(ui, &mut form) {
                            write_open_app_form(&mut settings, &form);
                            changed = true;
                        }
                        if changed {
                            self.instance.settings = settings.clone();
                            self.dirty = true;
                            if self.json_error.is_none() {
                                self.json_text = serde_json::to_string_pretty(&self.instance.settings)
                                    .unwrap_or_default();
                            }
                        }

                        ui.add_space(6.0);
                        egui::CollapsingHeader::new("原始 JSON")
                            .default_open(false)
                            .show(ui, |ui| {
                                let resp = ui.add(
                                    egui::TextEdit::multiline(&mut self.json_text)
                                        .desired_rows(10)
                                        .desired_width(f32::INFINITY)
                                        .code_editor(),
                                );
                                if resp.changed() {
                                    self.sync_settings_from_json_text();
                                }
                                if let Some(err) = &self.json_error {
                                    ui.label(
                                        egui::RichText::new(err)
                                            .small()
                                            .color(egui::Color32::from_rgb(230, 120, 110)),
                                    );
                                }
                            });
                    });
            }
            None => {
                egui::ScrollArea::vertical()
                    .id_salt("editor_raw")
                    .auto_shrink([false, false])
                    .max_height(body_height)
                    .show(ui, |ui| {
                        self.appearance_ui(ui);
                        ui.label(
                            egui::RichText::new("这个动作没有 settings-schema.json，直接编辑 JSON：")
                                .small()
                                .weak(),
                        );
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut self.json_text)
                                .desired_rows(16)
                                .desired_width(f32::INFINITY)
                                .code_editor(),
                        );
                        if resp.changed() {
                            self.sync_settings_from_json_text();
                        }
                        if let Some(err) = &self.json_error {
                            ui.label(
                                egui::RichText::new(err)
                                    .small()
                                    .color(egui::Color32::from_rgb(230, 120, 110)),
                            );
                        }
                    });
            }
        }

        // 按钮行在正文之后画。
        //
        // 正文已经被 `max_height(body_height)` 收窄，所以这里一定还有空间。
        // 把 `outcome` 的赋值放在最后不影响语义：它只在这一帧结束时被读。
        let mut outcome = EditorOutcome::None;
        ui.add_space(4.0);
        ui.separator();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    self.dirty && self.json_error.is_none(),
                    egui::Button::new("应用"),
                )
                .clicked()
            {
                self.cancel_hotkey_recording();
                self.dirty = false;
                outcome = EditorOutcome::Apply;
            }
            if ui
                .add_enabled(self.dirty, egui::Button::new("放弃"))
                .clicked()
            {
                self.cancel_hotkey_recording();
                self.instance.settings = self.original.clone();
                self.instance.states = self.original_states.clone();
                // 文本框也要一起回滚：只还原 settings 会让面板显示一份用户已经
                // 放弃的 JSON，下一次编辑又把它写回去，「放弃」就等于没放弃。
                self.json_text = serde_json::to_string_pretty(&self.original).unwrap_or_default();
                self.json_error = None;
                self.dirty = false;
                outcome = EditorOutcome::Discard;
            }
            if self.dirty {
                ui.label(egui::RichText::new("● 未保存").small().color(egui::Color32::from_rgb(230, 170, 60)));
            } else if let Some(p) = &self.schema_path {
                ui.label(
                    egui::RichText::new(format!(
                        "schema: {}",
                        p.file_name().unwrap_or_default().to_string_lossy()
                    ))
                    .small()
                    .weak(),
                );
            } else if self.schema.is_some() {
                ui.label(egui::RichText::new("内置表单").small().weak());
            } else {
                ui.label(egui::RichText::new("无 schema").small().weak());
            }
        });

        outcome
    }
}

/// 找 schema：动作级目录 → `ea/<action>` → 插件根。
fn load_schema(
    instance: &ActionInstance,
    plugin_dir: Option<&PathBuf>,
) -> (Option<Value>, Option<PathBuf>) {
    // Hotkey 的录制控件是自定义表单，不走 schema_form；即使插件目录里
    // 意外存在同名 schema，也优先用能直接按键录制的图形界面。
    if instance.action.uuid == HOTKEY_ACTION_UUID {
        return (None, None);
    }

    // 内置动作在插件目录里没有 schema；用 core 提供的官方表单子集。
    if let Some(schema) =
        leandeck_core::builtin_schema::settings_schema(&instance.action.uuid)
    {
        return (Some(schema), None);
    }

    let Some(dir) = plugin_dir else {
        return (None, None);
    };

    let action_short = instance
        .action
        .uuid
        .rsplit('.')
        .next()
        .unwrap_or("action")
        .to_owned();

    let mut candidates: Vec<PathBuf> = Vec::new();

    if !instance.action.property_inspector.is_empty() {
        let pi = PathBuf::from(&instance.action.property_inspector);
        if let Some(parent) = pi.parent() {
            candidates.push(parent.join("settings-schema.json"));
        }
    }

    candidates.push(dir.join("ea").join(&action_short).join("settings-schema.json"));
    candidates.push(dir.join("settings-schema.json"));

    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                return (Some(v), Some(path));
            }
        }
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个带 schema 的编辑器，用于布局测试。
    fn editor_with_schema() -> ActionEditor {
        let mut inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "截图", "UUID": "com.test.shot", "States": [] },
            "context": "d.p.Keypad.7.0",
            "states": [],
            "current_state": 0,
            "settings": { "Hotkeys": [ { "NativeCode": 42 } ] }
        }))
        .unwrap();
        // 测试不该去碰真实插件目录，schema 直接塞进去。
        inst.action.states = vec![];
        let mut ed = ActionEditor::new(inst, None);
        ed.schema = Some(serde_json::json!({
            "type": "object",
            "properties": { "Hotkeys": { "type": "string" } }
        }));
        ed
    }

    /// 在离屏 context 里把面板跑几帧，返回最后一帧的 (可用区, 内容区)。
    fn run_editor(ed: &mut ActionEditor) -> (egui::Rect, egui::Rect) {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1400.0, 900.0),
        ));
        let mut avail = egui::Rect::NOTHING;
        let mut content = egui::Rect::NOTHING;
        for _ in 0..3 {
            let _ = ctx.run(raw.clone(), |ctx| {
                egui::SidePanel::right("probe")
                    .default_width(330.0)
                    .show(ctx, |ui| {
                        avail = ui.available_rect_before_wrap();
                        let _ = ed.ui(ui);
                        content = ui.min_rect();
                    });
            });
        }
        (avail, content)
    }

    /// 构造一个**没有** schema 的编辑器。
    ///
    /// 这条分支必须单独测：没有 schema 时正文是一整块 JSON 文本框，
    /// 比有 schema 时高得多，按钮最容易在这一支被挤出去。实际程序里
    /// 出问题的正是这一支。
    fn editor_without_schema() -> ActionEditor {
        let inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Raw plugin", "UUID": "com.test.raw-settings", "States": [] },
            "context": "d.p.Keypad.7.0",
            "states": [],
            "current_state": 0,
            "settings": { "Hotkeys": [ { "NativeCode": 42 } ] }
        }))
        .unwrap();
        let mut ed = ActionEditor::new(inst, None);
        ed.schema = None;
        ed
    }

    fn editor_hotkey() -> ActionEditor {
        let inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Hotkey", "UUID": HOTKEY_ACTION_UUID, "States": [] },
            "context": "d.p.Keypad.7.0",
            "states": [],
            "current_state": 0,
            "settings": {
                "Coalesce": true,
                "Hotkeys": [
                    { "KeyCmd": true, "KeyCtrl": false, "KeyModifiers": 9, "KeyOption": false, "KeyShift": true, "NativeCode": 83, "QTKeyCode": 83, "VKeyCode": -1 },
                    { "NativeCode": 146 }, {}, {}
                ]
            }
        }))
        .unwrap();
        ActionEditor::new(inst, None)
    }

    fn editor_open_app() -> ActionEditor {
        let inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Open Application", "UUID": "com.elgato.streamdeck.system.openapp", "States": [] },
            "context": "d.p.Keypad.0.0",
            "states": [],
            "current_state": 0,
            "settings": {}
        }))
        .unwrap();
        let mut ed = ActionEditor::new(inst, None);
        ed.schema = None;
        ed
    }

    #[test]
    fn buttons_stay_inside_the_panel() {
        // 正文的 ScrollArea 会吃掉所有剩余高度，按钮行排在它后面时会被挤出
        // 面板下沿、根本点不到——这个测试钉住「保存入口必须可见」。
        //
        // 两支都要测。没有 schema 时正文是一整块 JSON 文本框，比有 schema
        // 时高得多；实际程序里按钮消失的正是这一支，只测有 schema 的分支
        // 会让这个 bug 整个漏过去。
        for (label, mut ed) in [
            ("有 schema", editor_with_schema()),
            ("无 schema", editor_without_schema()),
            ("Open Application", editor_open_app()),
            ("Hotkey 录制表单", editor_hotkey()),
        ] {
            let (avail, content) = run_editor(&mut ed);
            assert!(
                avail.contains_rect(content),
                "{label}: 面板内容溢出，按钮被裁掉: avail={avail:?} content={content:?}"
            );
        }
    }

    #[test]
    fn builtin_actions_get_a_form_instead_of_raw_json() {
        let inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Go to Page", "UUID": "com.elgato.streamdeck.page.goto", "States": [] },
            "context": "d.p.Keypad.0.0",
            "states": [],
            "current_state": 0,
            "settings": {}
        }))
        .unwrap();
        let editor = ActionEditor::new(inst, None);
        let schema = editor.schema.expect("Go to Page 应该有内置表单");
        assert_eq!(schema["properties"]["PageIndex"]["type"], "integer");
    }

    #[test]
    fn hotkey_action_uses_recorder_form_not_raw_json_even_with_plugin_schema() {
        let inst: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Hotkey", "UUID": HOTKEY_ACTION_UUID, "States": [] },
            "context": "d.p.Keypad.0.0",
            "states": [],
            "current_state": 0,
            "settings": {}
        }))
        .unwrap();
        let ed = ActionEditor::new(inst.clone(), None);
        assert!(ed.schema.is_none(), "Hotkey 必须走自定义录制表单");
        assert!(ed.schema_path.is_none());

        // 即使插件目录意外有 schema，也不能绕过录制器退化成 JSON。
        let dir = std::env::temp_dir().join(format!(
            "leandeck-hotkey-schema-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings-schema.json"),
            r#"{"type":"object","properties":{"Hotkeys":{"type":"string"}}}"#,
        )
        .unwrap();
        let ed = ActionEditor::new(inst, Some(&dir));
        assert!(ed.schema.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkey_editor_writes_official_slots_and_preserves_unrelated_fields() {
        let mut ed = editor_hotkey();
        assert!(!ed.is_recording_hotkey());
        let mut form = HotkeyForm::from_settings(&ed.instance.settings);
        assert_eq!(
            form.slots[0],
            Some(leandeck_core::hotkey::HotkeyChord {
                vk: 0x53,
                modifiers: leandeck_core::hotkey::HotkeyModifiers {
                    ctrl: false,
                    shift: true,
                    alt: false,
                    cmd: true,
                },
            })
        );
        form.slots[1] = Some(leandeck_core::hotkey::HotkeyChord {
            vk: 0x73,
            modifiers: leandeck_core::hotkey::HotkeyModifiers {
                ctrl: false,
                shift: false,
                alt: true,
                cmd: false,
            },
        });
        let mut settings = ed.instance.settings.clone();
        settings["Unrelated"] = serde_json::json!("keep");
        form.write_settings(&mut settings);
        ed.instance.settings = settings.clone();

        assert_eq!(settings["Unrelated"], "keep");
        assert_eq!(settings["Hotkeys"][0]["NativeCode"], 83);
        assert_eq!(settings["Hotkeys"][0]["KeyModifiers"], 9);
        assert_eq!(settings["Hotkeys"][1]["NativeCode"], 0x73);
        assert_eq!(settings["Hotkeys"][1]["KeyOption"], true);
        assert_eq!(settings["Hotkeys"][1]["KeyModifiers"], 4);
        assert_eq!(settings["Hotkeys"][2]["NativeCode"], 146);
        assert_eq!(settings["Hotkeys"][3]["NativeCode"], 146);
    }

    #[test]
    fn cancelling_hotkey_recording_resets_session_and_error() {
        let mut ed = editor_hotkey();
        ed.hotkey_error = Some("测试错误".to_owned());
        ed.cancel_hotkey_recording();
        assert!(!ed.is_recording_hotkey());
        assert!(ed.hotkey_error.is_none());
    }

    #[test]
    fn invalid_json_is_rejected() {
        // 少一个右括号：必须报错，不能返回一个「能用的」值。
        assert!(parse_json_text(r#"{"a": 1"#).is_err());
    }

    #[test]
    fn valid_json_round_trips() {
        let v = parse_json_text(r#"{"a": 1}"#).unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn invalid_json_leaves_settings_untouched() {
        // 走面板里真正的那条路径（`sync_settings_from_json_text`），而不是在测试里
        // 另写一份 `if let Ok`：只有测到真代码，才挡得住以后有人改成 `unwrap_or_default`
        // 之类的兜底——那会把配置换成空值，而且不报错。
        let mut ed = editor_with_schema();
        let before = ed.instance.settings.clone();
        ed.json_text = r#"{"Hotkeys": [{"NativeCode": 4"#.to_owned();

        ed.sync_settings_from_json_text();

        assert_eq!(ed.instance.settings, before, "非法 JSON 覆盖了设置");
        assert!(ed.json_error.is_some(), "非法 JSON 没有报错");
        assert!(!ed.dirty, "非法输入不该被当成待保存的改动");
    }

    #[test]
    fn valid_json_updates_settings_and_clears_error() {
        let mut ed = editor_with_schema();
        ed.json_text = r#"{"Hotkeys": [{"NativeCode": 7}]}"#.to_owned();

        ed.sync_settings_from_json_text();

        assert_eq!(ed.instance.settings["Hotkeys"][0]["NativeCode"], 7);
        assert!(ed.json_error.is_none());
        assert!(ed.dirty);
    }

    #[test]
    fn open_app_form_roundtrips_into_launch_settings() {
        let mut settings = serde_json::json!({
            "exec": r"C:\Old\App.exe",
            "bundle_path": r"C:\Old\App.exe",
            "source": r"C:\Start Menu\App.lnk",
            "bring_to_front": false,
            "long_press": "nothing"
        });
        let mut form = open_app_form_from_settings(&settings);
        assert_eq!(form.path, r"C:\Old\App.exe");
        assert!(!form.bring_to_front);
        assert!(!form.quit_on_long_press);

        form.path = r"C:\New\renamed-app.exe".into();
        form.args = "--new-window".into();
        form.app_name = "OpenCode".into();
        form.bring_to_front = true;
        form.quit_on_long_press = true;
        write_open_app_form(&mut settings, &form);

        assert_eq!(settings["exec"], r"C:\New\renamed-app.exe");
        assert_eq!(settings["bundle_path"], r"C:\New\renamed-app.exe");
        assert_eq!(settings["bundle_id"], r"C:\New\renamed-app.exe");
        assert_eq!(settings["args"], "--new-window");
        assert_eq!(settings["app_name"], "OpenCode");
        assert_eq!(
            settings["bring_to_front"], true,
            "表单里勾选的切前台选项必须保存为 true（不能再强制写成 false）"
        );
        assert_eq!(settings["long_press"], "quit");
        assert_eq!(settings["source"], r"C:\Start Menu\App.lnk", "原快捷方式字段应保留");
    }

    #[test]
    fn open_app_form_defaults_bring_to_front_to_true() {
        let form = open_app_form_from_settings(&serde_json::json!({}));
        assert!(form.bring_to_front, "缺省应与官方一致：已运行时切到前台并聚焦窗口");
    }

    #[test]
    fn open_app_form_keeps_explicit_bring_to_front_false() {
        let mut settings = serde_json::json!({
            "exec": r"C:\Old\App.exe",
            "bring_to_front": false
        });
        let mut form = open_app_form_from_settings(&settings);
        assert!(!form.bring_to_front, "显式关闭的键应保持后台");

        form.args = "--flag".into();
        write_open_app_form(&mut settings, &form);

        assert_eq!(settings["bring_to_front"], false);
        assert_eq!(settings["args"], "--flag");
        assert_eq!(settings["exec"], r"C:\Old\App.exe");
    }

    #[test]
    fn open_app_form_keeps_legacy_bring_to_front_true() {
        let mut settings = serde_json::json!({
            "exec": r"C:\Old\App.exe",
            "bring_to_front": true
        });
        let mut form = open_app_form_from_settings(&settings);
        assert!(form.bring_to_front, "旧 profile 的 true 应读入并继续生效");

        form.args = "--flag".into();
        write_open_app_form(&mut settings, &form);

        assert_eq!(settings["bring_to_front"], true);
        assert_eq!(settings["exec"], r"C:\Old\App.exe");
    }

    #[test]
    fn open_app_form_derives_name_from_new_path_when_empty() {
        let mut settings = serde_json::json!({});
        let mut form = open_app_form_from_settings(&settings);
        form.path = r"C:\Apps\opencode-desktop.exe".into();
        write_open_app_form(&mut settings, &form);
        assert_eq!(settings["app_name"], "opencode-desktop");
    }
}
