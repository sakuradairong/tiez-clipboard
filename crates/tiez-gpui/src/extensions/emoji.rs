//! Emoji panel business: the same favorite directory and `app.emoji_favorites`
//! setting the React panel uses, plus direct paste through `tiez-core`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use tiez_core::Core;
use tiez_core::services::clipboard_ops::{self, PanelPaste};

const FAVORITES_KEY: &str = "app.emoji_favorites";
pub const TAB_KEY: &str = "app.emoji_panel_tab";
pub const ENABLED_KEY: &str = "app.emoji_panel_enabled";
const MAX_FAVORITE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_SYNC_PAYLOAD_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
struct EmojiFile {
    groups: Vec<EmojiGroup>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmojiGroup {
    pub name: String,
    pub emojis: Vec<String>,
}

pub fn groups() -> Vec<EmojiGroup> {
    let raw = include_str!("../../../../assets/emoji-data.json");
    serde_json::from_str::<EmojiFile>(raw)
        .map(|file| file.groups)
        .unwrap_or_default()
}

pub fn parse_paths(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

pub fn list_favorites(data_dir: &Path, saved: &[String]) -> Vec<String> {
    let mut paths = saved.to_vec();
    let dir = data_dir.join("emoji_favorites");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && image_ext(path.extension().and_then(|s| s.to_str()).unwrap_or("")).is_some()
            {
                let text = path.to_string_lossy().to_string();
                if !paths.iter().any(|p| p == &text) {
                    paths.push(text);
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

pub fn add_favorite_file(core: &Core, source: &str) -> Result<Vec<String>, String> {
    let source = source.trim().trim_matches('"');
    if source.is_empty() {
        return Err("请填写图片路径".into());
    }
    let ext = image_ext(Path::new(source).extension().and_then(|s| s.to_str()).unwrap_or(""))
        .ok_or_else(|| "只支持 png、jpg、webp、gif".to_string())?;
    let bytes = std::fs::read(source).map_err(|e| format!("读取图片失败: {e}"))?;
    if bytes.is_empty() || bytes.len() > MAX_FAVORITE_BYTES {
        return Err("图片为空或超过 8MB".into());
    }
    let data_dir = data_dir(core);
    let saved = save_bytes(&data_dir, &bytes, ext)?;
    let mut paths = current_paths(core, &data_dir);
    if !paths.iter().any(|p| p == &saved) {
        paths.push(saved);
    }
    paths.sort();
    paths.dedup();
    persist(core, &paths)?;
    Ok(paths)
}

pub fn remove_favorite(core: &Core, path: &str) -> Result<Vec<String>, String> {
    let data_dir = data_dir(core);
    let favorites = data_dir.join("emoji_favorites");
    let target = PathBuf::from(path);
    let root = favorites.canonicalize().unwrap_or(favorites);
    let canonical = target.canonicalize().unwrap_or(target);
    if canonical.starts_with(&root) && canonical.is_file() {
        let _ = std::fs::remove_file(&canonical);
    }
    let paths = current_paths(core, &data_dir)
        .into_iter()
        .filter(|p| p != path)
        .collect::<Vec<_>>();
    persist(core, &paths)?;
    Ok(paths)
}

#[derive(Debug, Clone)]
pub enum EmojiRequest {
    EmojiPaste { text: String, destination: PanelPaste },
    EmojiPasteImage { path: String, destination: PanelPaste },
}

pub fn perform_emoji(
    core: &Core, runtime: &'static tokio::runtime::Runtime, request: EmojiRequest,
) -> Result<String, String> {
    use super::shutdown;
    let _guard = shutdown::try_enter(shutdown::WriteKind::Other)
        .ok_or("扩展宿主正在退出，已取消表情粘贴。")?;
    let result = match request {
        EmojiRequest::EmojiPaste { text, destination } => {
            runtime.block_on(clipboard_ops::paste_text_directly(core, text, destination))
        }
        EmojiRequest::EmojiPasteImage { path, destination } => {
            destination.validate_target()?;
            let data_url = file_to_data_url(Path::new(&path))?;
            runtime.block_on(clipboard_ops::paste_content_transiently(
                core, &core.db, &core.session, data_url, "image".into(), 0, Some(false), destination,
            ))
        }
    };
    result.map(|()| "已发送表情粘贴按键".into()).map_err(|error| match error {
        tiez_core::error::AppError::Validation(message) => message,
        other => other.to_string(),
    })
}

pub fn copy_text(runtime: &'static tokio::runtime::Runtime, text: String) -> Result<(), String> {
    runtime
        .block_on(async move { tiez_core::services::clipboard_ops::set_plain_text_from_app(&text).await })
        .map_err(|e| e.to_string())
}

/// Favorite images as data URLs, matching the payload the Tauri client uploads.
pub fn encode_for_sync(core: &Core) -> Option<String> {
    let data_dir = data_dir(core);
    let settings = tiez_core::services::settings::get_settings(&core.db).ok()?;
    let raw = settings.get(FAVORITES_KEY).cloned().unwrap_or_else(|| "[]".into());
    let paths = list_favorites(&data_dir, &parse_paths(&raw));
    let encoded = paths
        .iter()
        .filter_map(|path| {
            let root = data_dir.join("emoji_favorites");
            let resource = tiez_core::services::local_image_resource::read_managed_image(
                Path::new(path), &[root], MAX_FAVORITE_BYTES,
            )?;
            let payload = base64::engine::general_purpose::STANDARD.encode(resource.bytes);
            Some(format!("data:{};base64,{payload}", resource.mime))
        })
        .collect::<Vec<_>>();
    if encoded.is_empty() {
        None
    } else {
        serde_json::to_string(&encoded).ok()
    }
}

pub fn payload_hash(payload: &str) -> i64 {
    let mut hasher = DefaultHasher::new();
    payload.hash(&mut hasher);
    hasher.finish() as i64
}

pub fn merge_remote(core: &Core, raw: &str) -> Result<(), String> {
    if raw.len() > MAX_SYNC_PAYLOAD_BYTES { return Err("表情同步数据超过大小限制。".into()); }
    let items: Vec<String> = serde_json::from_str(raw).map_err(|e| format!("表情同步数据无效: {e}"))?;
    let data_dir = data_dir(core);
    let mut paths = current_paths(core, &data_dir);
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(path) = materialize_one(&data_dir, trimmed)? {
            if !paths.iter().any(|p| p == &path) {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    persist(core, &paths)
}

fn materialize_one(data_dir: &Path, item: &str) -> Result<Option<String>, String> {
    let Some((header, payload)) = item.split_once(',') else { return Ok(None); };
    let Some(mime) = header.strip_prefix("data:").and_then(|header| header.strip_suffix(";base64")) else {
        return Ok(None);
    };
    let Some(ext) = mime_ext(mime) else { return Ok(None); };
    if payload.len() > MAX_FAVORITE_BYTES.div_ceil(3) * 4
        || tiez_core::database::sync_inline_image_hash(item).is_none()
    {
        return Ok(None);
    }
    let (_, bytes) = decode_data_url(item)?;
    if bytes.len() > MAX_FAVORITE_BYTES { return Ok(None); }
    Ok(Some(save_bytes(data_dir, &bytes, ext)?))
}

fn current_paths(core: &Core, data_dir: &Path) -> Vec<String> {
    let raw = tiez_core::services::settings::get_settings(&core.db)
        .ok()
        .and_then(|map| map.get(FAVORITES_KEY).cloned())
        .unwrap_or_else(|| "[]".into());
    list_favorites(data_dir, &parse_paths(&raw))
}

fn persist(core: &Core, paths: &[String]) -> Result<(), String> {
    let json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
    core.save_setting(FAVORITES_KEY.into(), json).map_err(|e| e.to_string())
}

fn save_bytes(data_dir: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    let ext = image_ext(ext).ok_or_else(|| "不支持的图片类型".to_string())?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let dir = data_dir.join("emoji_favorites");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建收藏目录失败: {e}"))?;
    let target = dir.join(format!("fav_{:x}.{ext}", hasher.finish()));
    if !target.exists() {
        std::fs::write(&target, bytes).map_err(|e| format!("写入收藏失败: {e}"))?;
    }
    Ok(target.to_string_lossy().to_string())
}

fn file_to_data_url(path: &Path) -> Result<String, String> {
    let ext = image_ext(path.extension().and_then(|s| s.to_str()).unwrap_or(""))
        .ok_or_else(|| "不是支持的图片".to_string())?;
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片失败: {e}"))?;
    if bytes.len() > MAX_FAVORITE_BYTES {
        return Err("图片超过 8MB".into());
    }
    let mime = match ext {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

fn decode_data_url(data_url: &str) -> Result<(&str, Vec<u8>), String> {
    let rest = data_url.strip_prefix("data:").ok_or("无效的 data URL")?;
    let (meta, payload) = rest.split_once(',').ok_or("无效的 data URL")?;
    if !meta.contains(";base64") {
        return Err("表情数据不是 base64".into());
    }
    let mime = meta.split(';').next().unwrap_or("").trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| format!("表情数据解码失败: {e}"))?;
    Ok((mime, bytes))
}

fn image_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        _ => None,
    }
}

fn mime_ext(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

pub fn data_dir(core: &Core) -> PathBuf {
    core.data_dir.0.lock().map(|guard| guard.clone()).unwrap_or_default()
}
