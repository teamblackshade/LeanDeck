//! 图片源解析的单元测试。
//!
//! 设备渲染路径支持两种图片源：
//!
//! 1. `data:image/png;base64,...` —— 插件通过 `setImage` 发来的
//! 2. 文件路径 —— 迁移过来的 profile 里存的
//!
//! 第二条曾经缺失，导致迁移后设备全黑。

/// 把图片源统一解析成原始字节。
///
/// 这是 `device::update_image` 的核心：无论来源是 data URI 还是文件，
/// 都要拿到同一份字节。
pub fn resolve_image_bytes(source: &str) -> anyhow::Result<Vec<u8>> {
    if let Some((header, payload)) = source.split_once(',') {
        if header.starts_with("data:") {
            use base64::Engine;
            return Ok(base64::engine::general_purpose::STANDARD.decode(payload)?);
        }
    }

    // 不是 data URI，按文件路径读
    std::fs::read(source).map_err(|e| anyhow::anyhow!("读取图片 {source} 失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_data_uri() {
        // 1x1 透明 PNG
        let uri = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAAXNSR0IArs4c6QAAAARnQU1BAACxjwv8YQUAAAAJcEhZcwAADsMAAA7DAcdvqGQAAAALSURBVBhXY2AAAgAABQABqtXIUQAAAABJRU5ErkJggg==";
        let bytes = resolve_image_bytes(uri).unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
    }

    #[test]
    fn resolves_file_path() {
        let dir = std::env::temp_dir().join("leandeck-img-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tiny.png");
        // 写一个真的 1x1 PNG
        use base64::Engine;
        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAAXNSR0IArs4c6QAAAARnQU1BAACxjwv8YQUAAAAJcEhZcwAADsMAAA7DAcdvqGQAAAALSURBVBhXY2AAAgAABQABqtXIUQAAAABJRU5ErkJggg==")
            .unwrap();
        std::fs::write(&path, &png).unwrap();

        let bytes = resolve_image_bytes(path.to_str().unwrap()).unwrap();
        assert_eq!(bytes, png);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_file_is_an_error() {
        let result = resolve_image_bytes("C:/definitely/not/here.png");
        assert!(result.is_err());
    }

    /// 这条是回归测试：Windows 路径里有逗号或盘符时不能误判成 data URI。
    #[test]
    fn windows_path_is_not_mistaken_for_data_uri() {
        let dir = std::env::temp_dir().join("leandeck-img-test2");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a,b.png");
        use base64::Engine;
        let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAAXNSR0IArs4c6QAAAARnQU1BAACxjwv8YQUAAAAJcEhZcwAADsMAAA7DAcdvqGQAAAALSURBVBhXY2AAAgAABQABqtXIUQAAAABJRU5ErkJggg==")
            .unwrap();
        std::fs::write(&path, &png).unwrap();

        // 路径里带逗号，但前缀不是 data:
        let bytes = resolve_image_bytes(path.to_str().unwrap()).unwrap();
        assert_eq!(bytes, png);

        std::fs::remove_dir_all(&dir).ok();
    }
}
