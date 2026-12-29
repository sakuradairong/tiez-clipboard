//! Prepare an owned target on the ops thread. Only the host invokes the shell.
use crate::domain::models::is_sync_source;
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::services::clipboard::strip_sync_rich_markers;
use crate::{
    database,
    error::{AppError, AppResult},
    managed_file, Core,
};
use base64::Engine;
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 32;
const EXTENSIONS: &[&str] = &["txt", "html", "png", "jpg", "gif", "webp", "bmp"];

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.into())
}

impl Core {
    /// Resolve by signed ID again on the worker. Never select a path from
    /// a truncated preview, remote text or a temporary editing copy.
    pub fn reveal_entry(&self, id: i64, select: impl FnOnce(&OsStr) -> AppResult<()>) -> AppResult<()> {
        let entry = self.exportable_entry(id)?;
        if !entry.is_external || !matches!(entry.content_type.as_str(), "file" | "folder" | "directory" | "video" | "image") {
            return Err(invalid("此条目没有可定位的本地文件。"));
        }
        let path = self.external_path(&entry)?;
        if self.exportable_entry(id)? != entry {
            return Err(invalid("文件条目已改变，请重新选择。"));
        }
        select(path.as_os_str())
    }

    fn external_path(&self, entry: &database::ClipboardEntry) -> AppResult<PathBuf> {
        let image = entry.content_type == "image";
        if is_sync_source(&entry.source_app) && !image {
            return Err(invalid("同步的文件路径不能作为本地文件打开。"));
        }
        if image {
            managed_file::local_volume(Path::new(&entry.content))
                .map_err(|_| invalid("图片附件不在本地磁盘。"))?;
            let root = self.data_dir.0.lock().map_err(|_| invalid("无法读取附件目录。"))?.join("attachments");
            crate::services::local_image_resource::read_attachment(
                Path::new(&entry.content), &root, database::MAX_ENCODED_IMAGE_BYTES,
            ).ok_or_else(|| invalid("图片附件内容与受管文件名不符或无法读取。"))?;
        }
        local_path(&entry.content, image)
    }

