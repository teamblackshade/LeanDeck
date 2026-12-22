//! Hotkey 动作的图形化录制与编辑。
//!
//! 官方属性面板的 Hotkey 动作不需要用户手写 `NativeCode`：点录制后直接按键，
//! 可以同时按组合键，也可以按官方说明「一次按一个键、松开、再按下一个」。
//! 这里把两件事分开：
//!
//! - [`HotkeyForm`] 负责和官方 `{ "Coalesce": true, "Hotkeys": [...] }` 数据互转；
//! - [`HotkeyCapture`] 是纯状态机，负责把按键事件合并成一个 [`HotkeyChord`]；
//! - [`HotkeyRecorder`] 在 Windows 上用低级键盘钩子抓键，录制期间拦截输入，
//!   因此 Win+Shift+S 之类的系统快捷键不会在录制时先触发一次。
//!
//! 低级钩子的回调函数没有上下文参数，Windows 会在安装钩子的线程上调用它。
//! 所以钩子线程用 thread-local 的 `HookState` 保存状态，UI 线程只通过
//! channel 收事件、通过 `PostThreadMessageW(WM_QUIT)` 让钩子线程退出。

use std::collections::BTreeSet;

use leandeck_core::hotkey::{
    DEFAULT_SLOT_COUNT, HotkeyChord, HotkeyModifiers, empty_slot_value, is_supported_key,
};
use serde_json::Value;

/// Hotkey 动作的多个快捷键槽位。
///
/// 官方 profile 通常写 4 个槽位（空槽位用 `NativeCode: 146` 占位）。
/// 解析时如果旧数据超过 4 个槽位，这里保留全部，不在保存时静默丢弃。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyForm {
    pub slots: Vec<Option<HotkeyChord>>,
}

impl HotkeyForm {
    pub fn from_settings(settings: &Value) -> Self {
        let mut slots = Vec::new();
        if let Some(items) = settings.get("Hotkeys").and_then(Value::as_array) {
            for item in items {
                slots.push(HotkeyChord::from_settings_value(item));
            }
        }
        while slots.len() < DEFAULT_SLOT_COUNT {
            slots.push(None);
        }
        Self { slots }
    }

    /// 写回官方可读的 `{ Coalesce, Hotkeys }` 形状，保留其它字段。
    pub fn write_settings(&self, settings: &mut Value) {
        if !settings.is_object() {
            *settings = Value::Object(Default::default());
        }
        let Some(object) = settings.as_object_mut() else {
            return;
        };
        object.insert("Coalesce".to_owned(), Value::Bool(true));
        let items = self
            .slots
            .iter()
            .map(|slot| {
                slot.map(HotkeyChord::to_settings_value)
                    .unwrap_or_else(empty_slot_value)
            })
            .collect();
        object.insert("Hotkeys".to_owned(), Value::Array(items));
    }

    pub fn first_empty(&self) -> Option<usize> {
        self.slots.iter().position(Option::is_none)
    }

    pub fn find_chord(&self, chord: &HotkeyChord) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.as_ref() == Some(chord))
    }

    pub fn find_chord_except(&self, chord: &HotkeyChord, except: usize) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .position(|(index, slot)| index != except && slot.as_ref() == Some(chord))
    }

    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    /// 录制到指定槽位。重复的快捷键会被拒绝，避免按一次键发送两遍。
    pub fn set_chord(&mut self, slot: usize, chord: HotkeyChord) -> Result<(), String> {
        if slot >= self.slots.len() {
            return Err(format!("快捷键槽位 {} 不存在。", slot + 1));
        }
        if let Some(duplicate) = self.find_chord_except(&chord, slot) {
            return Err(format!(
                "组合键 {} 已在快捷键 {} 中，请按其他组合键或取消录制。",
                chord.label(),
                duplicate + 1
            ));
        }
        self.slots[slot] = Some(chord);
        Ok(())
    }

    pub fn clear_slot(&mut self, slot: usize) -> bool {
        let Some(target) = self.slots.get_mut(slot) else {
            return false;
        };
        target.take().is_some()
    }

    pub fn clear_all(&mut self) -> bool {
        let mut changed = false;
        for slot in &mut self.slots {
            if slot.take().is_some() {
                changed = true;
            }
        }
        changed
    }

    /// 把常用预设写入第一个空槽位；重复组合键会被拒绝。
    pub fn apply_preset(&mut self, chord: HotkeyChord) -> Result<usize, String> {
        if let Some(existing) = self.find_chord(&chord) {
            return Err(format!(
                "组合键 {} 已在快捷键 {} 中。",
                chord.label(),
                existing + 1
            ));
        }
        let Some(slot) = self.first_empty() else {
            return Err("全部快捷键槽位都已占用，请先清除一个槽位。".to_owned());
        };
        self.slots[slot] = Some(chord);
        Ok(slot)
    }
}

