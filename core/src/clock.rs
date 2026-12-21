//! 内置「时钟」动作。
//!
//! Elgato 官方的时钟是 `com.elgato.clocks`（HTML 插件，靠 SDK 全局 `Action`
//! 类），零 webview 架构下跑不起来。这里用纯 Rust 重画：
//!
//! - 大号时间（24/12 小时制）
//! - 可选星期 / 日期
//! - 冒号闪烁
//!
//! ## 为什么不用定时器推送
//!
//! 按键内容是「时间」，必须随时间自己变。做法是：
//!
//! 1. 渲染时记下这张图对应的时间点
//! 2. 后台每 500ms 扫一遍，发现「显示的分钟数」变了就重渲染
//!
//! 这样只在真正需要时才算，CPU 开销接近零。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use crate::shared::ActionInstance;

/// 时钟配置，从 Elgato 的 `settings` 里解析。
#[derive(Debug, Clone)]
pub struct ClockSettings {
    /// 时区，形如 `Asia/Shanghai`。空表示本地时间。
    pub timezone: String,
    pub hour12: bool,
    pub show_weekday: bool,
    pub show_date: bool,
    pub show_seconds: bool,
    pub flash_colons: bool,
    /// 天气地名（如 `上海`）。空表示不画天气背景。
    pub weather_place: String,
}

impl ClockSettings {
    pub fn from_settings(settings: &serde_json::Value) -> Self {
        let timezone = settings
            .get("locations")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();

        // 天气地名：优先读 `weather` 字段，退回到时区对应的城市。
        let weather_place = settings
            .get("weather")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| city_for_timezone(&timezone).to_owned());

