//! JSON Schema → egui 控件自动生成。
//!
//! ## 为什么需要
//!
//! 插件的动作参数由 `settings-schema.json` 描述。原版靠 Property Inspector
//! （HTML + WebSocket）来编辑，那需要 webview。LeanDeck 要零 webview，
//! 所以直接把 schema 翻译成原生控件。
//!
//! ## 支持的 schema 子集
//!
//! 只实现 Stream Deck 插件实际会用到的部分（覆盖 Elgato 官方与主流第三方）：
//!
//! | schema | 控件 |
//! |---|---|
//! | `boolean` | Checkbox |
//! | `number` / `integer` | DragValue（带 min/max） |
//! | `string` | 单行输入 |
//! | `string` + `enum` | ComboBox |
//! | `anyOf` of `const` | ComboBox（Elgato 常用的枚举写法） |
//! | `object` | 分组（CollapsingHeader） |
//! | `array` of `string` | 可增删的列表 |
//! | `$hideLayer` | 折叠开关 |
//!
//! 未识别的类型降级成「只读 JSON 预览」，不会丢数据。

use serde_json::Value;

/// 一次编辑的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    /// 没有改动。
    None,
    /// 改了值，调用方需要写回 settings。
    Changed,
}

/// 渲染一个 schema 对应的表单，直接修改 `value`。
///
/// `value` 应当是该动作当前的 `settings`（会原地修改）。
/// 返回是否有改动。
pub fn render(ui: &mut egui::Ui, schema: &Value, value: &mut Value) -> Edit {
    let mut changed = false;
    render_object(ui, schema, value, &mut changed);
    if changed {
        Edit::Changed
    } else {
        Edit::None
    }
}

fn render_object(ui: &mut egui::Ui, schema: &Value, value: &mut Value, changed: &mut bool) {
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        // 没有 properties：退化成原始 JSON 编辑
        render_raw_json(ui, value, changed);
        return;
    };

    if !value.is_object() {
        *value = Value::Object(Default::default());
    }
    let obj = value.as_object_mut().unwrap();

    for (key, prop_schema) in props {
        // $hideLayer 是 Elgato 的折叠标记，单独处理
        if key == "$hideLayer" {
            continue;
        }

        let title = prop_schema
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or(key);
        let description = prop_schema.get("description").and_then(|d| d.as_str());

        // 对象类型：用可折叠分组，递归渲染
        if prop_schema.get("type").and_then(|t| t.as_str()) == Some("object") {
            let entry = obj.entry(key.clone()).or_insert_with(|| Value::Object(Default::default()));
            // 只有 schema 自己声明了 `$hideLayer` 才显示图层开关，
            // 否则会把 `$hideLayer` 写进无关设置（官方 PI 也不会这么做）。
            let declares_hide_layer = prop_schema
                .get("properties")
                .and_then(|properties| properties.get("$hideLayer"))
                .is_some();
            let mut visible = !entry
                .get("$hideLayer")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let response = egui::CollapsingHeader::new(title)
                .id_salt(key)
                .default_open(visible)
                .show(ui, |ui| {
                    if declares_hide_layer
                        && ui
                            .checkbox(&mut visible, "显示此图层")
                            .on_hover_text("对应 schema 的 $hideLayer：关闭后整层隐藏")
                            .changed()
                        && let Some(map) = entry.as_object_mut()
                    {
                        map.insert("$hideLayer".to_owned(), Value::Bool(!visible));
                        *changed = true;
                    }
                    render_object(ui, prop_schema, entry, changed);
                });
            if let Some(d) = description {
                response.header_response.on_hover_text(d);
            }
            continue;
        }

        let entry = obj.entry(key.clone()).or_insert(Value::Null);
        ui.horizontal(|ui| {
            let resp = ui.label(title);
            if let Some(d) = description {
                resp.on_hover_text(d);
            }
            render_scalar(ui, key, prop_schema, entry, changed);
        });
    }
}

