//! 把 profile 渲染并推送到物理设备。
//!
//! ## 这是之前缺失的那一环
//!
//! 上游 OpenDeck 的流程是「UI 合成图 → 推给后端 → 写设备」，见
//! `docs/device-render-root-cause.md`。换成 egui 之后没有 UI 去推图，
//! 所以设备永远黑着。
//!
//! 这里补上：给定设备，遍历它当前选中的 profile，把每个键渲染成图并写到硬件。
//!
//! ## 什么时候调
//!
//! - 设备刚连接完成
//! - 切换 profile
//! - 增删/移动按键
//! - 插件改了图（`setImage`）
//!
//! 全部走 [`render_key`] 和 [`render_profile`]，不要绕过。

use crate::shared::{ActionInstance, Context, DEVICES};

/// 这个键是不是由插件负责画图。
///
/// Elgato 内置动作的插件名是 `com.elgato.streamdeck.*`，这些没有真实插件
/// 进程，必须由 [`crate::key_render`] 自己合成。
/// 其余（media-keys / hwmon / weather / Companion …）都有自己的进程，
/// 会通过 `setImage` 把图推回来，我们不能插手。
fn is_plugin_owned(instance: &ActionInstance) -> bool {
    let plugin = instance.action.plugin.as_str();

    // Elgato 内置动作没有真实插件进程，必须由我们合成。
    if plugin.is_empty() || plugin.starts_with("com.elgato.streamdeck") || plugin == "opendeck" || plugin.starts_with("opendeck.") {
        return false;
    }

    // 这些插件是 HTML 插件（依赖 SDK 全局 `Action` 类），零 webview 架构下
    // 根本起不来，永远不会有人 `setImage`。当作内置动作处理，由我们自己画。
    if crate::plugin::is_html_only_plugin(plugin) {
        return false;
    }

    true
}

async fn push_key_inner(context: &Context, image: Option<String>, buffered: bool) {
    // 熄屏期间禁止任何推图：否则时钟 ticker、插件 setImage、切页渲染
    // 都会把刚清空的屏幕重新点亮，用户看到的就是「按熄屏没反应」。
    if crate::device_sleep::is_device_sleeping(&context.device) {
        return;
    }

    // 切页竞态防护：确认这个键当前仍属于「选中的 profile」。
    //
    // 插件的 `setImage` 是异步的。切页时我们会发 willDisappear，但插件
    // 可能在几百毫秒后才把图推回来——那时 `position` 相同，会直接盖到
    // 新页的键上（用户看到的就是「旧页封面挤掉新页内容」）。
    //
    // 硬件层只认 device + position，不认 profile，所以必须在这里挡。
    if !still_on_selected_profile(context) {
        log::info!(
            "丢弃过期的键面推送: {} position={} 推送来自 profile={}（当前已切走）",
            context.device,
            context.position,
            context.profile
        );
        return;
    }

    let result = if buffered {
        crate::events::outbound::devices::update_image_buffered(context.clone(), image).await
    } else {
        crate::events::outbound::devices::update_image(context.clone(), image).await
    };
    if let Err(error) = result {
        log::warn!("推送键面图失败 ({}:{}): {error}", context.device, context.position);
    }
}

/// 渲染并推送一个键。
///
/// `image` 为 `None` 时清空该键。
pub async fn push_key(context: &Context, image: Option<String>) {
    push_key_inner(context, image, false).await;
}

/// 渲染一个键但只写入设备图片缓存；整页渲染结束后统一 flush。
async fn push_key_buffered(context: &Context, image: Option<String>) {
    push_key_inner(context, image, true).await;
}

/// 这个键是否仍属于设备当前选中的 profile。
///
/// 先读无锁镜像 `SELECTED_PAGES`：切页期间 `DEVICE_STORES` 的写锁被
/// `set_selected_profile` 长期持有，`try_read()` 必然失败，原来失败就放行，
/// 导致旧页插件推回来的封面被写到新页上。镜像不参与那把锁，切页一发生就
/// 已经更新，能可靠挡住过期推送。
fn still_on_selected_profile(context: &Context) -> bool {
    if let Some(selected) = crate::store::profiles::remembered_selected_page(&context.device) {
        return selected == context.profile;
    }

    // 镜像还没建立（进程刚启动、设备刚连上）：退回读存储。
    // 拿不到锁时保守放行，避免把刚连上时的首帧全丢掉。
    let Ok(stores) = crate::store::profiles::DEVICE_STORES.try_read() else {
        return true;
    };

    stores
        .selected_profile_of(&context.device)
        .map(|selected| selected == context.profile)
        .unwrap_or(true)
}

