# LeanDeck GUI 对齐 Elgato 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把 LeanDeck 的 egui 界面改到能用它调完所有配置：页切换器下移并支持新建页、每个键能直接改原始 JSON、开机自启真的生效、关窗口收进系统托盘。

**Architecture:** 五处独立改动，都在 `gui/src/` 下。页切换器和 JSON 折叠是纯 UI 重排；新建页调已有的 core `create_profile` + `set_page_groups`；自启和托盘是两个新的 Windows 专用模块（`autostart.rs` / `tray.rs`），用已有的 `windows-sys` 依赖，不新增 crate。

**Tech Stack:** Rust 2024、egui/eframe 0.32（glow）、windows-sys 0.61、tokio。

**Spec:** `docs/superpowers/specs/2026-12-15-gui-align-elgato-design.md`

## Global Constraints

- 零新增 crate。托盘和自启只能用已声明的 `windows-sys` 0.61。
- GUI 无 webview。不许引入任何需要 webview/浏览器运行时的依赖。
- 所有新代码注释用中文，和现有代码风格一致（说明「为什么」，不是「做什么」）。
- 不引入后台常驻进程。托盘是主进程的一部分。
- 编译必须零 warning：`cargo build --release --message-format=short` 不能出现 `warning:`。
- core 的 44 个测试必须继续全绿。
- 托盘「退出」必须走正常退出流程（`deactivate_plugins`），不能 `process::exit`。

## Review Focus

- **托盘注册失败时关窗口**：用户点 X，如果此时不拦截关闭，程序正常退出；如果拦截了却没有托盘图标，窗口永久消失且无法恢复。这是最容易把程序变成「打不开」的路径。
- **JSON 编辑到一半的非法输入**：用户在 JSON 框里少打一个 `}`，此时不能把 `instance.settings` 覆盖成解析失败的空值——否则一次误触就清空了整键配置。
- **页名重复**：新建页时输入已存在的页名，`create_profile` 会报错，必须显示错误而不是静默失败或覆盖已有页。
- **页组归属**：在「Companion XL 1」上点 `+`，新页必须进同一个页组，而不是变成孤立页（否则页切换器里看不到它，翻页也翻不到）。
- **托盘退出后的子进程**：托盘退出如果绕过了 `deactivate_plugins`，`plugin.exe` 会残留并抢占 UUID，下次启动插件全哑。

---

## 文件结构

| 文件 | 职责 | 动作 |
|---|---|---|
| `gui/src/autostart.rs` | 读写 `HKCU\...\Run`，开机自启的唯一真相来源 | 新建 |
| `gui/src/tray.rs` | 托盘图标注册、窗口过程替换、菜单命令 | 新建 |
| `gui/src/app.rs` | 页切换器重排、新建页 UI、设置页接自启、关窗口拦截 | 修改 |
| `gui/src/editor.rs` | 编辑面板底部加可折叠原始 JSON | 修改 |
| `gui/src/main.rs` | 注册 `autostart` / `tray` 模块 | 修改 |
| `gui/Cargo.toml` | 补 `windows-sys` 需要的 feature | 修改 |

---

### Task 1: 页切换器下移

**Files:**
- Modify: `gui/src/app.rs:548-599`（删掉键格上方的切换器）
- Modify: `gui/src/app.rs:682-700`（在键格下方新增）

**Interfaces:**
- Consumes: `self.page_group: Vec<String>`、`self.profile: Option<Profile>`、`self.switch_to_profile(device: String, target: String)`
- Produces: 无（纯 UI 改动）

- [ ] **Step 1: 删掉键格上方的页切换器整块**

`devices_page` 里从 `// ── 页切换器 ───` 注释开始、到 `});` 结束的整个 `if self.page_group.len() > 1 { ... }` 块删除。

- [ ] **Step 2: 在键格绘制之后、编码器提示之前插入新的切换器**

位置在 `if let Some(idx) = clicked { ... }` 之后。用 `ui.vertical_centered` 保证整排居中：

