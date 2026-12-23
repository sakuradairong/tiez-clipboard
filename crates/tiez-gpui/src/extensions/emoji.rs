//! Emoji panel business: the same favorite directory and `app.emoji_favorites`
//! setting the React panel uses, plus direct paste through `tiez-core`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use tiez_core::services::clipboard_ops::{self, PanelPaste};
use tiez_core::services::local_image_resource as images;
use tiez_core::Core;

const FAVORITES_KEY: &str = "app.emoji_favorites";
pub const TAB_KEY: &str = "app.emoji_panel_tab";
pub const ENABLED_KEY: &str = "app.emoji_panel_enabled";
pub(super) const MAX_FAVORITE_BYTES: usize = images::FAVORITE_LIMIT;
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

// The setting is the enrollment list. Never discover arbitrary files on disk,
// including abandoned staging files and failed unpublished writes.
pub fn parse_paths(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| !p.to_ascii_lowercase().ends_with(".pending"))
        .collect()
}

fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpeg" | "jpg" | "gif" | "webp"
            )
        })
}

fn registered(core: &Core) -> Result<Vec<String>, String> {
    let settings = tiez_core::services::settings::get_settings(&core.db)
        .map_err(|_| "无法读取表情收藏设置。")?;
    let mut paths = settings
        .get(FAVORITES_KEY)
        .map(|raw| serde_json::from_str::<Vec<String>>(raw))
        .transpose()
        .map_err(|_| "收藏记录格式异常，已保留原设置。")?
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| !p.to_ascii_lowercase().ends_with(".pending") && seen.insert(p.clone()));
    Ok(paths)
}

fn normalize(root: &Path, paths: Vec<String>) -> Vec<String> {
    let mut names = std::collections::HashSet::new();
    paths.into_iter().filter_map(|raw| {
        let path = Path::new(&raw);
        let name = images::favorite_reference(root, path)
            // Keep unowned legacy names unowned even when the OS resolves
            // a short alias to a managed-looking name.
            .filter(|(actual, _)| path.file_name() == actual.file_name())
            .and_then(|(actual, _)| actual.to_str().map(str::to_owned))
            .unwrap_or(raw);
        names.insert(name.clone()).then_some(name)
    }).collect()
}

pub fn refresh(core: &Core) -> Result<Vec<String>, String> {
    let root = data_dir(core).join("emoji_favorites");
    Ok(normalize(&root, registered(core)?))
}

fn add_batch(
    core: &Core,
    values: impl IntoIterator<Item = Result<Option<images::LocalImageResource>, String>>,
) -> Result<(Vec<String>, usize), String> {
    let root = data_dir(core).join("emoji_favorites");
    let mut paths = refresh(core)?;
    let mut batch = images::FavoriteBatch::default();
    let mut skipped = 0;
    let outcome: Result<(), String> = (|| {
        for item in values {
            let Some(image) = item? else {
                skipped += 1;
                continue;
            };
            let path = batch.add(&root, &image)?;
            let name = path.to_str().ok_or("收藏路径无法保存。")?.to_owned();
            if !paths.contains(&name) {
                paths.push(name);
            }
        }
        persist(core, &paths)
    })();
    if let Err(err) = outcome {
        return Err(if batch.rollback() {
            format!("{err}已回滚本批新建文件。")
        } else {
            format!("{err}部分新文件回滚失败，未登记文件不会自动加入收藏。")
        });
    }
    batch.commit();
    Ok((paths, skipped))
}

pub fn add_files(core: &Core, sources: Vec<PathBuf>) -> Result<(Vec<String>, usize), String> {
    if sources.len() > 32 {
        return Err("每次最多选择 32 张图片。".into());
    }
    add_batch(
        core,
        sources.into_iter().map(|source| {
            Ok(supported(&source)
                .then(|| images::read_selected_image(&source, MAX_FAVORITE_BYTES))
                .flatten()
                .filter(|image| image.extension != "bmp"))
        }),
    )
}

pub fn collect_entry(core: &Core, id: i64) -> Result<(Vec<String>, usize), String> {
    let entry = core.exportable_entry(id).map_err(|e| e.to_string())?;
    if entry.content_type != "image" {
        return Err("只能收藏图片。".into());
    }
    let image = if entry.is_external {
        images::read_attachment(
            Path::new(&entry.content),
            &data_dir(core).join("attachments"),
            MAX_FAVORITE_BYTES,
        )
    } else {
        images::favorite_from_data_url(&entry.content)
    }
    .ok_or("无法核对图片格式、受管名称或大小（上限 8 MiB）。")?;
    add_batch(core, [Ok(Some(image))])
}

pub fn remove_favorite(core: &Core, path: &str) -> Result<Vec<String>, String> {
    let mut paths = registered(core)?;
    let root = data_dir(core).join("emoji_favorites");
    if !root.is_absolute() {
        return Err("无法确认收藏目录。".into());
    }
    let index = paths.iter().position(|p| p == path).or_else(|| {
        let target = images::favorite_reference(&root, Path::new(path))?;
        paths.iter().position(|p| images::favorite_reference(&root, Path::new(p)).as_ref() == Some(&target))
    }).ok_or("此收藏已变化，请刷新。")?;
    let removed = paths.remove(index);
    let paths = normalize(&root, paths);
    let staged = images::PendingRemoval::stage(&root, Path::new(&removed), &paths)?;
    if let Err(error) = persist(core, &paths) {
        return Err(match staged {
            Some(file) => {
                if file.restore() {
                    format!("{error}已恢复原文件。")
                } else {
                    format!("{error}恢复原名失败，文件保留在收藏目录的暂存名下。")
                }
            }
            None => format!("{error}未删除原文件。"),
        });
    }
    if staged.is_some_and(|file| !file.finish()) {
        return Err("已移除收藏引用，但清理暂存文件失败。".into());
    }
    Ok(paths)
}