/// 官方 7.0 起提供的常用 Hotkey 预设（Windows 键位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyPreset {
    pub name: &'static str,
    pub chord: HotkeyChord,
}

const CTRL: HotkeyModifiers = HotkeyModifiers {
    ctrl: true,
    shift: false,
    alt: false,
    cmd: false,
};
const CTRL_SHIFT: HotkeyModifiers = HotkeyModifiers {
    ctrl: true,
    shift: true,
    alt: false,
    cmd: false,
};
const ALT: HotkeyModifiers = HotkeyModifiers {
    ctrl: false,
    shift: false,
    alt: true,
    cmd: false,
};
const WIN_SHIFT: HotkeyModifiers = HotkeyModifiers {
    ctrl: false,
    shift: true,
    alt: false,
    cmd: true,
};
const NONE: HotkeyModifiers = HotkeyModifiers::NONE;

const fn preset(name: &'static str, vk: u16, modifiers: HotkeyModifiers) -> HotkeyPreset {
    HotkeyPreset {
        name,
        chord: HotkeyChord { vk, modifiers },
    }
}

pub const HOTKEY_PRESETS: &[HotkeyPreset] = &[
    preset("复制", 0x43, CTRL),         // Ctrl+C
    preset("粘贴", 0x56, CTRL),         // Ctrl+V
    preset("剪切", 0x58, CTRL),         // Ctrl+X
    preset("撤销", 0x5A, CTRL),         // Ctrl+Z
    preset("重做", 0x59, CTRL),         // Ctrl+Y
    preset("全选", 0x41, CTRL),         // Ctrl+A
    preset("保存", 0x53, CTRL),         // Ctrl+S
    preset("查找", 0x46, CTRL),         // Ctrl+F
    preset("打印", 0x50, CTRL),         // Ctrl+P
    preset("任务管理器", 0x1B, CTRL_SHIFT), // Ctrl+Shift+Esc
    preset("关闭窗口", 0x73, ALT),      // Alt+F4
    preset("运行", 0x52, HotkeyModifiers { ctrl: false, shift: false, alt: false, cmd: true }), // Win+R
    preset("截图", 0x53, WIN_SHIFT),    // Win+Shift+S
    preset("语音输入", 0x20, ALT),      // Alt+Space（官方默认 profile 的麦克风键）
    preset("播放/暂停", 0xB3, NONE),    // 媒体播放/暂停键
];

/// 录制结果事件（钩子线程 → UI 线程）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyCaptureEvent {
    /// 修饰键状态变化（用于录制中的实时提示）。
    Preview(HotkeyModifiers),
    /// 成功录制到一个完整组合键。
    Captured(HotkeyChord),
    /// 这个主键当前不支持模拟发送；录制继续，用户可以换一个主键。
    Unsupported(u16),
    /// 没按修饰键直接按 Esc：取消录制。
    Cancelled,
}

/// 把 Windows 虚拟键码归类成修饰键。
fn modifier_of_vk(vk: u16) -> Option<HotkeyModifiers> {
    Some(match vk {
        0x11 | 0xA2 | 0xA3 => HotkeyModifiers {
            ctrl: true,
            ..HotkeyModifiers::NONE
        },
        0x10 | 0xA0 | 0xA1 => HotkeyModifiers {
            shift: true,
            ..HotkeyModifiers::NONE
        },
        0x12 | 0xA4 | 0xA5 => HotkeyModifiers {
            alt: true,
            ..HotkeyModifiers::NONE
        },
        0x5B | 0x5C => HotkeyModifiers {
            cmd: true,
            ..HotkeyModifiers::NONE
        },
        _ => return None,
    })
}

