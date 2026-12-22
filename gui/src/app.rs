//! LeanDeck 原生界面（egui）。
//!
//! ## 布局
//!
//! 对齐 Elgato 官方上位机：没有左侧栏，设备与页都在顶栏下拉里。
//!
//! ```text
//! ┌────────────────────────────────────────────┬───────────────┐
//! │ 设备 ⌄                                     │ [键] [插件]   │
//! │ 页   ⌄                    搜索  ⚙  ☰       │  动作库       │
//! ├────────────────────────────────────────────┤               │
//! │            8×4 键格（居中）                 │               │
//! │            ★ 1 2 3 +                       │               │
//! │        选择要配置操作的按键。               │               │
//! ├────────────────────────────────────────────┤               │
//! │ 按键详细设置（只占左侧设备区，拖动上沿）   │               │
//! └────────────────────────────────────────────┴───────────────┘
//! ```
//!
//! 按键详情面板通过 `TopBottomPanel::show_inside` 嵌在左侧设备区内部，
//! 右侧动作库/插件栏是独立的 `SidePanel`，始终保持整列高度。
//!
//! ## 内存设计
//!
//! - **纹理有上限**：最多缓存 512 张，超了按插入顺序淘汰。
//! - **空闲不重绘**：只有 core 发事件才 `request_repaint`；设备页开着的
//!   时候才做 1 秒一次的轻量快照刷新。
//! - **不做图像预处理**：直接从 `ActionState.image` 解码，不建中间缓存。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use eframe::egui;
use leandeck_core::shared::{ActionInstance, DeviceInfo, Profile};
use leandeck_core::store::Settings;

use crate::editor::{ActionEditor, EditorOutcome};
use crate::sink::UiEvent;

// 键面纹理缓存按「键位」存，条目数 = 见过的键位数（三页约 96 个），
// 不再需要单独的条数上限。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Deck,
    Settings,
}

/// 右侧面板的两个标签，对应官方截图里的「键 / 插件」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Keys,
    Plugins,
}

/// 按键详情面板：只嵌在左侧设备区内部，选中按键/旋钮后展开，可拖动上沿调整高度。
///
/// 高度按**左侧设备区自己的可用高度**计算，和右侧动作库/插件栏互不影响。
const KEY_DETAILS_PANEL_ID: &str = "key_details_panel";
const KEY_DETAILS_SCROLL_ID: &str = "key_editor_scroll";
const KEY_DETAILS_DEFAULT_HEIGHT: f32 = 300.0;
const KEY_DETAILS_CONTAINER_HEIGHT: f32 = 360.0;
const KEY_DETAILS_MIN_HEIGHT: f32 = 150.0;
const KEY_DETAILS_MAX_HEIGHT: f32 = 720.0;
/// 面板展开时，左侧设备区上方仍要留给键格、分页栏和旋钮/触摸区的最小高度。
const KEY_DETAILS_GRID_RESERVE: f32 = 160.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct KeyDetailsPanelLayout {
    default_height: f32,
    min_height: f32,
    max_height: f32,
}

fn key_details_panel_layout(is_container: bool, area_height: f32) -> KeyDetailsPanelLayout {
    // 只按左侧设备区自己的高度算：右侧动作库/插件栏不参与，也不会被压缩。
    let max_height = (area_height - KEY_DETAILS_GRID_RESERVE).clamp(KEY_DETAILS_MIN_HEIGHT, KEY_DETAILS_MAX_HEIGHT);
    let preferred = if is_container {
        KEY_DETAILS_CONTAINER_HEIGHT
    } else {
        KEY_DETAILS_DEFAULT_HEIGHT
    };
    KeyDetailsPanelLayout {
        default_height: preferred.min(max_height),
        min_height: KEY_DETAILS_MIN_HEIGHT.min(max_height),
        max_height,
    }
}

/// `editor_panel` 末尾「测试按下 / 删除此键 / 打开插件面板」这一行要占的高度。
fn action_footer_reserve(ui: &egui::Ui) -> f32 {
    let spacing = ui.spacing();
    spacing.interact_size.y + spacing.item_spacing.y * 3.0 + 16.0
}

/// Multi Action 面板底部固定的「添加子动作 + 测试/删除」区域高度。
fn multi_action_bottom_reserve(ui: &egui::Ui) -> f32 {
    let spacing = ui.spacing();
    let add_controls = 6.0 + 1.0 + 18.0 + 44.0 + spacing.interact_size.y;
    let footer = 6.0 + 1.0 + spacing.interact_size.y;
    add_controls + footer + spacing.item_spacing.y * 8.0 + 18.0
}

fn show_key_details_panel<R>(
    ui: &mut egui::Ui,
    layout: KeyDetailsPanelLayout,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::TopBottomPanel::bottom(KEY_DETAILS_PANEL_ID)
        .resizable(true)
        .default_height(layout.default_height)
        .min_height(layout.min_height)
        .max_height(layout.max_height)
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(KEY_DETAILS_SCROLL_ID)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    add_contents(ui)
                })
                .inner
        })
}

/// 拖放负载：动作库里的动作，或键格里已有的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DragPayload {
    LibraryAction { uuid: String },
    Key { from: usize },
    Aux { controller: String, from: usize },
    /// 多动作 / 切换动作面板里的子动作行（下标），拖到另一行上重排顺序。
    Child { index: usize },
}

/// 键格在当帧收到的交互结果。
#[derive(Debug, Default, PartialEq, Eq)]
struct KeyInteraction {
    clicked: bool,
    double_clicked: bool,
    drop_hover: bool,
    drop_payload: Option<DragPayload>,
}

/// 官方键格右键菜单的条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyMenuEntry {
    Edit,
    Copy,
    Duplicate,
    Separator,
    Delete,
    Paste { enabled: bool },
}

/// 用户选中的键格菜单动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyMenuAction {
    Edit,
    Copy,
    Duplicate,
    Delete,
    Paste,
}

/// 有动作的键：编辑 / 复制 / 创建副本 / 删除；空键：粘贴（剪贴板为空时禁用）。
fn key_menu_entries(has_action: bool, can_paste: bool) -> Vec<KeyMenuEntry> {
    if has_action {
        vec![
            KeyMenuEntry::Edit,
            KeyMenuEntry::Copy,
            KeyMenuEntry::Duplicate,
            KeyMenuEntry::Separator,
            KeyMenuEntry::Delete,
        ]
    } else {
        vec![KeyMenuEntry::Paste { enabled: can_paste }]
    }
}

/// 在键格上挂右键菜单，返回用户这一帧点选的菜单项。
fn key_context_menu(
    resp: &egui::Response,
    has_action: bool,
    can_paste: bool,
) -> Option<KeyMenuAction> {
    let mut chosen = None;
    let entries = key_menu_entries(has_action, can_paste);
    resp.context_menu(|ui| {
        for entry in entries {
            match entry {
                KeyMenuEntry::Edit => {
                    if ui.button("编辑").clicked() {
                        chosen = Some(KeyMenuAction::Edit);
                        ui.close();
                    }
                }
                KeyMenuEntry::Copy => {
                    if ui.button("复制").clicked() {
                        chosen = Some(KeyMenuAction::Copy);
                        ui.close();
                    }
                }
                KeyMenuEntry::Duplicate => {
                    if ui.button("创建副本").clicked() {
                        chosen = Some(KeyMenuAction::Duplicate);
                        ui.close();
                    }
                }
                KeyMenuEntry::Separator => {
                    ui.separator();
                }
                KeyMenuEntry::Delete => {
                    if ui.button("删除").clicked() {
                        chosen = Some(KeyMenuAction::Delete);
                        ui.close();
                    }
                }
                KeyMenuEntry::Paste { enabled } => {
                    if ui
                        .add_enabled(enabled, egui::Button::new("粘贴"))
                        .clicked()
                    {
                        chosen = Some(KeyMenuAction::Paste);
                        ui.close();
                    }
                }
            }
        }
    });
    chosen
}

/// 动作库的一行：可点击，也可拖到键格上。
fn action_row(ui: &mut egui::Ui, name: &str, uuid: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 21.0),
        egui::Sense::CLICK | egui::Sense::DRAG,
    );
    let dragging = resp.dragged();
    if resp.hovered() || dragging {
        let fill = if dragging {
            ui.visuals().widgets.active.bg_fill
        } else {
            ui.visuals().widgets.hovered.bg_fill
        };
        ui.painter().rect_filled(rect, 4.0, fill);
    }
    ui.painter().text(
        egui::pos2(rect.left() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(13.0),
        ui.visuals().text_color(),
    );

    resp.dnd_set_drag_payload(DragPayload::LibraryAction {
        uuid: uuid.to_owned(),
    });
    if dragging {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    resp.on_hover_text(format!("{uuid}\n拖到键格上，或先选中键再点击"))
}

/// 读取键格响应当前的点击、双击与拖放状态。
fn key_interaction(resp: &egui::Response) -> KeyInteraction {
    let drop_payload = resp
        .dnd_release_payload::<DragPayload>()
        .map(|payload| (*payload).clone());
    let drop_hover = drop_payload.is_some()
        || resp.dnd_hover_payload::<DragPayload>().is_some();
    KeyInteraction {
        clicked: resp.clicked(),
        double_clicked: resp.double_clicked(),
        drop_hover,
        drop_payload,
    }
}

/// 拖到已有动作的键上时，先确认再替换，避免误删原动作设置。
#[derive(Debug, Clone)]
struct PendingReplace {
    controller: String,
    slot: usize,
    uuid: String,
    new_name: String,
    old_name: String,
}

/// 多动作 / 切换动作编辑面板里用户做的一次操作。
#[derive(Clone)]
enum ParentEditOp {
    Add(String),
    Remove(leandeck_core::shared::ActionContext),
    /// 多选后一次性删除多个子动作（按 context 唯一标识）。
    RemoveMany(Vec<leandeck_core::shared::ActionContext>),
    Move { from: usize, to: usize },
    SetDelays {
        index: usize,
        delay: leandeck_core::shared::ChildDelay,
    },
    SetOverride {
        context: leandeck_core::shared::ActionContext,
        state: u16,
    },
    SetDelayChild {
        context: leandeck_core::shared::ActionContext,
        ms: u64,
    },
}

fn find_instance_recursive(instance: &ActionInstance, context: &leandeck_core::shared::ActionContext) -> Option<ActionInstance> {
    if &instance.context == context {
        return Some(instance.clone());
    }
    instance
        .children
        .iter()
        .flatten()
        .find_map(|child| find_instance_recursive(child, context))
}

fn find_instance_in_profile(profile: &Profile, context: &leandeck_core::shared::ActionContext) -> Option<ActionInstance> {
    profile
        .keys
        .iter()
        .chain(profile.sliders.iter())
        .chain(profile.infobars.iter())
        .flatten()
        .find_map(|instance| find_instance_recursive(instance, context))
}

fn slot_instance<'a>(profile: &'a Profile, controller: &str, position: usize) -> Option<&'a ActionInstance> {
    let slot = match controller {
        "Encoder" => profile.sliders.get(position),
        "Infobar" => profile.infobars.get(position),
        _ => profile.keys.get(position),
    };
    slot.and_then(|item| item.as_ref())
}

fn controller_label(controller: &str) -> &'static str {
    match controller {
        "Encoder" => "旋钮",
        "Infobar" => "信息条",
        _ => "键位",
    }
}

/// 把动作上下文拆成 `(控制器, 位置, 子序号)`，供就地更新使用。
fn slot_of(context: &leandeck_core::shared::ActionContext) -> Option<(&str, usize, u16)> {
    Some((context.controller.as_str(), context.position as usize, context.index))
}

fn child_delay_display(parent: &ActionInstance, index: usize) -> leandeck_core::shared::ChildDelay {
    leandeck_core::multi_action::child_delay(parent, index)
}

/// 子动作行点击后的多选状态更新：Ctrl 切换、Shift 从锚点连选、普通点击单选。
fn update_child_selection(
    selected: &mut std::collections::BTreeSet<usize>,
    anchor: &mut Option<usize>,
    index: usize,
    ctrl: bool,
    shift: bool,
) {
    if ctrl {
        if !selected.remove(&index) {
            selected.insert(index);
        }
        *anchor = Some(index);
    } else if shift {
        let anchor = match *anchor {
            Some(anchor) => anchor,
            None => {
                *anchor = Some(index);
                index
            }
        };
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        selected.clear();
        for i in lo..=hi {
            selected.insert(i);
        }
    } else {
        selected.clear();
        selected.insert(index);
        *anchor = Some(index);
    }
}

/// 把子动作行拖到另一行上：拖回原位不产生操作；否则交给 core 的 Move（remove + insert）。
fn child_drop_reorder(from: usize, to: usize) -> Option<(usize, usize)> {
    (from != to).then_some((from, to))
}

/// 子动作（`index != 0`）所属父组合的上下文；顶层动作返回 None。
fn parent_context_of(context: &leandeck_core::shared::ActionContext) -> Option<leandeck_core::shared::ActionContext> {
    (context.index != 0).then(|| {
        let mut parent = context.clone();
        parent.index = 0;
        parent
    })
}

/// 画一个可拖动 / 可点击选择的子动作行，返回覆盖整行的响应（用于拖放与点击）。
///
/// 行的交互部件注册在内容之前（`scope_builder` 的 sense 背景），所以行内的
/// 编辑 / 删除 / 上下移按钮和 DragValue 仍然在它上面，能正常拿到点击和拖动。
fn child_row_scope<R>(
    ui: &mut egui::Ui,
    index: usize,
    selected: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::Response {
    let frame = if selected {
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(40, 62, 96))
            .stroke(egui::Stroke::new(
                1.0,
                egui::Color32::from_rgb(96, 148, 220),
            ))
    } else {
        egui::Frame::group(ui.style())
    };
    ui.scope_builder(
        egui::UiBuilder::new()
            .id_salt(("ma_child_row", index))
            // 不要 FOCUSABLE：行拿到焦点会让 `wants_keyboard_input()` 为真，
            // 之后的 Delete 快捷键就删不掉所选子动作了。
            .sense(egui::Sense::CLICK | egui::Sense::DRAG),
        |ui| {
            frame.show(ui, |ui| {
                // 撑满面板宽度，整行都能点选 / 拖动 / 当放置目标。
                ui.set_min_width(ui.available_width());
                add_contents(ui);
            });
        },
    )
    .response
}

