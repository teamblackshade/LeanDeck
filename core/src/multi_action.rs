//! 官方 Multi Action 家族（顺序、双序列切换、随机）的共享语义。
//!
//! 这里只放纯函数，方便单测并让 GUI、迁移和 keypad 使用同一份规则。

use crate::shared::{ActionInstance, ChildDelay};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Sequential,
    Switch,
    Random,
    LegacyToggle,
}

/// 识别所有 Multi Action 家族 UUID（包括尚未迁移的官方 UUID）。
pub fn container_kind(uuid: &str) -> Option<ContainerKind> {
    match uuid {
        "opendeck.multiaction" | "com.elgato.streamdeck.multiactions.routine" | "com.elgato.streamdeck.multiactions.routine2" => {
            if uuid == "com.elgato.streamdeck.multiactions.routine2" {
                Some(ContainerKind::Switch)
            } else {
                Some(ContainerKind::Sequential)
            }
        }
        "opendeck.multiaction_switch" => Some(ContainerKind::Switch),
        "opendeck.randomaction" | "com.elgato.streamdeck.multiactions.random" => Some(ContainerKind::Random),
        "opendeck.toggleaction" => Some(ContainerKind::LegacyToggle),
        _ => None,
    }
}

pub fn is_container(uuid: &str) -> bool {
    container_kind(uuid).is_some()
}

/// 当前父动作应执行哪些子动作（返回 `parent.children` 的下标）。
///
/// `random_pick` 只对随机动作生效；其它类型忽略它。
pub fn plan_for(parent: &ActionInstance, random_pick: usize) -> Vec<usize> {
    let children = parent.children.as_deref().unwrap_or(&[]);
    match container_kind(&parent.action.uuid) {
        Some(ContainerKind::Sequential) => (0..children.len()).collect(),
        Some(ContainerKind::Switch) => {
            let sequence = (parent.current_state % 2) as u8;
            children
                .iter()
                .enumerate()
                .filter(|(_, child)| child.sequence == sequence)
                .map(|(index, _)| index)
                .collect()
        }
        Some(ContainerKind::Random) => {
            if children.is_empty() {
                Vec::new()
            } else {
                vec![random_pick % children.len()]
            }
        }
        Some(ContainerKind::LegacyToggle) => {
            if children.is_empty() {
                Vec::new()
            } else {
                vec![(parent.current_state as usize) % children.len()]
            }
        }
        None => Vec::new(),
    }
}

/// 多动作子动作的 `userDesiredState`。
///
/// 官方约定：省略 `OverrideState` 等于状态 0；只支持 0/1，非法值回退到 0。
/// 绝不修改子动作持久化的 `current_state`。
pub fn desired_state(child: &ActionInstance) -> u16 {
    let max = child.states.len().saturating_sub(1).min(1) as u16;
    child.override_state.unwrap_or(0).min(max)
}