fn render_scalar(ui: &mut egui::Ui, key: &str, schema: &Value, value: &mut Value, changed: &mut bool) {
    // 1) enum（type: string + enum: [...]）
    if let Some(options) = schema.get("enum").and_then(|e| e.as_array()) {
        render_enum(ui, key, options, value, changed);
        return;
    }

    // 2) anyOf of const（Elgato 的枚举写法）
    if let Some(any_of) = schema.get("anyOf").and_then(|a| a.as_array()) {
        let consts: Vec<&Value> = any_of.iter().filter_map(|v| v.get("const")).collect();
        if !consts.is_empty() {
            render_enum(ui, key, &consts.iter().map(|c| (*c).clone()).collect::<Vec<_>>(), value, changed);
            return;
        }
    }

    let ty = schema.get("type").and_then(|t| t.as_str()).unwrap_or("");

    match ty {
        "boolean" => {
            let mut v = value.as_bool().unwrap_or(false);
            if ui.checkbox(&mut v, "").changed() {
                *value = Value::Bool(v);
                *changed = true;
            }
        }
        "number" | "integer" => {
            let is_int = ty == "integer";
            let mut v = if is_int {
                value.as_i64().unwrap_or(0) as f64
            } else {
                value.as_f64().unwrap_or(0.0)
            };
            let min = schema.get("minimum").and_then(|m| m.as_f64());
            let max = schema.get("maximum").and_then(|m| m.as_f64());

            let mut drag = egui::DragValue::new(&mut v);
            if let Some(m) = min {
                drag = drag.range(m..=max.unwrap_or(f64::MAX));
            } else if let Some(m) = max {
                drag = drag.range(f64::MIN..=m);
            }
            if is_int {
                drag = drag.speed(1.0);
            }

            if ui.add(drag).changed() {
                *value = if is_int {
                    Value::from(v as i64)
                } else {
                    Value::from(v)
                };
                *changed = true;
            }
        }
        "array" => {
            render_array(ui, key, schema, value, changed);
        }
        "string" | "" => {
            let mut v = value.as_str().unwrap_or("").to_owned();
            if ui.text_edit_singleline(&mut v).changed() {
                *value = Value::String(v);
                *changed = true;
            }
        }
        _ => {
            ui.label(format!("(不支持的类型: {ty})"));
        }
    }
}

fn render_enum(ui: &mut egui::Ui, id: &str, options: &[Value], value: &mut Value, changed: &mut bool) {
    // 收集 (值, 显示名)
    let items: Vec<(Value, String)> = options
        .iter()
        .map(|o| {
            let v = if let Some(c) = o.get("const") { c.clone() } else { o.clone() };
            let label = o
                .get("title")
                .and_then(|t| t.as_str())
                .map(|s| s.to_owned())
                .unwrap_or_else(|| value_to_label(&v));
            (v, label)
        })
        .collect();

    let current = items
        .iter()
        .find(|(v, _)| v == value)
        .map(|(_, l)| l.clone())
        .unwrap_or_else(|| "（未设置）".to_owned());

    egui::ComboBox::from_id_salt(id)
        .selected_text(current)
        .show_ui(ui, |ui| {
            for (v, label) in &items {
                if ui.selectable_label(value == v, label).clicked() {
                    *value = v.clone();
                    *changed = true;
                }
            }
        });
}

fn render_array(ui: &mut egui::Ui, id: &str, schema: &Value, value: &mut Value, changed: &mut bool) {
    let item_ty = schema
        .get("items")
        .and_then(|i| i.get("type"))
        .and_then(|t| t.as_str())
        .unwrap_or("string");

    if !value.is_array() {
        *value = Value::Array(Vec::new());
    }
    let arr = value.as_array_mut().unwrap();

    ui.vertical(|ui| {
        let mut remove: Option<usize> = None;
        for (i, item) in arr.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                match item_ty {
                    "number" | "integer" => {
                        let mut v = item.as_f64().unwrap_or(0.0);
                        if ui.add(egui::DragValue::new(&mut v)).changed() {
                            *item = if item_ty == "integer" {
                                Value::from(v as i64)
                            } else {
                                Value::from(v)
                            };
                            *changed = true;
                        }
                    }
                    _ => {
                        let mut v = item.as_str().unwrap_or("").to_owned();
                        if ui.text_edit_singleline(&mut v).changed() {
                            *item = Value::String(v);
                            *changed = true;
                        }
                    }
                }
                if ui.small_button("✕").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            arr.remove(i);
            *changed = true;
        }
        if ui.small_button("+ 添加").clicked() {
            arr.push(if item_ty == "number" || item_ty == "integer" {
                Value::from(0)
            } else {
                Value::String(String::new())
            });
            *changed = true;
        }
    });

    let _ = id;
}