/// 渲染单个实例并推到设备。
///
/// 插件刚通过 `setImage` / `setTitle` / `setState` 改过这个实例，
/// 图已经存在 `states[current_state].image` 里，直接用它合成即可。
pub async fn render_key(instance: &ActionInstance) {
    let context = Context::from(&instance.context);
    let image = crate::key_render::render_instance(instance);
    push_key(&context, image).await;
}

/// 把某个设备当前 profile 的所有键渲染到硬件。
///
/// 这是「设备连接后能看到东西」的关键函数。它不依赖任何 UI。
pub async fn render_profile(device_id: &str) -> anyhow::Result<()> {
    // 熄屏时什么都不画。
    if crate::device_sleep::is_device_sleeping(device_id) {
        return Ok(());
    }

    let Some(device) = DEVICES.get(device_id).map(|d| d.clone()) else {
        return Err(anyhow::anyhow!("设备 {device_id} 未注册"));
    };
    log::info!(
        "渲染 profile 到设备 {device_id}（{}×{}）",
        device.columns,
        device.rows
    );

    let mut locks = crate::store::profiles::acquire_locks_mut().await;
    let selected = locks.device_stores.get_selected_profile(device_id)?;
    let profile = locks.profile_stores.get_profile_store(&device, &selected)?.value.clone();
    drop(locks);

    // 按需启动：这个 profile 用到的插件进程现在才拉起；同时安排闲置宽限回收
    // 与相邻页预热。willAppear 会排在插件注册之前进入队列，注册后自动补发。
    crate::plugin::sync_to_active_profiles().await;

    // 键
    let key_count = (device.rows as usize) * (device.columns as usize);
    for position in 0..key_count {
        let context = Context {
            device: device_id.to_owned(),
            profile: selected.clone(),
            controller: "Keypad".to_owned(),
            position: position as u8,
        };

        match profile.keys.get(position).and_then(|s| s.as_ref()) {
            Some(instance) => {
                // 插件负责的键（media-keys / hwmon / weather / Companion …）
                // 绝对不能在这里推图：插件会自己发 `setImage`，而我们推的
                // `None` 会把刚画好的图清成黑色。
                //
                // 这正是「打开 Companion 再切回来 media-keys 就黑、按一下才
                // 恢复」的原因——willAppear 让插件画了图，紧接着这里的
                // render_profile 又把它清掉，插件的缓存以为已画过不再补发。
                if is_plugin_owned(instance) {
                    continue;
                }

                // 内置动作（Elgato 编译进 exe 的那些）没有插件会给它发图，
                // 只能靠这里主动渲染。
                let image = crate::key_render::render_instance(instance);
                push_key_buffered(&context, image).await;
            }
            None => {
                // 空键：清成黑色
                push_key_buffered(&context, None).await;
            }
        }
    }

    // 旋钮 / 触摸条（有的话）
    for (position, slot) in profile.sliders.iter().enumerate() {
        if let Some(instance) = slot {
            let context = Context {
                device: device_id.to_owned(),
                profile: selected.clone(),
                controller: "Encoder".to_owned(),
                position: position as u8,
            };
            let image = crate::key_render::render_instance(instance);
            push_key_buffered(&context, image).await;
        }
    }

    // 信息条（Neo 的宽条）单独存放在 profile.infobars。
    for (position, slot) in profile.infobars.iter().enumerate() {
        if let Some(instance) = slot {
            let context = Context {
                device: device_id.to_owned(),
                profile: selected.clone(),
                controller: "Infobar".to_owned(),
                position: position as u8,
            };
            let image = crate::key_render::render_instance(instance);
            push_key_buffered(&context, image).await;
        } else {
            let context = Context {
                device: device_id.to_owned(),
                profile: selected.clone(),
                controller: "Infobar".to_owned(),
                position: position as u8,
            };
            push_key_buffered(&context, None).await;
        }
    }

    // Neo 的触摸点存在 keys 末尾（key_count..key_count+touchpoints）。
    for position in key_count..key_count + device.touchpoints as usize {
        let context = Context {
            device: device_id.to_owned(),
            profile: selected.clone(),
            controller: "Keypad".to_owned(),
            position: position as u8,
        };
        match profile.keys.get(position).and_then(|slot| slot.as_ref()) {
            Some(instance) => {
                if !is_plugin_owned(instance) {
                    let image = crate::key_render::render_instance(instance);
                    push_key_buffered(&context, image).await;
                }
            }
            None => push_key_buffered(&context, None).await,
        }
    }

    // 整页图片先全部写入设备缓存，再一次性 flush：启动和切页从每键一次
    // HID 往返降到整页一次，硬件能更快响应。
    if !crate::device_sleep::is_device_sleeping(device_id) {
        if let Err(error) = crate::events::outbound::devices::flush_images(device_id).await {
            log::warn!("刷新设备画面失败 ({device_id}): {error}");
        }
    }

    // 插件键：跳过本地渲染，但要**通知插件重画**。
    //
    // 之前只是 `continue` 跳过，结果屏幕清空后插件内部的「已画过」
    // 缓存还在，以为不用重发，那些键就永远黑着——「刷新后媒体键不恢复」
    // 就是这个。发 `willAppear` 会让插件清掉自己那格缓存并重新 setImage。
    //
    // 顺序很重要：必须先 `willDisappear` 再 `willAppear`。
    // 只发 willAppear 的话，插件看到 context 没变会当成「已经在显示」，
    // 直接跳过重画；只有走过一次消失-出现的完整周期，插件才会真正重发图。
    // 切页后零星几格残留上一页的封面，就是这个原因。
    let mut plugin_owned = Vec::new();
    for position in 0..key_count {
        if let Some(instance) = profile.keys.get(position).and_then(|s| s.as_ref())
            && is_plugin_owned(instance)
        {
            plugin_owned.push(instance.clone());
        }
    }

    for instance in plugin_owned {
        log::info!(
            "通知插件重画: {} position={} plugin={}",
            instance.action.uuid,
            instance.context.position,
            instance.action.plugin
        );
        // 先让它消失，再让它出现。少了 willDisappear 这一步，插件会把
        // willAppear 当成重复通知而跳过重画。
        let _ = crate::events::outbound::will_appear::will_disappear(&instance, false).await;
        let _ = crate::events::outbound::will_appear::will_appear(&instance).await;
    }

    log::info!("渲染完成：{device_id} 共 {key_count} 个键");
    Ok(())
}

