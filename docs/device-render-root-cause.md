# 设备不出图：根因分析

## 症状

LeanDeck 能识别 Stream Deck XL（`VID_0FD9&PID_008F`，序列号 `A00NA44333P0PM`），
独占 HID 句柄，profile 数据完整（157 键、68 张图），但**设备屏幕上什么都不显示**。

## 证据链

### 1. 设备是好的，被正确打开

```
Status       : OK
Class        : HIDClass
InstanceId   : USB\VID_0FD9&PID_008F\A00NA44333P0PM
```

只有 `leandeck.exe` 持有句柄，没有 Elgato 进程抢。

### 2. profile 数据完整

`%APPDATA%\opendeck\profiles\sd-A00NA44333P0PM\Default Profile.json`
里 22 个键有内容，`%APPDATA%\opendeck\images\...` 里 68 张图都在。

### 3. 但 `states[].image` 是空的

```json
{ "image": "images/sd-A00NA44333P0PM/Default Profile/HR0M90....png" }
```

早期迁移写的是相对路径，`rewrite_image_paths` 没匹配上（实际写成了
`images/...` 而非绝对路径），于是 `image` 被清空。

### 4. 即使修好路径，设备仍然不会出图

这是**真正的根因**，与路径无关。

`core/src/device.rs::update_image` 假定传入的 `image` 一定是
`data:image/png;base64,...`：

```rust
let data = image.split_once(',').unwrap().1;   // 传文件路径会 panic
let bytes = base64::...::decode(data)?;
```

也就是说 **core 只会写 base64 图，不会读文件**。迁移出来的文件路径根本走不到。

### 5. 更根本：没有任何代码在「渲染并推送」

上游 OpenDeck 的架构是：

```
Svelte DeviceView
  └─ renderImage()          ← canvas 合成：背景色 + 图片(缩放) + 标题文字 + ok/alert 图标
       └─ canvas.toDataURL("image/jpeg")
            └─ invoke("update_image", { context, image })   ← 推给后端
                 └─ device.set_button_image()
```

**设备上显示的是 UI 合成后的图，不是原始图片。**

证据（上游 issue #518 原文）：

> the device image is rendered from the UI

我把 Svelte 换成 egui 后，egui 只在自己的窗口里画，**从不把图推给设备**。
`rerender_images` 在 core 里只剩一行 `emit`，那是给已经不存在的 Tauri 前端用的。

### 6. 上游最近三个提交都在修这条链路

- **#540**（2026-12-13 合并）`send willAppear to existing action instances after installing a plugin`
  —— 插件重启后不重发 `willAppear`，键就冻在旧图上。
- **#541** `keep images set by plugins while an instance is created or moved`
  —— `setImage` 和命令返回值竞争，导致插件设的图被默认图覆盖。
- **#518** `Rapid profile switching can leave the device blank`
  —— 快速切 profile 时 `update_image` 因 profile 不匹配丢弃所有图。

三者共同说明：**出图完全依赖「有人主动推图」这个动作**，而 LeanDeck 的 egui 层没有。

## 根因

三个缺陷叠加，缺一不可：

| # | 缺陷 | 位置 | 影响 |
|---|---|---|---|
| 1 | `image` 只支持 data URI，不认文件路径 | `core/src/device.rs` | 迁移的图读不到 |
| 2 | 没有渲染器（背景/文字/缩放合成） | 缺失 | 即使读到图也没有标题和样式 |
| 3 | 没有「profile → 设备」的推送路径 | 缺失 | 设备永远黑 |

## 修复方案

### 已修

**缺陷 1** —— 新增 `core/src/image_source.rs::resolve_image_bytes`，
统一处理 data URI 和文件路径，带 4 个单元测试（含 Windows 路径带逗号的边界）。

### 待修

**缺陷 2 + 3** —— 在 core 里实现渲染器 `core/src/render.rs`：

```rust
pub fn render_key(state: &ActionState, fallback: Option<&str>) -> Option<String>
```

职责对应原版 `renderImage`：

1. 取 `image_override` 或 `image`
2. 解码（data URI 或文件）
3. 按 `image_scale` 缩放居中，画到 144×144 画布
4. 填 `background_colour`
5. 用 `ab_glyph` 画 `text`（对齐、颜色、描边、下划线）
6. 输出 `data:image/jpeg;base64,...`

然后补推送路径：

```rust
pub async fn render_profile_to_device(device: &str) -> Result<()>
```

遍历选中 profile 的所有键，`render_key` 后调 `device::update_image`。

触发点：
- 设备连接完成（`device::init`）
- 切换 profile（`set_selected_profile`）
- 键位变化（`create_instance` / `remove_instance` / `move_instance`）
- 插件 `setImage`（已有 `update_image` 路径，但要走渲染器）

## 为什么必须自己做渲染

零 webview 是硬约束，所以不能用 canvas。`ab_glyph` 是纯 Rust 字体光栅化，
`sdkit/src/render/text.rs` 里已有验证过的实现（含 mmap 字体加载、换行、滚动），
可以直接移植进 core。

## 附带发现

`core/src/device.rs` 里引用了 `generate_encoder_image`，但该函数在文件中
不存在（编译能过说明在别处或已删除），修渲染器时一并确认。