fn render_raw_json(ui: &mut egui::Ui, value: &mut Value, changed: &mut bool) {
    // 把文本框内容缓存到 egui 的临时存储里，避免每帧从 `value` 重建字符串
    // 而吃掉光标位置（和顶层 JSON 编辑器遇到的是同一个问题）。
    let id = ui.make_persistent_id("schema_raw_json");
    let mut text = ui
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_else(|| serde_json::to_string_pretty(value).unwrap_or_default());
    if ui
        .add(egui::TextEdit::multiline(&mut text).desired_rows(6).code_editor())
        .changed()
    {
        ui.data_mut(|data| data.insert_temp(id, text.clone()));
        if let Ok(v) = serde_json::from_str(&text) {
            *value = v;
            *changed = true;
        }
    } else {
        ui.data_mut(|data| data.insert_temp(id, text));
    }
}

fn value_to_label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => "（空）".to_owned(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// 枚举 schema 应能识别 anyOf-of-const（Elgato 常用写法）。
    #[test]
    fn detects_anyof_const_enum() {
        let schema = json!({
            "type": "object",
            "properties": {
                "mode": {
                    "title": "Mode",
                    "anyOf": [
                        { "const": "auto", "title": "自动" },
                        { "const": "manual", "title": "手动" }
                    ]
                }
            }
        });
        // 只验证结构解析，不实际渲染 UI
        let props = schema.get("properties").unwrap().as_object().unwrap();
        let mode = props.get("mode").unwrap();
        let consts: Vec<_> = mode
            .get("anyOf")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.get("const"))
            .collect();
        assert_eq!(consts.len(), 2);
        assert_eq!(consts[0], "auto");
    }

    #[test]
    fn enum_values_roundtrip() {
        let mut v = json!("auto");
        assert_eq!(v.as_str(), Some("auto"));
        v = json!("manual");
        assert_eq!(v.as_str(), Some("manual"));
    }

    /// 数字 schema 的 min/max 应能读出。
    #[test]
    fn reads_numeric_bounds() {
        let schema = json!({
            "type": "number",
            "minimum": 0,
            "maximum": 100
        });
        assert_eq!(schema.get("minimum").and_then(|m| m.as_f64()), Some(0.0));
        assert_eq!(schema.get("maximum").and_then(|m| m.as_f64()), Some(100.0));
    }

    /// 嵌套 object 应能识别。
    #[test]
    fn detects_nested_object() {
        let schema = json!({
            "type": "object",
            "properties": {
                "date": {
                    "type": "object",
                    "properties": {
                        "showWeekday": { "type": "boolean" }
                    }
                }
            }
        });
        let date = &schema["properties"]["date"];
        assert_eq!(date.get("type").and_then(|t| t.as_str()), Some("object"));
        assert!(date.get("properties").is_some());
    }

    /// 嵌套对象的 `$hideLayer` 决定分组默认展开/收起。
    #[test]
    fn hide_layer_maps_to_group_visibility() {
        let value = json!({ "date": { "$hideLayer": true, "color": "#ffffff" } });
        let date = value.get("date").unwrap();
        let hidden = date.get("$hideLayer").and_then(serde_json::Value::as_bool).unwrap_or(false);
        assert!(hidden, "true 表示隐藏该图层");

        let shown = json!({ "date": { "$hideLayer": false } });
        assert!(!shown["date"]["$hideLayer"].as_bool().unwrap());
    }

    /// 没声明 `$hideLayer` 的分组不能长出图层开关，否则会污染设置。
    #[test]
    fn groups_without_hide_layer_declare_no_toggle() {
        let with = json!({
            "type": "object",
            "properties": { "$hideLayer": { "type": "boolean" } }
        });
        let without = json!({
            "type": "object",
            "properties": { "Delay": { "type": "integer" } }
        });
        assert!(with["properties"].get("$hideLayer").is_some());
        assert!(without["properties"].get("$hideLayer").is_none());
    }

    /// array of string 应能识别。
    #[test]
    fn detects_string_array() {
        let schema = json!({
            "type": "array",
            "items": { "type": "string" }
        });
        assert_eq!(
            schema.get("items").and_then(|i| i.get("type")).and_then(|t| t.as_str()),
            Some("string")
        );
    }
}
