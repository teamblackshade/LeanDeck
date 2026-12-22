//! 可复用的快捷键（Hotkey）数据模型。
//!
//! 官方 Stream Deck 的 `system.hotkey` 动作把组合键存成 `Hotkeys` 数组，每个槽位是
//! `{ NativeCode, VKeyCode, QTKeyCode, KeyCtrl, KeyShift, KeyOption, KeyCmd, KeyModifiers }`。
//! 这里只放纯数据与转换逻辑（不碰 enigo / Windows API）：
//!
//! - GUI 录制面板用它读写官方 profile 槽位；
//! - 执行层用 [`key_label`] 判断一个主键是否受支持，实际发送仍由
//!   `builtin_actions::vk_to_key` 负责。
//!
//! 真实官方 profile 里 `KeyModifiers` 位图是：`Shift = 1`、`Ctrl = 2`、`Alt = 4`、
//! `Cmd = 8`（macOS 的 Cmd，在 Windows 上就是 Win 键）。例如 Win+Shift+S 是 `9`，
//! Alt+Space 是 `4`，Ctrl+Shift+S 是 `3`。

use serde_json::{Value, json};

/// 官方空槽位占位用的 `NativeCode`。
pub const EMPTY_NATIVE_CODE: u16 = 146;
/// 官方 profile 默认写 4 个快捷键槽位。
pub const DEFAULT_SLOT_COUNT: usize = 4;

/// 官方 `KeyModifiers` 位：Shift = 1。
const SHIFT_BIT: u8 = 1;
/// 官方 `KeyModifiers` 位：Ctrl = 2。
const CTRL_BIT: u8 = 2;
/// 官方 `KeyModifiers` 位：Alt = 4。
const ALT_BIT: u8 = 4;
/// 官方 `KeyModifiers` 位：Cmd / Win = 8。
const CMD_BIT: u8 = 8;

/// 官方占位槽位的 `QTKeyCode`（`0x01FF_FFFF`，Qt::Key_unknown 附近的哨兵值）。
const EMPTY_QT_KEY_CODE: i64 = 33_554_431;

/// 快捷键的修饰键集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Windows 键 / macOS Command 键。
    pub cmd: bool,
}

impl HotkeyModifiers {
    /// 没有任何修饰键。
    pub const NONE: Self = Self {
        ctrl: false,
        shift: false,
        alt: false,
        cmd: false,
    };

    /// 是否至少按了一个修饰键。
    pub fn any(self) -> bool {
        self.ctrl || self.shift || self.alt || self.cmd
    }

    /// 官方 `KeyModifiers` 位图：Shift=1, Ctrl=2, Alt=4, Cmd=8。
    pub fn bitmask(self) -> u8 {
        let mut mask = 0;
        if self.shift {
            mask |= SHIFT_BIT;
        }
        if self.ctrl {
            mask |= CTRL_BIT;
        }
        if self.alt {
            mask |= ALT_BIT;
        }
        if self.cmd {
            mask |= CMD_BIT;
        }
        mask
    }

    /// 从官方 `KeyModifiers` 位图还原；未知高位被忽略。
    pub fn from_bitmask(mask: u8) -> Self {
        Self {
            ctrl: mask & CTRL_BIT != 0,
            shift: mask & SHIFT_BIT != 0,
            alt: mask & ALT_BIT != 0,
            cmd: mask & CMD_BIT != 0,
        }
    }

    /// 是否没有任何修饰键（等价于 `!any()`）。
    pub fn is_empty(self) -> bool {
        !self.any()
    }
}

/// 一个「修饰键 + 主键」的快捷键组合。主键用 Windows 虚拟键码表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyChord {
    pub vk: u16,
    pub modifiers: HotkeyModifiers,
}

impl HotkeyChord {
    /// 生成官方 Stream Deck 槽位对象
    /// （`NativeCode`、`VKeyCode`、`QTKeyCode`、`KeyCtrl`、`KeyShift`、`KeyOption`、`KeyCmd`、`KeyModifiers`）。
    pub fn to_settings_value(self) -> serde_json::Value {
        let modifiers = self.modifiers;
        json!({
            "NativeCode": self.vk,
            "VKeyCode": self.vk,
            "QTKeyCode": qt_key_code(self.vk),
            "KeyCtrl": modifiers.ctrl,
            "KeyShift": modifiers.shift,
            "KeyOption": modifiers.alt,
            "KeyCmd": modifiers.cmd,
            "KeyModifiers": modifiers.bitmask(),
        })
    }

