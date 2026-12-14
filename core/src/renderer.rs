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

/// 渲染并推送一个键。
///
/// `image` 为 `None` 时清空该键。
pub async fn push_key(context: &Context, image: Option<String>) {
    if let Err(error) = crate::events::outbound::devices::update_image(context.clone(), image).await {
        log::warn!("推送键面图失败 ({}:{}): {error}", context.device, context.position);
    }
}

/// 渲染单个实例并推到设备。
pub async fn render_key(instance: &ActionInstance) {
    let context = Context::from(&instance.context);
    let image = crate::key_render::render_instance(instance);
    push_key(&context, image).await;
}

/// 把某个设备当前 profile 的所有键渲染到硬件。
///
/// 这是「设备连接后能看到东西」的关键函数。它不依赖任何 UI。
pub async fn render_profile(device_id: &str) -> anyhow::Result<()> {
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
                // 内置动作（Elgato 编译进 exe 的那些）没有插件会给它发图，
                // 只能靠这里主动渲染。
                let image = crate::key_render::render_instance(instance);
                log::debug!(
                    "键 {position} {} → {}",
                    instance.action.uuid,
                    image.as_ref().map(|i| i.len()).unwrap_or(0)
                );
                push_key(&context, image).await;
            }
            None => {
                // 空键：清成黑色
                push_key(&context, None).await;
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
            push_key(&context, image).await;
        }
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