#[derive(Debug, Clone)]
pub enum EmojiRequest {
    EmojiPaste {
        text: String,
        destination: PanelPaste,
    },
    EmojiPasteImage {
        path: String,
        destination: PanelPaste,
    },
}

pub fn perform_emoji(
    core: &Core,
    runtime: &'static tokio::runtime::Runtime,
    request: EmojiRequest,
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
            let dir = data_dir(core);
            let saved = registered(core)?;
            if !saved.contains(&path) && !normalize(&dir.join("emoji_favorites"), saved).contains(&path) {
                return Err("收藏已变化，已取消粘贴。".into());
            }
            let data_url = file_to_data_url(&dir, Path::new(&path))?;
            runtime.block_on(clipboard_ops::paste_content_transiently(
                core,
                &core.db,
                &core.session,
                data_url,
                "image".into(),
                0,
                Some(false),
                destination,
            ))
        }
    };
    result
        .map(|()| "已发送表情粘贴按键".into())
        .map_err(|error| match error {
            tiez_core::error::AppError::Validation(message) => message,
            other => other.to_string(),
        })
}

pub fn copy_text(runtime: &'static tokio::runtime::Runtime, text: String) -> Result<(), String> {
    runtime
        .block_on(async move {
            tiez_core::services::clipboard_ops::set_plain_text_from_app(&text).await
        })
        .map_err(|e| e.to_string())
}

/// Budget the full JSON array before reading each file. MIME and base64 use
/// only JSON-safe ASCII, so no expansion by string escaping is possible.
pub fn encode_for_sync(core: &Core) -> Result<Option<String>, String> {
    let root = data_dir(core).join("emoji_favorites");
    let mut payload = String::from("[");
    let mut seen = std::collections::HashSet::new();
    for raw in registered(core)? {
        let path = Path::new(&raw);
        if !images::favorite_name(path) {
            continue;
        } // registered legacy display-only reference
        let (actual, id) = images::favorite_reference(&root, path)
            .filter(|(actual, _)| actual.file_name() == path.file_name())
            .ok_or("表情同步失败，受管收藏身份无法核对。")?;
        if !seen.insert((actual, id)) { continue; }
        let source = images::FavoriteSource::open(&root, path)
            .ok_or("表情同步失败，有受管收藏无法读取或超过 8 MiB，未发送部分集合。")?;
        let mime = match path.extension().and_then(|s| s.to_str()) {
            Some("png") => "image/png",
            Some("jpg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            _ => return Err("表情同步失败，受管扩展名无效。".into()),
        };
        let separator = usize::from(payload.len() > 1);
        let bytes = separator + 2 + "data:;base64,".len() + mime.len() + source.len.div_ceil(3) * 4;
        if bytes + payload.len() + 1 > MAX_SYNC_PAYLOAD_BYTES {
            return Err("表情同步失败，完整收藏编码超过 24 MiB，未上传部分集合。".into());
        }
        let image = source
            .read(false)
            .filter(|image| image.mime == mime)
            .ok_or("表情同步失败，收藏内容与受管名称不符，未上传部分集合。")?;
        payload
            .try_reserve_exact(bytes + 1)
            .map_err(|_| "表情同步失败，内存不足。")?;
        if separator != 0 {
            payload.push(',');
        }
        payload.push_str("\"data:");
        payload.push_str(mime);
        payload.push_str(";base64,");
        base64::engine::general_purpose::STANDARD.encode_string(image.bytes, &mut payload);
        payload.push('"');
    }
    payload.push(']');
    Ok((payload != "[]").then_some(payload))
}

pub fn payload_hash(payload: &str) -> i64 {
    let mut hasher = DefaultHasher::new();
    payload.hash(&mut hasher);
    hasher.finish() as i64
}

fn remote_items(raw: &str) -> Result<Vec<String>, String> {
    if raw.len() > MAX_SYNC_PAYLOAD_BYTES {
        return Err("表情同步数据超过 24 MiB。".into());
    }
    let items: Vec<String> = serde_json::from_str(raw).map_err(|_| "表情同步数据无效。")?;
    if items.is_empty() { return Err("不能用空集合确认表情同步。".into()); }
    Ok(items)
}

pub(super) fn validate_remote(raw: &str) -> Result<(), String> {
    for item in remote_items(raw)? {
        images::favorite_from_data_url(&item).ok_or("已有表情快照包含无法核对的图片，已停止覆盖。")?;
    }
    Ok(())
}

pub fn merge_remote(core: &Core, raw: &str) -> Result<(), String> {
    add_batch(
        core,
        remote_items(raw)?.into_iter().map(|item| {
            images::favorite_from_data_url(item.trim())
                .map(Some)
                .ok_or_else(|| "远端收藏格式或尺寸无效。".to_string())
        }),
    )?;
    Ok(())
}

fn persist(core: &Core, paths: &[String]) -> Result<(), String> {
    let json = serde_json::to_string(paths).map_err(|_| "无法编码收藏列表。")?;
    core.save_setting(FAVORITES_KEY.into(), json)
        .map_err(|_| "保存收藏设置失败。".into())
}

fn file_to_data_url(dir: &Path, path: &Path) -> Result<String, String> {
    let image = images::FavoriteSource::open(&dir.join("emoji_favorites"), path)
        .and_then(|source| source.read(true))
        .ok_or("无法核对收藏图片，文件缺失、损坏或超过 8 MiB。")?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(image.bytes);
    Ok(format!("data:{};base64,{b64}", image.mime))
}

pub fn data_dir(core: &Core) -> PathBuf {
    core.data_dir
        .0
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}