    /// The caller only supplies the path of a worker-owned transfer record.
    pub fn reveal_transfer(&self, target: &Path, select: impl FnOnce(&OsStr) -> AppResult<()>) -> AppResult<()> {
        let text = target.to_str().filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| invalid("传输记录中的文件名无效。"))?;
        let path = local_path(text, false)?;
        if !path.is_file() { return Err(invalid("传输文件已不存在。")); }
        select(path.as_os_str())
    }

    pub fn open_local_folder(&self, folder: &Path, open: impl FnOnce(&OsStr) -> AppResult<()>) -> AppResult<()> {
        let text = folder.to_str().filter(|s| !s.chars().any(char::is_control))
            .ok_or_else(|| invalid("本地目录无效。"))?;
        let path = local_path(text, false)?;
        managed_file::directory(&path).map_err(|_| invalid("该本地目录不可用。"))?;
        open(path.as_os_str())
    }

    pub fn open_with_default(
        &self,
        id: i64,
        launch: impl FnOnce(&OsStr) -> AppResult<()>,
    ) -> AppResult<()> {
        // This snapshot checks both tag stores, reads the full payload by signed
        // ID and releases the session/connection guard before any filesystem I/O.
        let entry = self.exportable_entry(id)?;
        // Creating a managed copy or validating an attachment can take time.
        // Re-check both tag stores and the exact signed-ID payload at handoff.
        let launch = |target: &OsStr| {
            if self.exportable_entry(id)? != entry {
                return Err(invalid("打开前条目已改变，请重新选择。"));
            }
            launch(target)
        };
        let content = entry.content.as_str();
        let kind = entry.content_type.as_str();
        match kind {
            "url" | "link" => launch(OsStr::new(&network_url(content)?))?,
            // Pre-r11 captures classified mail links as plain text. Do not
            // reinterpret source code, HTML, or other schemes as links.
            "text" if content.trim_start().get(..7)
                .is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) =>
            {
                launch(OsStr::new(&network_url(content)?))?
            }
            "file" | "folder" | "directory" | "video" | "image" if entry.is_external => {
                let path = self.external_path(&entry)?;
                launch(path.as_os_str())?;
            }
            "image" => {
                let (header, payload) = content
                    .split_once(',')
                    .ok_or_else(|| invalid("图片数据无效。"))?;
                let ext = match header {
                    "data:image/png;base64" => "png",
                    "data:image/jpeg;base64" => "jpg",
                    "data:image/gif;base64" => "gif",
                    "data:image/webp;base64" => "webp",
                    "data:image/bmp;base64" => "bmp",
                    _ => return Err(invalid("不支持此图片格式。")),
                };
                if payload.len() > MAX_BYTES.div_ceil(3) * 4
                    || database::sync_inline_image_hash(content).is_none()
                {
                    return Err(invalid("图片损坏或超过尺寸限制。"));
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(payload)
                    .map_err(|_| invalid("图片解码失败。"))?;
                open_temp(&bytes, ext, launch)?;
            }
            "rich_text" | "html" => {
                let html = entry
                    .html_content
                    .as_deref()
                    .or((kind == "html").then_some(content))
                    .filter(|html| !html.trim().is_empty());
                if html.is_some_and(|html| html.len() > MAX_BYTES) {
                    return Err(invalid("富文本超过 16 MiB。"));
                }
                if let Some(html) = html
                    .and_then(strip_sync_rich_markers)
                    .filter(|s| !s.trim().is_empty())
                {
                    open_temp(inert_html(&html).as_bytes(), "html", launch)?;
                } else {
                    open_temp(content.as_bytes(), "txt", launch)?;
                }
            }
            "text" | "code" => open_temp(content.as_bytes(), "txt", launch)?,
            _ => return Err(invalid("无法确认此条目的文件来源或内容类型。")),
        }
        if id > 0 {
            let _ = self.db.repo.increment_use_count(id);
        }
        Ok(())
    }
}