fn merge_modifiers(target: &mut HotkeyModifiers, source: HotkeyModifiers) {
    target.ctrl |= source.ctrl;
    target.shift |= source.shift;
    target.alt |= source.alt;
    target.cmd |= source.cmd;
}

/// 录制用的纯状态机。
///
/// 修饰键在按下的瞬间被记住（latch），所以在松开之后才按主键也能组合：
/// `Alt↓ Alt↑ F4↓` → `Alt+F4`。同时按下 `Ctrl+Shift+S` 也一样成立。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HotkeyCapture {
    held: BTreeSet<u16>,
    latched: HotkeyModifiers,
    finished: bool,
}

impl HotkeyCapture {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn latched(&self) -> HotkeyModifiers {
        self.latched
    }

    /// 喂入一个按键事件。返回 `None` 表示事件被吞掉但没有产生 UI 需要的变化。
    pub fn on_key(&mut self, vk: u16, down: bool) -> Option<HotkeyCaptureEvent> {
        if self.finished {
            return None;
        }

        if let Some(modifier) = modifier_of_vk(vk) {
            if down {
                if !self.held.insert(vk) {
                    return None; // 按住不放产生的重复 down
                }
                let before = self.latched;
                merge_modifiers(&mut self.latched, modifier);
                if before != self.latched {
                    return Some(HotkeyCaptureEvent::Preview(self.latched));
                }
            } else {
                self.held.remove(&vk);
            }
            return None;
        }

        if !down {
            self.held.remove(&vk);
            return None;
        }
        if !self.held.insert(vk) {
            return None; // 主键的自动重复
        }

        let modifiers = self.latched;
        if vk == 0x1B && !modifiers.any() {
            self.finished = true;
            return Some(HotkeyCaptureEvent::Cancelled);
        }
        if !is_supported_key(vk) {
            return Some(HotkeyCaptureEvent::Unsupported(vk));
        }
        self.finished = true;
        Some(HotkeyCaptureEvent::Captured(HotkeyChord {
            vk,
            modifiers,
        }))
    }
}

