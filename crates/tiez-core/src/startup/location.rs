//! A Windows GPUI choice applies only on the next ordinary launch. Never
//! move an open database or modify the legacy host's datapath.txt.
use crate::{
    error::{AppError, AppResult},
    infrastructure::encryption,
    managed_file::{self, OwnedFile},
    services::backup::{PENDING_BACKUP_NAME, RESTORE_JOURNAL},
    Core,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::path::Component;
#[cfg(windows)]
use std::path::Prefix;

const PLAN: &str = "storage-v1.dat";
const PREFIX: &str = "tiez-gpui-storage-v1:";
const MAX_BYTES: usize = 16 * 1024;

fn invalid() -> AppError {
    AppError::Validation("请选择本机固定磁盘上的独立空文件夹或可信 TieZ 数据目录，不使用链接、共享盘或上级路径。".into())
}
fn unavailable() -> AppError {
    AppError::IO("无法安全访问 GPUI 的目录选择文件，已保留现有数据。可用 --data-dir 显式启动后检查设置。".into())
}

fn portable() -> AppResult<bool> {
    if crate::PORTABLE_BUILD { return Ok(true); }
    let exe = std::env::current_exe().map_err(|_| unavailable())?;
    let dir = exe.parent().ok_or_else(unavailable)?.join("data");
    match fs::metadata(&dir) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

fn config_parent() -> AppResult<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or_else(unavailable)
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(unavailable)?;
        Ok(home.join("Library").join("Application Support"))
    }
}

fn config_root(create: bool) -> AppResult<Option<PathBuf>> {
    let parent = config_parent()?;
    let root = parent.join("com.tiez.gpui");
    if !create && !root.try_exists().map_err(|_| unavailable())? { return Ok(None); }
    let parent = managed_file::directory(&parent).map_err(|_| unavailable())?;
    let root = parent.join("com.tiez.gpui");
    if create {
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(unavailable()),
        }
    }
    let root = managed_file::directory(&root).map_err(|_| unavailable())?;
    if root.parent() != Some(parent.as_path()) { return Err(unavailable()); }
    Ok(Some(root))
}

