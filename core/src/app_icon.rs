//! 从 Windows 可执行文件 / 快捷方式里提取图标。
//!
//! ## 为什么需要
//!
//! Elgato 的 `Open Application` 动作在官方软件里显示的是**应用自己的图标**，
//! 而迁移过来的数据里只有路径（`exec` / `source`），没有图标图片——
//! 图标是 Elgato 运行时从系统里取的。
//!
//! 这里用 `SHGetFileInfoW` 做同样的事：给它一个 .exe / .lnk / .ico 路径，
//! 它返回系统为该文件关联的图标。这是 Explorer 显示图标用的同一个 API。
//!
//! ## 内存
//!
//! 结果按路径缓存成 data URI。图标提取要创建 HICON、查注册表、读 PE 资源，
//! 每次按键都做会很慢，而一个 profile 里同一个 exe 通常只出现一次。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};

    /// 把路径转成以 NUL 结尾的 UTF-16。
    fn wide(path: &str) -> Vec<u16> {
        OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// 用 `SHGetFileInfoW` 拿到系统关联的图标，返回 BGRA 像素 + 尺寸。
    ///
    /// 返回 `None` 表示路径无效或系统没有为该文件提供图标。
    pub fn shell_icon(path: &str) -> Option<(Vec<u8>, u32, u32)> {
        // `SHGetFileInfoW` 只认 Windows 原生路径（反斜杠）。迁移过来的数据
        // 里大量路径是正斜杠（`C:/Users/...`），直接传进去会返回 0。
        let native = path.trim().trim_matches('"').replace('/', "\\");
        if !std::path::Path::new(&native).exists() {
            return None;
        }

        let path_w = wide(&native);
        let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };

        let ok = unsafe {
            SHGetFileInfoW(
                path_w.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if ok == 0 {
            log::debug!("app_icon: SHGetFileInfoW 返回 0: {path}");
            return None;
        }
        if info.hIcon.is_null() {
            log::debug!("app_icon: hIcon 为空: {path}");
            return None;
        }

        let hicon = info.hIcon;

        // HICON → 位图 → RGBA。GetIconInfo 给出 AND/XOR 两张位图，
        // 用 GDI 读 XOR 位图的像素即可（大图标带 alpha 通道）。
        let result = unsafe { read_hicon(hicon) };
        if result.is_none() {
            log::debug!("app_icon: read_hicon 失败: {path}");
        }

        unsafe { DestroyIcon(hicon) };
        result
    }

    unsafe fn read_hicon(hicon: *mut core::ffi::c_void) -> Option<(Vec<u8>, u32, u32)> {
        use windows_sys::Win32::Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
            BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
        };

        let mut icon_info: ICONINFO = unsafe { std::mem::zeroed() };
        if unsafe { GetIconInfo(hicon, &mut icon_info) } == 0 {
            log::debug!("app_icon: GetIconInfo 失败");
            return None;
        }

        let hbm_colour = icon_info.hbmColor;
        let hbm_mask = icon_info.hbmMask;

        // 清理辅助位图（无论成功与否）
        let cleanup = || {
            if !hbm_colour.is_null() {
                unsafe { DeleteObject(hbm_colour as HGDIOBJ) };
            }
            if !hbm_mask.is_null() {
                unsafe { DeleteObject(hbm_mask as HGDIOBJ) };
            }
        };

        if hbm_colour.is_null() {
            cleanup();
            return None;
        }

        let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
        if unsafe { GetObjectW(hbm_colour, std::mem::size_of::<BITMAP>() as i32, &mut bitmap as *mut _ as *mut _) } == 0 {
            cleanup();
            return None;
        }

        let width = bitmap.bmWidth as u32;
        let height = bitmap.bmHeight as u32;
        if width == 0 || height == 0 || width > 512 || height > 512 {
            cleanup();
            return None;
        }

        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width as i32;
        // 负高度 = 自上而下，省得后面翻转
        info.bmiHeader.biHeight = -(height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;

        let mut buffer = vec![0u8; (width * height * 4) as usize];
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        if dc.is_null() {
            cleanup();
            return None;
        }

        let lines = unsafe {
            GetDIBits(
                dc,
                hbm_colour,
                0,
                height,
                buffer.as_mut_ptr() as *mut _,
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        unsafe { DeleteDC(dc) };
        cleanup();

        if lines == 0 {
            return None;
        }

        // 位图是 BGRA，转成 RGBA。
        for px in buffer.chunks_exact_mut(4) {
            px.swap(0, 2);
        }

        Some((buffer, width, height))
    }
}

/// 图标缓存：路径 → data URI。
static CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// 取某个可执行文件 / 快捷方式的图标，返回 PNG data URI。
///
/// 结果会缓存；同一路径重复调用只做一次系统查询。
pub fn icon_data_uri(path: &str) -> Option<String> {
    let key = path.trim().trim_matches('"').to_owned();
    if key.is_empty() {
        return None;
    }

    if let Ok(cache) = CACHE.lock()
        && let Some(cached) = cache.get(&key)
    {
        return cached.clone();
    }

    let result = extract(&key);

    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(key, result.clone());
    }

    result
}

#[cfg(windows)]
fn extract(path: &str) -> Option<String> {
    let (bgra, width, height) = imp::shell_icon(path)?;
    let img = image::RgbaImage::from_raw(width, height, bgra)?;

    // 系统图标常见 32×32，缩到 128 再给渲染层用，避免放大后糊。
    let resized = image::imageops::resize(&img, 128, 128, image::imageops::FilterType::Lanczos3);

    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(resized)
        .write_to(&mut buf, image::ImageFormat::Png)
        .ok()?;

    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(buf.into_inner());
    Some(format!("data:image/png;base64,{b64}"))
}

#[cfg(not(windows))]
fn extract(_path: &str) -> Option<String> {
    None
}

/// 清空缓存（空闲时释放内存）。
pub fn unload() {
    if let Ok(mut cache) = CACHE.lock() {
        cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_returns_none() {
        assert!(icon_data_uri("").is_none());
        assert!(icon_data_uri("   ").is_none());
    }

    #[test]
    fn missing_file_returns_none() {
        assert!(icon_data_uri("C:\\definitely\\not\\here.exe").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn extracts_icon_from_notepad() {
        // 记事本一定存在，而且有图标。
        let windir = std::env::var("WINDIR").unwrap();
        let path = format!("{windir}\\System32\\notepad.exe");
        let uri = icon_data_uri(&path).expect("记事本应该有图标");
        assert!(uri.starts_with("data:image/png;base64,"));
        assert!(uri.len() > 500);
    }
}