    /// 从官方槽位对象解析。
    ///
    /// 空占位（`NativeCode <= 0` 或 `146`）、非对象、缺少 `NativeCode` 都返回 `None`。
    /// 其它正数 vk 一律保留，即使当前执行层并不能模拟这个键——这样保存 profile 时
    /// 不会悄悄丢掉不认识的键。
    pub fn from_settings_value(value: &serde_json::Value) -> Option<Self> {
        let object = value.as_object()?;
        let code = object.get("NativeCode")?.as_i64()?;
        if code <= 0 || code == i64::from(EMPTY_NATIVE_CODE) {
            return None;
        }
        let vk = u16::try_from(code).ok()?;

        // 官方同时写四个布尔字段和 KeyModifiers 位图，正常两者一致。
        // 以布尔字段为准；只有位图的精简数据也能还原。
        let mask = object.get("KeyModifiers").and_then(Value::as_u64).unwrap_or(0) as u8;
        let flag = |key: &str, bit: u8| {
            object
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(mask & bit != 0)
        };

        Some(Self {
            vk,
            modifiers: HotkeyModifiers {
                ctrl: flag("KeyCtrl", CTRL_BIT),
                shift: flag("KeyShift", SHIFT_BIT),
                alt: flag("KeyOption", ALT_BIT),
                cmd: flag("KeyCmd", CMD_BIT),
            },
        })
    }

    /// 人类可读标签，例如 `"Ctrl + Shift + S"`、`"Win + Shift + S"`、`"Alt + F4"`、
    /// `"↑"`、`"Num +"`。
    ///
    /// 修饰键顺序为 Win、Ctrl、Alt、Shift：既符合 `Win + Shift + S` 的 Windows 写法，
    /// 也保留 `Ctrl + Shift + Esc`、`Ctrl + Alt + Del` 的习惯顺序。
    /// 执行层不认识的 vk 用 `VK <十进制>` 兜底，不会丢信息。
    pub fn label(self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.modifiers.cmd {
            parts.push("Win");
        }
        if self.modifiers.ctrl {
            parts.push("Ctrl");
        }
        if self.modifiers.alt {
            parts.push("Alt");
        }
        if self.modifiers.shift {
            parts.push("Shift");
        }
        match key_label(self.vk) {
            Some(key) => {
                parts.push(key);
                parts.join(" + ")
            }
            None => {
                let fallback = format!("VK {}", self.vk);
                parts.push(&fallback);
                parts.join(" + ")
            }
        }
    }
}

/// 官方空占位槽位，字段与真实 profile 完全一致：
/// `KeyCmd false, KeyCtrl false, KeyModifiers 0, KeyOption false, KeyShift false,
/// NativeCode 146, QTKeyCode 33554431, VKeyCode -1`。
pub fn empty_slot_value() -> serde_json::Value {
    json!({
        "NativeCode": EMPTY_NATIVE_CODE,
        "VKeyCode": -1,
        "QTKeyCode": EMPTY_QT_KEY_CODE,
        "KeyCtrl": false,
        "KeyShift": false,
        "KeyOption": false,
        "KeyCmd": false,
        "KeyModifiers": 0,
    })
}