/// 设备连接后调用：先清屏，再渲染当前 profile。
pub async fn initial_render(device_id: &str) {
    if let Err(error) = crate::device::clear_screen(device_id).await {
        log::warn!("清屏失败: {error}");
    }
    if let Err(error) = render_profile(device_id).await {
        log::warn!("首次渲染失败: {error}");
    }
}

/// 启动时钟刷新循环。
///
/// 时钟键的内容必须随时间变。这里每 500ms 扫一遍所有设备的当前 profile，
/// 只重画「分钟变了」的那些键——没变就什么都不做，CPU 开销接近零。
///
/// 用 500ms 而不是 60s：冒号闪烁需要亚秒精度，而一次扫描只是几次
/// HashMap 查询，比来回启停定时器便宜。
pub fn spawn_clock_ticker() {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tick.tick().await;

            let now = chrono::Utc::now();
            let device_ids: Vec<String> = crate::shared::DEVICES.iter().map(|d| d.id.clone()).collect();

            for device_id in device_ids {
                // 熄屏的设备不需要刷新。
                if crate::device_sleep::is_device_sleeping(&device_id) {
                    continue;
                }

                let Some(device) = crate::shared::DEVICES.get(&device_id).map(|d| d.clone()) else {
                    continue;
                };

                let clocks = {
                    let mut locks = crate::store::profiles::acquire_locks_mut().await;
                    let Ok(selected) = locks.device_stores.get_selected_profile(&device_id) else {
                        continue;
                    };
                    let Ok(store) = locks.profile_stores.get_profile_store(&device, &selected) else {
                        continue;
                    };

                    store
                        .value
                        .keys
                        .iter()
                        .flatten()
                        .filter(|i| i.action.uuid == "com.elgato.clocks.action" || i.action.uuid == "opendeck.clock")
                        .cloned()
                        .collect::<Vec<_>>()
                };

                for instance in clocks {
                    let settings = crate::clock::ClockSettings::from_settings(&instance.settings);
                    if !crate::clock::needs_redraw(&instance, &settings, now) {
                        continue;
                    }
                    render_key(&instance).await;
                }
            }
        }
    });
}
