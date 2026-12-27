use crate::app_state::AppDataDir;
use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::managed_file;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BACKUP_FORMAT_VERSION: u32 = 1;
const MANIFEST_NAME: &str = "manifest.json";
const DATABASE_NAME: &str = "clipboard.db";
pub(crate) const PENDING_BACKUP_NAME: &str = ".tiez-restore-pending.tiez-backup";
const MAX_RESTORE_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupFileEntry {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupManifest {
    format_version: u32,
    app_version: String,
    created_at: i64,
    source_data_path: String,
    entry_count: i64,
    files: Vec<BackupFileEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub format_version: u32,
    pub app_version: String,
    pub created_at: i64,
    pub entry_count: i64,
    pub file_count: usize,
    pub total_bytes: u64,
    pub path: String,
    #[serde(skip)]
    approval: Option<std::sync::Arc<Approval>>,
}

struct Approval {
    file_id: u128,
    manifest: BackupManifest,
}

impl std::fmt::Debug for Approval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Approval")
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn io_error(context: &str, err: impl std::fmt::Display) -> AppError {
    AppError::IO(format!("{context}: {err}"))
}

fn normalize_archive_path(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

// The allowlist must also hold after name resolution. A junction below
// attachments, or a hard link to the active search cache, is not an asset.
fn backup_source(path: &Path) -> AppResult<File> {
    if managed_file::ambiguous_component(path)
        || path.file_name().is_none_or(|name| name.to_string_lossy().contains(':'))
    {
        return Err(AppError::Validation("备份来源路径不明确。".into()));
    }
    let parent = path.parent().ok_or_else(|| AppError::Validation("无效的备份来源。".into()))?;
    let file = managed_file::open_image_source(parent, path)
        .map_err(|err| io_error("无法安全读取备份来源", err))?;
    managed_file::require_single_link(&file)
        .map_err(|_| AppError::Validation("备份来源包含多重链接，已停止备份。".into()))?;
    Ok(file)
}

#[cfg(test)]
fn hash_file(path: &Path) -> AppResult<(u64, String)> {
    let mut file = backup_source(path)?;
    hash_reader(&mut file)
}

fn hash_reader(file: &mut File) -> AppResult<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| io_error("无法计算文件校验值", err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((size, format!("{:x}", hasher.finalize())))
}

fn collect_directory_files(
    root: &Path,
    relative: &Path,
    output: &mut Vec<(PathBuf, String)>,
) -> AppResult<()> {
    if relative.components().count() > 64 {
        return Err(AppError::Validation("备份来源目录嵌套过深。".into()));
    }
    let directory = root.join(relative);
    match fs::symlink_metadata(&directory) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(m) if m.is_dir() && !managed_file::is_reparse(&m) => {}
        _ => return Err(AppError::Validation("备份来源目录无法确认，已停止备份。".into())),
    }
    let directory = managed_file::directory(&directory).map_err(|err| io_error("无法核对备份来源目录", err))?;
    for entry in fs::read_dir(&directory).map_err(|err| io_error("无法读取数据目录", err))?
    {
        let entry = entry.map_err(|err| io_error("无法读取数据目录项", err))?;
        let relative_path = relative.join(entry.file_name());
        let metadata = fs::symlink_metadata(entry.path()).map_err(|err| io_error("无法读取数据文件类型", err))?;
        if managed_file::is_reparse(&metadata) {
            return Err(AppError::Validation("备份来源包含重定向，请先核对附件或收藏目录。".into()));
        }
        if metadata.is_dir() {
            if entry.file_name().eq_ignore_ascii_case(crate::infrastructure::repository::search_index::DIRECTORY) {
                return Err(AppError::Validation("备份来源中嵌套了搜索缓存目录，请检查数据目录。".into()));
            }
            collect_directory_files(root, &relative_path, output)?;
        } else if metadata.is_file() {
            if output.len() >= 100_000 {
                return Err(AppError::Validation("备份文件过多，无法生成受限清单。".into()));
            }
            output.push((entry.path(), normalize_archive_path(&relative_path)));
        }
    }
    Ok(())
}

fn info_from_manifest(manifest: &BackupManifest, path: &Path) -> BackupInfo {
    BackupInfo {
        format_version: manifest.format_version,
        app_version: manifest.app_version.clone(),
        created_at: manifest.created_at,
        entry_count: manifest.entry_count,
        file_count: manifest.files.len(),
        total_bytes: manifest.files.iter().map(|file| file.size).sum(),
        path: path.to_string_lossy().to_string(),
        approval: None,
    }
}

fn validated_backup_path(raw: &str) -> AppResult<PathBuf> {
    let invalid = || AppError::Validation("备份包含不安全路径".to_string());
    // Backups use '/' on every platform. Validate Windows semantics even when
    // inspecting an archive on another host (prefixes, ADS and device names).
    if raw.is_empty() || raw.contains('\\') {
        return Err(invalid());
    }
    let parts: Vec<&str> = raw.split('/').collect();
    if !(parts.len() == 1 && parts[0] == DATABASE_NAME)
        && !(parts.len() > 1 && matches!(parts[0], "attachments" | "emoji_favorites"))
    {
        return Err(invalid());
    }
    for part in &parts {
        if part.is_empty()
            || part.eq_ignore_ascii_case(crate::infrastructure::repository::search_index::DIRECTORY)
            || matches!(*part, "." | "..")
            || part.ends_with('.')
            || part.ends_with(' ')
            || part
                .chars()
                .any(|ch| ch.is_control() || "<>:\"|?*".contains(ch))
        {
            return Err(invalid());
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let numbered_device = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
        ) || numbered_device
        {
            return Err(invalid());
        }
    }
    let path = PathBuf::from(raw);
    if path
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(invalid());
    }
    Ok(path)
}