/// 处理子动作行这一帧的拖放：整行是拖动源也是放置目标。
///
/// 返回这一帧产生的编辑操作：拖到别的行上重排；动作库动作拖到行上则追加子动作。
fn child_row_dnd(
    ui: &egui::Ui,
    row_resp: &egui::Response,
    index: usize,
) -> Option<ParentEditOp> {
    row_resp.dnd_set_drag_payload(DragPayload::Child { index });
    let hovered_payload = row_resp.dnd_hover_payload::<DragPayload>();
    let hovering_child = matches!(
        hovered_payload.as_deref(),
        Some(DragPayload::Child { index: from }) if *from != index
    );
    // 动作库动作落在这一行上 = 追加子动作；也给同样的高亮，提示这是放置目标。
    let hovering_library = matches!(
        hovered_payload.as_deref(),
        Some(DragPayload::LibraryAction { .. })
    );
    if hovering_child || hovering_library {
        ui.painter().rect_stroke(
            row_resp.rect,
            4.0,
            egui::Stroke::new(2.0, egui::Color32::from_rgb(120, 180, 255)),
            egui::StrokeKind::Inside,
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if row_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    let payload = row_resp.dnd_release_payload::<DragPayload>()?;
    match &*payload {
        DragPayload::Child { index: from } => child_drop_reorder(*from, index)
            .map(|(from, to)| ParentEditOp::Move { from, to }),
        DragPayload::LibraryAction { uuid } => Some(ParentEditOp::Add(uuid.clone())),
        DragPayload::Key { .. } | DragPayload::Aux { .. } => None,
    }
}

pub struct LeanDeckApp {
    rx: Receiver<UiEvent>,
    visible: Arc<AtomicBool>,
    config: PathBuf,
    logs: PathBuf,

    tab: Tab,
    right_tab: RightTab,
    devices: Vec<DeviceInfo>,
    selected_device: Option<String>,
    profiles: Vec<String>,
    profile: Option<Profile>,
    selected_slot: Option<usize>,
    /// 选中的旋钮 / 信息条（控制器名, 位置）。与 `selected_slot` 互斥。
    selected_aux: Option<(String, usize)>,
    /// 复制按键动作时记录源位置，粘贴用 move_instance(retain=true)。
    clipboard: Option<leandeck_core::shared::Context>,
    /// 已通知插件的 Property Inspector 上下文，按选择变化发 appear/disappear。
    pi_session: leandeck_core::events::frontend::property_inspector::PropertyInspectorSession,
    /// 硬件上正被按住的键位（来自 `key_moved`），用于界面按压反馈。
    pressed_slot: Option<leandeck_core::shared::Context>,

    /// 当前 profile 所在的「页组」顺序（同组内的兄弟页）。
    ///
    /// Elgato 的页是 profile 目录里的多页，迁移后每页成了独立 profile。
    /// GUI 用它画页切换器，用户才能自由跳转，不必依赖页里的翻页键。
    page_group: Vec<String>,

    categories: Vec<(String, leandeck_core::shared::Category)>,
    action_filter: String,

    plugins: Vec<leandeck_core::events::frontend::plugins::PluginInfo>,
    settings: Settings,

    editor: Option<ActionEditor>,

    /// 多动作子动作列表里被选中的行下标（普通点击单选、Ctrl+点击切换、Shift 连选）。
    multi_children_selected: std::collections::BTreeSet<usize>,
    /// Shift 连选的锚点（最近一次普通 / Ctrl 点击的行）。
    multi_children_anchor: Option<usize>,
    /// 上面两个字段所属的父动作上下文；换了父动作就清空，避免下标错位。
    multi_children_parent: Option<leandeck_core::shared::ActionContext>,

    status: String,
    status_is_error: bool,
    /// 状态消息出现时间；超过 8 秒自动消失，避免旧提示一直挂在顶栏。
    status_at: Option<std::time::Instant>,

    /// 键面纹理缓存：`设备.页.控制器.位置.子序号` → (内容签名, 纹理)。
    ///
    /// 按键位存而不是按签名存：时钟/监控键每次刷新都会产生新签名，
    /// 按签名存旧纹理永远留在显存里（512 张 ≈ 40 MB）。按位置存则每次
    /// 直接替换旧纹理，条目数 = 见过的键位数，天然有界。
    textures: HashMap<String, (String, egui::TextureHandle)>,
    /// 侧栏品牌 logo 的纹理句柄。只解码一次，之后一直复用。
    brand: Option<egui::TextureHandle>,

    new_profile_name: String,
    rename_buffer: String,
    /// 新建页后请求把焦点放到顶栏改名框：下一次绘制时消费掉。
    focus_rename: bool,
    /// 顶栏是否展开「重命名当前页」输入行。
    renaming: bool,
    /// 改名行刚展开，需要把焦点塞进输入框（只请求一次）。
    rename_focus: bool,
    /// 顶栏是否展开「新建 profile」输入行。
    creating_profile: bool,
    /// 被星标的页（仅本次运行内有效，官方那个星标也是收藏页）。
    starred: Vec<String>,
    confirm_delete: Option<String>,
    /// 拖放/点击到已占用的键时，等待用户确认替换。
    pending_replace: Option<PendingReplace>,
    /// 设置页点了「恢复配置」，等用户确认。
    confirm_restore: bool,

    /// 应用联动 profile 编辑窗口是否打开。
    smart_profiles_open: bool,
    /// 应用联动 profile 的本地副本（保存时整体写回）。
    smart_profiles: std::collections::HashMap<String, std::collections::HashMap<String, String>>,
    /// 最近观察到的前台应用（来自 core 的 `applications` 事件）。
    observed_applications: Vec<String>,

    /// 主窗口句柄。托盘图标挂在这个窗口上。
    hwnd: Option<isize>,
    /// 托盘是否注册成功。失败时**不拦截关闭**，否则窗口藏起来就再也打不开。
    tray_ok: bool,
    /// 正在退出。
    ///
    /// 「退出」走的是 `ViewportCommand::Close`，而它会在下一帧把
    /// `close_requested()` 重新置为真——那正是「关闭 = 收进托盘」要拦的信号。
    /// 没有这个标志，退出请求会被自己拦下来，窗口又藏回去，永远退不掉。
    quitting: bool,
}

impl LeanDeckApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rx: Receiver<UiEvent>,
        visible: Arc<AtomicBool>,
        ctx_slot: Arc<Mutex<Option<egui::Context>>>,
        config: PathBuf,
        logs: PathBuf,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        if let Ok(mut slot) = ctx_slot.lock() {
            *slot = Some(cc.egui_ctx.clone());
        }

        let mut app = Self {
            rx,
            visible,
            config,
            logs,
            tab: Tab::Deck,
            right_tab: RightTab::Keys,
            devices: Vec::new(),
            selected_device: None,
            profiles: Vec::new(),
            profile: None,
            selected_slot: None,
            selected_aux: None,
            clipboard: None,
            pi_session: Default::default(),
            pressed_slot: None,
            page_group: Vec::new(),
            categories: Vec::new(),
            action_filter: String::new(),
            plugins: Vec::new(),
            settings: Settings::default(),
            editor: None,
            multi_children_selected: std::collections::BTreeSet::new(),
            multi_children_anchor: None,
            multi_children_parent: None,
            status: String::new(),
            status_is_error: false,
            status_at: None,
            textures: HashMap::new(),
            brand: None,
            new_profile_name: String::new(),
            rename_buffer: String::new(),
            focus_rename: false,
            renaming: false,
            rename_focus: false,
            creating_profile: false,
            starred: Vec::new(),
            confirm_delete: None,
            pending_replace: None,
            confirm_restore: false,
            smart_profiles_open: false,
            smart_profiles: Default::default(),
            observed_applications: Vec::new(),
            hwnd: None,
            tray_ok: false,
            quitting: false,
        };
        app.reload_all();
        app
    }

    fn note(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.status_is_error = false;
        self.status_at = Some(std::time::Instant::now());
    }

    fn error(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.status_is_error = true;
        self.status_at = Some(std::time::Instant::now());
    }

    // ─────────────────────────── 数据加载 ───────────────────────────

    /// 只重读设备列表（比 reload_all 轻，设备增删时用）。
    fn reload_devices(&mut self) {
        let rt = crate::rt().clone();
        self.devices = rt.block_on(async {
            leandeck_core::events::frontend::get_devices()
                .await
                .iter()
                .map(|d| d.value().clone())
                .collect::<Vec<_>>()
        });
        self.devices.sort_by(|a, b| a.id.cmp(&b.id));

        // 之前选中的设备没了就重新选一个
        let still_there = self
            .selected_device
            .as_ref()
            .is_some_and(|id| self.devices.iter().any(|d| &d.id == id));
        if !still_there {
            self.selected_device = self.devices.first().map(|d| d.id.clone());
            self.selected_slot = None;
            self.selected_aux = None;
            self.close_editor();
        }
    }

    fn reload_all(&mut self) {
        self.reload_devices();

        let rt = crate::rt().clone();

        self.categories = rt.block_on(async {
            let mut v = leandeck_core::events::frontend::get_categories()
                .await
                .into_iter()
                .collect::<Vec<_>>();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        });

        self.plugins = rt
            .block_on(async {
                leandeck_core::events::frontend::plugins::list_plugins(leandeck_core::ui_sink::ui())
                    .await
            })
            .unwrap_or_default();
        self.plugins.sort_by(|a, b| a.name.cmp(&b.name));

        self.settings = rt.block_on(async { leandeck_core::events::frontend::settings::get_settings().await });

        self.reload_profiles();
    }

    fn reload_profiles(&mut self) {
        let Some(device) = self.selected_device.clone() else {
            self.profiles.clear();
            self.profile = None;
            return;
        };
        self.profiles = leandeck_core::events::frontend::profiles::get_profiles(&device)
            .map(|mut v| {
                v.sort();
                v
            })
            .unwrap_or_default();
        self.reload_profile();
    }

    fn reload_profile(&mut self) {
        let Some(device) = self.selected_device.clone() else {
            self.profile = None;
            self.page_group.clear();
            return;
        };
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::profiles::get_selected_profile(device.clone()).await
        }) {
            Ok(p) => {
                if !self.profiles.contains(&p.id) {
                    self.profiles.push(p.id.clone());
                    self.profiles.sort();
                }

                // 同步页组，供键格下方的页切换器使用。
                self.page_group = rt.block_on(async {
                    leandeck_core::events::frontend::profiles::get_page_group(&device, &p.id).await
                });

                // 换了页就把旧页的键面纹理放掉（GPU 纹理随 TextureHandle drop 释放）。
                if self.profile.as_ref().map(|old| &old.id) != Some(&p.id) {
                    self.textures.clear();
                }
                self.profile = Some(p);
            }
            Err(e) => {
                self.profile = None;
                self.page_group.clear();
                self.textures.clear();
                self.error(format!("读取 profile 失败: {}", e.description));
            }
        }
    }

    /// 轻量刷新：只重读 profile 内容（内存克隆，无 I/O）。
    /// 把 core 推来的单个实例更新写进内存快照。
    ///
    /// 不整份重读 profile：插件高频 `setTitle` / `setImage` 时，重读会拿
    /// 独占写锁，和硬件渲染抢锁，界面反而更慢。
    fn apply_instance_update(&mut self, updated: ActionInstance) {
        let Some(profile) = self.profile.as_mut() else {
            return;
        };
        let Some((controller, position, index)) = slot_of(&updated.context) else {
            return;
        };
        let slot = match controller {
            "Encoder" => profile.sliders.get_mut(position),
            "Infobar" => profile.infobars.get_mut(position),
            _ => profile.keys.get_mut(position),
        };
        let Some(Some(instance)) = slot else {
            return;
        };
        if index == 0 {
            // 父实例整体替换，但保留 GUI 侧可能更新的子动作顺序。
            *instance = updated;
        } else if let Some(children) = instance.children.as_mut()
            && let Some(child) = children.iter_mut().find(|child| child.context.index == index)
        {
            *child = updated;
        }
    }

    fn refresh_profile_snapshot(&mut self) {
        let Some(device) = self.selected_device.clone() else {
            return;
        };
        let rt = crate::rt().clone();
        if let Ok(p) = rt.block_on(async {
            leandeck_core::events::frontend::profiles::get_selected_profile(device).await
        }) {
            self.profile = Some(p);
        }
    }

    /// 切换 profile（GUI 的页切换器和侧边栏共用）。
    fn switch_to_profile(&mut self, device: String, target: String) {
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::profiles::set_selected_profile(device, target.clone()).await
        }) {
            Ok(()) => {
                self.selected_slot = None;
                self.selected_aux = None;
                self.close_editor();
                self.rename_buffer.clear();
                self.renaming = false;
                self.reload_profile();
                self.note(format!("已切换到 {target}"));
            }
            Err(e) => self.error(format!("切换失败: {}", e.description)),
        }
    }

    /// 点 `+` 直接建页：名字自动生成，之后在顶栏改名。
    ///
    /// 自动名取「页组第一页的名字 + 递增序号」，跳过已占用的名字。
    /// 不能拿当前页名当基名：当前页已经是 `Companion XL 1`，再加序号就成了
    /// `Companion XL 1 2`——序号会一层层叠下去。
    fn add_page_auto(&mut self, device: String) {
        let current = self
            .profile
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| "Page".to_owned());
        let base = self
            .page_group
            .first()
            .cloned()
            .unwrap_or_else(|| current.clone());

        // 跳过已被占用的 `base N`。`base` 本身是第 1 页。
        let existing: std::collections::HashSet<String> =
            self.profiles.iter().cloned().collect();
        let mut n = 2usize;
        let name = loop {
            let candidate = format!("{base} {n}");
            if !existing.contains(&candidate) {
                break candidate;
            }
            n += 1;
        };

        self.add_page(device, name);
    }

    /// 新建一页**空白页**，并入当前页组后切过去。
    ///
    /// 模板为 None：新页只有和当前设备一样的键位格子，全部为空，
    /// 不复制当前页的任何按键（之前复制当前页，新页总是带着旧内容）。
    fn add_page(&mut self, device: String, name: String) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            self.error("页名不能为空");
            return;
        }

        let current = self
            .profile
            .as_ref()
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let rt = crate::rt().clone();

        if let Err(e) = rt.block_on(async {
            leandeck_core::events::frontend::profiles::create_profile(
                device.clone(),
                name.clone(),
                None,
            )
            .await
        }) {
            self.error(format!("创建失败: {}", e.description));
            return;
        }

        // 并入当前页组：否则新页在页切换器里看不见，翻页键也翻不到它。
        //
        // 当前页本来就不属于任何组（手工建的单页 profile 就是这样）时，
        // 用「当前页 + 新页」现搭一个组。要是遇到空组就直接跳过，单页设备
        // 上新建的页永远进不了切换器——那 `+` 按钮等于白给。
        let group = rt.block_on(async {
            leandeck_core::events::frontend::profiles::get_page_group(&device, &current).await
        });

        // 官方每个 profile 最多 10 页；超出时拒绝，不静默截断。
        if group.len() >= 10 {
            self.error(format!(
                "每个 profile 最多 10 页，当前页组已有 {} 页",
                group.len()
            ));
            // 已经建好的空 profile 不要留下垃圾。
            let _ = rt.block_on(async {
                leandeck_core::events::frontend::profiles::delete_profile(
                    device.clone(),
                    name.clone(),
                )
                .await
            });
            self.reload_profiles();
            return;
        }

        let mut next = if group.is_empty() && !current.is_empty() {
            vec![current]
        } else {
            group
        };
        next.push(name.clone());

        let groups: std::collections::HashMap<String, Vec<String>> =
            next.iter().map(|p| (p.clone(), next.clone())).collect();

        let _ = rt.block_on(async {
            let mut stores = leandeck_core::store::profiles::DEVICE_STORES.write().await;
            stores.set_page_groups(&device, groups)
        });

        self.reload_profiles();
        self.switch_to_profile(device, name.clone());
        // 名字是自动生成的，直接把顶栏改名框填好并请求聚焦，
        // 用户接着打字就是改名，不用再点一次。
        self.rename_buffer = name.clone();
        self.focus_rename = true;
        self.note(format!("已新建页 {name}"));
    }

    /// 删除一页（profile）。如果删的是当前页，自动切到同组相邻页/其它可用页。
    ///
    /// 至少保留一页：删光了设备就没有可渲染的 profile。
    fn delete_page(&mut self, device: String, page: String) {
        let remaining: Vec<String> = self
            .profiles
            .iter()
            .filter(|p| *p != &page)
            .cloned()
            .collect();
        if remaining.is_empty() {
            self.confirm_delete = None;
            self.error("至少保留一页，不能删除最后一页");
            return;
        }

        let deleting_current = self.profile.as_ref().map(|p| p.id.as_str()) == Some(page.as_str());
        let mut fallback: Option<String> = None;
        if deleting_current {
            // 优先接替同组里的后一页，其次前一页，最后任意剩余页。
            let group = self.page_group.clone();
            if let Some(pos) = group.iter().position(|p| p == &page) {
                if pos + 1 < group.len() && remaining.contains(&group[pos + 1]) {
                    fallback = Some(group[pos + 1].clone());
                } else if pos > 0 && remaining.contains(&group[pos - 1]) {
                    fallback = Some(group[pos - 1].clone());
                }
            }
            if fallback.is_none() {
                fallback = remaining.first().cloned();
            }
        }

        let rt = crate::rt().clone();
        rt.block_on(async {
            leandeck_core::events::frontend::profiles::delete_profile(device.clone(), page.clone()).await
        });

        if let Some(target) = fallback {
            let rt2 = crate::rt().clone();
            let switched = rt2.block_on(async {
                leandeck_core::events::frontend::profiles::set_selected_profile(
                    device.clone(),
                    target.clone(),
                )
                .await
            });
            self.selected_slot = None;
            self.selected_aux = None;
            self.close_editor();
            self.renaming = false;
            self.rename_buffer.clear();
            if let Err(e) = switched {
                self.error(format!("已删除 {page}，但切到 {target} 失败: {}", e.description));
            } else {
                // 让硬件立刻改画新选中的页。
                let rt3 = crate::rt().clone();
                rt3.block_on(async {
                    let _ = leandeck_core::renderer::render_profile(&device).await;
                });
                self.note(format!("已删除页面 {page}，已切到 {target}"));
            }
        } else {
            self.note(format!("已删除页面 {page}"));
        }

        self.confirm_delete = None;
        self.reload_profiles();
    }

    fn drain_events(&mut self) {
        let mut dirty = false;
        let mut reload_profiles = false;

        while let Ok(ev) = self.rx.try_recv() {
            match ev.name.as_str() {
                "devices" => {
                    // 设备插入/移除：必须重新读设备列表，否则 UI 会一直显示
                    // 「没有检测到设备」——reload_profiles 只重读 profile，不动设备。
                    self.reload_devices();
                    dirty = true;
                    reload_profiles = true;
                }
                "switch_profile" => {
                    // 应用联动 / 插件请求切页：真正切过去，而不只是刷新列表。
                    if let Some(payload) = ev.payload.as_object() {
                        let device = payload.get("device").and_then(|v| v.as_str());
                        let profile = payload
                            .get("profile")
                            .and_then(|v| v.as_str())
                            .or_else(|| payload.get("id").and_then(|v| v.as_str()));
                        if let (Some(device), Some(profile)) = (device, profile) {
                            let rt = crate::rt().clone();
                            let _ = rt.block_on(async {
                                leandeck_core::events::frontend::profiles::set_selected_profile(
                                    device.to_owned(),
                                    profile.to_owned(),
                                )
                                .await
                            });
                        }
                    }
                    dirty = true;
                    reload_profiles = true;
                }
                "selected_profile" => {
                    // 硬件翻页 / Go to Page：core 已切好 profile，这里只需重读快照。
                    dirty = true;
                    reload_profiles = true;
                }
                "update_state" => {
                    // 插件 setTitle / setImage / setState：core 已经把新实例
                    // 塞进 payload。就地更新内存快照，GUI 和硬件同一帧刷新，
                    // 不再等每秒一次的轮询（窗口不在前台时那轮询根本不跑）。
                    if let Some(contents) = ev.payload.get("contents")
                        && !contents.is_null()
                        && let Ok(instance) = serde_json::from_value::<ActionInstance>(contents.clone())
                    {
                        self.apply_instance_update(instance);
                        dirty = true;
                    }
                }
                "applications" => {
                    // core 观察到的前台应用列表（用于 Smart Profile 编辑）。
                    if let Some(list) = ev.payload.as_array() {
                        self.observed_applications = list
                            .iter()
                            .filter_map(|value| value.as_str())
                            .map(|value| value.to_owned())
                            .collect();
                    }
                }
                "profiles" | "rerender_images" | "plugin_reloaded" => {
                    dirty = true;
                    reload_profiles = true;
                }
                "show_alert" => {
                    self.status = "插件请求了一个警告".to_owned();
                    self.status_is_error = true;
                }
                "show_ok" => {
                    self.note("插件确认了一个操作");
                }
                "device_brightness" => {
                    // 硬件亮度键 / 插件改亮度：同步到设置并推到设备。
                    let payload = ev.payload.clone();
                    let action = payload
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let value = payload.get("value").and_then(|v| v.as_u64()).unwrap_or(0);
                    let mut next = self.settings.brightness;
                    match action.as_str() {
                        "increase" => next = next.saturating_add(value as u8),
                        "decrease" => next = next.saturating_sub(value as u8),
                        _ => next = value.min(100) as u8,
                    }
                    next = next.min(100);
                    if next != self.settings.brightness {
                        let mut s = self.settings.clone();
                        s.brightness = next;
                        let rt = crate::rt().clone();
                        if rt
                            .block_on(async {
                                leandeck_core::events::frontend::settings::set_settings(
                                    leandeck_core::ui_sink::ui(),
                                    s.clone(),
                                )
                                .await
                            })
                            .is_ok()
                        {
                            self.settings = s;
                        }
                    }
                    dirty = true;
                }
                "key_moved" => {
                    // 硬件按下/松开：记录按下的键位，界面同步显示按压反馈。
                    let pressed = ev.payload.get("pressed").and_then(|v| v.as_bool()).unwrap_or(false);
                    let context = ev
                        .payload
                        .get("context")
                        .and_then(|value| serde_json::from_value::<leandeck_core::shared::Context>(value.clone()).ok());
                    match (pressed, context) {
                        (true, Some(context)) => self.pressed_slot = Some(context),
                        (false, Some(context)) => {
                            if self.pressed_slot.as_ref() == Some(&context) {
                                self.pressed_slot = None;
                            }
                        }
                        _ => {}
                    }
                    dirty = true;
                }
                _ => {}
            }
        }

        if reload_profiles {
            self.reload_profiles();
        } else if dirty {
            self.refresh_profile_snapshot();
        }
    }

    // ─────────────────────────── 纹理 ───────────────────────────

    /// 取一个键面纹理。
    ///
    /// 走 core 的 [`leandeck_core::key_render::render_canvas_cached`]，和硬件
    /// 用的是**同一套渲染**——应用图标、功能键矢量图标、运行绿点、时钟天气
    /// 在 GUI 和 Stream Deck 上长得完全一样。
    ///
    /// 纹理按内容签名缓存：签名不变就直接复用，不重建纹理。
    fn key_texture(&mut self, ctx: &egui::Context, inst: &ActionInstance) -> Option<egui::TextureHandle> {
        let rendered = leandeck_core::key_render::render_canvas_cached(inst)?;
        let key = inst.context.to_string();

        // 签名没变就复用旧纹理；变了就重建并**替换**旧条目（旧纹理自动释放）。
        if let Some((sig, handle)) = self.textures.get(&key)
            && *sig == rendered.signature
        {
            return Some(handle.clone());
        }

        let size = [rendered.canvas.width() as usize, rendered.canvas.height() as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, rendered.canvas.as_raw());

        let handle = ctx.load_texture(
            format!("key_{key}"),
            image,
            egui::TextureOptions::LINEAR,
        );

        self.textures
            .insert(key, (rendered.signature, handle.clone()));

        Some(handle)
    }

    // ─────────────────────────── 绘制 ───────────────────────────

    /// 侧栏品牌 logo。第一次调用时解码并上传纹理，之后直接返回句柄。
    fn brand_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        if let Some(handle) = &self.brand {
            return Some(handle.clone());
        }
        let icon = crate::icon::window_icon()?;
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        );
        let handle = ctx.load_texture("brand", image, egui::TextureOptions::LINEAR);
        self.brand = Some(handle.clone());
        Some(handle)
    }

    /// 顶栏。对齐官方截图：左边两行下拉（设备 / 页），右边搜索 + 设置 + 菜单。
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        if std::mem::take(&mut self.focus_rename) {
            self.renaming = true;
            self.rename_focus = true;
        }

        ui.add_space(5.0);
        ui.horizontal(|ui| {
            if let Some(texture) = self.brand_texture(ui.ctx()) {
                ui.add(egui::Image::new(&texture).fit_to_exact_size(egui::vec2(24.0, 24.0)));
            }
            ui.add_space(4.0);

            ui.vertical(|ui| {
                // 设备下拉。
                let device_text = self
                    .devices
                    .iter()
                    .find(|d| Some(&d.id) == self.selected_device.as_ref())
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| "未检测到设备".to_owned());
                let devices: Vec<(String, String)> = self
                    .devices
                    .iter()
                    .map(|d| (d.id.clone(), d.name.clone()))
                    .collect();
                let mut picked_device = None;
                egui::ComboBox::from_id_salt("device_picker")
                    .selected_text(device_text)
                    .width(190.0)
                    .show_ui(ui, |ui| {
                        for (id, name) in &devices {
                            let selected =
                                self.selected_device.as_deref() == Some(id.as_str());
                            if ui.selectable_label(selected, name).clicked() {
                                picked_device = Some(id.clone());
                            }
                        }
                    });
                if let Some(id) = picked_device {
                    self.selected_device = Some(id);
                    self.selected_slot = None;
                    self.selected_aux = None;
                    self.close_editor();
                    self.reload_profiles();
                }

                // 页下拉 + 改名 / 新建入口。
                ui.horizontal(|ui| {
                    let profile_text = self
                        .profile
                        .as_ref()
                        .map(|p| p.id.clone())
                        .unwrap_or_else(|| "无 profile".to_owned());
                    let mut profiles = self.profiles.clone();
                    let mut picked = None;
                    // 页组外的 profile（文件夹子页、单独导入的 profile）也要能选到，
                    // 否则进过文件夹后从顶栏下拉回不去。
                    let mut grouped: Vec<String> = self.page_group.clone();
                    grouped.retain(|page| profiles.contains(page));
                    for page in &grouped {
                        profiles.retain(|item| item != page);
                    }
                    let ungrouped = profiles;
                    egui::ComboBox::from_id_salt("profile_picker")
                        .selected_text(profile_text)
                        .width(160.0)
                        .show_ui(ui, |ui| {
                            if !grouped.is_empty() {
                                ui.label(egui::RichText::new("当前页组").small().strong());
                                for p in &grouped {
                                    let selected =
                                        self.profile.as_ref().map(|x| &x.id) == Some(p);
                                    if ui.selectable_label(selected, p).clicked() {
                                        picked = Some(p.clone());
                                    }
                                }
                            }
                            if !ungrouped.is_empty() {
                                if !grouped.is_empty() {
                                    ui.separator();
                                }
                                ui.label(egui::RichText::new("其他 Profile").small().strong());
                                for p in &ungrouped {
                                    let selected =
                                        self.profile.as_ref().map(|x| &x.id) == Some(p);
                                    if ui.selectable_label(selected, p).clicked() {
                                        picked = Some(p.clone());
                                    }
                                }
                            }
                        });
                    if let Some(p) = picked {
                        if let Some(device) = self.selected_device.clone() {
                            self.switch_to_profile(device, p);
                        }
                    }

                    if ui
                        .small_button("✏")
                        .on_hover_text("重命名当前页")
                        .clicked()
                    {
                        self.rename_buffer = self
                            .profile
                            .as_ref()
                            .map(|p| p.id.clone())
                            .unwrap_or_default();
                        self.renaming = true;
                        self.rename_focus = true;
                    }
                    if ui
                        .small_button("＋")
                        .on_hover_text("新建 profile")
                        .clicked()
                    {
                        self.creating_profile = !self.creating_profile;
                    }
                    if ui
                        .small_button("⧉")
                        .on_hover_text("复制当前页")
                        .clicked()
                    {
                        if let Some(current) = self.profile.as_ref().map(|p| p.id.clone()) {
                            if let Some(device) = self.selected_device.clone() {
                                let rt = crate::rt().clone();
                                let base = current;
                                let existing: std::collections::HashSet<String> =
                                    self.profiles.iter().cloned().collect();
                                let mut n = 2usize;
                                let target = loop {
                                    let candidate = format!("{base} {n}");
                                    if !existing.contains(&candidate) {
                                        break candidate;
                                    }
                                    n += 1;
                                };
                                match rt.block_on(async {
                                    leandeck_core::events::frontend::profiles::rename_profile(
                                        device.clone(),
                                        base.clone(),
                                        target.clone(),
                                        true,
                                    )
                                    .await
                                }) {
                                    Ok(()) => {
                                        let rt_pages = crate::rt().clone();
                                        rt_pages.block_on(
                                            leandeck_core::events::frontend::profiles::insert_page_after(
                                                &device,
                                                &base,
                                                &target,
                                            ),
                                        );
                                        self.reload_profiles();
                                        self.switch_to_profile(device, target.clone());
                                        self.note(format!("已复制为 {target}"));
                                    }
                                    Err(e) => self.error(format!("复制失败: {}", e.description)),
                                }
                            }
                        }
                    }
                    if ui
                        .small_button("删")
                        .on_hover_text("删除当前页")
                        .clicked()
                    {
                        if let Some(current) = self.profile.as_ref().map(|p| p.id.clone()) {
                            if self.profiles.len() <= 1 {
                                self.error("至少保留一页，不能删除最后一页");
                            } else {
                                self.confirm_delete = Some(current);
                            }
                        }
                    }
                });

                // 展开的改名行。回车或点保存提交，取消收起。
                if self.renaming {
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.rename_buffer)
                                .desired_width(150.0)
                                .hint_text("页名"),
                        );
                        if std::mem::take(&mut self.rename_focus) {
                            resp.request_focus();
                        }
                        let target = self.rename_buffer.trim().to_owned();
                        let current = self
                            .profile
                            .as_ref()
                            .map(|p| p.id.clone())
                            .unwrap_or_default();
                        let dirty = !target.is_empty() && target != current;
                        let submitted = resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let save =
                            (dirty && ui.small_button("保存").clicked()) || (dirty && submitted);
                        if save {
                            if let Some(device) = self.selected_device.clone() {
                                let rt = crate::rt().clone();
                                match rt.block_on(async {
                                    leandeck_core::events::frontend::profiles::rename_profile(
                                        device.clone(),
                                        current.clone(),
                                        target.clone(),
                                        false,
                                    )
                                    .await
                                }) {
                                    Ok(()) => {
                                        self.renaming = false;
                                        self.rename_buffer.clear();
                                        self.reload_profiles();
                                        self.switch_to_profile(device, target.clone());
                                        self.note(format!("已改名为 {target}"));
                                    }
                                    Err(e) => self.error(format!("改名失败: {}", e.description)),
                                }
                            }
                        }
                        if ui.small_button("取消").clicked() {
                            self.renaming = false;
                        }
                    });
                }

                // 展开的新建 profile 行。
                if self.creating_profile {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_profile_name)
                                .desired_width(150.0)
                                .hint_text("新 profile 名"),
                        );
                        let name = self.new_profile_name.trim().to_owned();
                        if ui
                            .add_enabled(!name.is_empty(), egui::Button::new("创建").small())
                            .clicked()
                        {
                            if let Some(device) = self.selected_device.clone() {
                                let rt = crate::rt().clone();
                                match rt.block_on(async {
                                    leandeck_core::events::frontend::profiles::create_profile(
                                        device,
                                        name.clone(),
                                        None,
                                    )
                                    .await
                                }) {
                                    Ok(()) => {
                                        self.new_profile_name.clear();
                                        self.creating_profile = false;
                                        self.reload_profiles();
                                        self.note(format!("已创建 {name}"));
                                    }
                                    Err(e) => self.error(format!("创建失败: {}", e.description)),
                                }
                            }
                        }
                        if ui.small_button("取消").clicked() {
                            self.creating_profile = false;
                        }
                    });
                }
            });

            // 状态反馈：不单独占一条底栏，官方截图底部只有居中提示。
            // 放在顶栏设备/页之后，够显眼也不抢布局。8 秒后自动消失，
            // 点一下也能立即关掉，避免旧提示一直挂着。
            ui.add_space(14.0);
            let status_expired = self
                .status_at
                .is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(8));
            if status_expired {
                self.status.clear();
                self.status_at = None;
            }
            if !self.status.is_empty() {
                let color = if self.status_is_error {
                    egui::Color32::from_rgb(230, 120, 110)
                } else {
                    egui::Color32::from_rgb(140, 190, 140)
                };
                let response = ui.label(egui::RichText::new(&self.status).small().color(color));
                if response.clicked() {
                    self.status.clear();
                    self.status_at = None;
                }
            }

            // 右侧工具：菜单在最右，依次是搜索、设置。
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("☰", |ui| {
                    if ui.button("刷新设备与页").clicked() {
                        ui.close();
                        self.reload_all();
                        self.note("已刷新");
                    }
                    if ui.button("设置").clicked() {
                        ui.close();
                        self.tab = Tab::Settings;
                    }
                    ui.separator();
                    if ui.button("导出当前 Profile…").clicked() {
                        ui.close();
                        self.export_current_profile();
                    }
                    if ui.button("导入 Profile…").clicked() {
                        ui.close();
                        self.import_profile();
                    }
                    ui.separator();
                    if let Some(current) = self.profile.as_ref().map(|p| p.id.clone()) {
                        if ui.button("删除当前页…").clicked() {
                            ui.close();
                            self.confirm_delete = Some(current);
                        }
                    }
                    ui.separator();
                    if ui.button("退出 LeanDeck").clicked() {
                        ui.close();
                        crate::tray::request_quit();
                    }
                })
                .response
                .on_hover_text("菜单");

                ui.add(
                    egui::TextEdit::singleline(&mut self.action_filter)
                        .hint_text("搜索")
                        .desired_width(150.0),
                );

                let settings_active = self.tab == Tab::Settings;
                if ui
                    .selectable_label(settings_active, "⚙")
                    .on_hover_text("设置")
                    .clicked()
                {
                    self.tab = Tab::Settings;
                }
            });
        });
        ui.add_space(5.0);
    }

    /// 右侧面板：「键」是动作库，「插件」是插件管理。按键属性在左侧设备区底部的面板里。
    fn right_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.right_tab, RightTab::Keys, "键");
            ui.selectable_value(&mut self.right_tab, RightTab::Plugins, "插件");
        });
        ui.add_space(4.0);
        ui.separator();

        match self.right_tab {
            RightTab::Keys => self.actions_page(ui),
            RightTab::Plugins => self.plugins_page(ui),
        }
    }

    /// 选中按键/旋钮后，在**左侧设备区**底部展开详细设置；未选中时收起，把高度还给键格。
    ///
    /// 面板用 `show_inside` 挂在左侧区域内部，高度只按该区域自己的可用高度计算；
    /// 右侧动作库/插件栏是独立的 `SidePanel`，始终保持整列高度，两者互不影响。
    fn key_details_panel(&mut self, ui: &mut egui::Ui) {
        if self.editor.is_none() {
            return;
        }
        let is_container = self
            .editor
            .as_ref()
            .is_some_and(|editor| leandeck_core::multi_action::is_container(&editor.instance.action.uuid));
        let layout = key_details_panel_layout(is_container, ui.available_height());
        show_key_details_panel(ui, layout, |ui| self.editor_panel(ui));
    }

    fn devices_page(&mut self, ui: &mut egui::Ui) {
        let Some(device) = self
            .devices
            .iter()
            .find(|d| Some(&d.id) == self.selected_device.as_ref())
            .cloned()
        else {
            ui.centered_and_justified(|ui| {
                ui.label("没有检测到 Stream Deck 设备。插上后点右下角「刷新」。");
            });
            return;
        };

        let Some(profile) = self.profile.clone() else {
            ui.centered_and_justified(|ui| ui.label("这个设备还没有 profile。"));
            return;
        };

        ui.add_space(6.0);

        let cols = device.columns.max(1) as usize;
        let rows = device.rows.max(1) as usize;
        let key_count = cols * rows;

        // 键格边长由「宽能放几个」和「高能放几行」共同决定，两者取小。
        //
        // 分别算：宽度只扣列间距，高度只扣行间距。之前把宽度和高度套同一个
        // 公式，行数一多就把高度算超，最后一行被裁掉。
        // 底部留 90px 给页切换器和编码器提示。
        let gap = 6.0;
        let by_width = (ui.available_width() - (cols as f32 + 1.0) * gap) / cols as f32;
        let by_height =
            (ui.available_height() - 90.0 - (rows as f32 + 1.0) * gap) / rows as f32;
        let cell = by_width.min(by_height).clamp(40.0, 132.0);

        let mut clicked: Option<usize> = None;
        let mut double_clicked: Option<usize> = None;
        let mut dropped: Option<(usize, DragPayload)> = None;
        let mut menu_action: Option<(usize, KeyMenuAction)> = None;
        let can_paste = self.clipboard.is_some();
        let ctx = ui.ctx().clone();

        // 键格在中间区域水平居中（官方布局四周留白更均匀）。
        let grid_w = cols as f32 * cell + (cols as f32 - 1.0) * gap;
        let grid_pad = ((ui.available_width() - grid_w) / 2.0).max(0.0);
        ui.horizontal(|ui| {
            ui.add_space(grid_pad);
            egui::Grid::new("key_grid")
                .spacing([6.0, 6.0])
                .show(ui, |ui| {
                    for r in 0..rows {
                        for c in 0..cols {
                            let idx = r * cols + c;
                            let slot = profile.keys.get(idx).and_then(|s| s.as_ref());

                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(cell, cell),
                                egui::Sense::CLICK | egui::Sense::DRAG,
                            );
                            let interaction = key_interaction(&resp);

                            // 已有动作的键可拖到空键上移动；动作库仍可拖入。
                            if slot.is_some() {
                                resp.dnd_set_drag_payload(DragPayload::Key { from: idx });
                            }

                            let selected = self.selected_slot == Some(idx);
                            // 硬件按住时界面同步高亮，两边反馈一致。
                            let pressed = self.pressed_slot.as_ref().is_some_and(|context| {
                                context.controller == "Keypad" && context.position as usize == idx
                            });
                            let bg = if interaction.drop_hover {
                                egui::Color32::from_rgb(48, 88, 142)
                            } else if pressed {
                                egui::Color32::from_rgb(96, 150, 224)
                            } else if selected {
                                egui::Color32::from_rgb(56, 104, 172)
                            } else {
                                egui::Color32::from_rgb(34, 36, 43)
                            };
                            ui.painter().rect_filled(rect, 8.0, bg);
                            if interaction.drop_hover {
                                ui.painter().rect_stroke(
                                    rect,
                                    8.0,
                                    egui::Stroke::new(2.0, egui::Color32::from_rgb(120, 180, 255)),
                                    egui::StrokeKind::Inside,
                                );
                            }

                            if let Some(inst) = slot {
                                if let Some(tex) = self.key_texture(&ctx, inst) {
                                    let size = tex.size_vec2();
                                    let scale =
                                        (rect.width() / size.x).min(rect.height() / size.y);
                                    let draw =
                                        egui::Rect::from_center_size(rect.center(), size * scale);
                                    ui.painter().image(
                                        tex.id(),
                                        draw,
                                        egui::Rect::from_min_max(
                                            egui::pos2(0.0, 0.0),
                                            egui::pos2(1.0, 1.0),
                                        ),
                                        egui::Color32::WHITE,
                                    );
                                }
                            } else {
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    format!("{}", idx + 1),
                                    egui::FontId::proportional(13.0),
                                    egui::Color32::from_rgb(70, 74, 84),
                                );
                            }

                            if slot.is_some() && resp.hovered() && !resp.dragged() {
                                ctx.set_cursor_icon(egui::CursorIcon::Grab);
                            }

                            if interaction.clicked {
                                clicked = Some(idx);
                            }
                            if interaction.double_clicked {
                                double_clicked = Some(idx);
                            }
                            if let Some(payload) = interaction.drop_payload {
                                dropped = Some((idx, payload));
                            }

                            if let Some(inst) = slot {
                                let resp = resp.on_hover_text(format!(
                                    "{}\n{}\n{}.{}\n右键：编辑 / 复制 / 删除",
                                    inst.action.name,
                                    inst.action.uuid,
                                    inst.context.position,
                                    inst.context.index
                                ));
                                if let Some(action) = key_context_menu(&resp, true, can_paste) {
                                    menu_action = Some((idx, action));
                                }
                            } else if let Some(action) = key_context_menu(&resp, false, can_paste) {
                                menu_action = Some((idx, action));
                            }
                        }
                        ui.end_row();
                    }
                });
        });

        if let Some((idx, payload)) = dropped {
            self.handle_key_drop(idx, payload);
        }
        if let Some((idx, action)) = menu_action {
            self.handle_key_menu(idx, action);
        }
        if let Some(idx) = double_clicked {
            // 官方双击只打开编辑器，不触发动作——否则「退出应用」「删除」
            // 这类动作会被双击意外执行两次。
            self.selected_slot = Some(idx);
            self.selected_aux = None;
            self.open_editor(idx);
        } else if let Some(idx) = clicked {
            self.selected_slot = Some(idx);
            self.selected_aux = None;
            self.open_editor(idx);
        }

        // ── 页切换器（键格下方居中，对齐 Elgato 上位机）──────────────
        //
        // 设备上的翻页键不一定每页都有（Elgato 原始配置就是这样），一旦翻到
        // 没翻页键的页就出不来。这里给一个永远可见的入口。
        //
        // 整块不按「页组多于 1 页」来隐藏：单页设备上藏掉它，`+` 按钮也跟着
        // 消失，用户就永远没机会建出第二页。页号按钮自己判断要不要画。
        {
            ui.add_space(8.0);
            let current_index = self
                .page_group
                .iter()
                .position(|p| Some(p) == self.profile.as_ref().map(|pr| &pr.id))
                .unwrap_or(0);

            let mut goto: Option<String> = None;
            let mut want_new_page = false;
            let mut toggle_star = false;
            let mut pending_delete: Option<String> = None;

            ui.vertical_centered(|ui| {
                ui.horizontal(|ui| {
                    // 把这一排水平居中：先算宽度再塞一个等宽的占位。
                    // 星标和 `+` 也要计入宽度，否则整排会偏。
                    let total = self.page_group.len();
                    let button_w = 30.0;
                    let spacing = ui.spacing().item_spacing.x;
                    let count = total as f32 + 2.0;
                    let width = count * button_w + (count - 1.0) * spacing;
                    let pad = ((ui.available_width() - width) / 2.0).max(0.0);
                    ui.add_space(pad);

                    // 星标：收藏当前页（和官方一样排在页号最左边）。
                    let starred = self
                        .profile
                        .as_ref()
                        .is_some_and(|p| self.starred.contains(&p.id));
                    let star = if starred { "★" } else { "☆" };
                    if ui
                        .add_sized(
                            [button_w, 24.0],
                            egui::Button::new(star).selected(starred),
                        )
                        .on_hover_text("收藏此页")
                        .clicked()
                    {
                        toggle_star = true;
                    }

                    for (index, page) in self.page_group.clone().iter().enumerate() {
                        let selected = index == current_index;
                        let resp = ui
                            .add_sized(
                                [button_w, 24.0],
                                egui::Button::new(format!("{}", index + 1)).selected(selected),
                            )
                            .on_hover_text(format!("{page}\n右键可删除此页"));
                        if resp.clicked() {
                            goto = Some(page.clone());
                        }
                        resp.context_menu(|ui| {
                            ui.label(egui::RichText::new(page.as_str()).small().weak());
                            if ui.button("删除此页…").clicked() {
                                pending_delete = Some(page.clone());
                                ui.close();
                            }
                        });
                    }

                    if ui
                        .add_sized([button_w, 24.0], egui::Button::new("+"))
                        .on_hover_text("新建页面")
                        .clicked()
                    {
                        want_new_page = true;
                    }
                });
            });

            if let Some(page) = pending_delete {
                if self.profiles.len() <= 1 {
                    self.error("至少保留一页，不能删除最后一页");
                } else {
                    self.confirm_delete = Some(page);
                }
            }

            if toggle_star {
                if let Some(id) = self.profile.as_ref().map(|p| p.id.clone()) {
                    if let Some(pos) = self.starred.iter().position(|p| p == &id) {
                        self.starred.remove(pos);
                    } else {
                        self.starred.push(id);
                    }
                }
            }

            if let Some(target) = goto
                && Some(&target) != self.profile.as_ref().map(|p| &p.id)
            {
                self.switch_to_profile(device.id.clone(), target);
            }

            if want_new_page {
                // 不再弹窗问名字：按「页组基名 + 序号」自动建一页并切过去，
                // 名字在顶栏的改名框里改。少一次打断，符合「先建后命名」。
                self.add_page_auto(device.id.clone());
            }

            // 官方截图里这行灰提示就贴在页号下面居中。
            ui.add_space(6.0);
            if self.selected_slot.is_none() {
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new("选择要配置操作的按键或旋钮。右键：编辑 / 复制 / 删除；拖动按键可移动或交换；双击编辑。")
                            .small()
                            .weak(),
                    );
                });
            }
        }

        // 旋钮 / 信息条 / 触摸点（Plus、Neo 等设备）
        let encoder_count = device.encoders as usize;
        let infobar_count = device.infobars as usize;
        let touch_count = device.touchpoints as usize;
        if encoder_count > 0 || infobar_count > 0 || touch_count > 0 {
            ui.add_space(8.0);
            ui.separator();
            let can_paste = self.clipboard.is_some();

            if encoder_count > 0 {
                ui.label(egui::RichText::new("旋钮 / 触摸屏").small().strong());
                let enc_w = ((ui.available_width() - 30.0) / encoder_count.min(4) as f32).clamp(96.0, 200.0);
                let enc_h = (enc_w * 0.5).clamp(52.0, 100.0);
                let mut enc_clicked: Option<usize> = None;
                let mut enc_menu: Option<(usize, KeyMenuAction)> = None;
                let mut enc_dropped: Option<(usize, DragPayload)> = None;
                ui.horizontal_wrapped(|ui| {
                    for pos in 0..encoder_count {
                        let slot = profile.sliders.get(pos).and_then(|s| s.as_ref());
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(enc_w, enc_h),
                            egui::Sense::CLICK | egui::Sense::DRAG,
                        );
                        let interaction = key_interaction(&resp);
                        if slot.is_some() {
                            resp.dnd_set_drag_payload(DragPayload::Aux {
                                controller: "Encoder".to_owned(),
                                from: pos,
                            });
                        }
                        let selected = self
                            .selected_aux
                            .as_ref()
                            .is_some_and(|(controller, position)| controller == "Encoder" && *position == pos);
                        let pressed = self.pressed_slot.as_ref().is_some_and(|context| {
                            context.controller == "Encoder" && context.position as usize == pos
                        });
                        let bg = if interaction.drop_hover {
                            egui::Color32::from_rgb(48, 88, 142)
                        } else if pressed {
                            egui::Color32::from_rgb(96, 150, 224)
                        } else if selected {
                            egui::Color32::from_rgb(56, 104, 172)
                        } else {
                            egui::Color32::from_rgb(34, 36, 43)
                        };
                        ui.painter().rect_filled(rect, 8.0, bg);
                        if let Some(inst) = slot {
                            if let Some(tex) = self.key_texture(&ctx, inst) {
                                let size = tex.size_vec2();
                                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                                let draw = egui::Rect::from_center_size(rect.center(), size * scale);
                                ui.painter().image(
                                    tex.id(),
                                    draw,
                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    egui::Color32::WHITE,
                                );
                            }
                        } else {
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("旋钮 {}", pos + 1),
                                egui::FontId::proportional(13.0),
                                egui::Color32::from_rgb(90, 96, 110),
                            );
                        }
                        if interaction.clicked {
                            enc_clicked = Some(pos);
                        }
                        if let Some(payload) = interaction.drop_payload {
                            enc_dropped = Some((pos, payload));
                        }
                        if let Some(inst) = slot {
                            let resp = resp.on_hover_text(format!(
                                "{}\n{}\n旋钮 {} · 右键：编辑 / 复制 / 删除",
                                inst.action.name,
                                inst.action.uuid,
                                pos + 1
                            ));
                            if let Some(action) = key_context_menu(&resp, true, can_paste) {
                                enc_menu = Some((pos, action));
                            }
                        } else if let Some(action) = key_context_menu(&resp, false, can_paste) {
                            enc_menu = Some((pos, action));
                        }
                    }
                });
                if let Some((pos, payload)) = enc_dropped {
                    match payload {
                        DragPayload::LibraryAction { uuid } => {
                            self.place_action_in_controller(&uuid, "Encoder", pos);
                        }
                        DragPayload::Aux { controller, from } if controller == "Encoder" => {
                            self.move_aux_slot("Encoder", encoder_count, from, pos);
                        }
                        _ => {}
                    }
                }
                if let Some((pos, action)) = enc_menu {
                    self.handle_aux_menu("Encoder", encoder_count, pos, action);
                }
                if let Some(pos) = enc_clicked {
                    self.selected_slot = None;
                    self.selected_aux = Some(("Encoder".to_owned(), pos));
                    if let Some(profile) = self.profile.clone()
                        && let Some(inst) = profile.sliders.get(pos).and_then(|s| s.as_ref())
                    {
                        let context = inst.context.clone();
                        self.open_editor_context(&context);
                    } else {
                        self.close_editor();
                    }
                }
            }

            if infobar_count > 0 {
                ui.label(egui::RichText::new("信息条").small().strong());
                let bar_w = ui.available_width().clamp(248.0, 620.0);
                let mut bar_clicked: Option<usize> = None;
                let mut bar_menu: Option<(usize, KeyMenuAction)> = None;
                let mut bar_dropped: Option<(usize, DragPayload)> = None;
                ui.horizontal_wrapped(|ui| {
                    for pos in 0..infobar_count {
                        let slot = profile.infobars.get(pos).and_then(|s| s.as_ref());
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(bar_w, 58.0),
                            egui::Sense::CLICK | egui::Sense::DRAG,
                        );
                        let interaction = key_interaction(&resp);
                        if slot.is_some() {
                            resp.dnd_set_drag_payload(DragPayload::Aux {
                                controller: "Infobar".to_owned(),
                                from: pos,
                            });
                        }
                        let selected = self
                            .selected_aux
                            .as_ref()
                            .is_some_and(|(controller, position)| controller == "Infobar" && *position == pos);
                        let bg = if interaction.drop_hover {
                            egui::Color32::from_rgb(48, 88, 142)
                        } else if selected {
                            egui::Color32::from_rgb(56, 104, 172)
                        } else {
                            egui::Color32::from_rgb(34, 36, 43)
                        };
                        ui.painter().rect_filled(rect, 8.0, bg);
                        if let Some(inst) = slot {
                            if let Some(tex) = self.key_texture(&ctx, inst) {
                                let size = tex.size_vec2();
                                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                                let draw = egui::Rect::from_center_size(rect.center(), size * scale);
                                ui.painter().image(
                                    tex.id(),
                                    draw,
                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    egui::Color32::WHITE,
                                );
                            }
                        } else {
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("信息条 {}", pos + 1),
                                egui::FontId::proportional(13.0),
                                egui::Color32::from_rgb(90, 96, 110),
                            );
                        }
                        if interaction.clicked {
                            bar_clicked = Some(pos);
                        }
                        if let Some(payload) = interaction.drop_payload {
                            bar_dropped = Some((pos, payload));
                        }
                        if let Some(inst) = slot {
                            let resp = resp.on_hover_text(format!(
                                "{}\n{}\n信息条 {} · 右键：编辑 / 复制 / 删除",
                                inst.action.name,
                                inst.action.uuid,
                                pos + 1
                            ));
                            if let Some(action) = key_context_menu(&resp, true, can_paste) {
                                bar_menu = Some((pos, action));
                            }
                        } else if let Some(action) = key_context_menu(&resp, false, can_paste) {
                            bar_menu = Some((pos, action));
                        }
                    }
                });
                if let Some((pos, payload)) = bar_dropped {
                    match payload {
                        DragPayload::LibraryAction { uuid } => {
                            self.place_action_in_controller(&uuid, "Infobar", pos);
                        }
                        DragPayload::Aux { controller, from } if controller == "Infobar" => {
                            self.move_aux_slot("Infobar", infobar_count, from, pos);
                        }
                        _ => {}
                    }
                }
                if let Some((pos, action)) = bar_menu {
                    self.handle_aux_menu("Infobar", infobar_count, pos, action);
                }
                if let Some(pos) = bar_clicked {
                    self.selected_slot = None;
                    self.selected_aux = Some(("Infobar".to_owned(), pos));
                    if let Some(profile) = self.profile.clone()
                        && let Some(inst) = profile.infobars.get(pos).and_then(|s| s.as_ref())
                    {
                        let context = inst.context.clone();
                        self.open_editor_context(&context);
                    } else {
                        self.close_editor();
                    }
                }
            }

            if touch_count > 0 {
                ui.label(egui::RichText::new("触摸点").small().strong());
                let mut tp_clicked: Option<usize> = None;
                let mut tp_double: Option<usize> = None;
                let mut tp_menu: Option<(usize, KeyMenuAction)> = None;
                let mut tp_dropped: Option<(usize, DragPayload)> = None;
                ui.horizontal_wrapped(|ui| {
                    for pos in 0..touch_count {
                        let idx = key_count + pos;
                        let slot = profile.keys.get(idx).and_then(|s| s.as_ref());
                        let (rect, resp) = ui.allocate_exact_size(
                            egui::vec2(64.0, 64.0),
                            egui::Sense::CLICK | egui::Sense::DRAG,
                        );
                        let interaction = key_interaction(&resp);
                        if slot.is_some() {
                            resp.dnd_set_drag_payload(DragPayload::Key { from: idx });
                        }
                        let selected = self.selected_slot == Some(idx);
                        let bg = if interaction.drop_hover {
                            egui::Color32::from_rgb(48, 88, 142)
                        } else if selected {
                            egui::Color32::from_rgb(56, 104, 172)
                        } else {
                            egui::Color32::from_rgb(34, 36, 43)
                        };
                        ui.painter().rect_filled(rect, 8.0, bg);
                        if let Some(inst) = slot {
                            if let Some(tex) = self.key_texture(&ctx, inst) {
                                let size = tex.size_vec2();
                                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                                let draw = egui::Rect::from_center_size(rect.center(), size * scale);
                                ui.painter().image(
                                    tex.id(),
                                    draw,
                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    egui::Color32::WHITE,
                                );
                            }
                        } else {
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                format!("触摸 {}", pos + 1),
                                egui::FontId::proportional(11.0),
                                egui::Color32::from_rgb(90, 96, 110),
                            );
                        }
                        if interaction.clicked {
                            tp_clicked = Some(idx);
                        }
                        if interaction.double_clicked {
                            tp_double = Some(idx);
                        }
                        if let Some(payload) = interaction.drop_payload {
                            tp_dropped = Some((idx, payload));
                        }
                        if let Some(inst) = slot {
                            let resp = resp.on_hover_text(format!(
                                "{}\n{}\n触摸点 {} · 右键：编辑 / 复制 / 删除",
                                inst.action.name,
                                inst.action.uuid,
                                pos + 1
                            ));
                            if let Some(action) = key_context_menu(&resp, true, can_paste) {
                                tp_menu = Some((idx, action));
                            }
                        } else if let Some(action) = key_context_menu(&resp, false, can_paste) {
                            tp_menu = Some((idx, action));
                        }
                    }
                });
                if let Some((idx, payload)) = tp_dropped {
                    self.handle_key_drop(idx, payload);
                }
                if let Some((idx, action)) = tp_menu {
                    self.handle_key_menu(idx, action);
                }
                if let Some(idx) = tp_double.or(tp_clicked) {
                    self.selected_slot = Some(idx);
                    self.selected_aux = None;
                    self.open_editor(idx);
                }
            }
        }

    }

    /// 通知 core 当前选中的 Property Inspector 上下文变化。
    fn sync_property_inspector(&mut self, next: Option<leandeck_core::shared::ActionContext>) {
        let (old, new) = self.pi_session.transition(next);
        if old.is_none() && new.is_none() {
            return;
        }
        let rt = crate::rt().clone();
        rt.block_on(async {
            leandeck_core::events::frontend::property_inspector::switch_property_inspector(old, new).await;
        });
    }

    fn close_editor(&mut self) {
        self.editor = None;
        self.sync_property_inspector(None);
    }

    /// 停掉编辑器里可能正在运行的热键录制，避免低级键盘钩子残留。
    fn cancel_hotkey_recording(&mut self) {
        if let Some(editor) = self.editor.as_mut() {
            editor.cancel_hotkey_recording();
        }
    }

    fn open_editor_context(&mut self, context: &leandeck_core::shared::ActionContext) {
        // 换编辑器（包括编辑子动作后返回组合、编辑后重开父动作）都丢掉子动作多选，
        // 避免旧下标落到别的子动作上。
        self.multi_children_selected.clear();
        self.multi_children_anchor = None;
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let Some(inst) = find_instance_in_profile(&profile, context) else {
            self.close_editor();
            return;
        };
        let plugin_dir = leandeck_core::events::frontend::plugins::plugin_dir(&inst.action.plugin);
        self.editor = Some(ActionEditor::new(inst, plugin_dir.as_ref()));
        self.sync_property_inspector(Some(context.clone()));
    }

    fn open_editor(&mut self, idx: usize) {
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let Some(context) = profile
            .keys
            .get(idx)
            .and_then(|slot| slot.as_ref())
            .map(|inst| inst.context.clone())
        else {
            self.close_editor();
            return;
        };
        self.open_editor_context(&context);
    }

    /// 官方右键菜单的「复制」是复制成一份独立动作，粘贴后两边互不影响。
    /// 这里用「复制到目标空键」实现：源键保留，目标键得到同一份动作。
    fn duplicate_slot(&mut self, idx: usize) {
        self.copy_slot(idx);
        if let Some(target) = self.first_empty_slot() {
            self.paste_to_slot(target);
        } else {
            self.note("没有空键可放副本；已放入剪贴板");
        }
    }

    /// 拖到已占用的键：交换两个动作（官方行为）。
    fn swap_key_slots(&mut self, from: usize, to: usize) {
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            return;
        };
        let Some(source) = profile.keys.get(from).and_then(|s| s.as_ref()).cloned() else {
            return;
        };
        let Some(target) = profile.keys.get(to).and_then(|s| s.as_ref()).cloned() else {
            return;
        };
        let rt = crate::rt().clone();
        // 先把目标挪到临时空位，再把源挪到目标位，最后把临时挪回源位。
        let total = self
            .devices
            .iter()
            .find(|d| d.id == device)
            .map(|d| (d.columns as usize) * (d.rows as usize))
            .unwrap_or(0);
        let Some(temp) = (0..total).find(|idx| {
            *idx != from
                && *idx != to
                && profile.keys.get(*idx).and_then(|s| s.as_ref()).is_none()
        }) else {
            self.error("没有空位可做交换，请先腾出一个空键");
            return;
        };
        let ctx = |position: usize| leandeck_core::shared::Context {
            device: device.clone(),
            profile: profile.id.clone(),
            controller: "Keypad".to_owned(),
            position: position as u8,
        };
        let moved = rt.block_on(async {
            leandeck_core::events::frontend::instances::move_instance(
                leandeck_core::shared::Context::from(&target.context),
                ctx(temp),
                false,
            )
            .await?;
            leandeck_core::events::frontend::instances::move_instance(
                leandeck_core::shared::Context::from(&source.context),
                ctx(to),
                false,
            )
            .await?;
            leandeck_core::events::frontend::instances::move_instance(
                leandeck_core::shared::Context::from(&target.context),
                ctx(from),
                false,
            )
            .await
        });
        match moved {
            Ok(Some(_)) => {
                self.reload_profile();
                self.selected_slot = Some(to);
                self.open_editor(to);
                self.note("已交换两个按键");
            }
            Ok(None) => self.error("交换失败：目标键位不可用"),
            Err(e) => self.error(format!("交换失败: {}", e.description)),
        }
    }

    fn first_empty_slot(&self) -> Option<usize> {
        let device = self
            .devices
            .iter()
            .find(|d| Some(&d.id) == self.selected_device.as_ref())?;
        let profile = self.profile.as_ref()?;
        let total = (device.columns as usize) * (device.rows as usize);
        (0..total).find(|idx| profile.keys.get(*idx).and_then(|s| s.as_ref()).is_none())
    }

    fn handle_key_drop(&mut self, idx: usize, payload: DragPayload) {
        match payload {
            DragPayload::LibraryAction { uuid } => {
                // 正在编辑多动作/切换动作时，拖进来的动作加入子动作列表，
                // 而不是替换整个键（对齐官方 ParentActionView 的拖放）。
                if let Some(editor) = &self.editor
                    && leandeck_core::multi_action::is_container(&editor.instance.action.uuid)
                {
                    let parent = editor.instance.context.clone();
                    self.apply_parent_edit(parent, ParentEditOp::Add(uuid));
                    return;
                }
                self.selected_slot = Some(idx);
                self.selected_aux = None;
                self.place_action_at(&uuid, idx);
            }
            DragPayload::Key { from } => self.move_key_slot(from, idx),
            DragPayload::Aux { .. } | DragPayload::Child { .. } => {}
        }
    }

    /// 把已有动作的键拖到另一个空键上（官方交互：移动，不是复制）。
    fn move_key_slot(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            return;
        };
        if profile.keys.get(to).and_then(|s| s.as_ref()).is_some() {
            // 官方拖到已占用键是交换两个键，而不是拒绝。
            self.swap_key_slots(from, to);
            return;
        }
        let Some(inst) = profile.keys.get(from).and_then(|s| s.as_ref()).cloned() else {
            return;
        };
        let source = leandeck_core::shared::Context::from(&inst.context);
        let destination = leandeck_core::shared::Context {
            device,
            profile: profile.id,
            controller: "Keypad".to_owned(),
            position: to as u8,
        };
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::instances::move_instance(source, destination, false).await
        }) {
            Ok(Some(_)) => {
                self.reload_profile();
                self.selected_slot = Some(to);
                self.open_editor(to);
                self.note("已移动按键动作");
            }
            Ok(None) => self.error("移动失败：目标按键已有动作"),
            Err(e) => self.error(format!("移动失败: {}", e.description)),
        }
    }

    /// 旋钮 / 信息条槽位之间移动或交换（与键格一致）。
    fn move_aux_slot(&mut self, controller: &str, total: usize, from: usize, to: usize) {
        if from == to {
            return;
        }
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            return;
        };
        let Some(source) = slot_instance(&profile, controller, from).cloned() else {
            return;
        };
        let target = slot_instance(&profile, controller, to).cloned();
        let make_ctx = |position: usize| leandeck_core::shared::Context {
            device: device.clone(),
            profile: profile.id.clone(),
            controller: controller.to_owned(),
            position: position as u8,
        };
        let rt = crate::rt().clone();
        let result = if target.is_none() {
            rt.block_on(async {
                leandeck_core::events::frontend::instances::move_instance(
                    leandeck_core::shared::Context::from(&source.context),
                    make_ctx(to),
                    false,
                )
                .await
            })
        } else {
            let Some(target) = target else { return };
            let Some(temp) = (0..total).find(|idx| {
                *idx != from
                    && *idx != to
                    && slot_instance(&profile, controller, *idx).is_none()
            }) else {
                self.error("没有空槽位可做交换，请先腾出一个位置");
                return;
            };
            rt.block_on(async {
                leandeck_core::events::frontend::instances::move_instance(
                    leandeck_core::shared::Context::from(&target.context),
                    make_ctx(temp),
                    false,
                )
                .await?;
                leandeck_core::events::frontend::instances::move_instance(
                    leandeck_core::shared::Context::from(&source.context),
                    make_ctx(to),
                    false,
                )
                .await?;
                leandeck_core::events::frontend::instances::move_instance(
                    leandeck_core::shared::Context::from(&target.context),
                    make_ctx(from),
                    false,
                )
                .await
            })
        };
        match result {
            Ok(Some(_)) => {
                self.reload_profile();
                if let Some(profile) = self.profile.clone()
                    && let Some(inst) = slot_instance(&profile, controller, to)
                {
                    let context = inst.context.clone();
                    self.selected_aux = Some((controller.to_owned(), to));
                    self.selected_slot = None;
                    self.open_editor_context(&context);
                }
                self.note("已调整槽位");
            }
            Ok(None) => self.error("移动失败：目标槽位不可用"),
            Err(e) => self.error(format!("移动失败: {}", e.description)),
        }
    }

    fn duplicate_aux_slot(&mut self, controller: &str, total: usize, position: usize) {
        let Some(profile) = self.profile.clone() else { return };
        let Some(inst) = slot_instance(&profile, controller, position).cloned() else {
            return;
        };
        self.clipboard = Some(leandeck_core::shared::Context::from(&inst.context));
        let Some(target) = (0..total).find(|idx| slot_instance(&profile, controller, *idx).is_none()) else {
            self.note("没有空槽位可放副本；已放入剪贴板");
            return;
        };
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            return;
        };
        self.paste_to_context(leandeck_core::shared::Context {
            device,
            profile: profile.id,
            controller: controller.to_owned(),
            position: target as u8,
        });
    }

    fn handle_aux_menu(&mut self, controller: &str, total: usize, position: usize, action: KeyMenuAction) {
        let Some(profile) = self.profile.clone() else { return };
        let existing = slot_instance(&profile, controller, position).cloned();
        match action {
            KeyMenuAction::Edit => {
                if let Some(inst) = existing {
                    self.selected_aux = Some((controller.to_owned(), position));
                    self.selected_slot = None;
                    self.open_editor_context(&inst.context);
                }
            }
            KeyMenuAction::Copy => {
                if let Some(inst) = existing {
                    self.clipboard = Some(leandeck_core::shared::Context::from(&inst.context));
                    self.note(format!("已复制动作「{}」", inst.action.name));
                }
            }
            KeyMenuAction::Duplicate => self.duplicate_aux_slot(controller, total, position),
            KeyMenuAction::Delete => {
                if let Some(inst) = existing {
                    self.delete_context(inst.context.clone());
                }
            }
            KeyMenuAction::Paste => {
                let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
                    return;
                };
                self.paste_to_context(leandeck_core::shared::Context {
                    device,
                    profile: profile.id,
                    controller: controller.to_owned(),
                    position: position as u8,
                });
            }
        }
    }

    fn handle_key_menu(&mut self, idx: usize, action: KeyMenuAction) {
        match action {
            KeyMenuAction::Edit => {
                if self
                    .profile
                    .as_ref()
                    .and_then(|p| p.keys.get(idx))
                    .is_some_and(|s| s.is_some())
                {
                    self.selected_slot = Some(idx);
                    self.selected_aux = None;
                    self.open_editor(idx);
                }
            }
            KeyMenuAction::Copy => self.copy_slot(idx),
            KeyMenuAction::Duplicate => self.duplicate_slot(idx),
            KeyMenuAction::Delete => self.delete_slot(idx),
            KeyMenuAction::Paste => self.paste_to_slot(idx),
        }
    }

    fn copy_slot(&mut self, idx: usize) {
        if let Some(inst) = self
            .profile
            .as_ref()
            .and_then(|p| p.keys.get(idx))
            .and_then(|s| s.as_ref())
            .cloned()
        {
            self.clipboard = Some(leandeck_core::shared::Context::from(&inst.context));
            self.selected_slot = Some(idx);
            self.selected_aux = None;
            self.note(format!("已复制按键动作「{}」", inst.action.name));
        }
    }

    /// 删除任意控制器上的动作（键 / 旋钮 / 信息条 / Multi Action 子动作）。
    fn delete_context(&mut self, context: leandeck_core::shared::ActionContext) {
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let Some(inst) = find_instance_in_profile(&profile, &context) else {
            return;
        };
        let deleted_ctx = leandeck_core::shared::Context::from(&context);
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::instances::remove_instance(context.clone()).await
        }) {
            Ok(()) => {
                let selected = if let Some((controller, position)) = &self.selected_aux {
                    controller == &context.controller && *position == context.position as usize
                } else {
                    context.controller == "Keypad" && self.selected_slot == Some(context.position as usize)
                };
                if selected {
                    self.selected_slot = None;
                    self.selected_aux = None;
                    self.close_editor();
                }
                if self.clipboard.as_ref() == Some(&deleted_ctx) {
                    self.clipboard = None;
                }
                self.reload_profile();
                self.note(format!("已删除动作「{}」", inst.action.name));
            }
            Err(e) => self.error(format!("删除失败: {}", e.description)),
        }
    }

    /// 右键「删除」/ Delete：与官方一致，直接清除该键动作并立即写回 profile。
    fn delete_slot(&mut self, idx: usize) {
        let Some(context) = self
            .profile
            .as_ref()
            .and_then(|p| p.keys.get(idx))
            .and_then(|s| s.as_ref())
            .map(|inst| inst.context.clone())
        else {
            return;
        };
        self.delete_context(context);
    }

    /// 把剪贴板里的动作复制到任意控制器的空槽位。
    fn paste_to_context(&mut self, destination: leandeck_core::shared::Context) {
        let Some(source) = self.clipboard.clone() else {
            self.note("没有可粘贴的动作");
            return;
        };
        let Some(profile) = self.profile.clone() else {
            return;
        };
        if slot_instance(&profile, &destination.controller, destination.position as usize).is_some() {
            self.error("目标位置已有动作，不能粘贴");
            return;
        }
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::instances::move_instance(source, destination.clone(), true).await
        }) {
            Ok(Some(_)) => {
                self.reload_profile();
                if destination.controller == "Keypad" {
                    self.selected_slot = Some(destination.position as usize);
                    self.selected_aux = None;
                } else {
                    self.selected_slot = None;
                    self.selected_aux = Some((destination.controller.clone(), destination.position as usize));
                }
                if let Some(profile) = self.profile.clone()
                    && let Some(inst) = slot_instance(&profile, &destination.controller, destination.position as usize)
                {
                    let context = inst.context.clone();
                    self.open_editor_context(&context);
                }
                self.note("已粘贴动作");
            }
            Ok(None) => self.error("粘贴失败：原动作已不存在或目标位置不为空"),
            Err(e) => self.error(format!("粘贴失败: {}", e.description)),
        }
    }

    /// 右键空键「粘贴」/ Ctrl+V：把复制的按键动作放到这个空键上。
    fn paste_to_slot(&mut self, idx: usize) {
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            return;
        };
        self.paste_to_context(leandeck_core::shared::Context {
            device,
            profile: profile.id,
            controller: "Keypad".to_owned(),
            position: idx as u8,
        });
    }

    fn trigger_context_press(&mut self, context: leandeck_core::shared::ActionContext) {
        let rt = crate::rt().clone();
        let ctx = leandeck_core::shared::Context::from(&context);
        match rt.block_on(async {
            leandeck_core::events::frontend::instances::trigger_virtual_press(ctx).await
        }) {
            Ok(()) => self.note(format!("已触发{}", if context.controller == "Infobar" { "（信息条无按下事件）" } else { "动作" })),
            Err(e) => self.error(format!("触发失败: {}", e.description)),
        }
    }

    /// 键格键盘操作：Delete 删除、Ctrl+C/V 复制粘贴、F2 编辑、方向键移动选择。
    fn handle_key_shortcuts(&mut self, ctx: &egui::Context) {
        if self.tab != Tab::Deck
            || ctx.wants_keyboard_input()
            || self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_recording_hotkey())
        {
            return;
        }
        if self.confirm_delete.is_some() || self.pending_replace.is_some() {
            return;
        }
        let Some(device) = self
            .devices
            .iter()
            .find(|d| Some(&d.id) == self.selected_device.as_ref())
            .cloned()
        else {
            return;
        };
        let cols = device.columns.max(1) as usize;
        let rows = device.rows.max(1) as usize;
        let key_count = cols * rows;

        let selected_ctx: Option<leandeck_core::shared::Context> = if let Some((controller, position)) = self.selected_aux.clone() {
            self.selected_device.clone().zip(self.profile.as_ref().map(|p| p.id.clone())).map(|(device, profile)| {
                leandeck_core::shared::Context {
                    device,
                    profile,
                    controller,
                    position: position as u8,
                }
            })
        } else {
            self.selected_slot.and_then(|idx| {
                self.profile
                    .as_ref()?
                    .keys
                    .get(idx)?
                    .as_ref()
                    .map(|inst| leandeck_core::shared::Context::from(&inst.context))
            })
        };

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::C))
            && let Some(selected) = &selected_ctx
            && let Some(profile) = self.profile.clone()
            && let Some(inst) = slot_instance(&profile, &selected.controller, selected.position as usize)
        {
            self.clipboard = Some(leandeck_core::shared::Context::from(&inst.context));
            self.note(format!("已复制动作「{}」", inst.action.name));
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::V))
            && let Some(target) = selected_ctx.clone()
        {
            self.paste_to_context(target);
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Delete)) {
            // 多动作面板里选中了子动作时，Delete 只删所选子动作，不删整个键。
            if self.delete_selected_children() {
                return;
            }
            if let Some(selected) = selected_ctx.clone() {
                let context = self
                    .profile
                    .as_ref()
                    .and_then(|profile| slot_instance(profile, &selected.controller, selected.position as usize))
                    .map(|inst| inst.context.clone());
                if let Some(context) = context {
                    self.delete_context(context);
                }
            }
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F2))
            && let Some(selected) = selected_ctx.clone()
        {
            if let Some(profile) = self.profile.clone()
                && let Some(inst) = slot_instance(&profile, &selected.controller, selected.position as usize)
            {
                let context = inst.context.clone();
                self.open_editor_context(&context);
            }
        }

        let step = if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)) {
            Some((0i32, -1i32))
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)) {
            Some((0, 1))
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
            Some((-1, 0))
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
            Some((1, 0))
        } else {
            None
        };
        if let Some((dr, dc)) = step {
            let current = self.selected_slot.unwrap_or(0).min(key_count.saturating_sub(1));
            let row = (current / cols) as i32;
            let col = (current % cols) as i32;
            let next_row = (row + dr).clamp(0, rows as i32 - 1) as usize;
            let next_col = (col + dc).clamp(0, cols as i32 - 1) as usize;
            let idx = (next_row * cols + next_col).min(key_count.saturating_sub(1));
            self.selected_slot = Some(idx);
            self.selected_aux = None;
            self.open_editor(idx);
        }
    }

    /// 导出当前 profile 为单档 `.streamDeckProfile`（官方单档导出）。
    fn export_current_profile(&mut self) {
        let Some(profile) = self.profile.clone() else {
            self.error("当前没有可导出的 Profile");
            return;
        };
        // 导出前先落盘，避免导出的是旧的 stale 快照。
        let rt = crate::rt().clone();
        if let Some(device) = self.selected_device.clone() {
            let _ = rt.block_on(async {
                leandeck_core::store::profiles::save_profile_now(
                    &device,
                    &mut leandeck_core::store::profiles::acquire_locks_mut().await,
                )
                .await
            });
        }
        let safe_name: String = profile
            .id
            .chars()
            .map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let Some(path) = leandeck_core::ui_sink::ui().pick_save_file(
            "导出 Profile",
            &format!("{safe_name}.streamDeckProfile"),
            "Stream Deck Profile (*.streamDeckProfile)\0*.streamDeckProfile\0所有文件 (*.*)\0*.*\0",
        ) else {
            return;
        };
        match leandeck_core::profile_archive::export_profile_archive(&profile, &path) {
            Ok(()) => self.note(format!("已导出 {}", path.display())),
            Err(error) => self.error(format!("导出失败: {error}")),
        }
    }

    /// 从单档 `.streamDeckProfile` 导入 profile（官方单档导入）。
    fn import_profile(&mut self) {
        let Some(device) = self.selected_device.clone() else {
            self.error("先选中一个设备");
            return;
        };
        let Some(path) = leandeck_core::ui_sink::ui().pick_file_filtered(
            "导入 Profile",
            "Stream Deck Profile (*.streamDeckProfile)\0*.streamDeckProfile\0所有文件 (*.*)\0*.*\0",
        ) else {
            return;
        };
        let imported = match leandeck_core::profile_archive::import_profile_archive(&path) {
            Ok(profile) => profile,
            Err(error) => {
                self.error(format!("导入失败: {error}"));
                return;
            }
        };
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::profiles::import_profile(device.clone(), imported).await
        }) {
            Ok(name) => {
                self.reload_profiles();
                self.switch_to_profile(device, name.clone());
                self.note(format!("已导入 {name}"));
            }
            Err(error) => self.error(format!("导入失败: {}", error.description)),
        }
    }

    /// 应用联动 profile（官方 Smart Profile）编辑窗口。
    ///
    /// 数据形状与官方 `applications.json` 一致：`{ 应用名: { 设备 id: profile 名 } }`。
    /// 应用名来自 core 的 `applications` 事件，也允许手动输入（尚未切到前台的程序）。
    fn smart_profiles_window(&mut self, ctx: &egui::Context) {
        let devices = self.devices.clone();
        let profiles = self.profiles.clone();
        let mut open = self.smart_profiles_open;
        let mut save = false;
        let mut remove: Option<String> = None;
        let mut new_app = String::new();

        egui::Window::new("应用联动 Profile")
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(
                        "应用切到前台时自动切换到指定页；留空表示不联动。软件需要先切到前台一次才会出现在下拉里。",
                    )
                    .small()
                    .weak(),
                );
                ui.add_space(6.0);

                let mut applications: Vec<String> = self
                    .smart_profiles
                    .keys()
                    .cloned()
                    .chain(self.observed_applications.iter().cloned())
                    .collect();
                applications.sort();
                applications.dedup();

                if applications.is_empty() {
                    ui.label(egui::RichText::new("还没有观察到任何应用。先切到目标软件再回来。").weak());
                }

                egui::ScrollArea::vertical()
                    .id_salt("smart_profiles_scroll")
                    .max_height(360.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for app in &applications {
                            egui::Frame::group(ui.style()).show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(app).strong());
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if self.smart_profiles.contains_key(app)
                                                && ui.small_button("移除").clicked()
                                            {
                                                remove = Some(app.clone());
                                            }
                                        },
                                    );
                                });
                                let mut mapping = self.smart_profiles.get(app).cloned().unwrap_or_default();
                                let mut changed = false;
                                for device in &devices {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(&device.name).small());
                                        let current = mapping.get(&device.id).cloned().unwrap_or_default();
                                        let mut selected = current.clone();
                                        egui::ComboBox::from_id_salt(("smart", app, &device.id))
                                            .selected_text(if current.is_empty() {
                                                "（不联动）".to_owned()
                                            } else {
                                                current.clone()
                                            })
                                            .width(220.0)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(&mut selected, String::new(), "（不联动）");
                                                for profile in &profiles {
                                                    ui.selectable_value(
                                                        &mut selected,
                                                        profile.clone(),
                                                        profile,
                                                    );
                                                }
                                            });
                                        if selected != current {
                                            if selected.is_empty() {
                                                mapping.remove(&device.id);
                                            } else {
                                                mapping.insert(device.id.clone(), selected);
                                            }
                                            changed = true;
                                        }
                                    });
                                }
                                if changed {
                                    if mapping.is_empty() {
                                        self.smart_profiles.remove(app);
                                    } else {
                                        self.smart_profiles.insert(app.clone(), mapping);
                                    }
                                }
                            });
                        }
                    });

                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("添加应用");
                    ui.add(
                        egui::TextEdit::singleline(&mut new_app)
                            .desired_width(220.0)
                            .hint_text("进程名，例如 Spotify.exe"),
                    );
                    if ui.button("添加").clicked() && !new_app.trim().is_empty() {
                        self.smart_profiles
                            .entry(new_app.trim().to_owned())
                            .or_default();
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        save = true;
                    }
                    if ui.button("关闭").clicked() {
                        self.smart_profiles_open = false;
                    }
                    ui.label(
                        egui::RichText::new("保存后立即生效。")
                            .small()
                            .weak(),
                    );
                });
            });

        if let Some(app) = remove {
            self.smart_profiles.remove(&app);
        }
        if save {
            let rt = crate::rt().clone();
            let value = self.smart_profiles.clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::set_application_profiles(value).await
            }) {
                Ok(()) => self.note("应用联动已保存"),
                Err(e) => self.error(format!("保存应用联动失败: {}", e.description)),
            }
        }
        if !open {
            self.smart_profiles_open = false;
        }
    }

    /// 多动作面板里选中了子动作时删除所选；返回 true 表示这次 Delete 已被消费。
    fn delete_selected_children(&mut self) -> bool {
        let Some(editor) = self.editor.as_ref() else {
            return false;
        };
        if !leandeck_core::multi_action::is_container(&editor.instance.action.uuid)
            || self.multi_children_selected.is_empty()
        {
            return false;
        }
        let parent = editor.instance.context.clone();
        if self.multi_children_parent.as_ref() != Some(&parent) {
            return false;
        }
        let contexts: Vec<leandeck_core::shared::ActionContext> = editor
            .instance
            .children
            .iter()
            .flatten()
            .enumerate()
            .filter(|(index, _)| self.multi_children_selected.contains(index))
            .map(|(_, child)| child.context.clone())
            .collect();
        if contexts.is_empty() {
            return false;
        }
        self.apply_parent_edit(parent, ParentEditOp::RemoveMany(contexts));
        true
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui) {
        let Some(editor) = self.editor.as_ref() else {
            // 没有选中可编辑的动作时，底部详情面板直接收起。
            return;
        };

        // 编辑的是组合里的子动作（context.index != 0）：给一条回到父组合的入口。
        let parent_context = parent_context_of(&editor.instance.context);
        if let Some(parent_context) = parent_context {
            let mut back = false;
            ui.horizontal(|ui| {
                back = ui
                    .small_button("← 返回组合")
                    .on_hover_text("回到包含这个子动作的多动作 / 切换动作面板")
                    .clicked();
            });
            if back {
                self.open_editor_context(&parent_context);
            }
        }

        let Some(editor) = self.editor.as_mut() else {
            return;
        };

        // Multi Action 家族：显示子动作列表，而不是 JSON 表单。
        if leandeck_core::multi_action::is_container(&editor.instance.action.uuid) {
            let parent = editor.instance.clone();
            let kind = leandeck_core::multi_action::container_kind(&parent.action.uuid);
            ui.horizontal(|ui| {
                ui.heading(&parent.action.name);
                match kind {
                    Some(leandeck_core::multi_action::ContainerKind::LegacyToggle) => {
                        ui.label(
                            egui::RichText::new(format!(
                                "第 {} / {} 个（旧版兼容）",
                                parent.current_state as usize + 1,
                                parent.children.as_ref().map_or(0, Vec::len)
                            ))
                            .small()
                            .weak(),
                        );
                    }
                    Some(leandeck_core::multi_action::ContainerKind::Switch) => {
                        ui.label(
                            egui::RichText::new(if parent.current_state % 2 == 0 {
                                "下次执行：主序列"
                            } else {
                                "下次执行：副序列"
                            })
                            .small()
                            .weak(),
                        );
                    }
                    _ => {}
                }
            });
            let hint = match kind {
                Some(leandeck_core::multi_action::ContainerKind::Switch) => {
                    "Multi Action Switch：每次按下交替执行主序列与副序列；子动作不推进自身状态，用「输出状态」指定。"
                }
                Some(leandeck_core::multi_action::ContainerKind::Random) => {
                    "Random Action：每次按下随机执行一个子动作。子动作不推进自身状态，用「输出状态」指定。"
                }
                Some(leandeck_core::multi_action::ContainerKind::LegacyToggle) => {
                    "旧版单动作切换：每次按下切换到下一个动作。官方没有此独立动作，仅用于打开旧配置。"
                }
                _ => "Multi Action：按下时按顺序执行全部子动作；子动作不推进自身状态，用「输出状态」指定。",
            };
            ui.label(egui::RichText::new(hint).small().weak());
            ui.separator();
            self.multi_action_panel(ui, &parent);
            return;
        }

        let extra_footer = action_footer_reserve(ui);
        let outcome = editor.ui_with_bottom_reserve(ui, extra_footer);
        let context = editor.instance.context.clone();
        let settings = editor.instance.settings.clone();
        let has_pi = !editor.instance.action.property_inspector.is_empty();

        match outcome {
            EditorOutcome::Apply => {
                let rt = crate::rt().clone();
                let states = editor.instance.states.clone();
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::set_instance_settings(
                        context.clone(),
                        settings,
                    )
                    .await
                }) {
                    Ok(()) => {
                        if let Err(e) = rt.block_on(async {
                            leandeck_core::events::frontend::instances::set_instance_states(
                                context.clone(),
                                states,
                            )
                            .await
                        }) {
                            self.error(format!("保存标题/背景失败: {}", e.description));
                            return;
                        }
                        self.note("设置已保存");
                        self.refresh_profile_snapshot();
                    }
                    Err(e) => self.error(format!("保存失败: {}", e.description)),
                }
            }
            EditorOutcome::Discard => self.note("已放弃改动"),
            EditorOutcome::None => {}
        }

        ui.add_space(4.0);
        ui.separator();

        let ctx = context.clone();
        let mut do_remove = false;
        let mut do_test = false;
        let mut do_pi = false;
        ui.horizontal(|ui| {
            if ui.button("测试按下").clicked() {
                do_test = true;
            }
            if ui.button("删除此键").clicked() {
                do_remove = true;
            }
            if has_pi && ui.button("打开插件面板").clicked() {
                do_pi = true;
            }
        });

        if do_test {
            self.trigger_context_press(ctx.clone());
        }

        if do_remove {
            self.delete_context(ctx.clone());
        }

        if do_pi {
            let rt = crate::rt().clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::property_inspector::open_property_inspector(ctx.clone()).await
            }) {
                Ok(()) => self.note("已在浏览器打开插件面板；关闭标签页会通知插件面板已隐藏"),
                Err(e) => self.error(format!("打开插件面板失败: {}", e.description)),
            }
        }
    }

    /// Multi Action 家族的子动作列表（顺序 / 双序列切换 / 随机 / 旧版兼容）。
    fn multi_action_panel(&mut self, ui: &mut egui::Ui, parent: &ActionInstance) {
        let parent_context = parent.context.clone();
        let kind = leandeck_core::multi_action::container_kind(&parent.action.uuid);
        let is_switch = kind == Some(leandeck_core::multi_action::ContainerKind::Switch);
        let is_legacy = kind == Some(leandeck_core::multi_action::ContainerKind::LegacyToggle);
        let children = parent.children.clone().unwrap_or_default();
        let mut op: Option<ParentEditOp> = None;

        // 换了一个父动作就丢掉多选状态（下标只对当前父动作有效）。
        if self.multi_children_parent.as_ref() != Some(&parent_context) {
            self.multi_children_parent = Some(parent_context.clone());
            self.multi_children_selected.clear();
            self.multi_children_anchor = None;
        }
        // 列表变短时丢掉越界下标（例如 core 侧已经删掉了子动作）。
        let child_count = children.len();
        self.multi_children_selected.retain(|index| *index < child_count);

        let mut edit_child: Option<leandeck_core::shared::ActionContext> = None;
        let mut delete_selected = false;
        let mut clear_selection = false;

        if self.multi_children_selected.is_empty() {
            ui.label(
                egui::RichText::new("拖动行可调整顺序；Ctrl+点击 多选子动作，Shift+点击 连选。")
                    .small()
                    .weak(),
            );
        } else {
            let selected_count = self.multi_children_selected.len();
            ui.horizontal(|ui| {
                if ui
                    .small_button(format!("删除所选 ({selected_count})"))
                    .on_hover_text("删除所有选中的子动作（也可以按 Delete）")
                    .clicked()
                {
                    delete_selected = true;
                }
                if ui.small_button("清除选择").clicked() {
                    clear_selection = true;
                }
            });
        }

        let list_height = (ui.available_height() - multi_action_bottom_reserve(ui)).max(60.0);
        egui::ScrollArea::vertical()
            .id_salt("multi_action_children")
            .auto_shrink([false, false])
            .max_height(list_height)
            .show(ui, |ui| {
                if children.is_empty() {
                    ui.label(
                        egui::RichText::new("还没有子动作。把右侧动作拖到这里，或用下方下拉框添加。")
                            .small()
                            .weak(),
                    );
                }
                for (index, child) in children.iter().enumerate() {
                    let selected = self.multi_children_selected.contains(&index);
                    let row_resp = child_row_scope(ui, index, selected, |ui| {
                        ui.horizontal(|ui| {
                            let prefix = if is_switch {
                                if child.sequence == 0 { "主" } else { "副" }
                            } else {
                                ""
                            };
                            ui.label(
                                egui::RichText::new(format!("{prefix}{}.", index + 1))
                                    .monospace()
                                    .weak(),
                            );
                            ui.label(egui::RichText::new(&child.action.name).strong());
                            ui.label(
                                egui::RichText::new(&child.action.uuid)
                                    .small()
                                    .weak(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("删除").clicked() {
                                        op = Some(ParentEditOp::Remove(child.context.clone()));
                                    }
                                    if ui
                                        .small_button("编辑")
                                        .on_hover_text("打开这个子动作自己的设置")
                                        .clicked()
                                    {
                                        edit_child = Some(child.context.clone());
                                    }
                                    if index + 1 < children.len()
                                        && ui.small_button("↓").on_hover_text("下移").clicked()
                                    {
                                        op = Some(ParentEditOp::Move {
                                            from: index,
                                            to: index + 1,
                                        });
                                    }
                                    if index > 0 && ui.small_button("↑").on_hover_text("上移").clicked()
                                    {
                                        op = Some(ParentEditOp::Move {
                                            from: index,
                                            to: index - 1,
                                        });
                                    }
                                },
                            );
                        });

                        if child.action.uuid == leandeck_core::shared::DELAY_ACTION_UUID {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("等待").small().weak());
                                let mut ms = child
                                    .settings
                                    .get("delay")
                                    .or_else(|| child.settings.get("Delay"))
                                    .and_then(|value| value.as_u64())
                                    .unwrap_or(1000);
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut ms)
                                            .range(0..=600_000)
                                            .speed(10.0)
                                            .suffix(" ms"),
                                    )
                                    .on_hover_text("Delay 子动作的等待时长，官方字段为小写 delay")
                                    .changed()
                                {
                                    op = Some(ParentEditOp::SetDelayChild {
                                        context: child.context.clone(),
                                        ms,
                                    });
                                }
                            });
                        } else if child.states.len() > 1 {
                            let current = child.override_state.unwrap_or(0).min(1);
                            let mut selected = current;
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("输出状态").small().weak());
                                egui::ComboBox::from_id_salt(("ma_override", index))
                                    .selected_text(format!("状态 {}", current + 1))
                                    .show_ui(ui, |ui| {
                                        for state in 0..=(child.states.len().min(2) as u16 - 1) {
                                            let label = if child.states[state as usize].name.is_empty() {
                                                format!("状态 {}", state + 1)
                                            } else {
                                                format!("状态 {}（{}）", state + 1, child.states[state as usize].name)
                                            };
                                            ui.selectable_value(&mut selected, state, label);
                                        }
                                    });
                                if selected != current {
                                    op = Some(ParentEditOp::SetOverride {
                                        context: child.context.clone(),
                                        state: selected,
                                    });
                                }
                                ui.label(
                                    egui::RichText::new("不翻转子动作持久状态")
                                        .small()
                                        .weak(),
                                );
                            });
                        }

                        if !is_legacy {
                            let mut delay = child_delay_display(parent, index);
                            let mut changed = false;
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("按下保持").small().weak());
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut delay.press_ms)
                                            .range(1..=600_000)
                                            .speed(5.0)
                                            .suffix(" ms"),
                                    )
                                    .on_hover_text("Virtual Key Press：虚拟按下到松开的等待，官方默认 100ms")
                                    .changed();
                                ui.label(egui::RichText::new("下一动作前").small().weak());
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut delay.next_ms)
                                            .range(1..=600_000)
                                            .speed(5.0)
                                            .suffix(" ms"),
                                    )
                                    .on_hover_text("Next Action：该动作结束到下一个动作开始的间隔，官方默认 100ms")
                                    .changed();
                            });
                            if changed {
                                op = Some(ParentEditOp::SetDelays { index, delay });
                            }
                        }
                    });

                    // 整行：拖动源 + 放置目标（拖动重排 / 动作库动作落到这一行 = 追加）。
                    if let Some(next) = child_row_dnd(ui, &row_resp, index) {
                        op = Some(next);
                    }

                    // 点击选择：普通点击单选、Ctrl+点击切换、Shift+点击连选。
                    if row_resp.clicked() {
                        let (ctrl, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
                        update_child_selection(
                            &mut self.multi_children_selected,
                            &mut self.multi_children_anchor,
                            index,
                            ctrl,
                            shift,
                        );
                    }
                }
            });

        // 添加子动作：从动作库拖入，或从下拉里选。
        ui.add_space(6.0);
        ui.separator();
        ui.label(egui::RichText::new("添加子动作").strong());
        let (drop_rect, drop_resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 44.0),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let hover = matches!(
            drop_resp.dnd_hover_payload::<DragPayload>().as_deref(),
            Some(DragPayload::LibraryAction { .. })
        );
        ui.painter().rect_filled(
            drop_rect,
            6.0,
            if hover {
                egui::Color32::from_rgb(48, 88, 142)
            } else {
                egui::Color32::from_rgb(30, 32, 38)
            },
        );
        ui.painter().text(
            drop_rect.center(),
            egui::Align2::CENTER_CENTER,
            "把动作拖到这里",
            egui::FontId::proportional(13.0),
            egui::Color32::from_rgb(140, 146, 158),
        );
        if let Some(payload) = drop_resp.dnd_release_payload::<DragPayload>() {
            if let DragPayload::LibraryAction { uuid } = &*payload {
                op = Some(ParentEditOp::Add(uuid.clone()));
            }
        }

        let candidates: Vec<(String, String, String)> = self
            .categories
            .iter()
            .flat_map(|(cat, category)| {
                category.actions.iter().filter_map(move |action| {
                    if !action.visible_in_action_list {
                        return None;
                    }
                    // 官方硬限制：Multi Action 家族不能嵌套。
                    if leandeck_core::multi_action::is_container(&action.uuid) {
                        return None;
                    }
                    if action.uuid != leandeck_core::shared::DELAY_ACTION_UUID
                        && !action.supported_in_multi_actions
                    {
                        return None;
                    }
                    Some((cat.clone(), action.name.clone(), action.uuid.clone()))
                })
            })
            .collect();

        egui::ComboBox::from_id_salt("multi_action_add")
            .selected_text("选择动作…")
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                let mut current = String::new();
                for (cat, name, uuid) in &candidates {
                    if *cat != current {
                        if !current.is_empty() {
                            ui.separator();
                        }
                        ui.label(egui::RichText::new(cat).small().strong());
                        current = cat.clone();
                    }
                    if ui.selectable_label(false, name).clicked() {
                        op = Some(ParentEditOp::Add(uuid.clone()));
                    }
                }
            });

        if clear_selection {
            self.multi_children_selected.clear();
            self.multi_children_anchor = None;
        }

        if let Some(context) = edit_child {
            self.open_editor_context(&context);
            return;
        }

        if delete_selected {
            let contexts: Vec<leandeck_core::shared::ActionContext> = self
                .multi_children_selected
                .iter()
                .filter_map(|index| children.get(*index))
                .map(|child| child.context.clone())
                .collect();
            if contexts.is_empty() {
                self.multi_children_selected.clear();
            } else {
                op = Some(ParentEditOp::RemoveMany(contexts));
            }
        }

        if let Some(op) = op {
            self.apply_parent_edit(parent_context, op);
        }

        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("测试按下").clicked() {
                let ctx = leandeck_core::shared::Context::from(&parent.context);
                let rt = crate::rt().clone();
                let _ = rt.block_on(async {
                    leandeck_core::events::frontend::instances::trigger_virtual_press(ctx).await
                });
                self.note("已触发组合动作");
            }
            if ui.button("删除此键").clicked() {
                self.delete_context(parent.context.clone());
            }
        });
    }

    fn apply_parent_edit(&mut self, parent: leandeck_core::shared::ActionContext, op: ParentEditOp) {
        let rt = crate::rt().clone();
        match op {
            ParentEditOp::Add(uuid) => {
                let Some(action) = self
                    .categories
                    .iter()
                    .flat_map(|(_, c)| c.actions.iter())
                    .find(|a| a.uuid == uuid)
                    .cloned()
                else {
                    return;
                };
                let context = leandeck_core::shared::Context::from(&parent);
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::create_instance(
                        leandeck_core::ui_sink::ui(),
                        action,
                        context,
                    )
                    .await
                }) {
                    Ok(Some(_)) => {
                        self.reload_profile();
                        self.open_parent_editor(parent);
                        self.note("已添加子动作");
                    }
                    Ok(None) => self.error("这个动作不能加入当前组合"),
                    Err(e) => self.error(format!("添加失败: {}", e.description)),
                }
            }
            ParentEditOp::Remove(context) => {
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::remove_instance(context).await
                }) {
                    Ok(()) => {
                        self.reload_profile();
                        self.open_parent_editor(parent);
                        self.note("已删除子动作");
                    }
                    Err(e) => self.error(format!("删除失败: {}", e.description)),
                }
            }
            ParentEditOp::RemoveMany(contexts) => {
                if contexts.is_empty() {
                    return;
                }
                let total = contexts.len();
                // 每个 context 唯一，逐个删；core 每次删除都会重编号剩下的子动作，
                // 所以这里必须按 context 删，不能按下标。
                let mut failure = None;
                for context in contexts {
                    if let Err(e) = rt.block_on(async {
                        leandeck_core::events::frontend::instances::remove_instance(context).await
                    }) {
                        failure = Some(e);
                        break;
                    }
                }
                match failure {
                    Some(e) => self.error(format!("删除所选失败: {}", e.description)),
                    None => {
                        self.multi_children_selected.clear();
                        self.multi_children_anchor = None;
                        self.reload_profile();
                        self.open_parent_editor(parent);
                        self.note(format!("已删除 {total} 个子动作"));
                    }
                }
            }
            ParentEditOp::Move { from, to } => {
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::move_child(
                        parent.clone(),
                        from,
                        to,
                    )
                    .await
                }) {
                    Ok(_) => {
                        self.reload_profile();
                        self.open_parent_editor(parent);
                        self.note("已调整顺序");
                    }
                    Err(e) => self.error(format!("调整顺序失败: {}", e.description)),
                }
            }
            ParentEditOp::SetDelays { index, delay } => {
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::set_child_delays(
                        parent.clone(),
                        index,
                        delay,
                    )
                    .await
                }) {
                    Ok(_) => {
                        self.refresh_profile_snapshot();
                        self.open_parent_editor(parent);
                    }
                    Err(e) => self.error(format!("保存等待时间失败: {}", e.description)),
                }
            }
            ParentEditOp::SetOverride { context, state } => {
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::set_child_override_state(
                        context,
                        Some(state),
                    )
                    .await
                }) {
                    Ok(()) => {
                        self.reload_profile();
                        self.open_parent_editor(parent);
                    }
                    Err(e) => self.error(format!("保存输出状态失败: {}", e.description)),
                }
            }
            ParentEditOp::SetDelayChild { context, ms } => {
                match rt.block_on(async {
                    leandeck_core::events::frontend::instances::set_instance_settings(
                        context,
                        serde_json::json!({ "delay": ms }),
                    )
                    .await
                }) {
                    Ok(()) => {
                        self.reload_profile();
                        self.open_parent_editor(parent);
                    }
                    Err(e) => self.error(format!("保存 Delay 失败: {}", e.description)),
                }
            }
        }
    }

    fn open_parent_editor(&mut self, context: leandeck_core::shared::ActionContext) {
        self.open_editor_context(&context);
    }

    fn actions_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);

        if self.categories.is_empty() {
            ui.label(egui::RichText::new("还没有安装任何插件。").weak());
            return;
        }

        let filter = self.action_filter.trim().to_lowercase();

        // 先拍平数据，避免闭包里借用 self
        let mut rows: Vec<(String, String, String)> = Vec::new(); // (category, name, uuid)
        for (cat, category) in &self.categories {
            for action in &category.actions {
                if !action.visible_in_action_list {
                    continue;
                }
                if !filter.is_empty()
                    && !action.name.to_lowercase().contains(&filter)
                    && !action.uuid.to_lowercase().contains(&filter)
                {
                    continue;
                }
                rows.push((cat.clone(), action.name.clone(), action.uuid.clone()));
            }
        }

        let target_slot = self.selected_slot;
        let target_aux = self.selected_aux.clone();
        let mut place: Option<String> = None;
        let mut hint_no_slot = false;

        ui.label(
            egui::RichText::new("拖到键格 / 旋钮 / 信息条上，或先选中一个槽位再点击。")
                .small()
                .weak(),
        );

        egui::ScrollArea::vertical()
            .id_salt("action_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut current_cat = String::new();
                for (cat, name, uuid) in &rows {
                    if *cat != current_cat {
                        if !current_cat.is_empty() {
                            ui.add_space(8.0);
                        }
                        ui.label(egui::RichText::new(cat).strong().size(13.0));
                        ui.add_space(2.0);
                        current_cat = cat.clone();
                    }

                    let resp = action_row(ui, name, uuid);
                    if resp.clicked() {
                        if target_slot.is_some() || target_aux.is_some() {
                            place = Some(uuid.clone());
                        } else {
                            hint_no_slot = true;
                        }
                    }
                }
                if rows.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("没有匹配的动作").weak());
                }
            });

        if let Some(uuid) = place {
            if let Some((controller, position)) = target_aux {
                self.place_action_in_controller(&uuid, &controller, position);
            } else {
                self.place_action(&uuid);
            }
        }
        if hint_no_slot {
            self.note("先在设备页点选键、旋钮或信息条，再选动作");
        }
    }

    fn place_action(&mut self, uuid: &str) {
        if let Some((controller, position)) = self.selected_aux.clone() {
            self.place_action_in_controller(uuid, &controller, position);
            return;
        }
        let Some(idx) = self.selected_slot else {
            self.error("先在设备页选一个键或旋钮");
            return;
        };
        self.place_action_at(uuid, idx);
    }

    fn place_action_at(&mut self, uuid: &str, idx: usize) {
        self.place_action_in_controller(uuid, "Keypad", idx);
    }

    fn place_action_in_controller(&mut self, uuid: &str, controller: &str, position: usize) {
        if leandeck_core::builtin_actions::is_multi_action_only(uuid) {
            self.error("Delay 只能添加为 Multi Action / Multi Action Switch / Random Action 的子动作");
            return;
        }
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            self.error("先在设备页选一个槽位");
            return;
        };
        let Some(action) = self
            .categories
            .iter()
            .flat_map(|(_, c)| c.actions.iter())
            .find(|a| a.uuid == uuid)
            .cloned()
        else {
            return;
        };
        if let Some(existing) = slot_instance(&profile, controller, position) {
            self.pending_replace = Some(PendingReplace {
                controller: controller.to_owned(),
                slot: position,
                uuid: uuid.to_owned(),
                new_name: action.name.clone(),
                old_name: existing.action.name.clone(),
            });
            self.note(format!(
                "{} {} 已有动作「{}」，请确认替换",
                controller_label(controller),
                position + 1,
                existing.action.name
            ));
            return;
        }
        self.commit_place_action_in(device, profile, action, controller, position, false);
    }

    fn confirm_replace(&mut self, pending: PendingReplace) {
        self.pending_replace = None;
        let (Some(device), Some(profile)) = (self.selected_device.clone(), self.profile.clone()) else {
            self.error("当前页已不可用");
            return;
        };
        let Some(action) = self
            .categories
            .iter()
            .flat_map(|(_, c)| c.actions.iter())
            .find(|a| a.uuid == pending.uuid)
            .cloned()
        else {
            return;
        };

        let rt = crate::rt().clone();
        if let Some(existing) = slot_instance(&profile, &pending.controller, pending.slot).cloned() {
            let ctx = existing.context.clone();
            if let Err(e) = rt.block_on(async {
                leandeck_core::events::frontend::instances::remove_instance(ctx).await
            }) {
                self.error(format!("移除旧动作失败: {}", e.description));
                return;
            }
        }

        self.commit_place_action_in(
            device,
            profile,
            action,
            &pending.controller,
            pending.slot,
            true,
        );
    }

    fn commit_place_action_in(
        &mut self,
        device: String,
        profile: Profile,
        action: leandeck_core::shared::Action,
        controller: &str,
        position: usize,
        replaced: bool,
    ) {
        let context = leandeck_core::shared::Context {
            device,
            profile: profile.id,
            controller: controller.to_owned(),
            position: position as u8,
        };

        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::instances::create_instance(
                leandeck_core::ui_sink::ui(),
                action,
                context,
            )
            .await
        }) {
            Ok(Some(inst)) => {
                self.reload_profile();
                if controller == "Keypad" {
                    self.selected_slot = Some(position);
                    self.selected_aux = None;
                } else {
                    self.selected_slot = None;
                    self.selected_aux = Some((controller.to_owned(), position));
                }
                self.open_editor_context(&inst.context);
                self.note(if replaced { "已替换动作" } else { "已放置动作" });
            }
            Ok(None) => self.error(format!(
                "无法放置动作：这个动作不支持{}，或不能放进当前容器",
                controller_label(controller)
            )),
            Err(e) => self.error(format!("放置失败: {}", e.description)),
        }
    }

    fn plugins_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!("已安装 {} 个", self.plugins.len()))
                .small()
                .weak(),
        );
        ui.add_space(4.0);

        let mut reload: Option<String> = None;
        let mut remove: Option<String> = None;
        let mut settings: Option<String> = None;

        egui::ScrollArea::vertical()
            .id_salt("plugin_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for p in &self.plugins {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(&p.name).strong());
                                    if p.builtin {
                                        ui.label(egui::RichText::new("内置").small().weak());
                                    }
                                    if p.registered {
                                        ui.label(
                                            egui::RichText::new("运行中")
                                                .small()
                                                .color(egui::Color32::from_rgb(130, 190, 130)),
                                        );
                                    } else {
                                        ui.label(egui::RichText::new("未连接").small().weak());
                                    }
                                });
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} · v{} · {}",
                                        p.author, p.version, p.id
                                    ))
                                    .small()
                                    .weak(),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("重载").clicked() {
                                        reload = Some(p.id.clone());
                                    }
                                    if p.has_settings_interface && ui.small_button("设置").clicked() {
                                        settings = Some(p.id.clone());
                                    }
                                    if !p.builtin && ui.small_button("卸载").clicked() {
                                        remove = Some(p.id.clone());
                                    }
                                },
                            );
                        });
                    });
                }
            });

        if let Some(id) = reload {
            let rt = crate::rt().clone();
            rt.block_on(async {
                leandeck_core::events::frontend::plugins::reload_plugin(
                    leandeck_core::ui_sink::ui(),
                    id.clone(),
                )
                .await
            });
            self.note(format!("已重载 {id}"));
            self.reload_all();
        }

        if let Some(id) = settings {
            let rt = crate::rt().clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::plugins::show_settings_interface(id.clone()).await
            }) {
                Ok(()) => self.note(format!("{id} 的设置界面需要在插件内打开")),
                Err(e) => self.error(format!("打开设置失败: {}", e.description)),
            }
        }

        if let Some(id) = remove {
            let rt = crate::rt().clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::plugins::remove_plugin(
                    leandeck_core::ui_sink::ui(),
                    id.clone(),
                )
                .await
            }) {
                Ok(()) => {
                    self.note(format!("已卸载 {id}"));
                    self.reload_all();
                }
                Err(e) => self.error(format!("卸载失败: {}", e.description)),
            }
        }

        ui.add_space(6.0);
        ui.separator();
        ui.label(egui::RichText::new("安装插件").strong());
        let mut install_from_file = false;
        ui.horizontal(|ui| {
            if ui.button("从 Elgato 导入").clicked() {
                self.import_elgato();
            }
            if ui.button("从文件安装…").clicked() {
                install_from_file = true;
            }
            if ui.button("打开插件目录").clicked() {
                let dir = self.config.join("plugins");
                std::fs::create_dir_all(&dir).ok();
                let _ = open::that_detached(dir);
            }
        });
        if install_from_file
            && let Some(path) = leandeck_core::ui().pick_file("选择 Stream Deck 插件压缩包 (.streamDeckPlugin)")
        {
            let rt = crate::rt().clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::plugins::install_plugin(
                    leandeck_core::ui_sink::ui(),
                    None,
                    Some(path.to_string_lossy().into_owned()),
                    None,
                )
                .await
            }) {
                Ok(()) => {
                    self.note("插件已安装");
                    self.reload_all();
                }
                Err(e) => self.error(format!("安装失败: {}", e.description)),
            }
        }
        ui.label(
            egui::RichText::new("从 Elgato 导入会复制 .sdPlugin；也可以直接选择官方 .streamDeckPlugin 压缩包安装")
                .small()
                .weak(),
        );
    }

    fn import_elgato(&mut self) {
        let rt = crate::rt().clone();
        match rt.block_on(async {
            leandeck_core::events::frontend::plugins::import_from_elgato().await
        }) {
            Ok(list) if list.is_empty() => {
                self.note("没有新的插件需要导入");
            }
            Ok(list) => {
                self.note(format!("已导入 {} 个插件，正在重载…", list.len()));
                // 只启动刚导入的插件，别把已在跑的再 spawn 一遍。
                let plugin_dir = leandeck_core::ui().config_dir().join("plugins");
                rt.block_on(async {
                    leandeck_core::plugin::start_plugins_in(&plugin_dir).await;
                });
                std::thread::sleep(std::time::Duration::from_millis(1200));
                self.reload_all();
            }
            Err(e) => self.error(format!("导入失败: {}", e.description)),
        }
    }

    /// 从 Elgato 官方软件迁移全部配置（profile + 按键 + 图片）。
    fn migrate_elgato(&mut self) {
        let Some(device) = self
            .devices
            .iter()
            .find(|d| Some(&d.id) == self.selected_device.as_ref())
            .cloned()
        else {
            self.error("先选中一个设备");
            return;
        };

        let profiles = leandeck_core::migrate::list_elgato_profiles();
        if profiles.is_empty() {
            self.error("没有找到 Elgato 的配置");
            return;
        }

        // 先把 Elgato 的插件全部导入，否则迁移出来的键会因为「插件目录不存在」
        // 被 core 清掉。这一步在迁移 profile 之前做。
        let rt = crate::rt().clone();
        let imported = rt
            .block_on(async { leandeck_core::events::frontend::plugins::import_from_elgato().await })
            .unwrap_or_default();
        if !imported.is_empty() {
            // 只启动这次新导入的插件。全部重来会让已经在跑的那几个再 spawn
            // 一份，第二个实例抢同一个 WebSocket 端口，注册信息互相覆盖，
            // 表现就是「切页后部分键不刷新」。
            let rt = crate::rt().clone();
            let plugin_dir = leandeck_core::ui().config_dir().join("plugins");
            rt.block_on(async { leandeck_core::plugin::start_plugins_in(&plugin_dir).await });
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }

        let mut total_keys = 0usize;
        let mut total_images = 0usize;
        let mut created = Vec::new();
        let mut current: Option<String> = None;
        let mut page_groups: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        let mut warnings: Vec<String> = Vec::new();

        for (_name, path) in &profiles {
            match leandeck_core::migrate::migrate_profile(
                path,
                &device.id,
                device.columns,
                device.rows,
            ) {
                Ok(report) => {
                    total_keys += report.keys_migrated;
                    total_images += report.images_copied;
                    created.extend(report.profiles);
                    for page in &report.pages {
                        page_groups.insert(page.clone(), report.pages.clone());
                    }
                    if let Some(c) = report.current_profile {
                        current = Some(c);
                    }
                    warnings.extend(report.warnings);
                }
                Err(e) => warnings.push(format!("{}: {e}", path.display())),
            }
        }

        // 写入页分组，再切到迁移后的当前页
        let rt_pages = crate::rt().clone();
        let _ = rt_pages.block_on(async {
            leandeck_core::store::profiles::DEVICE_STORES
                .write()
                .await
                .set_page_groups(&device.id, page_groups)
        });

        if let Some(target) = current.clone() {
            let rt = crate::rt().clone();
            let _ = rt.block_on(async {
                leandeck_core::events::frontend::profiles::set_selected_profile(
                    device.id.clone(),
                    target,
                )
                .await
            });
        }

        // 迁移完立刻把新 profile 渲染到设备
        if let Some(dev) = self.selected_device.clone() {
            let rt2 = crate::rt().clone();
            rt2.block_on(async { leandeck_core::renderer::render_profile(&dev).await }).ok();
        }

        self.reload_profiles();
        self.reload_profile();

        let msg = format!(
            "迁移完成：{} 个 profile、{} 个按键、{} 张图",
            created.len(),
            total_keys,
            total_images
        );
        if warnings.is_empty() {
            self.note(msg);
        } else {
            self.note(format!("{msg}（{} 条提示）", warnings.len()));
            for w in warnings.iter().take(5) {
                log::warn!("迁移: {w}");
            }
        }
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("← 返回").clicked() {
                self.tab = Tab::Deck;
            }
            ui.heading("设置");
        });
        ui.add_space(4.0);

        let mut s = self.settings.clone();
        let mut changed = false;

        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([16.0, 10.0])
                    .show(ui, |ui| {
                        ui.label("亮度");
                        let mut b = s.brightness;
                        if ui.add(egui::Slider::new(&mut b, 0..=100)).changed() {
                            s.brightness = b;
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("旋转");
                        let mut r = s.rotation;
                        let mut rot_changed = false;
                        egui::ComboBox::from_id_salt("rot")
                            .selected_text(format!("{r}°"))
                            .show_ui(ui, |ui| {
                                for opt in [0u16, 90, 180, 270] {
                                    rot_changed |= ui
                                        .selectable_value(&mut r, opt, format!("{opt}°"))
                                        .changed();
                                }
                            });
                        if rot_changed {
                            s.rotation = r;
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("睡眠超时（分钟）");
                        let mut m = s.sleep_timeout_minutes;
                        if ui.add(egui::DragValue::new(&mut m).range(0..=600)).changed() {
                            s.sleep_timeout_minutes = m;
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("锁屏时睡眠");
                        if ui.checkbox(&mut s.sleep_when_computer_locked, "").changed() {
                            changed = true;
                        }
                        ui.end_row();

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

                        ui.label("显示背景");
                        if ui.checkbox(&mut s.background, "").changed() {
                            changed = true;
                        }
                        ui.end_row();

                        ui.label("开发者模式");
                        if ui.checkbox(&mut s.developer, "").changed() {
                            changed = true;
                        }
                        ui.end_row();
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("配置备份").strong());
                ui.label(
                    egui::RichText::new(
                        "备份会打包 profile、按键、插件设置和图标。恢复后 LeanDeck 会自动重启。",
                    )
                    .small()
                    .weak(),
                );
                ui.horizontal(|ui| {
                    if ui.button("备份配置…").clicked() {
                        let rt = crate::rt().clone();
                        match rt.block_on(async {
                            leandeck_core::events::frontend::settings::backup_config_directory(
                                leandeck_core::ui_sink::ui(),
                            )
                            .await
                        }) {
                            Ok(true) => self.note("配置已备份"),
                            Ok(false) => {}
                            Err(e) => self.error(format!("备份失败: {}", e.description)),
                        }
                    }
                    if ui.button("恢复配置…").clicked() {
                        self.confirm_restore = true;
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("从 Elgato 官方软件迁移").strong());
                ui.label(
                    egui::RichText::new(
                        "把官方软件里的全部 profile、按键、图标搬过来。已存在的同名 profile 会被覆盖。",
                    )
                    .small()
                    .weak(),
                );
                if ui.button("迁移全部配置").clicked() {
                    self.migrate_elgato();
                }

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("应用联动 Profile（Smart Profile）").strong());
                ui.label(
                    egui::RichText::new(
                        "应用切到前台时自动打开指定页。软件需要先切到前台一次才会出现在列表里。",
                    )
                    .small()
                    .weak(),
                );
                ui.horizontal(|ui| {
                    if ui.button("编辑应用联动…").clicked() {
                        let rt = crate::rt().clone();
                        self.smart_profiles = rt.block_on(async {
                            leandeck_core::events::frontend::get_application_profiles().await
                        });
                        self.smart_profiles_open = true;
                    }
                    if ui.small_button("打开配置文件").clicked() {
                        let _ = open::that_detached(self.config.join("applications.json"));
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("目录").strong());
                ui.horizontal_wrapped(|ui| {
                    ui.label("配置：");
                    ui.monospace(self.config.display().to_string());
                    if ui.small_button("打开").clicked() {
                        let _ = open::that_detached(&self.config);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("日志：");
                    ui.monospace(self.logs.display().to_string());
                    if ui.small_button("打开").clicked() {
                        let _ = open::that_detached(&self.logs);
                    }
                });

                ui.add_space(8.0);
                ui.separator();
                ui.label(egui::RichText::new("关于").strong());
                ui.label(format!(
                    "LeanDeck v{} · {} · 无 webview",
                    leandeck_core::built_info::PKG_VERSION,
                    leandeck_core::built_info::TARGET
                ));
            });

        if changed {
            let rt = crate::rt().clone();
            match rt.block_on(async {
                leandeck_core::events::frontend::settings::set_settings(
                    leandeck_core::ui_sink::ui(),
                    s.clone(),
                )
                .await
            }) {
                Ok(()) => {
                    self.settings = s;
                    self.note("设置已保存");
                }
                Err(e) => self.error(format!("保存失败: {}", e.description)),
            }
        }
    }
}

impl eframe::App for LeanDeckApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let focused = ctx.input(|i| i.focused);
        self.visible.store(focused, Ordering::Relaxed);

        // 热键录制只在键面页、无对话框、窗口聚焦时允许。只要有一个条件不满足，
        // 立即卸掉低级键盘钩子——否则它会继续拦截用户在其他窗口的键盘输入。
        let hotkey_recording_allowed = focused
            && self.tab == Tab::Deck
            && self.confirm_delete.is_none()
            && self.pending_replace.is_none()
            && !self.confirm_restore
            && !self.smart_profiles_open;
        if !hotkey_recording_allowed {
            self.cancel_hotkey_recording();
        }

        self.drain_events();

        // 首次运行拿到窗口句柄，装托盘图标。
        // eframe 只在第一帧之后才能给出有效的 window_handle。
        if self.hwnd.is_none() {
            if let Some(hwnd) = crate::tray::hwnd_from(frame) {
                self.hwnd = Some(hwnd);
                self.tray_ok = crate::tray::install(hwnd);
                if !self.tray_ok {
                    // 托盘装不上就不能拦关闭，否则用户关一次窗口程序就再也
                    // 打不开了（进程还在，但没有入口）。
                    log::warn!("托盘注册失败，关闭窗口将直接退出");
                }
            }
        }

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
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            // 窗口此时可能还藏着。隐藏窗口收不到 `WM_PAINT`，没有自发帧，
            // 而 `Close` 要到下一帧才变成 `close_requested()`。不补这一帧，
            // 进程就停在「等下一帧」上，永远退不掉。
            if let Some(hwnd) = self.hwnd {
                crate::tray::kick_frame(hwnd);
            }
        }

        // 键格快捷键与官方保持一致：Delete / Ctrl+C / Ctrl+V / F2 / 方向键。
        self.handle_key_shortcuts(ctx);

        // 顶栏：设备 / 页下拉，搜索、设置、菜单。没有左侧栏，对齐官方布局。
        egui::TopBottomPanel::top("topbar").show(ctx, |ui| self.top_bar(ui));

        if self.tab == Tab::Deck {
            // 右侧动作库 / 插件栏独立占一整列，高度不受左侧按键设置面板影响。
            egui::SidePanel::right("right_panel")
                .resizable(true)
                .default_width(300.0)
                .min_width(240.0)
                .max_width(420.0)
                .show(ctx, |ui| self.right_panel(ui));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);
            match self.tab {
                Tab::Deck => {
                    // 按键设置面板只嵌在左侧设备区内部（`show_inside`），高度按左侧
                    // 区域自己的可用高度计算；右侧栏已先声明，保持整列高度不受影响。
                    self.key_details_panel(ui);
                    // 面板展开后键格区会变矮；滚动区保证小窗口或带旋钮/触摸点的设备
                    // 仍能滚到分页栏和辅助槽位，不把控件裁掉。
                    egui::ScrollArea::vertical()
                        .id_salt("deck_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.devices_page(ui));
                }
                Tab::Settings => self.settings_page(ui),
            }
        });

        // 删除页面确认框。右键页号或菜单「删除当前页…」都走这里，避免误删。
        if let Some(page) = self.confirm_delete.clone() {
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("删除页面")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!("确定删除页面「{page}」？"));
                    ui.label(
                        egui::RichText::new("页面上的按键配置和图片会一起删除，不可恢复。")
                            .small()
                            .weak(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("删除").clicked() {
                            confirm = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
            if confirm {
                if let Some(device) = self.selected_device.clone() {
                    self.delete_page(device, page);
                } else {
                    self.confirm_delete = None;
                }
            } else if cancel {
                self.confirm_delete = None;
            }
        }

        // 恢复配置确认框：会替换整个配置目录并重启，必须二次确认。
        if self.confirm_restore {
            let mut do_restore = false;
            let mut cancel = false;
            egui::Window::new("恢复配置")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("恢复配置会替换当前全部 profile、按键和插件设置。");
                    ui.label(
                        egui::RichText::new("当前配置会被覆盖。LeanDeck 完成后自动重启。")
                            .small()
                            .weak(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("选择备份并恢复…").clicked() {
                            do_restore = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
            if do_restore {
                self.confirm_restore = false;
                let rt = crate::rt().clone();
                match rt.block_on(async {
                    leandeck_core::events::frontend::settings::restore_config_directory(
                        leandeck_core::ui_sink::ui(),
                    )
                    .await
                }) {
                    Ok(()) => {
                        crate::sink::relaunch();
                        self.note("配置已恢复，正在重启")
                    }
                    Err(e) => self.error(format!("恢复失败: {}", e.description)),
                }
            } else if cancel {
                self.confirm_restore = false;
            }
        }

        // 拖放/点击到已有动作的键：确认后再替换，避免误删原动作。
        if self.smart_profiles_open {
            self.smart_profiles_window(ctx);
        }

        if let Some(pending) = self.pending_replace.clone() {
            let mut do_replace = false;
            let mut cancel = false;
            egui::Window::new("替换按键动作")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label(format!(
                        "{} {} 已有动作「{}」。",
                        controller_label(&pending.controller),
                        pending.slot + 1,
                        pending.old_name
                    ));
                    ui.label(format!("用「{}」替换它？", pending.new_name));
                    ui.label(
                        egui::RichText::new("原动作的设置会一起删除，不可恢复。")
                            .small()
                            .weak(),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("替换").clicked() {
                            do_replace = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel = true;
                        }
                    });
                });
            if do_replace {
                self.confirm_replace(pending);
            } else if cancel {
                self.pending_replace = None;
            }
        }

        // 设备页可见且窗口聚焦时，1 秒刷一次键面快照（内存克隆，无 I/O）。
        if self.tab == Tab::Deck && focused {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }

        // 没检测到设备时每 2 秒重试一次。
        //
        // core 的设备轮询是独立的 tokio 任务，UI 启动时它可能还没跑完第一轮，
        // 那样 UI 会一直停在「没有检测到设备」——即使设备随后连上了。
        if self.devices.is_empty() {
            self.reload_devices();
            if !self.devices.is_empty() {
                self.reload_profiles();
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }

        // 关窗口 = 收进托盘。
        //
        // 只有托盘真的装上了才拦：否则窗口藏起来后没有图标能把它叫回来，
        // 用户会以为程序挂了（进程还在后台跑）。
        //
        // `quitting` 时必须放行：退出走的也是这条 `close_requested` 通路，
        // 拦下来就把自己锁死了。
        if self.tray_ok && !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
            // 收进托盘前先停掉热键录制，隐藏窗口后不会再画编辑面板。
            self.cancel_hotkey_recording();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            // 藏起来之后不会再画键面：把纹理和渲染缓存一并放掉，再让下一帧
            // 处理纹理删除，随后修剪工作集。
            self.textures.clear();
            leandeck_core::key_render::clear_render_cache();
            ctx.request_repaint();
            // 等系统把隐藏动画走完，再把本进程和插件子进程的工作集还给系统
            // （私有提交不变，驻留物理页大降）。
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_secs(2));
                trim_working_sets();
            });
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // 退出时不能留下低级键盘钩子。
        self.cancel_hotkey_recording();
        // 退出前把插件推来的标题/图片落盘。
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let _ = rt.block_on(leandeck_core::store::profiles::flush_stale_profiles());
        } else {
            let _ = crate::rt().block_on(leandeck_core::store::profiles::flush_stale_profiles());
        }
        // 图标必须在窗口销毁前摘掉，否则托盘区会留下一个点不动的死图标
        // （它指向的 HWND 已经没了），直到用户把鼠标划过去才消失。
        if let Some(hwnd) = self.hwnd {
            crate::tray::remove(hwnd);
        }
    }
}