/// 修饰键的人类可读标签（录制中提示用）。
pub fn modifiers_label(modifiers: HotkeyModifiers) -> String {
    // 与 core 的 HotkeyChord::label 保持同一顺序：Win、Ctrl、Alt、Shift。
    let mut parts = Vec::new();
    if modifiers.cmd {
        parts.push("Win");
    }
    if modifiers.ctrl {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    parts.join(" + ")
}

/// 键盘录制器。创建成功即开始拦截键盘；`poll` 取事件；Drop 自动卸钩子。
///
/// 注意：只应在 UI 线程持有；不要跨线程移动。
pub struct HotkeyRecorder {
    rx: std::sync::mpsc::Receiver<HotkeyCaptureEvent>,
    #[cfg(windows)]
    thread_id: Option<u32>,
    #[cfg(windows)]
    join: Option<std::thread::JoinHandle<()>>,
    #[cfg(not(windows))]
    _private: (),
}

impl HotkeyRecorder {
    /// 启动录制。非 Windows 平台暂不支持（LeanDeck 的发布目标是 Windows）。
    pub fn start() -> Result<Self, String> {
        #[cfg(windows)]
        {
            imp::start()
        }
        #[cfg(not(windows))]
        {
            Err("热键录制目前只支持 Windows。".to_owned())
        }
    }

    /// 取走自上次调用以来收到的全部事件（不阻塞）。
    pub fn poll(&mut self) -> Vec<HotkeyCaptureEvent> {
        self.rx.try_iter().collect()
    }

    /// 停止录制并等待钩子线程卸下。可重复调用。
    pub fn stop(&mut self) {
        #[cfg(windows)]
        {
            imp::stop(self);
        }
    }
}

impl Drop for HotkeyRecorder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::sync::mpsc::{self, Sender};
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
        WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use super::{HotkeyCapture, HotkeyCaptureEvent, HotkeyRecorder};

    struct HookState {
        capture: HotkeyCapture,
        tx: Sender<HotkeyCaptureEvent>,
    }

    thread_local! {
        static HOOK_STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
    }

    unsafe extern "system" fn keyboard_hook(code: i32, wparam: usize, lparam: isize) -> isize {
        if code < 0 {
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
        }
        // SAFETY: 低级键盘钩子回调的 lparam 指向 KBDLLHOOKSTRUCT。
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        // 不拦截其它程序或测试框架注入的按键（例如辅助功能、Steam 输入等）。
        if kb.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0 {
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
        }
        let down = match wparam as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) },
        };
        let vk = kb.vkCode as u16;
        HOOK_STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut()
                && let Some(event) = state.capture.on_key(vk, down)
            {
                let _ = state.tx.send(event);
            }
        });
        // 返回 1 丢弃这次按键：录制时不会触发 Win+Shift+S、Alt+F4 等。
        1
    }

    pub fn start() -> Result<HotkeyRecorder, String> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let join = thread::Builder::new()
            .name("leandeck-hotkey-recorder".to_owned())
            .spawn(move || hook_thread(tx, ready_tx))
            .map_err(|error| format!("创建键盘录制线程失败：{error}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(thread_id)) => Ok(HotkeyRecorder {
                rx,
                thread_id: Some(thread_id),
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err("键盘录制线程没有就绪。".to_owned())
            }
        }
    }

    fn hook_thread(
        tx: Sender<HotkeyCaptureEvent>,
        ready_tx: Sender<Result<u32, String>>,
    ) {
        // SAFETY: 整个函数只做 Win32 钩子安装、消息循环和卸载。
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            // 先让线程拥有消息队列，这样 UI 线程的 PostThreadMessageW(WM_QUIT) 一定能送达。
            let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            let thread_id = GetCurrentThreadId();
            HOOK_STATE.with(|cell| {
                *cell.borrow_mut() = Some(HookState {
                    capture: HotkeyCapture::new(),
                    tx,
                });
            });
            let module = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0);
            if hook.is_null() {
                HOOK_STATE.with(|cell| {
                    cell.borrow_mut().take();
                });
                let error = std::io::Error::last_os_error();
                let _ = ready_tx.send(Err(format!("无法安装键盘录制钩子：{error}")));
                return;
            }
            let _ = ready_tx.send(Ok(thread_id));

            loop {
                let result = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if result == 0 || result == -1 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            HOOK_STATE.with(|cell| {
                cell.borrow_mut().take();
            });
            let _ = UnhookWindowsHookEx(hook);
        }
    }

    pub fn stop(recorder: &mut HotkeyRecorder) {
        if let Some(thread_id) = recorder.thread_id.take() {
            // SAFETY: 只是向仍存活的钩子线程消息队列投递 WM_QUIT。
            let posted = unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
            if posted == 0 {
                log::warn!("无法向热键录制线程发送退出消息");
            }
        }
        if let Some(join) = recorder.join.take()
            && join.join().is_err()
        {
            log::warn!("热键录制线程异常退出");
        }
    }
}

#[cfg(not(windows))]
mod imp {}

/// 一帧 UI 上用户对 Hotkey 表单执行的动作。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HotkeyUiAction {
    pub start_slot: Option<usize>,
    pub cancel_recording: bool,
    pub clear_slot: Option<usize>,
    pub clear_all: bool,
    pub apply_preset: Option<HotkeyChord>,
}

/// 把 UI 动作应用到表单；设置真正写回在调用方做。
pub fn apply_hotkey_ui_action(
    form: &mut HotkeyForm,
    action: &HotkeyUiAction,
) -> Result<bool, String> {
    let mut changed = false;
    if let Some(slot) = action.clear_slot {
        changed |= form.clear_slot(slot);
    }
    if action.clear_all {
        changed |= form.clear_all();
    }
    if let Some(chord) = action.apply_preset {
        form.apply_preset(chord)?;
        changed = true;
    }
    Ok(changed)
}