// A reset may remove only our own authenticated record. Do not require
// the target still to be present, since that is a reason to reset it.
fn read_plan() -> AppResult<Option<(OwnedFile, u128, bool, String)>> {
    let Some(root) = config_root(false)? else { return Ok(None); };
    let mut plan = match OwnedFile::existing(&root, &root.join(PLAN)) {
        Ok(plan) => plan,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    managed_file::require_single_link(&plan.file).map_err(|_| unavailable())?;
    let mut raw = String::new();
    (&mut plan.file).take((MAX_BYTES+1) as u64).read_to_string(&mut raw).map_err(|_| unavailable())?;
    if raw.len() > MAX_BYTES { return Err(unavailable()); }
    let decoded = encryption::decrypt_value(&raw).ok_or_else(unavailable)?;
    let (identity, rest) = decoded.strip_prefix(PREFIX).and_then(|s| s.split_once(':')).ok_or_else(unavailable)?;
    let (existing, path) = rest.split_once(':').ok_or_else(unavailable)?;
    Ok(Some((plan, identity.parse().map_err(|_| unavailable())?,
        existing.parse().map_err(|_| unavailable())?, path.to_owned())))
}

fn present(file: &Path) -> AppResult<bool> {
    match fs::symlink_metadata(file) {
        Ok(meta) if meta.is_file() && !managed_file::is_reparse(&meta) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(invalid()),
    }
}

/// Keep the selected directory pinned through acquisition of the host lock.
pub struct Selected {
    path: PathBuf,
    root: PathBuf,
    lease: File,
    require_database: bool,
}

impl Selected {
    pub fn path(&self) -> &Path { &self.path }

    fn check(raw: &str) -> AppResult<Self> {
        let path = Path::new(raw);
        if !path.is_absolute() || path.file_name().is_none() || raw.len() > 1024
            || raw.chars().any(char::is_control)
            || managed_file::ambiguous_component(path)
        { return Err(invalid()); }
        #[cfg(windows)]
        {
            use windows::Win32::Storage::FileSystem::GetDriveTypeW;
            let Some(Component::Prefix(prefix)) = path.components().next() else { return Err(invalid()); };
            let Prefix::Disk(drive) = prefix.kind() else { return Err(invalid()); };
            if raw[2..].contains([':', '*', '?', '"', '|', '<', '>']) { return Err(invalid()); }
            let volume = [u16::from(drive), 58, 92, 0];
            // Reject mapped network drives as well as UNC/device spellings.
            if unsafe { GetDriveTypeW(windows::core::PCWSTR(volume.as_ptr())) } != 3 { return Err(invalid()); }
        }
        #[cfg(not(windows))]
        {
            managed_file::local_volume(path).map_err(|_| invalid())?;
        }
        let root = managed_file::directory(path).map_err(|_| invalid())?;
        let lease = managed_file::lease_directory(&root).map_err(|_| invalid())?;
        for name in ["clipboard.db", "clipboard.db-wal", "clipboard.db-shm", "clipboard.db-journal",
                     ".tiez-host.lock", PENDING_BACKUP_NAME, RESTORE_JOURNAL] {
            let file = root.join(name);
            if !present(&file)? { continue; }
            let handle = managed_file::open(&root, &file, OpenOptions::new().read(true)).map_err(|_| invalid())?;
            managed_file::require_single_link(&handle).map_err(|_| invalid())?;
        }
        for name in ["attachments", "emoji_favorites", "exchange", "search-cache"] {
            let child = root.join(name);
            match managed_file::directory(&child) {
                Ok(actual) if actual.parent() == Some(root.as_path()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(invalid()),
            }
        }
        Ok(Self { path: path.to_owned(), root, lease, require_database: false })
    }

    fn id(&self) -> AppResult<u128> {
        managed_file::identity(&self.lease).map_err(|_| invalid())
    }

    fn is_existing_or_empty(&self) -> AppResult<bool> {
        if present(&self.root.join("clipboard.db"))? { return Ok(true); }
        if self.require_database { return Err(unavailable()); }
        for item in fs::read_dir(&self.root).map_err(|_| invalid())? {
            if item.map_err(|_| invalid())?.file_name() != ".tiez-host.lock" { return Err(invalid()); }
        }
        Ok(false)
    }

    /// Called after taking the same file lock that protects Core::open.
    /// Never initialize an unrelated database or swallow an interrupted restore.
    pub fn verify_locked(&self, choosing: bool) -> AppResult<()> {
        if present(&self.root.join(PENDING_BACKUP_NAME))? || present(&self.root.join(RESTORE_JOURNAL))? {
            if choosing { return Err(AppError::Validation("目标有尚未完成的备份恢复，暂不能切换。".into())); }
            return Ok(());
        }
        let database = self.root.join("clipboard.db");
        if !self.is_existing_or_empty()? { return Ok(()); }
        let reader = rusqlite::Connection::open_with_flags(
            &database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ).map_err(|_| invalid())?;
        reader.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;").map_err(|_| invalid())?;
        let known = reader.query_row(
            "SELECT count(*)=3 FROM sqlite_schema WHERE type='table'
                AND name IN ('clipboard_history','settings','schema_migrations')",
            [], |r| r.get::<_, bool>(0),
        ).map_err(|_| invalid())?;
        if !known { return Err(invalid()); }
        Ok(())
    }
}

/// Called only after the per-user instance guards, never for --data-dir.
pub fn selected() -> AppResult<Option<Selected>> {
    if portable()? { return Ok(None); }
    let Some((_plan, id, existing, raw)) = read_plan()? else { return Ok(None); };
    let mut selection = Selected::check(&raw).map_err(|_| unavailable())?;
    if selection.id()? != id { return Err(unavailable()); }
    selection.require_database = existing;
    Ok(Some(selection))
}

#[derive(Clone)]
pub enum Action { Select(String), Reset, Show }

pub fn configure(
    core: &Core, action: Action, lock: impl FnOnce(&Path) -> Result<File, String>,
) -> AppResult<String> {
    if portable()? { return Err(AppError::Validation("便携模式使用程序自己的数据位置，未更改目录。".into())); }
    let _work = core.begin_capture().ok_or_else(unavailable)?;
    let previous = read_plan()?;
    if matches!(action, Action::Show) {
        return Ok(match previous {
            Some((_, _, _, raw)) => format!("已指定下次普通启动的目录：{raw}"),
            None => "下次普通启动按原有目录规则选择。".into(),
        });
    }
    let current = core.data_dir.0.lock().map_err(|_| unavailable())?.clone();
    let current = managed_file::directory(&current).map_err(|_| invalid())?;
    if present(&current.join(PENDING_BACKUP_NAME))? || present(&current.join(RESTORE_JOURNAL))? {
        return Err(AppError::Validation("当前库有待恢复的备份，请先完成恢复。".into()));
    }
    let Action::Select(raw) = action else {
        if let Some((file, ..)) = previous { file.delete().map_err(|_| unavailable())?; }
        return Ok("下次普通启动将恢复原有目录选择。各目录的数据均保留。".into());
    };
    if previous.is_some() {
        return Err(AppError::Validation("已有 GPUI 目录选择。更换前请先恢复原有目录规则。".into()));
    }
    let choice = Selected::check(&raw)?;
    let config = config_root(true)?.ok_or_else(unavailable)?;
    let _directory = managed_file::lease_directory(&config).map_err(|_| unavailable())?;
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    let target = PathBuf::from(key(&choice.root));
    for protected in [current, config.clone()] {
        let other = PathBuf::from(key(&protected));
        if target.starts_with(&other) || other.starts_with(&target) { return Err(invalid()); }
    }
    let existing = choice.is_existing_or_empty()?;
    let _target_lock = lock(choice.path()).map_err(|_| AppError::IO("目标数据目录被占用或不可写。".into()))?;
    choice.verify_locked(true)?;
    if existing != choice.is_existing_or_empty()? { return Err(invalid()); }
    let sealed = encryption::encrypt_value(&format!("{PREFIX}{}:{existing}:{raw}", choice.id()?))
        .filter(|v| v.starts_with(encryption::ENCRYPT_PREFIX) && v.len() <= MAX_BYTES).ok_or_else(unavailable)?;
    let stage = config.join(format!("storage-{}.tmp", uuid::Uuid::new_v4()));
    let mut owned = OwnedFile::create(&config, &stage).map_err(|_| unavailable())?;
    if owned.file.write_all(sealed.as_bytes()).and_then(|_| owned.file.sync_all())
        .and_then(|_| owned.rename(PLAN.as_ref())).is_err() {
        let _ = owned.delete();
        return Err(unavailable());
    }
    Ok("已保存。请从托盘正常退出，再普通启动；不会移动、合并或覆盖原数据。".into())
}