fn network_url(raw: &str) -> AppResult<String> {
    if raw.len() > 8192 || raw.chars().any(char::is_control) {
        return Err(invalid("链接过长或含控制字符。"));
    }
    let forbidden = |s: &str| s.chars().any(char::is_control) || s.contains(['\\', '"']);
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    let normalized = if lower.starts_with("www.") {
        format!("https://{raw}")
    } else {
        raw.to_owned()
    };
    let lower = normalized.to_ascii_lowercase();
    if !["https://", "http://", "mailto:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || forbidden(&normalized)
        || urlencoding::decode(&normalized).map_or(true, |value| forbidden(&value))
    {
        return Err(invalid("只支持安全的 HTTP、HTTPS 或邮件链接。"));
    }
    let url = reqwest::Url::parse(&normalized).map_err(|_| invalid("链接格式无效。"))?;
    if url.as_str().len() > 8192 {
        return Err(invalid("规范化后的链接超过 8192 字节。"));
    }
    match url.scheme() {
        "http" | "https" if url.host_str().is_some() => Ok(url.into()),
        "mailto" if !url.path().is_empty() && !url.has_host() => Ok(url.into()),
        _ => Err(invalid("链接缺少主机或邮件地址。")),
    }
}

fn local_path(content: &str, image: bool) -> AppResult<PathBuf> {
    use std::path::Component;
    let raw = content.lines().next().unwrap_or_default();
    // Canonical local attachment paths can carry the extended drive prefix.
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let path = Path::new(raw);
    #[cfg(windows)]
    let drive_ok = matches!(path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
        && !raw[2..].contains(':');
    #[cfg(not(windows))]
    let drive_ok = path.is_absolute() && !raw.contains('\0');
    if !path.is_absolute()
        || !drive_ok
        || raw.chars().any(char::is_control)
        || managed_file::ambiguous_component(path)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(invalid("请选择有效的本地绝对路径。"));
    }
    let missing = |_| invalid("文件或文件夹不存在，或没有读取权限。");
    managed_file::local_volume(path).map_err(|_| invalid("仅支持本机磁盘上的文件和目录。"))?;
    if let Some(parent) = path.parent() {
        managed_file::directory(parent)
            .map_err(|_| invalid("文件所在目录不可读或包含重解析点。"))?;
    }
    let metadata = fs::symlink_metadata(path).map_err(missing)?;
    if managed_file::is_reparse(&metadata) {
        return Err(invalid("不允许打开重解析点。"));
    }
    if metadata.is_dir() && !image {
        fs::read_dir(path).map_err(missing)?;
    } else {
        let file = fs::File::open(path).map_err(missing)?;
        let resolved = managed_file::opened_path(&file).map_err(missing)?;
        let name = resolved
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| invalid("无法确认文件名。"))?;
        let ext = resolved
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let allowed = if image {
            matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
            )
        } else {
            matches!(
                ext.as_str(),
                "txt"
                    | "log"
                    | "md"
                    | "csv"
                    | "tsv"
                    | "json"
                    | "pdf"
                    | "rtf"
                    | "docx"
                    | "xlsx"
                    | "pptx"
                    | "odt"
                    | "ods"
                    | "odp"
                    | "epub"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "bmp"
                    | "tif"
                    | "tiff"
                    | "heic"
                    | "avif"
                    | "mp3"
                    | "wav"
                    | "flac"
                    | "ogg"
                    | "m4a"
                    | "aac"
                    | "wma"
                    | "opus"
                    | "mp4"
                    | "mkv"
                    | "avi"
                    | "mov"
                    | "wmv"
                    | "flv"
                    | "webm"
                    | "m4v"
                    | "mpeg"
                    | "mpg"
            )
        };
        if !metadata.is_file()
            || !allowed
            || name.ends_with([' ', '.'])
            || !path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|raw| raw.eq_ignore_ascii_case(name))
            || raw.ends_with(['/', '\\'])
        {
            return Err(invalid(
                "出于安全考虑，不直接打开程序、脚本、文件名不一致或未列入白名单的文件。",
            ));
        }
    }
    Ok(path.to_owned())
}

// Reconstruct only simple formatting. Never forward clipboard attributes,
// active content, private format markers or remote resources to the browser.
fn inert_html(mut input: &str) -> String {
    let mut output = String::from(
        r#"<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; base-uri 'none'; form-action 'none'">"#,
    );
    while let Some((text, rest)) = input.split_once('<') {
        output.push_str(text);
        let Some((tag, after)) = rest.split_once('>') else {
            output.push_str("&lt;");
            output.push_str(&rest.replace('<', "&lt;"));
            return output;
        };
        let name = tag
            .trim_start_matches('/')
            .split_ascii_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "br" | "p"
                | "div"
                | "span"
                | "b"
                | "strong"
                | "i"
                | "em"
                | "u"
                | "s"
                | "blockquote"
                | "pre"
                | "code"
                | "ul"
                | "ol"
                | "li"
                | "table"
                | "tr"
                | "th"
                | "td"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        ) {
            output.push('<');
            if tag.starts_with('/') {
                output.push('/');
            }
            output.push_str(&name);
            output.push('>');
        }
        input = after;
    }
    output.push_str(input);
    output
}