/// LeanDeck 执行层（`builtin_actions::vk_to_key`）支持的全部主键及其标签。
///
/// 必须按 vk 升序排列，且不能包含 `0` 或 [`EMPTY_NATIVE_CODE`]（146）。
/// `builtin_actions` 的测试会遍历 `0..=u16::MAX`，保证这里报告的每个 vk 都能映射到
/// 一个 enigo 键。
const KEY_LABELS: &[(u16, &str)] = &[
    // 编辑 / 控制键
    (0x08, "Backspace"),
    (0x09, "Tab"),
    (0x0D, "Enter"),
    (0x13, "Pause"),
    (0x14, "Caps Lock"),
    (0x1B, "Esc"),
    (0x20, "Space"),
    (0x21, "Page Up"),
    (0x22, "Page Down"),
    (0x23, "End"),
    (0x24, "Home"),
    (0x25, "←"),
    (0x26, "↑"),
    (0x27, "→"),
    (0x28, "↓"),
    (0x2C, "Print Screen"),
    (0x2D, "Insert"),
    (0x2E, "Delete"),
    // 主键盘数字 0-9
    (0x30, "0"),
    (0x31, "1"),
    (0x32, "2"),
    (0x33, "3"),
    (0x34, "4"),
    (0x35, "5"),
    (0x36, "6"),
    (0x37, "7"),
    (0x38, "8"),
    (0x39, "9"),
    // 字母 A-Z
    (0x41, "A"),
    (0x42, "B"),
    (0x43, "C"),
    (0x44, "D"),
    (0x45, "E"),
    (0x46, "F"),
    (0x47, "G"),
    (0x48, "H"),
    (0x49, "I"),
    (0x4A, "J"),
    (0x4B, "K"),
    (0x4C, "L"),
    (0x4D, "M"),
    (0x4E, "N"),
    (0x4F, "O"),
    (0x50, "P"),
    (0x51, "Q"),
    (0x52, "R"),
    (0x53, "S"),
    (0x54, "T"),
    (0x55, "U"),
    (0x56, "V"),
    (0x57, "W"),
    (0x58, "X"),
    (0x59, "Y"),
    (0x5A, "Z"),
    // 小键盘数字与运算符
    (0x60, "Num 0"),
    (0x61, "Num 1"),
    (0x62, "Num 2"),
    (0x63, "Num 3"),
    (0x64, "Num 4"),
    (0x65, "Num 5"),
    (0x66, "Num 6"),
    (0x67, "Num 7"),
    (0x68, "Num 8"),
    (0x69, "Num 9"),
    (0x6A, "Num *"),
    (0x6B, "Num +"),
    (0x6D, "Num -"),
    (0x6E, "Num ."),
    (0x6F, "Num /"),
    // 功能键 F1-F20
    (0x70, "F1"),
    (0x71, "F2"),
    (0x72, "F3"),
    (0x73, "F4"),
    (0x74, "F5"),
    (0x75, "F6"),
    (0x76, "F7"),
    (0x77, "F8"),
    (0x78, "F9"),
    (0x79, "F10"),
    (0x7A, "F11"),
    (0x7B, "F12"),
    (0x7C, "F13"),
    (0x7D, "F14"),
    (0x7E, "F15"),
    (0x7F, "F16"),
    (0x80, "F17"),
    (0x81, "F18"),
    (0x82, "F19"),
    (0x83, "F20"),
    // 锁定键
    (0x90, "Num Lock"),
    // 音量与媒体键
    (0xAD, "Volume Mute"),
    (0xAE, "Volume Down"),
    (0xAF, "Volume Up"),
    (0xB0, "Next Track"),
    (0xB1, "Previous Track"),
    (0xB2, "Stop"),
    (0xB3, "Play/Pause"),
    // 美式布局 OEM 标点（与 builtin_actions::vk_to_key 的 OEM 映射一一对应）
    (0xBA, ";"),
    (0xBB, "="),
    (0xBC, ","),
    (0xBD, "-"),
    (0xBE, "."),
    (0xBF, "/"),
    (0xC0, "`"),
    (0xDB, "["),
    (0xDC, "\\"),
    (0xDD, "]"),
    (0xDE, "'"),
];

/// 主键的官方风格标签；执行层不支持这个 vk（包括 `0` 和 146 占位）时返回 `None`。
///
/// 覆盖范围与 `builtin_actions::vk_to_key` 完全一致。
pub fn key_label(vk: u16) -> Option<&'static str> {
    KEY_LABELS
        .iter()
        .find_map(|&(code, label)| (code == vk).then_some(label))
}

/// 执行层是否能模拟这个主键。
pub fn is_supported_key(vk: u16) -> bool {
    key_label(vk).is_some()
}