        Self {
            timezone,
            hour12: settings
                .get("time")
                .and_then(|t| t.get("hour12"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            show_weekday: settings
                .get("date")
                .and_then(|d| d.get("showWeekday"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            show_date: !settings
                .get("date")
                .and_then(|d| d.get("$hideLayer"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            show_seconds: !settings
                .get("seconds")
                .and_then(|s| s.get("$hideLayer"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            flash_colons: settings
                .get("colons")
                .and_then(|c| c.get("flashColons"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            weather_place,
        }
    }
}

/// 时区 → 城市名，用于默认天气位置。
fn city_for_timezone(timezone: &str) -> &'static str {
    match timezone {
        "Asia/Shanghai" | "Asia/Chongqing" | "Asia/Harbin" => "上海",
        "Asia/Hong_Kong" => "香港",
        "Asia/Taipei" => "台北",
        "Asia/Tokyo" => "Tokyo",
        "Asia/Seoul" => "Seoul",
        "Asia/Singapore" => "Singapore",
        "Europe/London" => "London",
        "Europe/Berlin" => "Berlin",
        "Europe/Paris" => "Paris",
        "Europe/Moscow" => "Moscow",
        "America/New_York" => "New York",
        "America/Los_Angeles" => "Los Angeles",
        "Australia/Sydney" => "Sydney",
        _ => "Shanghai",
    }
}

/// 把时区名映射到固定偏移（分钟）。
///
/// 不引入时区数据库：用户配置里实际只有几个常见值，硬编码足够，
/// 而且避免为了一个时钟拖进 `chrono-tz` 那样的大依赖。
fn offset_minutes(timezone: &str) -> i32 {
    match timezone {
        "Asia/Shanghai" | "Asia/Chongqing" | "Asia/Harbin" | "Asia/Hong_Kong" | "Asia/Taipei" | "Asia/Singapore" => 8 * 60,
        "Asia/Tokyo" | "Asia/Seoul" => 9 * 60,
        "Europe/London" => 0,
        "Europe/Berlin" | "Europe/Paris" | "Europe/Rome" | "Europe/Madrid" => 60,
        "Europe/Moscow" => 3 * 60,
        "America/New_York" => -5 * 60,
        "America/Chicago" => -6 * 60,
        "America/Denver" => -7 * 60,
        "America/Los_Angeles" => -8 * 60,
        "Australia/Sydney" => 10 * 60,
        _ => 0,
    }
}

/// 时钟此刻应该显示的内容。
pub struct ClockFace {
    /// 主时间，如 `14:05`
    pub time: String,
    /// 副标题，如 `周一 12-15`
    pub subtitle: String,
}

/// 算出当前应该显示什么。
pub fn face(settings: &ClockSettings, now: chrono::DateTime<chrono::Utc>) -> ClockFace {
    let offset = offset_minutes(&settings.timezone);
    let local = now + chrono::Duration::minutes(i64::from(offset));

    let hour = local.hour();
    let minute = local.minute();
    let second = local.second();

    // 冒号闪烁：奇数秒隐藏冒号。
    let colon = if settings.flash_colons && second % 2 == 1 { ' ' } else { ':' };

    let time = if settings.show_seconds {
        if settings.hour12 {
            let (h, suffix) = to_hour12(hour);
            format!("{h}{colon}{minute:02}{colon}{second:02} {suffix}")
        } else {
            format!("{hour:02}{colon}{minute:02}{colon}{second:02}")
        }
    } else if settings.hour12 {
        let (h, suffix) = to_hour12(hour);
        format!("{h}{colon}{minute:02} {suffix}")
    } else {
        format!("{hour:02}{colon}{minute:02}")
    };

    let mut parts: Vec<String> = Vec::new();
    if settings.show_weekday {
        parts.push(weekday_cn(local.weekday()).to_owned());
    }
    if settings.show_date {
        parts.push(format!("{}-{:02}", local.month(), local.day()));
    }

    ClockFace {
        time,
        subtitle: parts.join(" "),
    }
}

fn to_hour12(hour: u32) -> (u32, &'static str) {
    let suffix = if hour < 12 { "AM" } else { "PM" };
    let h = match hour % 12 {
        0 => 12,
        other => other,
    };
    (h, suffix)
}

fn weekday_cn(day: chrono::Weekday) -> &'static str {
    use chrono::Weekday::*;
    match day {
        Mon => "周一",
        Tue => "周二",
        Wed => "周三",
        Thu => "周四",
        Fri => "周五",
        Sat => "周六",
        Sun => "周日",
    }
}

use chrono::{Datelike, Timelike};

// ─────────────── 重绘调度 ───────────────

/// 每个时钟键上次画的是哪一刻（分钟精度）。
///
/// key = `device/profile/position`，value = `(hour, minute)`。
static LAST_DRAWN: LazyLock<Mutex<HashMap<String, (u32, u32)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn slot_key(instance: &ActionInstance) -> String {
    format!(
        "{}/{}/{}",
        instance.context.device, instance.context.profile, instance.context.position
    )
}

/// 判断这个时钟键是否需要重画。
///
/// 不显示秒时，一分钟变一次就够了；显示秒或者冒号闪烁时要更快。
pub fn needs_redraw(instance: &ActionInstance, settings: &ClockSettings, now: chrono::DateTime<chrono::Utc>) -> bool {
    let local = now + chrono::Duration::minutes(i64::from(offset_minutes(&settings.timezone)));
    let stamp = (local.hour(), local.minute());

    let Ok(map) = LAST_DRAWN.lock() else {
        return false;
    };

    let key = slot_key(instance);
    match map.get(&key) {
        Some(&previous) => previous != stamp,
        None => true,
    }
}

/// 记录这个时钟键已经画过了。
pub fn mark_drawn(instance: &ActionInstance, settings: &ClockSettings, now: chrono::DateTime<chrono::Utc>) {
    let local = now + chrono::Duration::minutes(i64::from(offset_minutes(&settings.timezone)));
    if let Ok(mut map) = LAST_DRAWN.lock() {
        map.insert(slot_key(instance), (local.hour(), local.minute()));
    }
}

/// 清空记录（切 profile 时调用，强制全部重画）。
pub fn reset_drawn() {
    if let Ok(mut map) = LAST_DRAWN.lock() {
        map.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    fn shanghai() -> ClockSettings {
        ClockSettings {
            timezone: "Asia/Shanghai".to_owned(),
            hour12: false,
            show_weekday: true,
            show_date: true,
            show_seconds: false,
            flash_colons: false,
            weather_place: String::new(),
        }
    }

    #[test]
    fn shows_24h_time_in_configured_zone() {
        // UTC 06:05 → 上海 14:05
        let f = face(&shanghai(), at(2026, 12, 15, 6, 5, 0));
        assert_eq!(f.time, "14:05");
    }

    #[test]
    fn shows_weekday_and_date() {
        // 2026-12-15 是周二
        let f = face(&shanghai(), at(2026, 12, 15, 6, 5, 0));
        assert_eq!(f.subtitle, "周二 12-15");
    }

    #[test]
    fn twelve_hour_mode() {
        let mut s = shanghai();
        s.hour12 = true;
        let f = face(&s, at(2026, 12, 15, 6, 5, 0)); // 上海 14:05 → 2:05 PM
        assert_eq!(f.time, "2:05 PM");
    }

    #[test]
    fn midnight_is_twelve_in_12h_mode() {
        let mut s = shanghai();
        s.hour12 = true;
        let f = face(&s, at(2026, 12, 14, 16, 0, 0)); // 上海 00:00
        assert_eq!(f.time, "12:00 AM");
    }

    #[test]
    fn flashing_colon_hides_on_odd_seconds() {
        let mut s = shanghai();
        s.flash_colons = true;
        s.show_seconds = true;

        let even = face(&s, at(2026, 12, 15, 6, 5, 0));
        let odd = face(&s, at(2026, 12, 15, 6, 5, 1));
        assert!(even.time.contains(':'));
        assert!(!odd.time.contains(':'));
    }

    #[test]
    fn redraw_only_when_minute_changes() {
    let inst = crate::shared::ActionInstance {
            action: crate::shared::Action {
                name: "Clock".to_owned(),
                uuid: "com.elgato.clocks.action".to_owned(),
                plugin: "com.elgato.clocks".to_owned(),
                tooltip: String::new(),
                icon: String::new(),
                disable_automatic_states: false,
                visible_in_action_list: true,
                supported_in_multi_actions: true,
                property_inspector: String::new(),
                controllers: vec!["Keypad".to_owned()],
                encoder: None,
                states: vec![],
            },
            context: crate::shared::ActionContext {
                device: "sd-t".to_owned(),
                profile: "P".to_owned(),
                controller: "Keypad".to_owned(),
                position: 22,
                index: 0,
            },
            states: vec![],
            current_state: 0,
            settings: serde_json::Value::Null,
            children: None,
            override_state: None,
            multi_action_delays: None,
            sequence: 0,
            auto_exit: None,
        };

        let s = shanghai();
        reset_drawn();

        assert!(needs_redraw(&inst, &s, at(2026, 12, 15, 6, 5, 0)), "第一次应该画");
        mark_drawn(&inst, &s, at(2026, 12, 15, 6, 5, 0));
        assert!(!needs_redraw(&inst, &s, at(2026, 12, 15, 6, 5, 30)), "同一分钟内不重画");
        assert!(needs_redraw(&inst, &s, at(2026, 12, 15, 6, 6, 0)), "换分钟要重画");
    }
}