/// 把本进程和插件子进程的工作集尽量还给系统。
#[cfg(windows)]
fn trim_working_sets() {
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: 当前进程伪句柄，(-1, -1) 即文档规定的「尽量修剪」。
    unsafe {
        SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
    leandeck_core::plugin::trim_child_working_sets();
}

#[cfg(not(windows))]
fn trim_working_sets() {}

/// 装中文字体（egui 自带字体没有 CJK）。
///
/// ## 为什么用 mmap
///
/// 微软雅黑 `.ttc` 有 19 MB。若用 `std::fs::read` 读进来，这 19 MB 会变成
/// **私有内存**，加上 fontdue 建的字形索引，实测多占 38 MB。
///
/// 改用只读内存映射后，字体页由系统按需调入、可被回收，进程私有内存几乎
/// 不增加（映射部分算在 shared/file-backed 里）。字形索引仍然要建，但只
/// 覆盖实际用到的字符集。
fn install_fonts(ctx: &egui::Context) {
    // 实验开关：LEANDECK_NO_CJK=1 跳过中文字体，用于归因内存
    if std::env::var_os("LEANDECK_NO_CJK").is_some() {
        log::warn!("已跳过中文字体（实验模式）");
        return;
    }

    let candidates = ["msyh.ttc", "simhei.ttf", "simsun.ttc", "Deng.ttf"];
    let Some(map) = candidates.iter().find_map(|name| {
        let path = PathBuf::from(std::env::var_os("WINDIR")?)
            .join("Fonts")
            .join(name);
        let file = std::fs::File::open(path).ok()?;
        // SAFETY: 字体文件在系统字体目录，运行期不会被改写。
        unsafe { memmap2::Mmap::map(&file).ok() }
    }) else {
        log::warn!("未找到中文字体，界面中文可能显示为方块");
        return;
    };

    let bytes: &'static [u8] = {
        // 把 Mmap 句柄泄漏成 'static，切片直接指向映射页，
        // 不发生任何字节复制。
        let leaked: &'static memmap2::Mmap = Box::leak(Box::new(map));
        &leaked[..]
    };

    let mut fonts = egui::FontDefinitions::default();
    // 只保留图标字体兜底（⚙ ★ ☰ 之类），去掉自带的 Ubuntu/Hack/NotoEmoji：
    // 文本一律走微软雅黑，少解析三套字体、少占几 MB 字形缓存。
    fonts.font_data.retain(|name, _| name == "emoji-icon-font");
    fonts.font_data.insert(
        "cjk".to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        let list = fonts.families.entry(family).or_default();
        list.retain(|name| name == "emoji-icon-font");
        list.insert(0, "cjk".to_owned());
    }
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event as EguiEvent, PointerButton, Pos2, RawInput, Rect, Vec2};

    fn press(pos: Pos2, pressed: bool) -> EguiEvent {
        EguiEvent::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn occupied_key_menu_offers_edit_copy_and_delete() {
        assert_eq!(
            key_menu_entries(true, false),
            vec![
                KeyMenuEntry::Edit,
                KeyMenuEntry::Copy,
                KeyMenuEntry::Duplicate,
                KeyMenuEntry::Separator,
                KeyMenuEntry::Delete,
            ]
        );
    }

    #[test]
    fn empty_key_menu_only_offers_paste_and_respects_clipboard() {
        assert_eq!(
            key_menu_entries(false, false),
            vec![KeyMenuEntry::Paste { enabled: false }]
        );
        assert_eq!(
            key_menu_entries(false, true),
            vec![KeyMenuEntry::Paste { enabled: true }]
        );
    }

    #[test]
    fn slot_lookup_covers_keys_encoders_and_infobars() {
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "id": "P",
            "keys": [null, null],
            "sliders": [],
            "infobars": []
        }))
        .unwrap();
        assert!(slot_instance(&profile, "Keypad", 0).is_none());
        assert_eq!(controller_label("Encoder"), "旋钮");
        assert_eq!(controller_label("Infobar"), "信息条");
        assert_eq!(controller_label("Keypad"), "键位");
    }

    /// `update_state` 的就地更新必须落到正确的槽位和子动作上。
    #[test]
    fn apply_instance_update_targets_the_right_slot() {
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "id": "P",
            "keys": [
                { "action": { "Name": "A", "UUID": "test.a", "States": [{}] },
                  "context": "d.P.Keypad.0.0", "states": [{}], "current_state": 0,
                  "settings": {}, "children": [
                      { "action": { "Name": "child", "UUID": "test.child", "States": [{}] },
                        "context": "d.P.Keypad.0.1", "states": [{}], "current_state": 0,
                        "settings": {} }
                  ] }
            ],
            "sliders": [],
            "infobars": []
        }))
        .unwrap();
        assert_eq!(slot_instance(&profile, "Keypad", 0).unwrap().action.name, "A");
        // 子动作 context 能定位到 index=1，父动作是 index=0。
        assert_eq!(slot_of(&profile.keys[0].as_ref().unwrap().context), Some(("Keypad", 0, 0)));
        let child_context = profile.keys[0]
            .as_ref()
            .unwrap()
            .children
            .as_ref()
            .unwrap()[0]
            .context
            .clone();
        assert_eq!(slot_of(&child_context), Some(("Keypad", 0, 1)));
    }

    #[test]
    fn dragging_action_row_onto_a_key_reports_that_key_and_uuid() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 360.0));
        let mut action_rect = Rect::NOTHING;
        let mut key_rects = [Rect::NOTHING; 2];
        let mut dropped: Option<(usize, String)> = None;

        fn run_frame(
            ctx: &egui::Context,
            screen: Rect,
            events: Vec<EguiEvent>,
            action_rect: &mut Rect,
            key_rects: &mut [Rect; 2],
            dropped: &mut Option<(usize, String)>,
        ) {
            let raw = RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::Area::new(egui::Id::new("test_actions"))
                    .fixed_pos(Pos2::new(20.0, 20.0))
                    .show(ctx, |ui| {
                        ui.set_width(200.0);
                        egui::ScrollArea::vertical()
                            .id_salt("test_action_scroll")
                            .show(ui, |ui| {
                                let resp = action_row(ui, "Open Application", "com.elgato.streamdeck.system.openapp");
                                *action_rect = resp.rect;
                            });
                    });
                egui::Area::new(egui::Id::new("test_keys"))
                    .fixed_pos(Pos2::new(320.0, 20.0))
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            for (idx, rect) in key_rects.iter_mut().enumerate() {
                                let (r, resp) = ui.allocate_exact_size(Vec2::new(80.0, 80.0), egui::Sense::click());
                                *rect = r;
                                let interaction = key_interaction(&resp);
                                if let Some(DragPayload::LibraryAction { uuid }) = interaction.drop_payload {
                                    *dropped = Some((idx, uuid));
                                }
                            }
                        });
                    });
            });
        }

        // 两个预热帧让 Area 记录到稳定尺寸，再按真实位置开始拖拽。
        run_frame(&ctx, screen, vec![], &mut action_rect, &mut key_rects, &mut dropped);
        run_frame(&ctx, screen, vec![], &mut action_rect, &mut key_rects, &mut dropped);
        assert!(action_rect.is_positive(), "应记录动作行区域");
        assert!(key_rects.iter().all(|r| r.is_positive()), "应记录键格区域");

        let start = action_rect.center();
        let end = key_rects[1].center();
        run_frame(&ctx, screen, vec![EguiEvent::PointerMoved(start), press(start, true)], &mut action_rect, &mut key_rects, &mut dropped);
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            run_frame(&ctx, screen, vec![EguiEvent::PointerMoved(start + (end - start) * t)], &mut action_rect, &mut key_rects, &mut dropped);
        }
        run_frame(&ctx, screen, vec![press(end, false)], &mut action_rect, &mut key_rects, &mut dropped);

        assert_eq!(
            dropped,
            Some((1, "com.elgato.streamdeck.system.openapp".to_owned())),
            "松手时应把动作 uuid 投递到鼠标所在的键位"
        );
    }

    #[test]
    fn child_selection_click_ctrl_and_shift() {
        use std::collections::BTreeSet;
        let mut selected = BTreeSet::new();
        let mut anchor = None;

        // 普通点击：只选这一行。
        update_child_selection(&mut selected, &mut anchor, 2, false, false);
        assert_eq!(selected, BTreeSet::from([2]));
        assert_eq!(anchor, Some(2));

        // Ctrl+点击：切换。
        update_child_selection(&mut selected, &mut anchor, 0, true, false);
        assert_eq!(selected, BTreeSet::from([0, 2]));
        update_child_selection(&mut selected, &mut anchor, 2, true, false);
        assert_eq!(selected, BTreeSet::from([0]));
        // Ctrl 点击也会移动锚点，Shift 从最近一次点击处连选。
        assert_eq!(anchor, Some(2));

        // Shift+点击：从锚点连选（含两端）。
        update_child_selection(&mut selected, &mut anchor, 3, false, true);
        assert_eq!(selected, BTreeSet::from([2, 3]));

        // 反向连选也成立（锚点不随 Shift 点击移动）。
        update_child_selection(&mut selected, &mut anchor, 0, false, true);
        assert_eq!(selected, BTreeSet::from([0, 1, 2]));
        assert_eq!(anchor, Some(2));

        // 没有锚点时 Shift 只选当前行。
        let mut selected = BTreeSet::new();
        let mut anchor = None;
        update_child_selection(&mut selected, &mut anchor, 1, false, true);
        assert_eq!(selected, BTreeSet::from([1]));
    }

    #[test]
    fn child_drop_reorder_ignores_same_row() {
        assert_eq!(child_drop_reorder(0, 1), Some((0, 1)));
        assert_eq!(child_drop_reorder(3, 1), Some((3, 1)));
        assert_eq!(child_drop_reorder(2, 2), None);
    }

    #[test]
    fn parent_context_is_only_defined_for_children() {
        let mut context = leandeck_core::shared::ActionContext {
            device: "D".to_owned(),
            profile: "P".to_owned(),
            controller: "Keypad".to_owned(),
            position: 3,
            index: 0,
        };
        assert!(parent_context_of(&context).is_none(), "顶层动作没有父组合");

        context.index = 2;
        let parent = parent_context_of(&context).expect("子动作应能定位到父组合");
        assert_eq!(parent.index, 0);
        assert_eq!(parent.position, 3);
        assert_eq!(parent.controller, "Keypad");
        assert_eq!(parent.profile, "P");
    }

    /// 拖子动作行到另一行上：应产生 Move { from, to }，而不是删除或添加。
    #[test]
    fn dragging_child_row_onto_another_row_reorders() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 360.0));
        let mut row_rects = [Rect::NOTHING; 2];
        let mut ops: Vec<ParentEditOp> = Vec::new();

        fn run_frame(
            ctx: &egui::Context,
            screen: Rect,
            events: Vec<EguiEvent>,
            row_rects: &mut [Rect; 2],
            ops: &mut Vec<ParentEditOp>,
        ) {
            let raw = RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::Area::new(egui::Id::new("test_children"))
                    .fixed_pos(Pos2::new(20.0, 20.0))
                    .show(ctx, |ui| {
                        ui.set_width(220.0);
                        for index in 0..2 {
                            let resp = child_row_scope(ui, index, false, |ui| {
                                ui.label(format!("子动作 {}", index + 1));
                            });
                            row_rects[index] = resp.rect;
                            if let Some(op) = child_row_dnd(ui, &resp, index) {
                                ops.push(op);
                            }
                        }
                    });
            });
        }

        run_frame(&ctx, screen, vec![], &mut row_rects, &mut ops);
        run_frame(&ctx, screen, vec![], &mut row_rects, &mut ops);
        assert!(
            row_rects.iter().all(|r| r.is_positive()),
            "应记录子动作行区域"
        );

        let start = row_rects[0].center();
        let end = row_rects[1].center();
        run_frame(
            &ctx,
            screen,
            vec![EguiEvent::PointerMoved(start), press(start, true)],
            &mut row_rects,
            &mut ops,
        );
        for step in 1..=8 {
            let t = step as f32 / 8.0;
            run_frame(
                &ctx,
                screen,
                vec![EguiEvent::PointerMoved(start + (end - start) * t)],
                &mut row_rects,
                &mut ops,
            );
        }
        run_frame(
            &ctx,
            screen,
            vec![press(end, false)],
            &mut row_rects,
            &mut ops,
        );

        assert_eq!(ops.len(), 1, "松手时应只产生一次重排操作");
        match &ops[0] {
            ParentEditOp::Move { from, to } => {
                assert_eq!((*from, *to), (0, 1), "第 1 行拖到第 2 行上");
            }
            _ => panic!("拖到别的行上应产生 Move"),
        }
    }

    #[test]
    fn key_details_panel_layout_is_taller_but_reserves_grid_space() {
        // 高度只按左侧设备区自己的可用高度算，与右侧栏无关。
        let regular = key_details_panel_layout(false, 640.0);
        assert_eq!(regular.default_height, 300.0);
        assert_eq!(regular.max_height, 480.0);
        assert_eq!(regular.min_height, 150.0);
        assert!(
            regular.max_height - regular.default_height >= 120.0,
            "默认窗口下也应有空间继续拖高设置面板"
        );

        let container = key_details_panel_layout(true, 1080.0);
        assert_eq!(container.default_height, 360.0);
        assert_eq!(container.max_height, 720.0);
        assert!(container.max_height > container.default_height);

        let short = key_details_panel_layout(false, 520.0);
        assert_eq!(short.max_height, 360.0);
        assert!(short.default_height <= short.max_height);
        assert!(short.min_height <= short.default_height);

        let tiny = key_details_panel_layout(false, 480.0);
        assert_eq!(tiny.max_height, 320.0);
        assert!(tiny.default_height <= tiny.max_height);
    }

    /// 设置面板只嵌在左侧设备区内部：宽度不越过右侧栏，右侧栏保持整列高度。
    #[test]
    fn key_details_panel_stays_inside_left_device_area() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0));
        let layout = key_details_panel_layout(false, screen.height());
        let mut top = Rect::NOTHING;
        let mut bottom = Rect::NOTHING;
        let mut side = Rect::NOTHING;
        let mut central = Rect::NOTHING;
        let mut grid = Rect::NOTHING;

        for _ in 0..2 {
            let raw = RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                top = egui::TopBottomPanel::top("test_topbar")
                    .show(ctx, |ui| {
                        ui.label("top");
                    })
                    .response
                    .rect;
                // 和 update() 相同顺序：右侧栏先声明并独占一整列，
                // 按键设置面板在左侧 CentralPanel 内部用 `show_inside` 展开。
                side = egui::SidePanel::right("test_right_panel")
                    .resizable(true)
                    .default_width(300.0)
                    .min_width(240.0)
                    .max_width(420.0)
                    .show(ctx, |ui| {
                        ui.label("actions / plugins");
                    })
                    .response
                    .rect;
                central = egui::CentralPanel::default()
                    .show(ctx, |ui| {
                        bottom = show_key_details_panel(ui, layout, |ui| {
                            ui.label("key details");
                        })
                        .response
                        .rect;
                        grid = ui.available_rect_before_wrap();
                    })
                    .response
                    .rect;
            });
        }

        assert!(bottom.is_positive(), "设置面板应可见");
        assert!(central.is_positive() && side.is_positive(), "键格区与右侧栏应可见");
        assert!(top.bottom() <= side.top() + 0.5, "右侧栏应位于顶栏下方");
        assert!(bottom.left() >= central.left() - 0.5, "设置面板左沿不应越过左侧设备区");
        assert!(
            bottom.right() <= side.left() + 0.5,
            "设置面板应只占左侧设备区，右沿不得越过右侧栏：panel={bottom:?} side={side:?}"
        );
        assert!(bottom.width() <= central.width() + 0.5, "设置面板宽度不应超过左侧设备区");
        assert!(bottom.height() >= layout.default_height - 1.0, "面板默认高度应达到设定值");
        assert!(grid.bottom() <= bottom.top() + 0.5, "键格应位于设置面板上方");
        assert!(
            side.bottom() >= screen.bottom() - 1.0,
            "右侧栏应保持整列高度，不被左侧设置面板压缩：side={side:?}"
        );
        assert!(
            side.bottom() > bottom.top() + 1.0,
            "右侧栏与设置面板互不影响，两者可以垂直重叠"
        );
    }

    #[test]
    fn action_editor_footer_fits_inside_default_bottom_dock() {
        let instance: ActionInstance = serde_json::from_value(serde_json::json!({
            "action": { "Name": "Raw Action", "UUID": "test.raw", "States": [{}] },
            "context": "d.p.Keypad.0.0",
            "states": [{}],
            "current_state": 0,
            "settings": {}
        }))
        .unwrap();
        let mut editor = ActionEditor::new(instance, None);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0));
        let layout = key_details_panel_layout(false, screen.height());
        let mut viewport_bottom = 0.0;
        let mut content_bottom = 0.0;
        let mut panel_rect = Rect::NOTHING;

        for _ in 0..3 {
            let raw = RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::TopBottomPanel::top("test_topbar").show(ctx, |ui| {
                    ui.label("top");
                });
                egui::SidePanel::right("test_right_panel")
                    .resizable(true)
                    .default_width(300.0)
                    .min_width(240.0)
                    .max_width(420.0)
                    .show(ctx, |ui| {
                        ui.label("actions / plugins");
                    });
                egui::CentralPanel::default().show(ctx, |ui| {
                    let resp = show_key_details_panel(ui, layout, |ui| {
                        viewport_bottom = ui.max_rect().bottom();
                        let reserve = action_footer_reserve(ui);
                        let _ = editor.ui_with_bottom_reserve(ui, reserve);
                        ui.add_space(4.0);
                        ui.separator();
                        ui.horizontal(|ui| {
                            let _ = ui.button("测试按下");
                            let _ = ui.button("删除此键");
                            let _ = ui.button("打开插件面板");
                        });
                        content_bottom = ui.min_rect().bottom();
                    });
                    panel_rect = resp.response.rect;
                });
            });
        }

        assert!(panel_rect.is_positive(), "底部设置面板应可见");
        assert!(viewport_bottom > 0.0);
        assert!(
            content_bottom <= viewport_bottom + 0.5,
            "编辑器底部按钮行超出面板可见区：content_bottom={content_bottom}, viewport_bottom={viewport_bottom}"
        );
    }
}