/// 取第 `index` 个子动作的两个延迟。
///
/// 优先级：父动作 `multi_action_delays[index]` → 旧 `settings.delays[index]`
/// （只当作 Next Action，Virtual Key Press 用默认 100ms）→ 默认 100/100。
pub fn child_delay(parent: &ActionInstance, index: usize) -> ChildDelay {
    if let Some(delay) = parent.multi_action_delays.as_ref().and_then(|delays| delays.get(index)) {
        return ChildDelay {
            press_ms: delay.press_ms.max(1),
            next_ms: delay.next_ms.max(1),
        };
    }
    if let Some(legacy) = parent
        .settings
        .get("delays")
        .and_then(|value| value.as_array())
        .and_then(|delays| delays.get(index))
        .and_then(|value| value.as_u64())
    {
        return ChildDelay {
            press_ms: 100,
            next_ms: legacy.max(1),
        };
    }
    ChildDelay::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{Action, ActionContext, ActionState, ChildDelay};

    fn child(uuid: &str, override_state: Option<u16>, sequence: u8) -> ActionInstance {
        ActionInstance {
            action: Action {
                name: uuid.to_owned(),
                uuid: uuid.to_owned(),
                plugin: "test".to_owned(),
                tooltip: String::new(),
                icon: String::new(),
                disable_automatic_states: false,
                visible_in_action_list: true,
                supported_in_multi_actions: true,
                property_inspector: String::new(),
                controllers: vec!["Keypad".to_owned()],
                encoder: None,
                states: vec![ActionState::default(), ActionState::default()],
            },
            context: ActionContext {
                device: "sd-test".to_owned(),
                profile: "p".to_owned(),
                controller: "Keypad".to_owned(),
                position: 0,
                index: 1,
            },
            states: vec![ActionState::default(), ActionState::default()],
            current_state: 0,
            settings: serde_json::json!({}),
            children: None,
            override_state,
            multi_action_delays: None,
            sequence,
            auto_exit: None,
        }
    }

    fn parent(uuid: &str, current_state: u16, children: Vec<ActionInstance>) -> ActionInstance {
        let mut parent = child(uuid, None, 0);
        parent.current_state = current_state;
        parent.children = Some(children);
        parent
    }

    #[test]
    fn desired_state_defaults_to_zero_and_never_reads_current_state() {
        let mut c = child("com.test.toggle", None, 0);
        c.current_state = 1;
        assert_eq!(desired_state(&c), 0);
        c.override_state = Some(1);
        assert_eq!(desired_state(&c), 1);
        c.override_state = Some(9);
        assert_eq!(desired_state(&c), 1, "out-of-range values clamp to a valid state");
        c.states.truncate(1);
        c.override_state = Some(1);
        assert_eq!(desired_state(&c), 0, "single-state actions always run state 0");
    }

    #[test]
    fn sequential_plan_runs_every_child_in_order() {
        let p = parent(
            "opendeck.multiaction",
            0,
            vec![child("a", None, 0), child("b", None, 0), child("c", None, 0)],
        );
        assert_eq!(plan_for(&p, 0), vec![0, 1, 2]);
    }

    #[test]
    fn switch_plan_runs_only_current_slot_then_other_slot() {
        let p = parent(
            "opendeck.multiaction_switch",
            0,
            vec![child("a", None, 0), child("b", None, 1), child("c", None, 1)],
        );
        assert_eq!(plan_for(&p, 0), vec![0]);
        let mut second = p.clone();
        second.current_state = 1;
        assert_eq!(plan_for(&second, 0), vec![1, 2]);
    }

    #[test]
    fn random_plan_picks_one_child() {
        let p = parent(
            "opendeck.randomaction",
            0,
            vec![child("a", None, 0), child("b", None, 0)],
        );
        assert_eq!(plan_for(&p, 1), vec![1]);
        assert_eq!(plan_for(&p, 5), vec![1]);
    }

    #[test]
    fn dual_delays_default_to_100_100() {
        let p = parent("opendeck.multiaction", 0, vec![]);
        assert_eq!(child_delay(&p, 0), ChildDelay { press_ms: 100, next_ms: 100 });
    }

    #[test]
    fn dual_delays_override_legacy_settings() {
        let mut p = parent("opendeck.multiaction", 0, vec![]);
        p.settings = serde_json::json!({ "delays": [250] });
        assert_eq!(child_delay(&p, 0), ChildDelay { press_ms: 100, next_ms: 250 });
        p.multi_action_delays = Some(vec![ChildDelay { press_ms: 1, next_ms: 75 }]);
        assert_eq!(child_delay(&p, 0), ChildDelay { press_ms: 1, next_ms: 75 });
    }

    #[test]
    fn clamps_zero_delays_to_one_ms() {
        let mut p = parent("opendeck.multiaction", 0, vec![]);
        p.multi_action_delays = Some(vec![ChildDelay { press_ms: 0, next_ms: 0 }]);
        assert_eq!(child_delay(&p, 0), ChildDelay { press_ms: 1, next_ms: 1 });
    }
}
