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
    /// 原始 JSON 文本框的内容。
    ///
    /// 存字符串而不是 `Value`：用户在编辑过程中会打出非法 JSON（少个括号），
    /// 那一刻不能拿它覆盖 `instance.settings`，否则一次误触就清空了配置。
    json_text: String,
    /// JSON 文本框的解析错误；`Some` 时禁止应用。
    json_error: Option<String>,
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

impl ActionEditor {
    pub fn new(instance: ActionInstance, plugin_dir: Option<&PathBuf>) -> Self {
        let (schema, schema_path) = load_schema(&instance, plugin_dir);
        let original = instance.settings.clone();
        // 文本框和 `instance.settings` 一开始必须一致：面板刚打开时两者若不同步，
        // 用户展开折叠区看到的是旧 JSON，一编辑就把刚在表单里改的内容悄悄覆盖掉。
        let json_text = serde_json::to_string_pretty(&instance.settings).unwrap_or_default();
        Self {
            instance,
            schema,
            schema_path,
            dirty: false,
            original,
            json_text,
            json_error: None,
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

    /// 渲染表单。
    pub fn ui(&mut self, ui: &mut egui::Ui) -> EditorOutcome {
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

        // 按钮行放进底部的 `TopBottomPanel`，而不是排在正文后面。
        //
        // 正文用 `ScrollArea` 且 `auto_shrink([false, false])`，它会吃掉所有剩余高度；
        // 按钮排在它后面就会被挤到面板下沿之外（实测内容高 955、面板只有 898），
        // 用户根本点不到「应用」——面板里唯一能保存的入口。先把底部区域占下来，
        // 正文就只能在上方滚动。
        let mut outcome = EditorOutcome::None;
        egui::TopBottomPanel::bottom("editor_actions").show_inside(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        self.dirty && self.json_error.is_none(),
                        egui::Button::new("应用"),
                    )
                    .clicked()
                {
                    self.dirty = false;
                    outcome = EditorOutcome::Apply;
                }
                if ui
                    .add_enabled(self.dirty, egui::Button::new("放弃"))
                    .clicked()
                {
                    self.instance.settings = self.original.clone();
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
                } else {
                    ui.label(egui::RichText::new("无 schema").small().weak());
                }
            });
        });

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
                    .show(ui, |ui| {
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
                                        "schema 覆盖不到的字段在这里改，比如 hotkey 的 NativeCode。",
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
            None => {
                ui.label(
                    egui::RichText::new("这个动作没有 settings-schema.json，直接编辑 JSON：")
                        .small()
                        .weak(),
                );
                // 这里也走 `self.json_text`：原来每帧从 settings 重建的局部 String
                // 会吃掉光标位置和还没写完整的非法文本，用户每敲一个字就跳回去。
                egui::ScrollArea::vertical()
                    .id_salt("editor_raw")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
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

        outcome
    }
}

/// 找 schema：动作级目录 → `ea/<action>` → 插件根。
fn load_schema(
    instance: &ActionInstance,
    plugin_dir: Option<&PathBuf>,
) -> (Option<Value>, Option<PathBuf>) {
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
        // `TopBottomPanel` 的高度取自上一帧（`PanelState`），所以首帧必然偏小、正文会多占
        // 几像素。真实程序每帧都跑，量稳定态才说明用户看到的布局，故连跑三帧取最后一帧。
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

    #[test]
    fn buttons_stay_inside_the_panel() {
        // 正文的 ScrollArea 是 `auto_shrink([false, false])`，会吃掉所有剩余高度。
        // 按钮行曾经排在它后面，于是被挤出面板下沿、根本点不到——这个测试就是
        // 钉住「保存入口必须可见」这条，防止有人把按钮挪回正文末尾。
        let mut ed = editor_with_schema();
        let (avail, content) = run_editor(&mut ed);
        assert!(
            avail.contains_rect(content),
            "面板内容溢出，按钮可能被裁掉: avail={avail:?} content={content:?}"
        );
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
}