/// 绘制 Hotkey 动作的快捷键表单。
///
/// 只负责画控件与收集动作；录制会话、写回 settings、dirty 状态由 `editor.rs`
/// 统一管理。这样无显示器的 egui 单测可以直接调用这个函数。
pub fn hotkey_form_ui(
    ui: &mut egui::Ui,
    form: &HotkeyForm,
    recording_slot: Option<usize>,
    preview: HotkeyModifiers,
    error: Option<&str>,
) -> HotkeyUiAction {
    let mut action = HotkeyUiAction::default();

    ui.label(egui::RichText::new("快捷键").strong());
    ui.label(
        egui::RichText::new(
            "点「录制」后直接按键盘。可以同时按组合键，也可以一次按一个键再松开（例：Alt → 松开 → F4 = Alt+F4）。录制时 LeanDeck 会拦截键盘，不会触发系统快捷键。",
        )
        .small()
        .weak(),
    );
    ui.add_space(4.0);

    if let Some(slot) = recording_slot {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("● 正在录制快捷键 {}…", slot + 1))
                        .strong()
                        .color(egui::Color32::from_rgb(230, 170, 60)),
                );
                if ui.button("取消录制").clicked() {
                    action.cancel_recording = true;
                }
            });
            if preview.any() {
                ui.label(format!(
                    "已记录修饰键：{}。请再按一个主键；修饰键在松开后仍会保留。",
                    modifiers_label(preview)
                ));
            } else {
                ui.label("等待按键：请按下要发送的组合键。");
            }
            ui.label(
                egui::RichText::new("按 Esc 取消录制（如果只想发送 Esc，请同时按住一个修饰键，例如 Ctrl+Esc）。")
                    .small()
                    .weak(),
            );
        });
    }
    if let Some(error) = error {
        ui.label(
            egui::RichText::new(error)
                .small()
                .color(egui::Color32::from_rgb(230, 120, 110)),
        );
    }
    ui.add_space(4.0);

    ui.add_enabled_ui(recording_slot.is_none(), |ui| {
        ui.horizontal(|ui| {
            ui.label("常用预设");
            egui::ComboBox::from_id_salt("hotkey_preset_picker")
                .selected_text("选择并写入第一个空槽位…")
                .width(250.0)
                .show_ui(ui, |ui| {
                    for preset in HOTKEY_PRESETS {
                        if ui
                            .selectable_label(
                                false,
                                format!("{}    {}", preset.name, preset.chord.label()),
                            )
                            .clicked()
                        {
                            action.apply_preset = Some(preset.chord);
                        }
                    }
                });
            if ui
                .add_enabled(!form.is_empty(), egui::Button::new("清空全部"))
                .clicked()
            {
                action.clear_all = true;
            }
        });
        ui.add_space(4.0);
        egui::Grid::new("hotkey_slots_grid")
            .num_columns(3)
            .spacing([10.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                for (slot, chord) in form.slots.iter().enumerate() {
                    ui.label(egui::RichText::new(format!("快捷键 {}", slot + 1)).strong());
                    match chord {
                        Some(chord) => {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(chord.label()).monospace());
                                if !is_supported_key(chord.vk) {
                                    ui.label(
                                        egui::RichText::new("当前版本无法发送这个键")
                                            .small()
                                            .color(egui::Color32::from_rgb(230, 170, 60)),
                                    );
                                }
                            });
                        }
                        None => {
                            ui.label(egui::RichText::new("未设置").weak().italics());
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.button("录制").clicked() {
                            action.start_slot = Some(slot);
                        }
                        if ui
                            .add_enabled(chord.is_some(), egui::Button::new("清除"))
                            .clicked()
                        {
                            action.clear_slot = Some(slot);
                        }
                    });
                    ui.end_row();
                }
            });
    });
    ui.label(
        egui::RichText::new("需要多步宏（例如快捷键 → 延迟 → 快捷键）时，把 Hotkey 和 Delay 子动作放进 Multi Action，再逐个录制。")
            .small()
            .weak(),
    );

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mods(ctrl: bool, shift: bool, alt: bool, cmd: bool) -> HotkeyModifiers {
        HotkeyModifiers {
            ctrl,
            shift,
            alt,
            cmd,
        }
    }

    #[test]
    fn form_writes_official_hotkey_slots_and_placeholder() {
        let mut form = HotkeyForm::from_settings(&json!({}));
        assert_eq!(form.slots.len(), DEFAULT_SLOT_COUNT);
        let ctrl_shift_s = HotkeyChord {
            vk: 0x53,
            modifiers: mods(true, true, false, false),
        };
        form.set_chord(0, ctrl_shift_s).unwrap();

        let mut settings = json!({ "KeepMe": 1, "Coalesce": false });
        form.write_settings(&mut settings);

        assert_eq!(settings["KeepMe"], 1);
        assert_eq!(settings["Coalesce"], true);
        let items = settings["Hotkeys"].as_array().unwrap();
        assert_eq!(items.len(), DEFAULT_SLOT_COUNT);
        assert_eq!(items[0]["NativeCode"], 83);
        assert_eq!(items[0]["VKeyCode"], 83);
        assert_eq!(items[0]["QTKeyCode"], 83);
        assert_eq!(items[0]["KeyModifiers"], 3);
        assert_eq!(items[0]["KeyCtrl"], true);
        assert_eq!(items[0]["KeyShift"], true);
        assert_eq!(items[0]["KeyOption"], false);
        assert_eq!(items[0]["KeyCmd"], false);
        assert_eq!(
            items[1],
            json!({
                "KeyCmd": false,
                "KeyCtrl": false,
                "KeyModifiers": 0,
                "KeyOption": false,
                "KeyShift": false,
                "NativeCode": 146,
                "QTKeyCode": 33554431,
                "VKeyCode": -1
            })
        );
    }

    #[test]
    fn form_reads_real_win_shift_s_and_mic_profile_shape() {
        let settings = json!({
            "Coalesce": true,
            "Hotkeys": [
                { "KeyCmd": true, "KeyCtrl": false, "KeyModifiers": 9, "KeyOption": false, "KeyShift": true, "NativeCode": 83, "QTKeyCode": 83, "VKeyCode": -1 },
                { "KeyCmd": false, "KeyCtrl": false, "KeyModifiers": 0, "KeyOption": false, "KeyShift": false, "NativeCode": 146, "QTKeyCode": 33554431, "VKeyCode": -1 },
                { "KeyCmd": false, "KeyCtrl": false, "KeyModifiers": 4, "KeyOption": true, "KeyShift": false, "NativeCode": 32, "QTKeyCode": 32, "VKeyCode": 32 },
                { "KeyCmd": false, "KeyCtrl": false, "KeyModifiers": 0, "KeyOption": false, "KeyShift": false, "NativeCode": 146, "QTKeyCode": 33554431, "VKeyCode": -1 }
            ]
        });
        let form = HotkeyForm::from_settings(&settings);
        assert_eq!(
            form.slots[0],
            Some(HotkeyChord {
                vk: 0x53,
                modifiers: mods(false, true, false, true)
            })
        );
        assert_eq!(form.slots[1], None);
        assert_eq!(
            form.slots[2],
            Some(HotkeyChord {
                vk: 0x20,
                modifiers: mods(false, false, true, false)
            })
        );
        assert_eq!(form.slots[0].unwrap().label(), "Win + Shift + S");
        assert_eq!(form.slots[2].unwrap().label(), "Alt + Space");
    }

    #[test]
    fn roundtrip_preserves_slots_and_unknown_positive_keys() {
        let settings = json!({
            "Hotkeys": [
                { "NativeCode": 200, "KeyCtrl": true, "KeyShift": false, "KeyOption": false, "KeyCmd": false },
                { "NativeCode": 146 },
                { "NativeCode": 65, "KeyCtrl": false, "KeyShift": false, "KeyOption": false, "KeyCmd": false },
                { "NativeCode": 0 }
            ]
        });
        let form = HotkeyForm::from_settings(&settings);
        assert_eq!(form.slots[0].unwrap().vk, 200, "未知正整数 vk 不能在解析时丢失");
        assert_eq!(form.slots[1], None);
        assert_eq!(form.slots[2].unwrap().vk, 65);
        assert_eq!(form.slots[3], None);

        let mut written = settings.clone();
        form.write_settings(&mut written);
        let again = HotkeyForm::from_settings(&written);
        assert_eq!(again, form);
    }

    #[test]
    fn longer_legacy_hotkey_lists_are_not_truncated() {
        let mut items = vec![];
        for index in 0..6 {
            items.push(HotkeyChord {
                vk: 0x70 + index,
                modifiers: HotkeyModifiers::NONE,
            }
            .to_settings_value());
        }
        let form = HotkeyForm::from_settings(&json!({ "Hotkeys": items }));
        assert_eq!(form.slots.len(), 6);
        let mut settings = json!({});
        form.write_settings(&mut settings);
        assert_eq!(settings["Hotkeys"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn duplicate_chords_are_rejected_instead_of_sending_twice() {
        let ctrl_c = HotkeyChord {
            vk: 0x43,
            modifiers: CTRL,
        };
        let mut form = HotkeyForm::from_settings(&json!({}));
        form.set_chord(0, ctrl_c).unwrap();
        let error = form.set_chord(1, ctrl_c).unwrap_err();
        assert!(error.contains("快捷键 1"), "{error}");
        assert_eq!(form.slots[1], None);
        // 同一个槽位重新录制成同一个组合键不算冲突。
        form.set_chord(0, ctrl_c).unwrap();
    }

    #[test]
    fn preset_fills_first_empty_slot_and_reports_duplicates_and_full_slots() {
        let mut form = HotkeyForm::from_settings(&json!({}));
        let slot = form.apply_preset(HOTKEY_PRESETS[0].chord).unwrap();
        assert_eq!(slot, 0);
        let error = form.apply_preset(HOTKEY_PRESETS[0].chord).unwrap_err();
        assert!(error.contains("已在快捷键 1"), "{error}");
        for preset in &HOTKEY_PRESETS[1..4] {
            form.apply_preset(preset.chord).unwrap();
        }
        let error = form.apply_preset(HOTKEY_PRESETS[5].chord).unwrap_err();
        assert!(error.contains("全部快捷键槽位都已占用"), "{error}");
    }

    #[test]
    fn clear_slot_and_clear_all_are_reported_as_changes() {
        let mut form = HotkeyForm::from_settings(&json!({}));
        assert!(!form.clear_slot(0));
        form.slots[0] = Some(HotkeyChord {
            vk: 0x43,
            modifiers: CTRL,
        });
        form.slots[2] = Some(HotkeyChord {
            vk: 0x56,
            modifiers: CTRL,
        });
        assert!(form.clear_slot(0));
        assert!(!form.clear_slot(0));
        assert!(!form.is_empty());
        assert!(form.clear_all());
        assert!(!form.clear_all());
        assert!(form.is_empty());
    }

    #[test]
    fn apply_ui_action_preset_sets_form_and_clear_removes_it() {
        let mut form = HotkeyForm::from_settings(&json!({}));
        let action = HotkeyUiAction {
            apply_preset: Some(HOTKEY_PRESETS[0].chord),
            ..Default::default()
        };
        assert!(apply_hotkey_ui_action(&mut form, &action).unwrap());
        assert_eq!(form.slots[0], Some(HOTKEY_PRESETS[0].chord));

        let duplicate = HotkeyUiAction {
            apply_preset: Some(HOTKEY_PRESETS[0].chord),
            ..Default::default()
        };
        assert!(apply_hotkey_ui_action(&mut form, &duplicate).is_err());

        let clear = HotkeyUiAction {
            clear_slot: Some(0),
            ..Default::default()
        };
        assert!(apply_hotkey_ui_action(&mut form, &clear).unwrap());
        assert_eq!(form.slots[0], None);
    }

    #[test]
    fn capture_combines_simultaneous_modifiers() {
        let mut capture = HotkeyCapture::new();
        assert_eq!(
            capture.on_key(0xA2, true),
            Some(HotkeyCaptureEvent::Preview(HotkeyModifiers {
                ctrl: true,
                ..HotkeyModifiers::NONE
            }))
        );
        assert_eq!(capture.on_key(0x10, true), Some(HotkeyCaptureEvent::Preview(CTRL_SHIFT)));
        assert_eq!(
            capture.on_key(0x53, true),
            Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                vk: 0x53,
                modifiers: mods(true, true, false, false),
            }))
        );
        assert_eq!(capture.on_key(0x53, false), None);
    }

    #[test]
    fn capture_combines_keys_pressed_and_released_one_at_a_time() {
        let mut capture = HotkeyCapture::new();
        assert!(matches!(
            capture.on_key(0xA4, true),
            Some(HotkeyCaptureEvent::Preview(HotkeyModifiers { alt: true, .. }))
        ));
        assert_eq!(capture.on_key(0xA4, false), None, "松开 Alt 后修饰键应保留");
        assert_eq!(
            capture.on_key(0x73, true),
            Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                vk: 0x73,
                modifiers: mods(false, false, true, false),
            }))
        );
    }

    #[test]
    fn capture_maps_win_key_to_cmd_flag_and_reports_screenshot_chord() {
        let mut capture = HotkeyCapture::new();
        capture.on_key(0x5B, true);
        capture.on_key(0x5B, false);
        capture.on_key(0xA0, true);
        capture.on_key(0xA0, false);
        assert_eq!(
            capture.on_key(0x53, true),
            Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                vk: 0x53,
                modifiers: mods(false, true, false, true),
            }))
        );
        let chord = HotkeyChord {
            vk: 0x53,
            modifiers: mods(false, true, false, true),
        };
        assert_eq!(chord.to_settings_value()["KeyModifiers"], 9);
    }

    #[test]
    fn capture_ignores_auto_repeat_and_modifier_only_taps() {
        let mut capture = HotkeyCapture::new();
        capture.on_key(0x11, true);
        capture.on_key(0x11, true); // repeated modifier down
        capture.on_key(0x11, false);
        assert_eq!(
            capture.latched(),
            HotkeyModifiers {
                ctrl: true,
                ..HotkeyModifiers::NONE
            }
        );
        assert_eq!(capture.on_key(0x41, true), Some(HotkeyCaptureEvent::Captured(HotkeyChord { vk: 0x41, modifiers: mods(true, false, false, false) })));
        assert_eq!(capture.on_key(0x41, true), None, "完成后不再产生事件");
    }

    #[test]
    fn escape_cancels_without_modifiers_but_ctrl_escape_is_recorded() {
        let mut plain = HotkeyCapture::new();
        assert_eq!(plain.on_key(0x1B, true), Some(HotkeyCaptureEvent::Cancelled));

        let mut with_ctrl = HotkeyCapture::new();
        with_ctrl.on_key(0xA2, true);
        with_ctrl.on_key(0xA2, false);
        assert_eq!(
            with_ctrl.on_key(0x1B, true),
            Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                vk: 0x1B,
                modifiers: mods(true, false, false, false),
            }))
        );
    }

    #[test]
    fn unsupported_keys_are_reported_and_capture_continues() {
        let mut capture = HotkeyCapture::new();
        assert_eq!(capture.on_key(0xE2, true), Some(HotkeyCaptureEvent::Unsupported(0xE2)));
        assert_eq!(capture.on_key(0xE2, true), None, "同一不支持的键按住重复不刷错误");
        assert_eq!(capture.on_key(0xE2, false), None);
        capture.on_key(0xA2, true);
        capture.on_key(0xA2, false);
        assert_eq!(
            capture.on_key(0x43, true),
            Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                vk: 0x43,
                modifiers: mods(true, false, false, false),
            }))
        );
    }

    #[test]
    fn supported_media_numpad_and_function_keys_are_captured() {
        for vk in [0xB3u16, 0x6B, 0x6D, 0x7C, 0x2C, 0x14] {
            let mut capture = HotkeyCapture::new();
            assert_eq!(
                capture.on_key(vk, true),
                Some(HotkeyCaptureEvent::Captured(HotkeyChord {
                    vk,
                    modifiers: HotkeyModifiers::NONE,
                })),
                "vk {vk:#x}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn recorder_installs_and_stops_cleanly() {
        let mut recorder = HotkeyRecorder::start().expect("低级键盘钩子应能安装");
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert!(recorder.poll().is_empty(), "未按键时不应有录制事件");
        recorder.stop();
        recorder.stop(); // 幂等
        // 停止后再次启动也应当正常。
        let mut again = HotkeyRecorder::start().expect("第二次录制应能正常启动");
        again.stop();
    }
}
