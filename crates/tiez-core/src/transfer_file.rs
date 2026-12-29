//! Local storage for the LAN receiver. Only the host decides when to publish
//! a transfer. Network input can name a file, never its parent directory.
use crate::error::{AppError, AppResult};
use crate::{managed_file, Core};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

fn invalid() -> AppError {
    AppError::Validation("请选择本机普通文件或目录，避免重解析点和 TieZ 内部数据目录。".into())
}

fn check_disk(path: &Path) -> AppResult<()> {
    let raw = path.to_str().ok_or_else(invalid)?;
    let plain = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    if plain.chars().any(char::is_control) || managed_file::ambiguous_component(path) {
        return Err(invalid());
    }
    #[cfg(windows)]
    if plain.get(2..).is_none_or(|s| s.contains(':')) {
        return Err(invalid());
    }
    #[cfg(not(windows))]
    if !path.is_absolute() {
        return Err(invalid());
    }
    managed_file::local_volume(path).map_err(|_| invalid())
}

fn check_parent(core: &Core, directory: &Path) -> AppResult<()> {
    let data = core.data_dir.0.lock()?.clone();
    check_disk(&data)?;
    let data = managed_file::directory(&data)?;
    // Do not expose the main DB, credentials, pending restore, derived caches
    // or managed attachments, even if a stale setting points at them.
    if let Some(root) = directory.ancestors().find(|p| p.as_os_str().eq_ignore_ascii_case(data.as_os_str())) {
        let first = directory.strip_prefix(root).ok().and_then(|path| path.iter().next());
        if !first.is_some_and(|p| p.eq_ignore_ascii_case("received")) { return Err(invalid()); }
    }
    Ok(())
}

pub fn receive_directory(core: &Core, path: &Path) -> AppResult<PathBuf> {
    check_disk(path)?;
    let parent = managed_file::directory(path.parent().ok_or_else(invalid)?)?;
    let _parent = managed_file::lease_directory(&parent)?;
    let expected = parent.join(path.file_name().ok_or_else(invalid)?);
    check_parent(core, &expected)?;
    match fs::create_dir(&expected) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let actual = managed_file::directory(&expected)?;
    check_parent(core, &actual)?;
    if actual.parent() != Some(parent.as_path()) { return Err(invalid()); }
    Ok(actual)
}

#[derive(Clone)]
pub struct SharedFile {
    path: PathBuf,
    id: u128,
    len: u64,
    modified: SystemTime,
}

impl SharedFile {
    pub fn select(core: &Core, path: &Path) -> AppResult<Self> {
        check_disk(path)?;
        let parent = managed_file::directory(path.parent().ok_or_else(invalid)?)?;
        check_parent(core, &parent)?;
        let file = managed_file::open_image_source(&parent, path)?;
        let path = managed_file::opened_path(&file)?;
        Self::capture(path, &file)
    }

    fn capture(path: PathBuf, file: &File) -> AppResult<Self> {
        managed_file::require_single_link(file)?;
        let metadata = file.metadata()?;
        Ok(Self { path, id: managed_file::identity(file)?, len: metadata.len(), modified: metadata.modified()? })
    }

    pub fn path(&self) -> &Path { &self.path }

    /// A single read-only handle with write and delete sharing denied is
    /// passed to the stream. The path cannot redirect a later read.
    pub fn open(&self) -> AppResult<File> {
        let parent = self.path.parent().ok_or_else(invalid)?;
        let file = managed_file::open_image_source(parent, &self.path)?;
        let observed = Self::capture(managed_file::opened_path(&file)?, &file)?;
        if observed.path != self.path || observed.id != self.id || observed.len != self.len
            || observed.modified != self.modified {
            return Err(AppError::Validation("文件已改变，请重新选择。".into()));
        }
        Ok(file)
    }
}

pub struct IncomingFile {
    directory: PathBuf,
    name: String,
    stage: managed_file::PrivateStage,
    _lease: File,
}

impl IncomingFile {
    pub fn begin(core: &Core, folder: &Path, name: &str) -> AppResult<Self> {
        if name.is_empty() || name.encode_utf16().count() > 220 || name.ends_with(['.', ' '])
            || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*']) || name.chars().any(char::is_control) {
            return Err(AppError::Validation("接收文件名不符合本机规则。".into()));
        }
        let directory = receive_directory(core, folder)?;
        let lease = managed_file::lease_directory(&directory)?;
        let stage = managed_file::PrivateStage::create(&directory, &directory.join(format!("{}.partial", uuid::Uuid::new_v4())))?;
        Ok(Self { directory, name: format!("{}_{name}", uuid::Uuid::new_v4().simple()), stage, _lease: lease })
    }

    pub fn append(&mut self, bytes: &[u8]) -> AppResult<()> {
        self.stage.file().write_all(bytes)?;
        Ok(())
    }

    pub fn complete(mut self) -> AppResult<SharedFile> {
        self.stage.file().sync_all()?;
        let id = managed_file::identity(self.stage.file())?;
        let path = self.directory.join(&self.name);
        self.stage.publish(self.name.as_ref())?;
        // Refresh the timestamp after closing the writer on Windows.
        let handle = managed_file::open_image_source(&self.directory, &path)?;
        let current = SharedFile::capture(path, &handle)?;
        if current.id != id { return Err(invalid()); }
        Ok(current)
    }
}