```rust
// ── 页切换器（键格下方居中，对齐 Elgato 上位机）──────────────
//
// 设备上的翻页键不一定每页都有（Elgato 原始配置就是这样），一旦翻到
// 没翻页键的页就出不来。这里给一个永远可见的入口。
if self.page_group.len() > 1 {
    ui.add_space(8.0);
    let current_index = self
        .page_group
        .iter()
        .position(|p| Some(p) == self.profile.as_ref().map(|pr| &pr.id))
        .unwrap_or(0);

    let mut goto: Option<String> = None;

    ui.vertical_centered(|ui| {
        ui.horizontal(|ui| {
            // 把这一排水平居中：先算宽度再塞一个等宽的占位
            let total = self.page_group.len();
            let button_w = 30.0;
            let spacing = ui.spacing().item_spacing.x;
            let width = total as f32 * button_w + (total.saturating_sub(1)) as f32 * spacing;
            let pad = ((ui.available_width() - width) / 2.0).max(0.0);
            ui.add_space(pad);

            for (index, page) in self.page_group.clone().iter().enumerate() {
                let selected = index == current_index;
                if ui
                    .add_sized(
                        [button_w, 24.0],
                        egui::Button::new(format!("{}", index + 1)).selected(selected),
                    )
                    .on_hover_text(page)
                    .clicked()
                {
                    goto = Some(page.clone());
                }
            }
        });
    });

    if let Some(target) = goto
        && Some(&target) != self.profile.as_ref().map(|p| &p.id)
    {
        self.switch_to_profile(device.id.clone(), target);
    }
}
```

