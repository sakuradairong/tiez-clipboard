//! Emoji panel business: the same favorite directory and `app.emoji_favorites`
//! setting the React panel uses, plus direct paste through `tiez-core`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use tiez_core::Core;
use tiez_core::services::local_image_resource as images;
use tiez_core::services::clipboard_ops::{self, PanelPaste};

const FAVORITES_KEY: &str = "app.emoji_favorites";
pub const TAB_KEY: &str = "app.emoji_panel_tab";
pub const ENABLED_KEY: &str = "app.emoji_panel_enabled";
pub(super) const MAX_FAVORITE_BYTES: usize = 8 * 1024 * 1024;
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
    if !data_dir.is_absolute() { return saved.to_vec(); }
    let dir = data_dir.join("emoji_favorites");
    let mut disk = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|ty| ty.is_file()) && supported(&path) {
                disk.push(path.to_string_lossy().into_owned());
            }
        }
    }
    disk.sort();
    let mut seen = std::collections::HashSet::new();
    saved.iter().cloned().chain(disk).filter(|p| supported(Path::new(p)) && seen.insert(p.clone())).collect()
}

fn supported(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).and_then(image_ext).is_some()
}

pub fn refresh(core: &Core) -> Result<Vec<String>, String> {
    let dir = data_dir(core);
    let settings = tiez_core::services::settings::get_settings(&core.db).map_err(|e| e.to_string())?;
    let saved = settings.get(FAVORITES_KEY).map(|raw| serde_json::from_str::<Vec<String>>(raw))
        .transpose().map_err(|_| "收藏记录格式异常，已保留原设置。")?.unwrap_or_default();
    let merged = list_favorites(&dir, &saved);
    if merged != saved { persist(core, &merged)?; }
    Ok(merged)
}

pub fn add_files(core: &Core, sources: Vec<PathBuf>) -> Result<(Vec<String>, usize), String> {
    if sources.len() > 32 { return Err("每次最多选择 32 张图片。".into()); }
    let dir = data_dir(core);
    let mut paths = current_paths(core, &dir)?;
    let mut skipped = 0;
    for source in sources {
        let image = supported(&source).then(|| images::read_selected_image(&source, MAX_FAVORITE_BYTES)).flatten();
        let Some(image) = image.filter(|image| image.extension != "bmp") else {
            skipped += 1;
            continue;
        };
        let saved = save_bytes(&dir, &image.bytes, image.extension)?;
        if !paths.contains(&saved) { paths.push(saved); }
    }
    persist(core, &paths)?;
    Ok((paths, skipped))
}

pub fn collect_entry(core: &Core, id: i64) -> Result<(Vec<String>, usize), String> {
    let entry = core.entry_snapshot(id).map_err(|e| e.to_string())?.entry;
    if entry.content_type != "image" || entry.has_legacy_sync_image_path()
        || tiez_core::database::has_sensitive_tag(&entry.tags) {
        return Err("无法收藏此条目，请检查图片来源和敏感标签。".into());
    }
    let dir = data_dir(core);
    let mut paths = current_paths(core, &dir)?;
    let saved = if entry.is_external {
        let image = images::read_managed_image(Path::new(&entry.content), &[dir.join("attachments")], MAX_FAVORITE_BYTES)
            .ok_or("无法读取附件，或图片超过 8 MiB。")?;
        save_bytes(&dir, &image.bytes, image.extension)?
    } else {
        materialize_one(&dir, &entry.content)?.ok_or("图片无效或超过 8 MiB。")?
    };
    if !paths.contains(&saved) { paths.push(saved); }
    persist(core, &paths)?;
    Ok((paths, 0))
}

pub fn remove_favorite(core: &Core, path: &str) -> Result<Vec<String>, String> {
    let dir = data_dir(core);
    let mut paths = current_paths(core, &dir)?;
    let target = Path::new(path);
    let root = dir.join("emoji_favorites");
    if target.parent() == Some(root.as_path()) && supported(target) && paths.iter().any(|p| p == path) {
        if let Err(err) = images::remove_favorite(&root, target) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err("无法移除收藏文件，请关闭占用它的程序后重试。".into());
            }
        }
    }
    paths.retain(|p| p != path);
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
            let data_url = file_to_data_url(&data_dir(core), Path::new(&path))?;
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
    let mut paths = current_paths(core, &data_dir)?;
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

fn current_paths(core: &Core, data_dir: &Path) -> Result<Vec<String>, String> {
    let raw = tiez_core::services::settings::get_settings(&core.db)
        .map_err(|error| error.to_string())?
        .get(FAVORITES_KEY).cloned()
        .unwrap_or_else(|| "[]".into());
    let saved: Vec<String> = serde_json::from_str(&raw).map_err(|_| "收藏记录格式异常，已保留原设置。")?;
    Ok(list_favorites(data_dir, &saved))
}

fn persist(core: &Core, paths: &[String]) -> Result<(), String> {
    let json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
    core.save_setting(FAVORITES_KEY.into(), json).map_err(|e| e.to_string())
}

fn save_bytes(data_dir: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    let ext = image_ext(ext).ok_or_else(|| "不支持的图片类型".to_string())?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    if !data_dir.is_absolute() { return Err("无法确认表情收藏目录。".into()); }
    let dir = data_dir.join("emoji_favorites");
    let target = dir.join(format!("fav_{:x}.{ext}", hasher.finish()));
    images::save_favorite(&dir, &target, bytes).map_err(|_| "无法写入收藏目录。".to_string())?;
    Ok(target.to_string_lossy().to_string())
}

fn file_to_data_url(dir: &Path, path: &Path) -> Result<String, String> {
    let image = images::read_managed_image(path, &[dir.join("emoji_favorites")], MAX_FAVORITE_BYTES)
        .ok_or("无法读取收藏图片，文件缺失、损坏或超过 8 MiB。")?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(image.bytes);
    Ok(format!("data:{};base64,{b64}", image.mime))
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