#[cfg(test)]
fn read_and_validate_manifest(path: &Path, verify_hashes: bool) -> AppResult<BackupManifest> {
    manifest_from(&mut backup_source(path)?, verify_hashes)
}

fn manifest_from(file: &mut File, verify_hashes: bool) -> AppResult<BackupManifest> {
    if file.metadata()?.len() > MAX_RESTORE_BYTES + 128 * 1024 * 1024 {
        return Err(AppError::Validation("备份压缩包超过安全限制。".into()));
    }
    file.rewind().map_err(|e| io_error("无法定位备份文件", e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|err| AppError::Validation(format!("备份文件格式无效: {err}")))?;
    let manifest: BackupManifest = {
        let mut entry = archive
            .by_name(MANIFEST_NAME)
            .map_err(|_| AppError::Validation("备份缺少 manifest.json".to_string()))?;
        if entry.size() > MAX_MANIFEST_BYTES {
            return Err(AppError::Validation("备份清单超过安全限制".to_string()));
        }
        let mut json = String::new();
        entry.by_ref().take(MAX_MANIFEST_BYTES + 1)
            .read_to_string(&mut json)
            .map_err(|err| io_error("无法读取备份清单", err))?;
        if json.len() as u64 != entry.size() { return Err(AppError::Validation("备份清单大小不匹配。".into())); }
        serde_json::from_str(&json)
            .map_err(|err| AppError::Validation(format!("备份清单无效: {err}")))?
    };

    if manifest.format_version != BACKUP_FORMAT_VERSION {
        return Err(AppError::Validation(format!(
            "不支持的备份格式版本: {}",
            manifest.format_version
        )));
    }
    if !manifest.files.iter().any(|file| file.path == DATABASE_NAME) {
        return Err(AppError::Validation("备份缺少剪贴板数据库".to_string()));
    }
    if manifest.files.len() + 1 != archive.len() {
        return Err(AppError::Validation("备份中存在未列入清单的文件或路径重复。".into()));
    }
    let total_bytes = manifest.files.iter().try_fold(0_u64, |total, entry| {
        total
            .checked_add(entry.size)
            .ok_or_else(|| AppError::Validation("备份解压后体积超过安全限制".to_string()))
    })?;
    if total_bytes > MAX_RESTORE_BYTES {
        return Err(AppError::Validation(
            "备份解压后体积超过安全限制".to_string(),
        ));
    }

    let mut seen = HashSet::new();
    for expected in &manifest.files {
        validated_backup_path(&expected.path)?;
        if !seen.insert(expected.path.to_lowercase()) {
            return Err(AppError::Validation("备份包含重复路径".to_string()));
        }
        let mut entry = archive
            .by_name(&expected.path)
            .map_err(|_| AppError::Validation(format!("备份缺少文件: {}", expected.path)))?;
        if entry.is_dir() || entry.size() != expected.size {
            return Err(AppError::Validation(format!(
                "备份文件大小不匹配: {}",
                expected.path
            )));
        }
        if verify_hashes {
            let mut hasher = Sha256::new();
            let bytes = std::io::copy(&mut entry.by_ref().take(expected.size + 1), &mut hasher)
                .map_err(|err| io_error("无法校验备份内容", err))?;
            if bytes != expected.size { return Err(AppError::Validation("备份文件大小不匹配。".into())); }
            let actual = format!("{:x}", hasher.finalize());
            if actual != expected.sha256 {
                return Err(AppError::Validation(format!(
                    "备份文件校验失败: {}",
                    expected.path
                )));
            }
        }
    }
    Ok(manifest)
}

fn validate_database(path: &Path) -> AppResult<()> {
    validate_open_database(Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

fn validate_committed_database(path: &Path) -> AppResult<()> {
    validate_open_database(immutable_database(path)?)
}

fn immutable_database(path: &Path) -> AppResult<Connection> {
    let raw = path.to_str().ok_or_else(|| AppError::Validation("恢复数据库路径无效".into()))?;
    #[cfg(windows)]
    let raw = if let Some(p) = raw.strip_prefix(r"\\?\UNC\") { format!(r"\\{p}") }
        else { raw.strip_prefix(r"\\?\").unwrap_or(raw).to_owned() };
    #[cfg(windows)]
    let raw = raw.replace('\\', "/");
    let mut uri = String::from("file:");
    if raw.starts_with("//") || !raw.starts_with('/') { uri.push('/'); }
    if raw.starts_with("//") { uri.push('/'); }
    let escaped = urlencoding::encode(&raw).replace("%2F", "/").replace("%3A", ":");
    uri.push_str(&escaped);
    uri.push_str("?mode=ro&immutable=1");
    Ok(Connection::open_with_flags(uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI)?)
}

fn validate_open_database(conn: Connection) -> AppResult<()> {
    let quick_check: String = conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    if quick_check != "ok" {
        return Err(AppError::Validation(format!(
            "备份数据库完整性检查失败: {quick_check}"
        )));
    }
    let has_history: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='clipboard_history')",
        [],
        |row| row.get(0),
    )?;
    if !has_history {
        return Err(AppError::Validation("备份数据库缺少历史记录表".to_string()));
    }
    Ok(())
}

#[cfg(test)]
fn extract_backup(path: &Path, destination: &Path, manifest: &BackupManifest) -> AppResult<()> {
    extract_from(&mut backup_source(path)?, destination, manifest)
}

fn extract_from(file: &mut File, destination: &Path, manifest: &BackupManifest) -> AppResult<()> {
    let safe_paths = manifest
        .files
        .iter()
        .map(|entry| validated_backup_path(&entry.path))
        .collect::<AppResult<Vec<_>>>()?;
    fs::create_dir_all(destination).map_err(|err| io_error("无法创建恢复暂存目录", err))?;
    file.rewind().map_err(|e| io_error("无法定位待恢复备份", e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|err| AppError::Validation(format!("备份文件格式无效: {err}")))?;
    for (expected, relative) in manifest.files.iter().zip(safe_paths) {
        let mut entry = archive
            .by_name(&expected.path)
            .map_err(|_| AppError::Validation(format!("备份缺少文件: {}", expected.path)))?;
        let output = destination.join(relative);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|err| io_error("无法创建恢复目录", err))?;
        }
        let parent = output.parent().ok_or_else(|| AppError::Validation("恢复路径无效。".into()))?;
        let mut writer = managed_file::create_new(parent, &output).map_err(|err| io_error("无法写入恢复文件", err))?;
        let bytes = std::io::copy(&mut entry.by_ref().take(expected.size + 1), &mut writer)
            .map_err(|err| io_error("无法解压恢复文件", err))?;
        if bytes != expected.size { return Err(AppError::Validation("恢复文件大小不匹配。".into())); }
    }
    validate_database(&destination.join(DATABASE_NAME))
}

/// Publish only a new leaf. A concurrent export, an existing pending restore
/// or even a dangling link at the requested name must win over this write.
fn publish_archive<T>(
    destination: &Path, write: impl FnOnce(&mut File) -> AppResult<T>,
) -> AppResult<T> {
    let invalid = || AppError::Validation("备份路径无效，或目标已有文件、链接或待恢复备份。".into());
    let name = destination.file_name().ok_or_else(invalid)?;
    if name.to_string_lossy().contains(':') || managed_file::ambiguous_component(destination) {
        return Err(invalid());
    }
    let root = managed_file::directory(destination.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
    #[cfg(windows)]
    let _lease = managed_file::lease_directory(&root).map_err(|_| invalid())?;
    if !matches!(fs::symlink_metadata(root.join(name)), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Err(invalid());
    }
    let path = root.join(format!(".tiez-backup-{}.tmp", uuid::Uuid::new_v4()));
    #[cfg(windows)]
    {
        let mut stage = managed_file::OwnedFile::create(&root, &path)
            .map_err(|e| io_error("无法创建备份暂存文件", e))?;
        let result = (|| {
            let result = write(&mut stage.file)?;
            stage.file.sync_all().map_err(|e| io_error("暂存备份未能落盘", e))?;
            managed_file::require_single_link(&stage.file).map_err(|_| invalid())?;
            stage.rename(name).map_err(|_| invalid())?;
            Ok(result)
        })();
        if result.is_err() { stage.delete().map_err(|e| io_error("无法清理备份暂存文件", e))?; }
        result
    }
    #[cfg(not(windows))]
    {
        let mut file = managed_file::create_new(&root, &path).map_err(|_| invalid())?;
        let result = write(&mut file).and_then(|value| {
            file.sync_all().map_err(|_| invalid())?;
            fs::hard_link(&path, root.join(name)).map_err(|_| invalid())?;
            Ok(value)
        });
        drop(file);
        managed_file::remove(&root, &path).map_err(|_| invalid())?;
        result
    }
}

pub fn create_backup(
    state: &DbState,
    app_data: &AppDataDir,
    destination: String,
    app_version: &str,
) -> AppResult<BackupInfo> {
    let destination = PathBuf::from(destination.trim());
    if destination.as_os_str().is_empty() {
        return Err(AppError::Validation("未选择备份保存位置".to_string()));
    }
    let data_dir = app_data
        .0
        .lock()
        .map_err(|err| AppError::Internal(err.to_string()))?
        .clone();
    let parent = destination.parent().ok_or_else(|| AppError::Validation("备份保存路径无效。".into()))?;
    let parent = managed_file::directory(parent)
        .map_err(|_| AppError::Validation("请选择已存在的本机备份目录，不能使用重定向路径。".into()))?;
    let data_root = managed_file::directory(&data_dir).map_err(|_| AppError::Validation("数据目录无法确认。".into()))?;
    let normalized = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let root_key = normalized(&data_root);
    let parent_key = normalized(&parent);
    if [crate::infrastructure::repository::search_index::DIRECTORY, "exchange", "attachments", "emoji_favorites"]
        .iter().any(|child| parent_key.starts_with(root_key.join(child)))
        || destination.file_name().is_some_and(|n| n.eq_ignore_ascii_case(PENDING_BACKUP_NAME)) {
        return Err(AppError::Validation("备份文件不能保存在 TieZ 管理的缓存、交换或附件目录内。".into()));
    }

    #[cfg(windows)]
    managed_file::local_volume(&std::env::temp_dir()).map_err(|_| AppError::IO("临时快照只能在本机磁盘生成。".into()))?;
    let temp_root = managed_file::directory(&std::env::temp_dir()).map_err(|_| AppError::IO("临时目录无法确认。".into()))?
        .join(format!("tiez-backup-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&temp_root).map_err(|err| io_error("无法创建备份暂存目录", err))?;
    #[cfg(windows)]
    let temp_lease = managed_file::lease_directory(&temp_root).map_err(|_| AppError::IO("无法固定备份暂存目录。".into()))?;
    let snapshot = temp_root.join(DATABASE_NAME);
    let initial = managed_file::create_new(&temp_root, &snapshot)?;
    let identity = managed_file::identity(&initial)?;
    let result = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
            opts.share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0);
        }
        let pinned = managed_file::open(&temp_root, &snapshot, &mut opts)?;
        drop(initial);
        if managed_file::identity(&pinned)? != identity {
            return Err(AppError::IO("无法确认临时快照。".into()));
        }
        let reader = state.repo.index.backup_reader()
            .ok_or_else(|| AppError::Database("无法获取当前历史的只读快照，请稍后重试。".into()))?;
        reader.execute("VACUUM INTO ?1", [snapshot.to_string_lossy().as_ref()])?;
        drop(reader);
        let _stable = backup_source(&snapshot)?;
        let entry_count = immutable_database(&snapshot)?.query_row(
            "SELECT COUNT(*) FROM clipboard_history", [], |row| row.get(0),
        )?;
        publish_archive(&destination, |archive_file| {
            let mut sources = vec![(snapshot.clone(), DATABASE_NAME.to_string())];
            collect_directory_files(&data_dir, Path::new("attachments"), &mut sources)?;
            collect_directory_files(&data_dir, Path::new("emoji_favorites"), &mut sources)?;
            let mut files = Vec::with_capacity(sources.len());
            let mut total = 0u64;
            let mut zip = ZipWriter::new(archive_file);
            let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (source, path) in sources {
                validated_backup_path(&path)?;
                let mut reader = backup_source(&source)?;
                let (size, sha256) = hash_reader(&mut reader)?;
                total = total.saturating_add(size);
                if total > MAX_RESTORE_BYTES { return Err(AppError::Validation("备份过大，无法安全还原。".into())); }
                reader.rewind().map_err(|e| io_error("无法重新定位备份来源", e))?;
                zip.start_file(&path, options.large_file(size > u32::MAX as u64))
                    .map_err(|e| io_error("无法写入备份条目", e))?;
                if std::io::copy(&mut reader, &mut zip).map_err(|e| io_error("无法写入备份内容", e))? != size {
                    return Err(AppError::IO("备份期间来源大小发生变化。".into()));
                }
                files.push(BackupFileEntry { path, size, sha256 });
            }
            let manifest = BackupManifest {
                format_version: BACKUP_FORMAT_VERSION, app_version: app_version.to_string(), created_at: now_ms(),
                source_data_path: data_dir.to_string_lossy().to_string(), entry_count, files,
            };
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|_| AppError::Internal("无法生成备份清单。".into()))?;
            if json.len() as u64 > MAX_MANIFEST_BYTES { return Err(AppError::Validation("备份清单过大。".into())); }
            zip.start_file(MANIFEST_NAME, options).map_err(|e| io_error("无法写入备份清单", e))?;
            zip.write_all(&json).map_err(|e| io_error("无法写入备份清单", e))?;
            zip.finish().map_err(|e| io_error("无法完成备份", e))?;
            Ok(info_from_manifest(&manifest, &destination))
        })
    })();
    #[cfg(windows)]
    {
        let cleanup = managed_file::remove_identical(&temp_root, &snapshot, identity);
        drop(temp_lease);
        if cleanup.is_err() {
            return Err(AppError::IO(if result.is_ok() {
                "备份已写入，但无法安全移除临时数据库快照，请检查临时目录中的 tiez-backup 文件夹。"
            } else {
                "备份失败，临时数据库快照可能仍在临时目录中的 tiez-backup 文件夹。"
            }.into()));
        }
    }
    #[cfg(not(windows))]
    if backup_source(&snapshot).is_ok_and(|f| managed_file::identity(&f).ok() == Some(identity)) {
        let _ = managed_file::remove(&temp_root, &snapshot);
    }
    let _ = fs::remove_dir(&temp_root);
    result
}

pub fn inspect_backup(path: String) -> AppResult<BackupInfo> {
    let path = PathBuf::from(path.trim());
    let mut file = backup_source(&path)?;
    let manifest = manifest_from(&mut file, true)?;
    let mut info = info_from_manifest(&manifest, &path);
    info.approval = Some(std::sync::Arc::new(Approval {
        file_id: managed_file::identity(&file)?, manifest,
    }));
    Ok(info)
}

pub fn schedule_backup_restore(
    app_data: &AppDataDir,
    approved: &BackupInfo,
) -> AppResult<BackupInfo> {
    let source = PathBuf::from(&approved.path);
    let mut checked = backup_source(&source)?;
    let manifest = manifest_from(&mut checked, true)?;
    let file_id = managed_file::identity(&checked)?;
    if !approved.approval.as_ref().is_some_and(|a| a.file_id == file_id && a.manifest == manifest) {
        return Err(AppError::Validation("备份文件在确认期间已变化，请重新读取并核对。".into()));
    }
    let data_dir = app_data
        .0
        .lock()
        .map_err(|err| AppError::Internal(err.to_string()))?
        .clone();
    let pending = data_dir.join(PENDING_BACKUP_NAME);
    checked.rewind().map_err(|e| io_error("无法重新定位备份来源", e))?;
    publish_archive(&pending, |stage| {
        std::io::copy(&mut checked, stage).map_err(|e| io_error("无法暂存待恢复备份", e))?;
        Ok(())
    })?;
    Ok(info_from_manifest(&manifest, &source))
}

pub(crate) const RESTORE_JOURNAL: &str = ".tiez-restore-state.json";
const RESTORE_ITEMS: [&str; 5] = [
    DATABASE_NAME, "clipboard.db-wal", "clipboard.db-shm", "attachments", "emoji_favorites",
];
const INSTALL_ITEMS: [&str; 3] = [DATABASE_NAME, "attachments", "emoji_favorites"];

#[derive(Deserialize, Serialize)]
struct RestorePlan {
    id: String,
    old_present: [bool; RESTORE_ITEMS.len()],
    new_present: [bool; INSTALL_ITEMS.len()],
}

fn present(path: &Path, directory: bool) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !crate::managed_file::is_reparse(&metadata)
            && if directory { metadata.is_dir() } else { metadata.is_file() } => Ok(true),
        Ok(_) => Err(std::io::Error::other("Unexpected type or redirected restore path")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn is_restore_dir(name: &str) -> bool {
    matches!(name, "attachments" | "emoji_favorites")
}

fn rename_durable(source: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
        let wide = |path: &Path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let source = wide(source);
        let destination = wide(destination);
        unsafe { MoveFileExW(PCWSTR(source.as_ptr()), PCWSTR(destination.as_ptr()), MOVEFILE_WRITE_THROUGH) }
            .map_err(std::io::Error::other)
    }
    #[cfg(not(windows))]
    {
        if destination.try_exists()? {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "Restore destination exists"));
        }
        fs::rename(source, destination)?;
        File::open(source.parent().ok_or_else(|| std::io::Error::other("Missing restore parent"))?)?.sync_all()?;
        File::open(destination.parent().ok_or_else(|| std::io::Error::other("Missing restore parent"))?)?.sync_all()
    }
}