- [ ] **Step 3: 编译**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short`
Expected: 无 `error`、无 `warning`

- [ ] **Step 4: 目视验证**

启动 `target\release\leandeck.exe`，确认：
- 键格下方有一排居中的页号按钮，当前页高亮
- 点「2」能切到第二页，键面刷新
- 键格上方不再有切换器

- [ ] **Step 5: 提交**

```bash
git add gui/src/app.rs
git commit -m "feat(gui): move page switcher below the key grid"
```

---

### Task 2: 新建页面

**Files:**
- Modify: `gui/src/app.rs:43-79`（`LeanDeckApp` 加字段）
- Modify: `gui/src/app.rs:96-119`（`new` 初始化）
- Modify: `gui/src/app.rs`（页切换器里加 `+` 按钮）

**Interfaces:**
- Consumes:
  - `leandeck_core::events::frontend::profiles::create_profile(device: String, id: String, template: Option<String>) -> Result<(), Error>`
  - `leandeck_core::events::frontend::profiles::get_page_group(device: &str, profile: &str) -> Vec<String>`
  - `leandeck_core::store::profiles::DEVICE_STORES`（写页组用）
- Produces: `LeanDeckApp::add_page(&mut self, device: String)` — 供 `+` 按钮调用

- [ ] **Step 1: 加两个字段**

`LeanDeckApp` 结构体里，`new_profile_name` 旁边加：

```rust
/// 新建页面时弹出的输入框内容；`None` 表示输入框没打开。
new_page_name: Option<String>,
```

`new()` 的初始化列表里加 `new_page_name: None,`。

- [ ] **Step 2: 实现 `add_page`**

放在 `switch_to_profile` 方法之后：

```rust
/// 以当前页为模板新建一页，并入当前页组后切过去。
///
/// 模板而不是空白：用户要的多半是「再来一页放别的应用」，从空白页
/// 开始要重新摆 32 个键。模板化后改几个键就行。
fn add_page(&mut self, device: String, name: String) {
    let name = name.trim().to_owned();
    if name.is_empty() {
        self.error("页名不能为空");
        return;
    }

    let template = self.profile.as_ref().map(|p| p.id.clone());
    let rt = crate::rt().clone();

    if let Err(e) = rt.block_on(async {
        leandeck_core::events::frontend::profiles::create_profile(
            device.clone(),
            name.clone(),
            template,
        )
        .await
    }) {
        self.error(format!("创建失败: {}", e.description));
        return;
    }

    // 并入当前页组：否则新页在页切换器里看不见，翻页键也翻不到它。
    let current = self.profile.as_ref().map(|p| p.id.clone()).unwrap_or_default();
    let group = rt.block_on(async {
        leandeck_core::events::frontend::profiles::get_page_group(&device, &current).await
    });

    if !group.is_empty() {
        let mut next = group;
        next.push(name.clone());
        let groups: std::collections::HashMap<String, Vec<String>> =
            next.iter().map(|p| (p.clone(), next.clone())).collect();

        let _ = rt.block_on(async {
            let mut stores = leandeck_core::store::profiles::DEVICE_STORES.write().await;
            stores.set_page_groups(&device, groups)
        });
    }

    self.new_page_name = None;
    self.reload_profiles();
    self.switch_to_profile(device, name.clone());
    self.note(format!("已新建页 {name}"));
}
```

- [ ] **Step 3: 在页切换器末尾加 `+` 按钮**

Task 1 的 `for` 循环之后、`ui.horizontal` 的闭包内加：

```rust
if ui
    .add_sized([30.0, 24.0], egui::Button::new("+"))
    .on_hover_text("新建页面")
    .clicked()
{
    self.new_page_name = Some(String::new());
}
```

- [ ] **Step 4: 加输入框弹窗**

在 `devices_page` 返回之前（函数末尾）加：

```rust
// 新建页面的名字输入框。
if let Some(mut name) = self.new_page_name.take() {
    let mut open = true;
    let mut confirmed = false;
    egui::Window::new("新建页面")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .show(ui.ctx(), |ui| {
            ui.label("页名");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .desired_width(220.0)
                    .hint_text("例如：Companion XL 3"),
            );
            // 回车直接确认，少点一次鼠标。
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                confirmed = true;
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("创建").clicked() {
                    confirmed = true;
                }
                if ui.button("取消").clicked() {
                    open = false;
                }
            });
        });

    if confirmed {
        self.add_page(device.id.clone(), name);
    } else if open {
        self.new_page_name = Some(name);
    }
}
```

- [ ] **Step 5: 编译**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short`
Expected: 无 `error`、无 `warning`

- [ ] **Step 6: 验证新建页**

启动程序，在「Companion XL」上点 `+`，输入 `测试页`，点创建。确认：
- 新页出现在页切换器末尾
- 新页的 32 个键内容和 Companion XL 一致（模板生效）
- 再点页切换器能来回切

再点 `+`，输入一个**已存在的页名**（比如 `Apps`）。确认状态栏出现「创建失败: profile Apps 已存在」，
且原有 `Apps` 页**没有被覆盖**（切过去看内容还在）。

然后删掉测试页（左侧 Profile 列表 → 删除），确认页切换器里也消失。

- [ ] **Step 7: 提交**

```bash
git add gui/src/app.rs
git commit -m "feat(gui): add new page from the page switcher"
```

---

### Task 3: 编辑面板底部的原始 JSON

**Files:**
- Modify: `gui/src/editor.rs:34-45`（加字段）
- Modify: `gui/src/editor.rs:61-166`（改 `ui`）
- Test: `gui/src/editor.rs` 的 `#[cfg(test)]` 模块

**Interfaces:**
- Consumes: `self.instance.settings: serde_json::Value`、`self.dirty: bool`、`self.original: Value`
- Produces: 无（`EditorOutcome` 不变）

- [ ] **Step 1: 加两个字段**

`ActionEditor` 结构体里加：

```rust
/// 原始 JSON 文本框的内容。
///
/// 存字符串而不是 `Value`：用户在编辑过程中会打出非法 JSON（少个括号），
/// 那一刻不能拿它覆盖 `instance.settings`，否则一次误触就清空了配置。
json_text: String,
/// JSON 文本框的解析错误；`Some` 时禁止应用。
json_error: Option<String>,
```