fn open_temp(
    bytes: &[u8],
    ext: &str,
    launch: impl FnOnce(&OsStr) -> AppResult<()>,
) -> AppResult<()> {
    if bytes.len() > MAX_BYTES || !EXTENSIONS.contains(&ext) {
        return Err(invalid("临时文件格式无效或超过 16 MiB。"));
    }
    let temp = std::env::temp_dir();
    managed_file::local_volume(&temp).map_err(|_| invalid("临时目录必须位于本机磁盘。"))?;
    let root = managed_file::directory(&temp).map_err(|_| invalid("无法确认临时目录。"))?;
    let _lease = managed_file::lease_directory(&root).map_err(|_| invalid("无法固定临时目录。"))?;
    let dir = temp.join("TieZ-GPUI-Open");
    match fs::create_dir(root.join("TieZ-GPUI-Open")) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(invalid("无法创建临时打开目录。")),
    }
    let verified = managed_file::directory(&dir).map_err(|_| invalid("无法确认临时打开目录的安全性。"))?;
    if verified != root.join("TieZ-GPUI-Open") { return Err(invalid("临时打开目录已改变。")); }
    let _folder = managed_file::lease_directory(&verified).map_err(|_| invalid("无法固定临时打开目录。"))?;
    trim_temp(&dir).map_err(|err| invalid(if err.kind() == std::io::ErrorKind::StorageFull {
        "临时副本已达上限，有身份不符、无法核对或被占用的旧副本，请检查后重试。"
    } else {
        "无法枚举临时目录，请检查访问权限后重试。"
    }))?;
    let nonce = uuid::Uuid::new_v4().simple();
    let staging = dir.join(format!(".{nonce}.pending"));
    let mut owned = managed_file::OwnedFile::create(&dir, &staging)
        .map_err(|e| invalid(if e.kind() == std::io::ErrorKind::Other {
            "无法创建或核对临时文件，暂存副本可能未清理。"
        } else {
            "无法新建临时文件。"
        }))?;
    let prepared = (|| -> std::io::Result<_> {
        let identity = managed_file::identity(&owned.file)?;
        owned.file.write_all(bytes)?;
        owned.file.flush()?;
        let name = format!("clip-{nonce}-{identity:032x}.{ext}");
        owned.rename(OsStr::new(&name))?;
        Ok((dir.join(name), identity))
    })();
    let Ok((path, identity)) = prepared else {
        return Err(invalid(if owned.delete().is_err() {
            "临时文件写入失败，暂存文件清理也失败。"
        } else {
            "临时文件写入失败，已清理暂存文件。"
        }));
    };
    drop(owned);
    // Keep the checked file pinned through the entire shell handoff.
    let handoff = (|| {
        let file = managed_file::open_image_source(&dir, &path)
            .map_err(|_| invalid("无法确认临时副本的文件身份。"))?;
        if managed_file::identity(&file).ok() != Some(identity) || managed_file::require_single_link(&file).is_err() {
            return Err(invalid("临时副本已被替换。"));
        }
        launch(path.as_os_str())
    })();
    if let Err(error) = handoff {
        if managed_file::remove_identical(&dir, &path, identity).is_err() {
            return Err(invalid("打开失败，临时副本身份已变化或无法清理。"));
        }
        return Err(error);
    }
    Ok(())
}

fn trim_temp(dir: &Path) -> std::io::Result<()> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        let name = path
            .file_stem()
            .and_then(OsStr::to_str)
            .and_then(|s| s.strip_prefix("clip-"));
        let Some((nonce, identity)) = name.and_then(|name| name.split_once('-')) else {
            continue;
        };
        if ![nonce, identity]
            .iter()
            .all(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            || !path
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|ext| EXTENSIONS.contains(&ext))
        {
            continue;
        }
        let Ok(id) = u128::from_str_radix(identity, 16) else {
            continue;
        };
        files.push((item.metadata().and_then(|m| m.modified()).ok(), path, id));
    }
    files.sort_unstable();
    let mut remaining = files.len();
    let (mut changed, mut unavailable) = (0, 0);
    for (time, path, id) in files {
        if remaining < MAX_FILES
            && !time.and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= Duration::from_secs(86400))
        {
            continue;
        }
        // A replaced or busy file consumes a slot, but must not prevent
        // reclamation of the next oldest verified export.
        match managed_file::remove_identical(dir, &path, id) {
            Ok(()) => remaining -= 1,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => changed += 1,
            Err(_) => unavailable += 1,
        }
    }
    if changed + unavailable > 0 {
        eprintln!("临时副本清理保留了 {changed} 份身份不符及 {unavailable} 份无法处理的文件。");
    }
    if remaining >= MAX_FILES { return Err(std::io::ErrorKind::StorageFull.into()); }
    Ok(())
}