fn publish_restore_marker(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = File::create_new(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    rename_durable(&temporary, path)
}

fn move_restore_item(source: &Path, destination: &Path, directory: bool) -> std::io::Result<()> {
    if !present(source, directory)? || present(destination, directory)? {
        return Err(std::io::Error::other("Restore source or destination does not match the plan"));
    }
    rename_durable(source, destination)?;
    if present(source, directory)? || !present(destination, directory)? {
        return Err(std::io::Error::other("Restore move could not be verified"));
    }
    Ok(())
}

impl RestorePlan {
    fn staging(&self, root: &Path) -> PathBuf {
        root.join(format!(".tiez-restore-staging-{}", self.id))
    }

    fn rollback(&self, root: &Path) -> PathBuf {
        root.join(format!("restore-rollback-{}", self.id))
    }

    fn install(&self, root: &Path) -> std::io::Result<()> {
        let staging = crate::managed_file::directory(&self.staging(root))?;
        let rollback = crate::managed_file::directory(&self.rollback(root))?;
        for (name, expected) in RESTORE_ITEMS.into_iter().zip(self.old_present) {
            let current = root.join(name);
            if present(&current, is_restore_dir(name))? != expected {
                return Err(std::io::Error::other("Current restore files changed before install"));
            }
            if expected { move_restore_item(&current, &rollback.join(name), is_restore_dir(name))?; }
        }
        publish_restore_marker(&rollback.join("installing"), b"installing\n")?;
        for (name, expected) in INSTALL_ITEMS.into_iter().zip(self.new_present) {
            let source = staging.join(name);
            if present(&source, is_restore_dir(name))? != expected {
                return Err(std::io::Error::other("Staged restore files changed before install"));
            }
            if expected { move_restore_item(&source, &root.join(name), is_restore_dir(name))?; }
        }
        self.verify_installed(root)?;
        publish_restore_marker(&rollback.join("committed"), b"committed\n")
    }

    fn verify_installed(&self, root: &Path) -> std::io::Result<()> {
        if !self.new_present[0] {
            return Err(std::io::Error::other("Restore plan lacks the main database"));
        }
        let verify_layout = || -> std::io::Result<()> {
            for name in RESTORE_ITEMS {
                let expected = INSTALL_ITEMS.iter().position(|&item| item == name)
                    .is_some_and(|index| self.new_present[index]);
                if present(&root.join(name), is_restore_dir(name))? != expected {
                    return Err(std::io::Error::other("Restore database and attachment layout could not be verified"));
                }
            }
            Ok(())
        };
        verify_layout()?;
        validate_committed_database(&root.join(DATABASE_NAME)).map_err(std::io::Error::other)?;
        verify_layout()
    }

    fn recover(&self, root: &Path) -> std::io::Result<bool> {
        let rollback = crate::managed_file::directory(&self.rollback(root))?;
        let committed = present(&rollback.join("committed"), false)?;
        if committed {
            self.verify_installed(root)?;
        } else {
            let staging = crate::managed_file::directory(&self.staging(root))?;
            if present(&rollback.join("installing"), false)? {
                // The new copy is either still staged, or was moved to the
                // live location. Move it back before reinstating the old copy.
                for (name, expected) in INSTALL_ITEMS.into_iter().zip(self.new_present) {
                    let source = staging.join(name);
                    if expected && !present(&source, is_restore_dir(name))? {
                        move_restore_item(&root.join(name), &source, is_restore_dir(name))?;
                    }
                }
            }
            for (name, expected) in RESTORE_ITEMS.into_iter().zip(self.old_present) {
                let saved = rollback.join(name);
                let live = root.join(name);
                let directory = is_restore_dir(name);
                if present(&saved, directory)? {
                    if !expected { return Err(std::io::Error::other("Unexpected rollback file")); }
                    move_restore_item(&saved, &live, directory)?;
                }
                if present(&live, directory)? != expected {
                    return Err(std::io::Error::other("Rollback could not be verified"));
                }
            }
        }

        // A crash after consumption must never reapply the same archive.
        // Preserve the archive and the journal in the rollback directory.
        let pending = root.join(PENDING_BACKUP_NAME);
        let consumed = rollback.join("pending-archive.tiez-backup");
        match (present(&pending, false)?, present(&consumed, false)?) {
            (true, false) => move_restore_item(&pending, &consumed, false)?,
            (false, true) => {}
            _ => return Err(std::io::Error::other("Restore archive consumption is uncertain")),
        }
        move_restore_item(&root.join(RESTORE_JOURNAL), &rollback.join("restore-plan.json"), false)?;
        Ok(committed)
    }
}

pub fn apply_pending_restore(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !present(&data_dir.join(RESTORE_JOURNAL), false)?
        && !present(&data_dir.join(PENDING_BACKUP_NAME), false)?
    {
        return Ok(());
    }
    let root = crate::managed_file::directory(data_dir)?;
    let journal = root.join(RESTORE_JOURNAL);
    let pending = root.join(PENDING_BACKUP_NAME);
    if present(&journal, false)? {
        let mut json = Vec::new();
        File::open(&journal)?.take(4097).read_to_end(&mut json)?;
        if json.len() > 4096 { return Err(std::io::Error::other("Restore journal is too large").into()); }
        let plan: RestorePlan = serde_json::from_slice(&json)?;
        if uuid::Uuid::parse_str(&plan.id)?.to_string() != plan.id {
            return Err(std::io::Error::other("Invalid restore journal identifier").into());
        }
        if plan.recover(&root)? { return Ok(()); }
        return Err(std::io::Error::other("Interrupted restore rolled back. The original database and the restore materials were kept.").into());
    }
    if !present(&pending, false)? { return Ok(()); }
    let id = uuid::Uuid::new_v4().to_string();
    let mut plan = RestorePlan { id: id.clone(), old_present: [false; RESTORE_ITEMS.len()], new_present: [false; INSTALL_ITEMS.len()] };
    let staging = plan.staging(&root);
    let prepare = (|| -> AppResult<()> {
        let mut source = backup_source(&pending)?;
        let manifest = manifest_from(&mut source, true)?;
        fs::create_dir(&staging).map_err(|err| io_error("Cannot create restore staging directory", err))?;
        extract_from(&mut source, &staging, &manifest)?;
        drop(source);
        let staged_db = staging.join(DATABASE_NAME);
        let old_base = PathBuf::from(&manifest.source_data_path);
        crate::relocate::rewrite_attachment_paths_in_db(&staged_db, &old_base, data_dir)?;
        crate::relocate::rewrite_emoji_favorites_in_db(&staged_db, &old_base, data_dir)?;
        crate::relocate::rewrite_custom_background_in_db(&staged_db, &old_base, data_dir)?;
        let conn = Connection::open_with_flags(&staged_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let (busy, remaining, checkpointed): (i64, i64, i64) = conn.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE)", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if busy != 0 || remaining != checkpointed {
            return Err(AppError::Database("暂存数据库未能完成 WAL 收尾。".into()));
        }
        conn.close().map_err(|(_, err)| AppError::from(err))?;
        for name in ["clipboard.db-wal", "clipboard.db-shm"] {
            if present(&staging.join(name), false)? {
                return Err(AppError::Database("暂存数据库存在未验证的 WAL 或 SHM 文件。".into()));
            }
        }
        validate_committed_database(&staged_db)
    })();
    if let Err(error) = prepare {
        move_restore_item(&pending, &root.join(format!("restore-failed-{id}.tiez-backup")), false)?;
        return Err(Box::new(error));
    }
    for (index, name) in RESTORE_ITEMS.into_iter().enumerate() {
        plan.old_present[index] = present(&root.join(name), is_restore_dir(name))?;
    }
    for (index, name) in INSTALL_ITEMS.into_iter().enumerate() {
        plan.new_present[index] = present(&staging.join(name), is_restore_dir(name))?;
    }
    if !plan.new_present[0] { return Err(std::io::Error::other("Staged restore database is missing").into()); }
    crate::thumbnail_cache::purge_for_restore(&root)?;
    fs::create_dir(plan.rollback(&root))?;
    publish_restore_marker(&journal, &serde_json::to_vec(&plan)?)?;
    let install = plan.install(&root);
    match (install, plan.recover(&root)) {
        (_, Ok(true)) => Ok(()),
        (Err(error), Ok(false)) => Err(error.into()),
        (Ok(()), Ok(false)) => Err(std::io::Error::other("Restore completion marker was missing").into()),
        (_, Err(error)) => Err(std::io::Error::other(
            format!("Restore could not be verified. Recovery materials were preserved. {error}")
        ).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::repository::migrations::run_migrations;

    fn test_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("tiez-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create test directory");
        path
    }

    #[test]
    fn backup_paths_reject_windows_escape_aliases_and_streams() {
        for path in [
            r"\outside.txt",
            r"C:outside.txt",
            r"C:\outside.txt",
            r"\\server\share\outside.txt",
            r"\\?\C:\outside.txt",
            "/outside.txt",
            "attachments/../outside.txt",
            "attachments/./file.png",
            "attachments//file.png",
            "attachments/file.png:secret",
            "attachments/file.png.",
            "attachments/file.png ",
            "attachments/NUL.png",
            "attachments/con .txt",
            "attachments/COM1.png",
            "attachments/LPT¹.txt",
            "settings.json",
            "clipboard.db/extra",
            "attachments",
            "attachments/file\0.png",
        ] {
            assert!(
                validated_backup_path(path).is_err(),
                "unsafe backup path: {path:?}"
            );
        }
        for path in [
            "clipboard.db",
            "attachments/image.png",
            "attachments/subdir/照片.webp",
            "emoji_favorites/收藏.gif",
            "attachments/COM10.png",
        ] {
            assert_eq!(
                validated_backup_path(path).expect("valid managed file"),
                PathBuf::from(path)
            );
        }
    }

    fn write_path_test_archive(archive_path: &Path, names: &[&str]) -> BackupManifest {
        let payload = b"safe test payload";
        let manifest = BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            app_version: "test".to_string(),
            created_at: 1,
            source_data_path: "unused".to_string(),
            entry_count: 0,
            files: names
                .iter()
                .map(|name| BackupFileEntry {
                    path: (*name).to_string(),
                    size: payload.len() as u64,
                    sha256: format!("{:x}", Sha256::digest(payload)),
                })
                .collect(),
        };
        let mut archive =
            ZipWriter::new(File::create(archive_path).expect("create path test archive"));
        for name in names {
            archive
                .start_file(*name, SimpleFileOptions::default())
                .expect("start path test entry");
            archive.write_all(payload).expect("write path test entry");
        }
        archive
            .start_file(MANIFEST_NAME, SimpleFileOptions::default())
            .expect("start path manifest");
        archive
            .write_all(&serde_json::to_vec(&manifest).expect("serialize path manifest"))
            .expect("write path manifest");
        archive.finish().expect("finish path archive");
        manifest
    }

    #[test]
    fn invalid_pending_path_is_quarantined_before_any_extraction() {
        let root = test_dir("backup-unsafe-path");
        let pending = root.join(PENDING_BACKUP_NAME);
        let manifest =
            write_path_test_archive(&pending, &[DATABASE_NAME, "attachments/file.txt:secret"]);
        let current_db = root.join(DATABASE_NAME);
        fs::write(&current_db, "current database must survive").expect("write current sentinel");
        let staging = root.join("extract-test");
        assert!(extract_backup(&pending, &staging, &manifest).is_err());
        assert!(
            !staging.exists(),
            "all paths must be checked before extraction starts"
        );
        apply_pending_restore(&root).expect("quarantine unsafe backup");
        assert!(!pending.exists());
        assert_eq!(
            fs::read_to_string(current_db).expect("read current sentinel"),
            "current database must survive"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn backup_manifest_rejects_windows_case_aliases() {
        let root = test_dir("backup-duplicate-path");
        let archive = root.join("duplicate.tiez-backup");
        write_path_test_archive(
            &archive,
            &[
                DATABASE_NAME,
                "attachments/image.png",
                "attachments/IMAGE.png",
            ],
        );
        let error =
            read_and_validate_manifest(&archive, true).expect_err("reject Windows path aliases");
        assert!(error.to_string().contains("重复路径"));
        let _ = fs::remove_dir_all(root);
    }

    fn write_test_backup(
        archive_path: &Path,
        source_base: &Path,
        content: &str,
        valid_hash: bool,
    ) -> BackupManifest {
        let build_dir = test_dir("backup-build");
        let database = build_dir.join(DATABASE_NAME);
        let conn = Connection::open(&database).expect("open test backup database");
        run_migrations(&conn).expect("migrate test backup database");
        let attachment_path = source_base.join("attachments").join("image.png");
        conn.execute(
            "INSERT INTO clipboard_history
                (content_type, content, source_app, timestamp, preview, content_hash)
             VALUES ('image', ?1, 'test', 1, 'image', 7)",
            [attachment_path.to_string_lossy().as_ref()],
        )
        .expect("insert test image entry");
        drop(conn);

        let attachment = build_dir.join("image.png");
        fs::write(&attachment, content).expect("write test attachment");
        let sources = vec![
            (database, DATABASE_NAME.to_string()),
            (attachment, "attachments/image.png".to_string()),
        ];
        let files = sources
            .iter()
            .map(|(path, name)| {
                let (size, mut sha256) = hash_file(path).expect("hash test backup file");
                if !valid_hash && name == DATABASE_NAME {
                    sha256 = "0".repeat(64);
                }
                BackupFileEntry {
                    path: name.clone(),
                    size,
                    sha256,
                }
            })
            .collect();
        let manifest = BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            app_version: "test".to_string(),
            created_at: 1,
            source_data_path: source_base.to_string_lossy().to_string(),
            entry_count: 1,
            files,
        };

        let writer = File::create(archive_path).expect("create test backup archive");
        let mut zip = ZipWriter::new(writer);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (source, name) in sources {
            zip.start_file(name, options)
                .expect("start test backup file");
            let mut source = File::open(source).expect("open test backup source");
            std::io::copy(&mut source, &mut zip).expect("write test backup source");
        }
        zip.start_file(MANIFEST_NAME, options)
            .expect("start test manifest");
        zip.write_all(&serde_json::to_vec(&manifest).expect("serialize test backup manifest"))
            .expect("write test manifest");
        zip.finish().expect("finish test backup");
        let _ = fs::remove_dir_all(build_dir);
        manifest
    }

    #[test]
    fn validates_and_extracts_complete_backup() {
        let root = test_dir("backup-validation");
        let source_base = root.join("old-data");
        let archive = root.join("valid.tiez-backup");
        write_test_backup(&archive, &source_base, "attachment", true);

        let manifest = read_and_validate_manifest(&archive, true).expect("validate backup");
        assert_eq!(manifest.entry_count, 1);
        let extracted = root.join("extracted");
        extract_backup(&archive, &extracted, &manifest).expect("extract backup");
        assert_eq!(
            fs::read_to_string(extracted.join("attachments/image.png"))
                .expect("read restored attachment"),
            "attachment"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_backup_with_wrong_checksum() {
        let root = test_dir("backup-checksum");
        let archive = root.join("invalid.tiez-backup");
        write_test_backup(&archive, &root.join("old-data"), "attachment", false);
        let error = read_and_validate_manifest(&archive, true).expect_err("reject bad checksum");
        assert!(error.to_string().contains("校验失败"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn applies_pending_restore_and_keeps_rollback() {
        let root = test_dir("backup-restore");
        let data_dir = root.join("current-data");
        fs::create_dir_all(&data_dir).expect("create current data directory");
        let current_db = data_dir.join(DATABASE_NAME);
        let conn = Connection::open(&current_db).expect("open current database");
        run_migrations(&conn).expect("migrate current database");
        conn.execute(
            "INSERT INTO clipboard_history
                (content_type, content, source_app, timestamp, preview, content_hash)
             VALUES ('text', 'old entry', 'test', 1, 'old', 1)",
            [],
        )
        .expect("insert current entry");
        drop(conn);

        let source_base = root.join("source-data");
        let pending = data_dir.join(PENDING_BACKUP_NAME);
        write_test_backup(&pending, &source_base, "restored attachment", true);
        apply_pending_restore(&data_dir).expect("apply pending restore");

        assert!(!pending.exists());
        let restored = Connection::open(data_dir.join(DATABASE_NAME)).expect("open restored db");
        let restored_path: String = restored
            .query_row(
                "SELECT content FROM clipboard_history WHERE content_type = 'image'",
                [],
                |row| row.get(0),
            )
            .expect("read restored image entry");
        assert_eq!(
            PathBuf::from(restored_path),
            data_dir.join("attachments/image.png")
        );
        assert_eq!(
            fs::read_to_string(data_dir.join("attachments/image.png"))
                .expect("read installed attachment"),
            "restored attachment"
        );
        let rollback_count = fs::read_dir(&data_dir)
            .expect("list restore data directory")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("restore-rollback-")
            })
            .count();
        assert_eq!(rollback_count, 1);
        let _ = fs::remove_dir_all(root);
    }
}