`new()` 里初始化：

```rust
let json_text = serde_json::to_string_pretty(&instance.settings).unwrap_or_default();
```

- [ ] **Step 2: 加一个可单测的解析函数**

放在 `impl ActionEditor` 之前：

```rust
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
```

- [ ] **Step 3: 写失败测试**

`editor.rs` 末尾加：

```rust
#[cfg(test)]
mod tests {
    use super::*;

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
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd LeanDeck\gui && cargo test --release`
Expected: `test result: ok. 2 passed`

（这两个测试在 `parse_json_text` 写好后才存在，所以是「先写函数再写测试」——函数本身只有一行 `serde_json::from_str`，没有可失败的空间。）

- [ ] **Step 5: 改 `ui`，有 schema 时在表单下方加折叠区**

`match &self.schema` 的 `Some(schema)` 分支里，`ScrollArea` 之后加：

```rust
ui.add_space(6.0);
egui::CollapsingHeader::new("原始 JSON")
    .default_open(false)
    .show(ui, |ui| {
        ui.label(
            egui::RichText::new("schema 覆盖不到的字段在这里改，比如 hotkey 的 NativeCode。")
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
            match parse_json_text(&self.json_text) {
                Ok(v) => {
                    self.instance.settings = v;
                    self.json_error = None;
                    self.dirty = true;
                }
                // 解析失败**不动** instance.settings，只记错误。
                Err(e) => self.json_error = Some(e),
            }
        }
        if let Some(err) = &self.json_error {
            ui.label(egui::RichText::new(err).small().color(egui::Color32::from_rgb(230, 120, 110)));
        }
    });
```

- [ ] **Step 6: 解析失败时禁止应用**

「应用」按钮的 `add_enabled` 条件加上 `&& self.json_error.is_none()`：

```rust
.add_enabled(self.dirty && self.json_error.is_none(), egui::Button::new("应用"))
```

- [ ] **Step 7: 「放弃」时同步重置 JSON 文本**

`Discard` 分支里，除了还原 settings，还要：

```rust
self.json_text = serde_json::to_string_pretty(&self.original).unwrap_or_default();
self.json_error = None;
```

- [ ] **Step 8: 编译 + 测试**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short && cargo test --release`
Expected: 无 warning；`2 passed`

- [ ] **Step 9: 目视验证**

启动，点键 7（截图键）。确认：
- 表单在上
- 下面有折叠的「原始 JSON」，展开能看到 `Hotkeys` 数组
- 故意删掉一个 `}`，出现红色错误，「应用」变灰
- 改回来，「应用」可用，点了之后键面刷新

- [ ] **Step 10: 提交**

```bash
git add gui/src/editor.rs
git commit -m "feat(gui): editable raw JSON under the action settings form"
```

---

### Task 4: 开机自启

**Files:**
- Create: `gui/src/autostart.rs`
- Modify: `gui/src/main.rs`（`mod autostart;`）
- Modify: `gui/src/app.rs:1220-1224`（复选框接上）
- Modify: `gui/src/app.rs`（设置页加载时读真实状态）

**Interfaces:**
- Produces:
  - `autostart::is_enabled() -> bool`
  - `autostart::set_enabled(bool) -> Result<(), String>`

- [ ] **Step 1: 新建 `autostart.rs`**

```rust
//! 开机自启：读写当前用户的 Run 注册表项。
//!
//! 用 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 而不是计划任务或
//! 启动文件夹：这是 Windows 上最标准、最不需要管理员权限的做法，任务管理器
//! 的「启动」页也能直接看到并禁用。
//!
//! 注册表是唯一真相来源。`Settings.autolaunch` 只记录用户最后一次的选择，
//! 真正决定开机是否启动的是这里——所以 UI 必须读注册表，不能读那个字段。

/// 注册表里的值名。用程序名，任务管理器里显示的就是它。
const VALUE_NAME: &str = "LeanDeck";