/// 官方槽位 `QTKeyCode` 的近似值（Qt 键码）。
///
/// - 字母、数字、空格是 ASCII，和 vk 数值相同（官方 profile 里 S → 83、Space → 32）；
/// - OEM 标点与小键盘数字/运算符用美式布局下对应的 ASCII 字符；
/// - 编辑键、方向键、功能键、媒体键落在 Qt 的 `0x0100_0000` 特殊键区间；
/// - 其余（含未知 vk）退回 `vk` 本身，保证信息不丢。
pub fn qt_key_code(vk: u16) -> i64 {
    match vk {
        // 主键盘数字与字母：Qt::Key_0..9 / Qt::Key_A..Z == ASCII。
        0x30..=0x39 | 0x41..=0x5A => i64::from(vk),
        // OEM 标点：Qt 用对应字符的 ASCII（美式布局）。
        0xBA => i64::from(b';'),
        0xBB => i64::from(b'='),
        0xBC => i64::from(b','),
        0xBD => i64::from(b'-'),
        0xBE => i64::from(b'.'),
        0xBF => i64::from(b'/'),
        0xC0 => i64::from(b'`'),
        0xDB => i64::from(b'['),
        0xDC => i64::from(b'\\'),
        0xDD => i64::from(b']'),
        0xDE => i64::from(b'\''),
        // 小键盘：Qt 上报 ASCII 数字/运算符，再叠加 Keypad modifier。
        0x60..=0x69 => i64::from(b'0') + i64::from(vk - 0x60),
        0x6A => i64::from(b'*'),
        0x6B => i64::from(b'+'),
        0x6C => i64::from(b','),
        0x6D => i64::from(b'-'),
        0x6E => i64::from(b'.'),
        0x6F => i64::from(b'/'),
        // 以下为 Qt::Key_* 特殊键（0x01000000 起）。
        0x08 => 0x0100_0003, // Qt::Key_Backspace
        0x09 => 0x0100_0001, // Qt::Key_Tab
        0x0D => 0x0100_0004, // Qt::Key_Return
        0x13 => 0x0100_0008, // Qt::Key_Pause
        0x14 => 0x0100_0024, // Qt::Key_CapsLock
        0x1B => 0x0100_0000, // Qt::Key_Escape
        0x20 => 0x20,        // Qt::Key_Space 是 ASCII
        0x21 => 0x0100_0016, // Qt::Key_PageUp
        0x22 => 0x0100_0017, // Qt::Key_PageDown
        0x23 => 0x0100_0011, // Qt::Key_End
        0x24 => 0x0100_0010, // Qt::Key_Home
        0x25 => 0x0100_0012, // Qt::Key_Left
        0x26 => 0x0100_0013, // Qt::Key_Up
        0x27 => 0x0100_0014, // Qt::Key_Right
        0x28 => 0x0100_0015, // Qt::Key_Down
        0x2C => 0x0100_0009, // Qt::Key_Print
        0x2D => 0x0100_0006, // Qt::Key_Insert
        0x2E => 0x0100_0007, // Qt::Key_Delete
        0x70..=0x83 => 0x0100_0030 + i64::from(vk - 0x70), // Qt::Key_F1..F20
        0x90 => 0x0100_0025, // Qt::Key_NumLock
        0xAD => 0x0100_0071, // Qt::Key_VolumeMute
        0xAE => 0x0100_0070, // Qt::Key_VolumeDown
        0xAF => 0x0100_0072, // Qt::Key_VolumeUp
        0xB0 => 0x0100_0083, // Qt::Key_MediaNext
        0xB1 => 0x0100_0082, // Qt::Key_MediaPrevious
        0xB2 => 0x0100_0081, // Qt::Key_MediaStop
        0xB3 => 0x0100_0086, // Qt::Key_MediaTogglePlayPause
        _ => i64::from(vk),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn mods(ctrl: bool, shift: bool, alt: bool, cmd: bool) -> HotkeyModifiers {
        HotkeyModifiers { ctrl, shift, alt, cmd }
    }

    fn chord(vk: u16, modifiers: HotkeyModifiers) -> HotkeyChord {
        HotkeyChord { vk, modifiers }
    }

    #[test]
    fn modifiers_bitmask_matches_real_profiles() {
        assert_eq!(EMPTY_NATIVE_CODE, 146);
        assert_eq!(DEFAULT_SLOT_COUNT, 4);
        assert_eq!(HotkeyModifiers::NONE, HotkeyModifiers::default());
        assert_eq!(HotkeyModifiers::NONE.bitmask(), 0);
        assert!(!HotkeyModifiers::NONE.any());
        assert!(HotkeyModifiers::NONE.is_empty());

        // 逐位核对官方 KeyModifiers：Shift=1, Ctrl=2, Alt=4, Cmd=8。
        assert_eq!(mods(false, true, false, false).bitmask(), 1);
        assert_eq!(mods(true, false, false, false).bitmask(), 2);
        assert_eq!(mods(false, false, true, false).bitmask(), 4);
        assert_eq!(mods(false, false, false, true).bitmask(), 8);
        assert_eq!(mods(true, true, false, false).bitmask(), 3);

        // 真实 profile：Win+Shift+S → KeyModifiers 9, KeyCmd true, KeyShift true。
        let win_shift_s = chord(0x53, mods(false, true, false, true));
        assert_eq!(win_shift_s.to_settings_value()["KeyModifiers"], 9);
        // 真实 profile：Alt+Space（官方麦克风键）→ KeyModifiers 4, KeyOption true。
        let alt_space = chord(0x20, mods(false, false, true, false));
        assert_eq!(alt_space.to_settings_value()["KeyModifiers"], 4);

        // 位图与结构互逆；未知高位被丢弃。
        for mask in 0..=255u8 {
            let parsed = HotkeyModifiers::from_bitmask(mask);
            assert_eq!(parsed.bitmask(), mask & 0x0F, "mask {mask}");
            assert_eq!(parsed.any(), !parsed.is_empty());
            assert_eq!(HotkeyModifiers::from_bitmask(parsed.bitmask()), parsed);
        }
        assert_eq!(HotkeyModifiers::from_bitmask(9), mods(false, true, false, true));
        assert_eq!(HotkeyModifiers::from_bitmask(4), mods(false, false, true, false));
        assert_eq!(HotkeyModifiers::from_bitmask(3), mods(true, true, false, false));
    }

    #[test]
    fn slot_roundtrip_for_common_chords() {
        // Ctrl+Shift+S
        let ctrl_shift_s = chord(0x53, mods(true, true, false, false));
        let value = ctrl_shift_s.to_settings_value();
        assert_eq!(
            value,
            json!({
                "NativeCode": 83,
                "VKeyCode": 83,
                "QTKeyCode": 83,
                "KeyCtrl": true,
                "KeyShift": true,
                "KeyOption": false,
                "KeyCmd": false,
                "KeyModifiers": 3,
            })
        );
        assert_eq!(HotkeyChord::from_settings_value(&value), Some(ctrl_shift_s));

        // Win+Shift+S
        let win_shift_s = chord(0x53, mods(false, true, false, true));
        let value = win_shift_s.to_settings_value();
        assert_eq!(
            value,
            json!({
                "NativeCode": 83,
                "VKeyCode": 83,
                "QTKeyCode": 83,
                "KeyCtrl": false,
                "KeyShift": true,
                "KeyOption": false,
                "KeyCmd": true,
                "KeyModifiers": 9,
            })
        );
        assert_eq!(HotkeyChord::from_settings_value(&value), Some(win_shift_s));

        // Alt+F4
        let alt_f4 = chord(0x73, mods(false, false, true, false));
        let value = alt_f4.to_settings_value();
        assert_eq!(value["NativeCode"], 0x73);
        assert_eq!(value["KeyOption"], true);
        assert_eq!(value["KeyModifiers"], 4);
        assert_eq!(value["QTKeyCode"], 0x0100_0033);
        assert_eq!(HotkeyChord::from_settings_value(&value), Some(alt_f4));

        // 真实 profile 形状（VKeyCode 为 -1、只有部分布尔字段）也能解析。
        let real = json!({
            "KeyCmd": true, "KeyCtrl": false, "KeyModifiers": 9, "KeyOption": false,
            "KeyShift": true, "NativeCode": 83, "QTKeyCode": 83, "VKeyCode": -1
        });
        assert_eq!(HotkeyChord::from_settings_value(&real), Some(win_shift_s));
        let real_mic = json!({
            "KeyCmd": false, "KeyCtrl": false, "KeyModifiers": 4, "KeyOption": true,
            "KeyShift": false, "NativeCode": 32, "QTKeyCode": 32, "VKeyCode": 32
        });
        assert_eq!(
            HotkeyChord::from_settings_value(&real_mic),
            Some(chord(0x20, mods(false, false, true, false)))
        );
    }

    #[test]
    fn slot_roundtrip_for_media_keys() {
        for vk in [0xB0u16, 0xB1, 0xB2, 0xB3, 0xAD, 0xAE, 0xAF] {
            let plain = chord(vk, HotkeyModifiers::NONE);
            let value = plain.to_settings_value();
            assert_eq!(value["NativeCode"], i64::from(vk));
            assert_eq!(value["VKeyCode"], i64::from(vk));
            assert_eq!(value["KeyModifiers"], 0);
            let qt = value["QTKeyCode"].as_i64().unwrap();
            assert!((0x0100_0000..=0x0100_FFFF).contains(&qt), "vk {vk:#x} qt {qt:#x}");
            assert_eq!(HotkeyChord::from_settings_value(&value), Some(plain));

            // 带修饰键（如 Ctrl + 媒体键、Win + 音量键）同样可往返。
            let with_mods = chord(vk, mods(true, false, false, true));
            let value = with_mods.to_settings_value();
            assert_eq!(value["KeyModifiers"], 10);
            assert_eq!(HotkeyChord::from_settings_value(&value), Some(with_mods));
        }
    }

    #[test]
    fn every_supported_key_roundtrips_with_every_modifier_mask() {
        let mut count = 0;
        for vk in 0..=u16::MAX {
            if key_label(vk).is_none() {
                continue;
            }
            count += 1;
            for mask in 0..16u8 {
                let original = chord(vk, HotkeyModifiers::from_bitmask(mask));
                let value = original.to_settings_value();
                assert_eq!(value["NativeCode"], i64::from(vk));
                assert_eq!(value["KeyModifiers"], i64::from(mask));
                assert_eq!(HotkeyChord::from_settings_value(&value), Some(original), "vk {vk:#x} mask {mask}");
            }
        }
        assert_eq!(count, 108, "支持的主键数量变了就同步检查 vk_to_key 与测试列表");
    }

    #[test]
    fn bitmask_only_slot_payload_is_understood() {
        let value = json!({ "NativeCode": 83, "KeyModifiers": 9 });
        assert_eq!(
            HotkeyChord::from_settings_value(&value),
            Some(chord(0x53, mods(false, true, false, true)))
        );
        // 显式布尔字段优先于位图。
        let value = json!({ "NativeCode": 83, "KeyModifiers": 9, "KeyCtrl": true, "KeyShift": false, "KeyCmd": false });
        assert_eq!(
            HotkeyChord::from_settings_value(&value),
            Some(chord(0x53, mods(true, false, false, false)))
        );
    }

    #[test]
    fn empty_placeholder_is_created_and_skipped() {
        assert_eq!(
            empty_slot_value(),
            json!({
                "KeyCmd": false,
                "KeyCtrl": false,
                "KeyModifiers": 0,
                "KeyOption": false,
                "KeyShift": false,
                "NativeCode": 146,
                "QTKeyCode": 33554431,
                "VKeyCode": -1,
            })
        );
        // 直接拿 146 构造的 chord 不是官方占位（VKeyCode/QTKeyCode 不同），
        // 官方占位只能由 empty_slot_value 生成。
        assert_ne!(empty_slot_value(), json!({ "NativeCode": EMPTY_NATIVE_CODE }));
        assert_eq!(empty_slot_value()["QTKeyCode"], 33_554_431);
        assert_eq!(empty_slot_value()["VKeyCode"], -1);

        // 空占位一律跳过：包括带修饰键的 146、0、负数。
        for value in [
            empty_slot_value(),
            json!({ "NativeCode": 146 }),
            json!({ "NativeCode": 146, "KeyCtrl": true, "KeyCmd": true, "KeyModifiers": 10 }),
            json!({ "NativeCode": 0 }),
            json!({ "NativeCode": 0, "KeyShift": true }),
            json!({ "NativeCode": -1 }),
            json!({ "NativeCode": -146 }),
        ] {
            assert_eq!(HotkeyChord::from_settings_value(&value), None, "{value}");
        }
        // 非对象 / 缺字段 / 非整数都不是合法槽位。
        for value in [
            json!(null),
            json!(true),
            json!(42),
            json!("83"),
            json!([]),
            json!([{ "NativeCode": 83 }]),
            json!({}),
            json!({ "KeyCtrl": true }),
            json!({ "NativeCode": null }),
            json!({ "NativeCode": "83" }),
            json!({ "NativeCode": 83.5 }),
        ] {
            assert_eq!(HotkeyChord::from_settings_value(&value), None, "{value}");
        }
    }

    #[test]
    fn unknown_positive_vk_is_preserved() {
        // 200 = 0xC8：官方数据里出现过，但现代执行层没有映射。
        for vk in [200u16, 0x84, 0xFF, 0xFFFF] {
            assert!(!is_supported_key(vk), "vk {vk:#x} 不应被当成可执行键");
            assert_eq!(key_label(vk), None);
            let value = json!({
                "NativeCode": vk,
                "VKeyCode": -1,
                "QTKeyCode": vk,
                "KeyCtrl": true,
                "KeyShift": false,
                "KeyOption": false,
                "KeyCmd": false,
                "KeyModifiers": 2,
            });
            let parsed = HotkeyChord::from_settings_value(&value).expect("未知正数 vk 必须保留");
            assert_eq!(parsed, chord(vk, mods(true, false, false, false)));
            let written = parsed.to_settings_value();
            assert_eq!(written["NativeCode"], i64::from(vk));
            assert_eq!(HotkeyChord::from_settings_value(&written), Some(parsed));
            // 超出 u16 的 NativeCode 不是合法 vk。
            assert_eq!(HotkeyChord::from_settings_value(&json!({ "NativeCode": 65536i64 })), None);
        }
    }

    #[test]
    fn labels_are_human_readable() {
        assert_eq!(chord(0x53, mods(true, true, false, false)).label(), "Ctrl + Shift + S");
        assert_eq!(chord(0x53, mods(false, true, false, true)).label(), "Win + Shift + S");
        assert_eq!(chord(0x73, mods(false, false, true, false)).label(), "Alt + F4");
        assert_eq!(chord(0x20, mods(false, false, true, false)).label(), "Alt + Space");
        assert_eq!(chord(0x43, mods(true, false, false, false)).label(), "Ctrl + C");
        assert_eq!(chord(0x52, mods(false, false, false, true)).label(), "Win + R");
        assert_eq!(chord(0x1B, mods(true, true, false, false)).label(), "Ctrl + Shift + Esc");

        // 无修饰键：只显示主键，包括方向箭头与小键盘符号。
        assert_eq!(chord(0x26, HotkeyModifiers::NONE).label(), "↑");
        assert_eq!(chord(0x28, HotkeyModifiers::NONE).label(), "↓");
        assert_eq!(chord(0x25, HotkeyModifiers::NONE).label(), "←");
        assert_eq!(chord(0x27, HotkeyModifiers::NONE).label(), "→");
        assert_eq!(chord(0x6B, HotkeyModifiers::NONE).label(), "Num +");
        assert_eq!(chord(0x6D, HotkeyModifiers::NONE).label(), "Num -");
        assert_eq!(chord(0x60, HotkeyModifiers::NONE).label(), "Num 0");
        assert_eq!(chord(0x41, HotkeyModifiers::NONE).label(), "A");
        assert_eq!(chord(0x30, HotkeyModifiers::NONE).label(), "0");
        assert_eq!(chord(0x70, HotkeyModifiers::NONE).label(), "F1");
        assert_eq!(chord(0xB3, HotkeyModifiers::NONE).label(), "Play/Pause");
        assert_eq!(chord(0xBA, mods(true, false, false, false)).label(), "Ctrl + ;");
        assert_eq!(chord(0xDC, HotkeyModifiers::NONE).label(), "\\");

        // 四个修饰键全部带上时固定按 Win、Ctrl、Alt、Shift 排列。
        assert_eq!(chord(0x41, mods(true, true, true, true)).label(), "Win + Ctrl + Alt + Shift + A");

        // 执行层不认识的 vk 也不能 panic，要有可读兜底。
        assert_eq!(chord(200, HotkeyModifiers::NONE).label(), "VK 200");
        assert_eq!(chord(200, mods(true, false, false, false)).label(), "Ctrl + VK 200");
    }

    #[test]
    fn supported_keys_all_have_labels_and_exclude_placeholders() {
        let mut seen = BTreeSet::new();
        for vk in 0..=u16::MAX {
            match key_label(vk) {
                Some(label) => {
                    assert!(!label.is_empty(), "vk {vk:#x} 标签为空");
                    assert!(is_supported_key(vk), "vk {vk:#x}");
                    assert!(seen.insert(vk), "vk {vk:#x} 重复出现");
                    assert_ne!(vk, 0);
                    assert_ne!(vk, EMPTY_NATIVE_CODE);
                    assert!(qt_key_code(vk) > 0, "vk {vk:#x} QTKeyCode 应为正数");
                }
                None => assert!(!is_supported_key(vk), "vk {vk:#x}"),
            }
        }
        // 标签必须两两不同，避免界面上两个不同键显示成同一个名字。
        let labels: BTreeSet<&str> = KEY_LABELS.iter().map(|&(_, label)| label).collect();
        assert_eq!(labels.len(), KEY_LABELS.len(), "标签有重复");

        // 占位值、零、以及未映射的键都必须被排除。
        for vk in [0u16, 1, 0x0A, 0x0C, EMPTY_NATIVE_CODE, 0x84, 0x87, 0x92, 200, 0xE2, u16::MAX] {
            assert_eq!(key_label(vk), None, "vk {vk:#x} 不应有标签");
            assert!(!is_supported_key(vk), "vk {vk:#x} 不应受支持");
        }
        assert_eq!(key_label(0), key_label(EMPTY_NATIVE_CODE));
        assert_eq!(key_label(EMPTY_NATIVE_CODE), None);

        // 明确核对任务要求覆盖的键族，防止表里漏项。
        let required: Vec<u16> = [
            0x08u16, 0x09, 0x0D, 0x13, 0x14, 0x1B, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27,
            0x28, 0x2C, 0x2D, 0x2E, 0x90, 0xAD, 0xAE, 0xAF, 0xB0, 0xB1, 0xB2, 0xB3, 0xBA, 0xBB, 0xBC,
            0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE,
        ]
        .into_iter()
        .chain(0x30..=0x39)
        .chain(0x41..=0x5A)
        .chain(0x60..=0x6B)
        .chain(0x6D..=0x6F)
        .chain(0x70..=0x83)
        .collect();
        assert_eq!(required.len(), 108);
        for vk in required {
            assert!(is_supported_key(vk), "vk {vk:#04X} 应受支持");
            assert!(key_label(vk).is_some(), "vk {vk:#04X} 应有标签");
        }
        assert_eq!(seen.len(), 108);
    }

    #[test]
    fn qt_key_code_matches_official_examples_and_qt_special_range() {
        assert_eq!(qt_key_code(0x53), 83); // S
        assert_eq!(qt_key_code(0x20), 32); // Space
        for vk in 0x41..=0x5A {
            assert_eq!(qt_key_code(vk), i64::from(vk));
        }
        for vk in 0x30..=0x39 {
            assert_eq!(qt_key_code(vk), i64::from(vk));
        }

        // OEM 标点用美式布局字符的 ASCII。
        for (vk, ch) in [
            (0xBAu16, b';'),
            (0xBB, b'='),
            (0xBC, b','),
            (0xBD, b'-'),
            (0xBE, b'.'),
            (0xBF, b'/'),
            (0xC0, b'`'),
            (0xDB, b'['),
            (0xDC, b'\\'),
            (0xDD, b']'),
            (0xDE, b'\''),
        ] {
            assert_eq!(qt_key_code(vk), i64::from(ch), "vk {vk:#x}");
        }

        // 小键盘走 ASCII 数字/运算符。
        for (offset, digit) in (0x60u16..=0x69).enumerate() {
            assert_eq!(qt_key_code(digit), i64::from(b'0') + offset as i64);
        }
        assert_eq!(qt_key_code(0x6A), i64::from(b'*'));
        assert_eq!(qt_key_code(0x6B), i64::from(b'+'));
        assert_eq!(qt_key_code(0x6D), i64::from(b'-'));
        assert_eq!(qt_key_code(0x6E), i64::from(b'.'));
        assert_eq!(qt_key_code(0x6F), i64::from(b'/'));

        // 特殊键落在 Qt 0x01000000 区间。
        assert_eq!(qt_key_code(0x1B), 0x0100_0000);
        assert_eq!(qt_key_code(0x09), 0x0100_0001);
        assert_eq!(qt_key_code(0x08), 0x0100_0003);
        assert_eq!(qt_key_code(0x0D), 0x0100_0004);
        assert_eq!(qt_key_code(0x2D), 0x0100_0006);
        assert_eq!(qt_key_code(0x2E), 0x0100_0007);
        assert_eq!(qt_key_code(0x24), 0x0100_0010);
        assert_eq!(qt_key_code(0x26), 0x0100_0013);
        assert_eq!(qt_key_code(0x14), 0x0100_0024);
        assert_eq!(qt_key_code(0x90), 0x0100_0025);
        assert_eq!(qt_key_code(0x70), 0x0100_0030);
        assert_eq!(qt_key_code(0x7B), 0x0100_003B);
        assert_eq!(qt_key_code(0x7C), 0x0100_003C);
        assert_eq!(qt_key_code(0x83), 0x0100_0043);
        assert_eq!(qt_key_code(0xAE), 0x0100_0070);
        assert_eq!(qt_key_code(0xAD), 0x0100_0071);
        assert_eq!(qt_key_code(0xAF), 0x0100_0072);
        assert_eq!(qt_key_code(0xB0), 0x0100_0083);
        assert_eq!(qt_key_code(0xB1), 0x0100_0082);
        assert_eq!(qt_key_code(0xB2), 0x0100_0081);
        assert_eq!(qt_key_code(0xB3), 0x0100_0086);

        for vk in (0x70u16..=0x83).chain([0xAD, 0xAE, 0xAF, 0xB0, 0xB1, 0xB2, 0xB3]) {
            let qt = qt_key_code(vk);
            assert!((0x0100_0000..=0x0100_FFFF).contains(&qt), "vk {vk:#x} qt {qt:#x}");
        }

        // 未知 vk 退回 vk 本身。
        assert_eq!(qt_key_code(200), 200);
        assert_eq!(qt_key_code(0), 0);
    }
}
