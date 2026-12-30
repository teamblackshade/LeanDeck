use super::{send_to_all_plugins, send_to_plugin};

use crate::encoder_layouts::generate_encoder_image;
use crate::plugin::{DEVICE_NAMESPACES, info_param::DeviceInfo};

use base64::Engine;
use image::ImageFormat;
use serde::Serialize;
use std::io::Cursor;

#[derive(Serialize)]
#[allow(non_snake_case)]
struct DeviceDidConnectEvent {
	event: &'static str,
	device: String,
	deviceInfo: DeviceInfo,
}

pub async fn device_did_connect(id: &str, info: DeviceInfo) -> Result<(), anyhow::Error> {
	send_to_all_plugins(&DeviceDidConnectEvent {
		event: "deviceDidConnect",
		device: id.to_owned(),
		deviceInfo: info,
	})
	.await
}

#[derive(Serialize)]
struct DeviceDidDisconnectEvent {
	event: &'static str,
	device: String,
}

pub async fn device_did_disconnect(id: &str) -> Result<(), anyhow::Error> {
	send_to_all_plugins(&DeviceDidDisconnectEvent {
		event: "deviceDidDisconnect",
		device: id.to_owned(),
	})
	.await
}

#[derive(Serialize)]
struct SetImageEvent {
	event: &'static str,
	device: String,
	controller: Option<String>,
	position: Option<u8>,
	image: Option<String>,
}

pub async fn update_image(context: crate::shared::Context, image: Option<String>) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&context.device[..2]) {
		let image = match (context.controller.as_str(), image) {
			("Encoder", Some(img)) => Some(to_encoder_jpeg_data_uri(&context, &img).await?),
			(_, img) => img,
		};

		send_to_plugin(
			plugin,
			&SetImageEvent {
				event: "setImage",
				device: context.device,
				controller: Some(context.controller),
				position: Some(context.position),
				image,
			},
		)
		.await?;
	} else if context.device.starts_with("sd-") {
		crate::device::update_image(&context, image.as_deref()).await?;
	}

	Ok(())
}

/// 与 [`update_image`] 相同，但只在真机上先写入图片缓存，不立即 flush。
/// 整页渲染时配合 [`flush_images`] 使用，避免每个键一次 HID 往返。
pub async fn update_image_buffered(context: crate::shared::Context, image: Option<String>) -> Result<(), anyhow::Error> {
	if DEVICE_NAMESPACES.read().await.get(&context.device[..2]).is_some() {
		return update_image(context, image).await;
	}
	if context.device.starts_with("sd-") {
		crate::device::update_image_buffered(&context, image.as_deref()).await?;
	}
	Ok(())
}

/// 把整页渲染缓存的图片一次性推给真机设备。
pub async fn flush_images(device: &str) -> Result<(), anyhow::Error> {
	if !device.starts_with("sd-") {
		return Ok(());
	}
	if DEVICE_NAMESPACES.read().await.get(&device[..2]).is_some() {
		return Ok(());
	}
	crate::device::flush_images(device).await
}

async fn to_encoder_jpeg_data_uri(context: &crate::shared::Context, image: &str) -> Result<String, anyhow::Error> {
	let data = image.split_once(',').unwrap().1;
	let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;

	let img = generate_encoder_image(context, &bytes).await?;

	let mut buf = Vec::new();
	img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)?;
	let encoded = base64::engine::general_purpose::STANDARD.encode(&buf);

	Ok(format!("data:image/jpeg;base64,{encoded}"))
}

pub async fn clear_screen(device: String) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device[..2]) {
		send_to_plugin(
			plugin,
			&SetImageEvent {
				event: "setImage",
				device,
				controller: None,
				position: None,
				image: None,
			},
		)
		.await?;
	} else if device.starts_with("sd-") {
		crate::device::clear_screen(&device).await?;
	}

	Ok(())
}

#[derive(Serialize)]
struct SetBrightnessEvent {
	event: &'static str,
	device: String,
	brightness: u8,
}

/// Set the brightness for all devices.
pub async fn set_brightness(brightness: u8) -> Result<(), anyhow::Error> {
	for device in crate::shared::DEVICES.iter() {
		set_device_brightness(&device.id, brightness).await?;
	}

	Ok(())
}

/// Set the brightness for a specific device.
///
/// 注意：这里**不能**因为设备在休眠就提前返回。
///
/// 熄屏动作本身就是「标记休眠 → 把亮度设成 0」，唤醒是「清标记 →
/// 恢复亮度」。如果在入口处挡掉休眠设备，这两步都做不成，
/// 屏幕永远停在原亮度——这正是「按熄屏没反应」的根因。
pub async fn set_device_brightness(device: &str, brightness: u8) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device[..2]) {
		send_to_plugin(
			plugin,
			&SetBrightnessEvent {
				event: "setBrightness",
				device: device.to_owned(),
				brightness,
			},
		)
		.await?;
	} else if device.starts_with("sd-") {
		crate::device::set_brightness(device, brightness).await;
	}

	Ok(())
}