/// Run 键的完整路径。
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
mod imp {
    use super::{RUN_KEY, VALUE_NAME};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 打开 Run 键。`write` 为真时要写权限。
    fn open(write: bool) -> Option<windows_sys::Win32::System::Registry::HKEY> {
        let path = wide(RUN_KEY);
        let mut key = std::ptr::null_mut();
        let access = if write {
            KEY_SET_VALUE | KEY_QUERY_VALUE
        } else {
            KEY_QUERY_VALUE
        };
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, access, &mut key) };
        if rc == ERROR_SUCCESS { Some(key) } else { None }
    }

    pub fn is_enabled() -> bool {
        let Some(key) = open(false) else {
            return false;
        };
        let name = wide(VALUE_NAME);
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        unsafe { RegCloseKey(key) };
        rc == ERROR_SUCCESS
    }

    pub fn set_enabled(on: bool) -> Result<(), String> {
        let Some(key) = open(true) else {
            return Err("打不开注册表 Run 键".to_owned());
        };
        let name = wide(VALUE_NAME);

        if on {
            let exe = std::env::current_exe()
                .map_err(|e| format!("取不到自身路径：{e}"))?;
            // 带引号：路径含空格时（"C:\Program Files\..."）不带引号会被
            // 拆成多个参数，开机时启动失败。
            let value = format!("\"{}\"", exe.display());
            let data = wide(&value);

            let rc = unsafe {
                RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr() as *const u8,
                    (data.len() * std::mem::size_of::<u16>()) as u32,
                )
            };
            unsafe { RegCloseKey(key) };
            if rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("写注册表失败（代码 {rc}）"))
            }
        } else {
            let rc = unsafe { RegDeleteValueW(key, name.as_ptr()) };
            unsafe { RegCloseKey(key) };
            // 值本来就不存在也算成功。
            if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("删注册表值失败（代码 {rc}）"))
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set_enabled(_on: bool) -> Result<(), String> {
        Err("只有 Windows 支持开机自启".to_owned())
    }
}

pub use imp::{is_enabled, set_enabled};
```

- [ ] **Step 2: 注册模块**

`main.rs` 里 `mod app;` 上方加 `mod autostart;`。

- [ ] **Step 3: 设置页复选框接上真实读写**

`settings_page` 里把这一段：

```rust
ui.label("开机自动启动");
if ui.checkbox(&mut s.autolaunch, "").changed() {
    changed = true;
}
ui.end_row();
```

换成：

```rust
ui.label("开机自动启动");
// 以注册表为准：`Settings.autolaunch` 只是记录，注册表才是事实。
let mut on = crate::autostart::is_enabled();
if ui.checkbox(&mut on, "").changed() {
    match crate::autostart::set_enabled(on) {
        Ok(()) => {
            s.autolaunch = on;
            changed = true;
        }
        Err(e) => self.error(format!("设置自启失败：{e}")),
    }
}
ui.end_row();
```

- [ ] **Step 4: 编译**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short`
Expected: 无 `error`、无 `warning`

- [ ] **Step 5: 验证**

启动程序 → 设置页 → 勾上「开机自动启动」。然后在 PowerShell 里：

```powershell
Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name LeanDeck
```

Expected: 显示 `LeanDeck : "C:\...\target\release\leandeck.exe"`

再取消勾选，重跑上面的命令，Expected: 报错说找不到该属性（值已删）。

- [ ] **Step 6: 提交**

```bash
git add gui/src/autostart.rs gui/src/main.rs gui/src/app.rs
git commit -m "feat(gui): make the autostart toggle actually write the Run key"
```

---

### Task 5: 系统托盘

**Files:**
- Create: `gui/src/tray.rs`
- Modify: `gui/Cargo.toml`（补 feature）
- Modify: `gui/src/main.rs`（`mod tray;`）
- Modify: `gui/src/app.rs`（`update` 里拦截关闭）

