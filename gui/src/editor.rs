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
}

impl ActionEditor {
    pub fn new(instance: ActionInstance, plugin_dir: Option<&PathBuf>) -> Self {
        let (schema, schema_path) = load_schema(&instance, plugin_dir);
        let original = instance.settings.clone();
        Self {
            instance,
            schema,
            schema_path,
            dirty: false,
            original,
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

        let mut changed = false;

        match &self.schema {
            Some(schema) => {
                let mut settings = self.instance.settings.clone();
                if !settings.is_object() {
                    settings = Value::Object(Default::default());
                }

                egui::ScrollArea::vertical()
                    .id_salt("editor_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if crate::schema_form::render(ui, schema, &mut settings)
                            == crate::schema_form::Edit::Changed
                        {
                            changed = true;
                        }
                    });

                if changed {
                    self.instance.settings = settings;
                    self.dirty = true;
                }
            }
            None => {
                ui.label(
                    egui::RichText::new("这个动作没有 settings-schema.json，直接编辑 JSON：")
                        .small()
                        .weak(),
                );
                let mut settings = self.instance.settings.clone();
                let mut text = serde_json::to_string_pretty(&settings).unwrap_or_default();
                egui::ScrollArea::vertical()
                    .id_salt("editor_raw")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut text)
                                    .desired_rows(16)
                                    .desired_width(f32::INFINITY)
                                    .code_editor(),
                            )
                            .changed()
                        {
                            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                                settings = v;
                                self.instance.settings = settings.clone();
                                self.dirty = true;
                            }
                        }
                    });
            }
        }

        ui.separator();
        let mut outcome = EditorOutcome::None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.dirty, egui::Button::new("应用"))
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