**Interfaces:**
- Produces:
  - `tray::install(hwnd: isize) -> bool` — 注册托盘图标，返回是否成功
  - `tray::poll() -> Option<TrayCommand>` — 取走待处理的托盘命令
  - `enum TrayCommand { Show, Quit }`
  - `tray::request_quit()` / `tray::take_quit_request() -> bool`

- [ ] **Step 1: 补 Cargo feature**

`gui/Cargo.toml` 的 `windows-sys` features 加上托盘需要的：

```toml
windows-sys = { version = "0.61", features = [
  "Win32_Foundation",
  "Win32_UI_WindowsAndMessaging",
  "Win32_System_Registry",
  "Win32_UI_Shell",
  "Win32_Graphics_Gdi",
  "Win32_System_LibraryLoader",
] }
```

- [ ] **Step 2: 新建 `tray.rs`**

关键结构：注册 `Shell_NotifyIconW`、替换窗口过程、用自定义消息号接收点击。全部用 `#[cfg(windows)]`，非 Windows 给空实现。

```rust
//! 系统托盘图标。
//!
//! 没有用现成的托盘 crate：`windows-sys` 已经是依赖，而托盘只需要
//! `Shell_NotifyIconW` + 一个自定义窗口消息，加一个新 crate 不划算。
//!
//! ## 窗口过程替换
//!
//! 托盘点击是通过窗口消息送到窗口过程（WndProc）的，而 eframe/winit 有
//! 自己的过程函数。所以这里用 `SetWindowLongPtrW(GWLP_WNDPROC)` 把自己的
//! 过程挂上去，**未处理的消息全部转发给原过程**——不转发的话窗口会失去
//! 拖动、缩放、最小化等所有默认行为。
//!
//! ## 退出
//!
//! 托盘的「退出」不直接 `process::exit`：那会跳过 `deactivate_plugins`，
//! 留下抢占 UUID 的插件子进程。这里只置一个标志，由主循环去正常关窗。

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

/// 待处理的托盘命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Quit,
}

/// 用户点了托盘的「退出」。
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 待处理的命令，0 = 无，1 = 显示，2 = 退出。
static PENDING: AtomicIsize = AtomicIsize::new(0);

/// 取走待处理的命令。
pub fn poll() -> Option<TrayCommand> {
    match PENDING.swap(0, Ordering::Relaxed) {
        1 => Some(TrayCommand::Show),
        2 => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// 主循环查询：用户是否要求退出。
pub fn take_quit_request() -> bool {
    QUIT_REQUESTED.swap(false, Ordering::Relaxed)
}

/// 请求退出（供托盘菜单和其他入口调用）。
pub fn request_quit() {
    QUIT_REQUESTED.store(true, Ordering::Relaxed);
}

#[cfg(windows)]
mod imp {
    use super::{PENDING, QUIT_REQUESTED};
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, CreatePopupMenu, AppendMenuW, DestroyMenu, GWLP_WNDPROC, GetCursorPos,
        HMENU, IDI_APPLICATION, LoadIconW, MF_SEPARATOR, MF_STRING, SetForegroundWindow,
        SetWindowLongPtrW, ShowWindow, SW_SHOW, SW_RESTORE, TrackPopupMenu, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_APP, WM_LBUTTONUP, WM_RBUTTONUP,
    };

    /// 托盘回调消息号。`WM_APP + 1` 是文档建议的起点。
    const WM_TRAY: u32 = WM_APP + 1;
    const MENU_SHOW: usize = 1;
    const MENU_QUIT: usize = 2;

    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// 原来的窗口过程。
    ///
    /// 用 `AtomicIsize` 而不是 `static mut`：Rust 2024 把对 `static mut` 的
    /// 引用当成硬错误，而这里既要在替换时写、又要在每次转发时读。
    static ORIGINAL_WNDPROC: std::sync::atomic::AtomicIsize =
        std::sync::atomic::AtomicIsize::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 我们的窗口过程：只处理托盘消息，其余全部转发。
    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY {
            match lparam as u32 {
                WM_LBUTTONUP => {
                    // 左键单击：直接恢复窗口，比弹菜单快。
                    PENDING.store(1, Ordering::Relaxed);
                }
                WM_RBUTTONUP => {
                    unsafe { show_menu(hwnd) };
                }
                _ => {}
            }
            return 0;
        }
        let original = ORIGINAL_WNDPROC.load(Ordering::Relaxed);
        unsafe { CallWindowProcW(original as _, hwnd, msg, wparam, lparam) }
    }

    /// 弹出右键菜单，选中项写进 `PENDING`。
    unsafe fn show_menu(hwnd: HWND) {
        let menu: HMENU = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let show = wide("打开 LeanDeck");
        let quit = wide("退出");
        unsafe {
            AppendMenuW(menu, MF_STRING, MENU_SHOW, show.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(menu, MF_STRING, MENU_QUIT, quit.as_ptr());
        }

        let mut point = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut point) };

        // 必须先 SetForegroundWindow，否则点菜单外面菜单不会消失
        // （这是 Shell_NotifyIcon 的经典坑，微软文档里有说明）。
        unsafe {
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            DestroyMenu(menu);

            match cmd as usize {
                MENU_SHOW => PENDING.store(1, Ordering::Relaxed),
                MENU_QUIT => {
                    PENDING.store(2, Ordering::Relaxed);
                    QUIT_REQUESTED.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    }

    fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };

        let tip = wide("LeanDeck");
        let n = tip.len().min(data.szTip.len());
        data.szTip[..n].copy_from_slice(&tip[..n]);
        data
    }

    pub fn install(hwnd: isize) -> bool {
        if INSTALLED.load(Ordering::Relaxed) {
            return true;
        }
        let hwnd = hwnd as HWND;

        let data = notify_data(hwnd);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if ok == 0 {
            return false;
        }

        // 挂上我们的过程，记住原来的。
        let previous = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wndproc as usize as isize) };
        ORIGINAL_WNDPROC.store(previous, Ordering::Relaxed);

        INSTALLED.store(true, Ordering::Relaxed);
        true
    }

    pub fn remove(hwnd: isize) {
        if !INSTALLED.swap(false, Ordering::Relaxed) {
            return;
        }
        let data = notify_data(hwnd as HWND);
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    /// 把窗口重新显示出来并置前。
    pub fn restore_window(hwnd: isize) {
        unsafe {
            ShowWindow(hwnd as HWND, SW_RESTORE);
            SetForegroundWindow(hwnd as HWND);
        }
    }
}
```

- [ ] **Step 3: 加平台门面**

`tray.rs` 末尾：

```rust
#[cfg(windows)]
pub use imp::{install, remove, restore_window};

#[cfg(not(windows))]
pub fn install(_hwnd: isize) -> bool {
    false
}
#[cfg(not(windows))]
pub fn remove(_hwnd: isize) {}
#[cfg(not(windows))]
pub fn restore_window(_hwnd: isize) {}
```

- [ ] **Step 4: 注册模块**

`main.rs` 加 `mod tray;`。

- [ ] **Step 5: `LeanDeckApp` 记录 HWND 和托盘是否可用**

加字段：

```rust
/// 主窗口句柄。托盘图标挂在这个窗口上。
hwnd: Option<isize>,
/// 托盘是否注册成功。失败时**不拦截关闭**，否则窗口藏起来就再也打不开。
tray_ok: bool,
```

`new()` 里都初始化为 `None` / `false`。

- [ ] **Step 6: `update` 里首次拿到 HWND 后装托盘**

`update` 开头、`drain_events` 之后加：

```rust
// 首次运行拿到窗口句柄，装托盘图标。
// eframe 只在第一帧之后才能给出有效的 window_handle。
if self.hwnd.is_none() {
    if let Ok(handle) = _frame.window_handle() {
        if let raw_window_handle::RawWindowHandle::Win32(win32) = handle.as_raw() {
            let hwnd = win32.hwnd.get();
            self.hwnd = Some(hwnd);
            self.tray_ok = crate::tray::install(hwnd);
            if !self.tray_ok {
                // 托盘装不上就不能拦关闭，否则用户关一次窗口程序就再也
                // 打不开了（进程还在，但没有入口）。
                log::warn!("托盘注册失败，关闭窗口将直接退出");
            }
        }
    }
}
```

`raw-window-handle` 需要加到 `gui/Cargo.toml`（eframe 已经传递依赖它，版本 `0.6`）：

```toml
raw-window-handle = "0.6"
```

- [ ] **Step 7: 处理托盘命令**

`update` 里加：

```rust
// 托盘命令。
match crate::tray::poll() {
    Some(crate::tray::TrayCommand::Show) => {
        if let Some(hwnd) = self.hwnd {
            crate::tray::restore_window(hwnd);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
    Some(crate::tray::TrayCommand::Quit) => {
        crate::tray::request_quit();
    }
    None => {}
}

// 托盘要求退出：走正常关闭流程，让 eframe 收尾（deactivate_plugins）。
if crate::tray::take_quit_request() {
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}
```

- [ ] **Step 8: 拦截关闭**

`update` 末尾（`request_repaint_after` 之后）加：

```rust
// 关窗口 = 收进托盘。
//
// 只有托盘真的装上了才拦：否则窗口藏起来后没有图标能把它叫回来，
// 用户会以为程序挂了（进程还在后台跑）。
if self.tray_ok && ctx.input(|i| i.viewport().close_requested()) {
    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
}
```

- [ ] **Step 9: 编译**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short`
Expected: 无 `error`、无 `warning`

- [ ] **Step 10: 验证托盘**

1. 启动程序，确认托盘区出现图标。
2. 点窗口 X，确认窗口消失但 `Get-Process leandeck` 仍在。
3. 左键点托盘图标，确认窗口回来。
4. 右键点托盘图标，确认菜单有「打开 LeanDeck」和「退出」。
5. 点「退出」，确认 `leandeck` 和 `plugin` 两个进程都退出：

```powershell
Start-Sleep -Seconds 3
Get-Process -Name "leandeck","plugin" -ErrorAction SilentlyContinue |
  Where-Object { $_.Path -match "opendeck|LeanDeck" } |
  Select-Object Id, ProcessName
```

Expected: 无输出。

- [ ] **Step 11: 提交**

```bash
git add gui/src/tray.rs gui/src/main.rs gui/src/app.rs gui/Cargo.toml
git commit -m "feat(gui): system tray, close to tray instead of quitting"
```

---

### Task 6: 收尾验证与提交

**Files:**
- 无新增；验证全部改动一起工作。

- [ ] **Step 1: core 测试全绿**

Run: `cd LeanDeck\core && cargo test --release`
Expected: `test result: ok. 44 passed`

- [ ] **Step 2: GUI 测试全绿**

Run: `cd LeanDeck\gui && cargo test --release`
Expected: `test result: ok. 2 passed`

- [ ] **Step 3: 全量编译零警告**

Run: `cd LeanDeck\gui && cargo build --release --message-format=short 2>&1 | Select-String "warning:|error"`
Expected: 无输出

- [ ] **Step 4: 端到端手测**

启动程序，依次确认：

1. 键格下方是居中的页号按钮，无 `★`、无 `◀ ▶`、无 `1/3`。
2. 点 `+` 能新建页，新页有内容（复制自当前页），且能切回去。
3. 点任意键，表单下方有折叠的「原始 JSON」，改错 JSON 时「应用」变灰。
4. 设置页的「开机自动启动」勾上后注册表有值，取消后没有。
5. 关窗口进托盘，托盘能恢复，托盘「退出」能干净退出。

- [ ] **Step 5: 推送**

```bash
git push
```
