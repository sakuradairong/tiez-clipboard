use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

pub(crate) fn managed_image_name(path: &Path) -> bool {
    path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.strip_prefix("img_"))
        .is_some_and(|hex| (1..=16).contains(&hex.len()) && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && path.extension().and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"))
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Unverified managed path")
}

pub(crate) fn is_reparse(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

// Inspect the spelling before Path::components normalizes embedded dots.
pub(crate) fn ambiguous_component(path: &Path) -> bool {
    path.to_string_lossy().split(['/', '\\']).any(|part| part.ends_with([' ', '.']))
}

/// A drive letter can also denote an SMB/WebDAV mapping. Reject those
/// before any file lookup, while allowing portable data on removable disks.
#[cfg(windows)]
pub(crate) fn local_volume(path: &Path) -> io::Result<()> {
    use std::path::Prefix;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else { return Err(invalid_path()); };
    let (Prefix::Disk(disk) | Prefix::VerbatimDisk(disk)) = prefix.kind() else {
        return Err(invalid_path());
    };
    if parts.next() != Some(Component::RootDir) { return Err(invalid_path()); }
    let drive = [u16::from(disk), 58, 92, 0];
    // DRIVE_REMOVABLE, DRIVE_FIXED
    if !matches!(unsafe { GetDriveTypeW(windows::core::PCWSTR(drive.as_ptr())) }, 2 | 3) {
        return Err(invalid_path());
    }
    Ok(())
}

/// Reject network and synthetic mounts. Local APFS/HFS and removable disks stay allowed.
#[cfg(unix)]
pub(crate) fn local_volume(path: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() { return Err(invalid_path()); }
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid_path())?;
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(c_path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    #[cfg(target_os = "macos")]
    if info.f_flags & (libc::MNT_LOCAL as u32) == 0 {
        return Err(invalid_path());
    }
    let fstype = unsafe { std::ffi::CStr::from_ptr(info.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(fstype.as_str(), "nfs" | "smbfs" | "afpfs" | "webdav" | "cifs" | "ftp" | "osxfuse" | "macfuse") {
        return Err(invalid_path());
    }
    Ok(())
}

pub(crate) fn directory(path: &Path) -> io::Result<PathBuf> {
    if ambiguous_component(path) || !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(invalid_path());
    }
    // Check each directory itself. A canonical target alone would also
    // accept a junction that happens to lead to another readable directory.
    // In particular, do not look up a child through a network junction
    // before inspecting the junction itself.
    let ancestors = path.ancestors().filter(|path| path.has_root()).collect::<Vec<_>>();
    for ancestor in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || is_reparse(&metadata) { return Err(invalid_path()); }
    }
    path.canonicalize()
}

#[cfg(windows)]
pub(crate) fn lease_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let handle = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let metadata = handle.metadata()?;
    if !metadata.is_dir() || is_reparse(&metadata) || opened_path(&handle)? != path {
        return Err(invalid_path());
    }
    Ok(handle)
}

#[cfg(windows)]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED}};

    let mut buffer = vec![0; 512];
    let handle = HANDLE(file.as_raw_handle());
    let mut len = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) } as usize;
    if len >= buffer.len() {
        if len > 32_768 { return Err(invalid_path()); }
        buffer.resize(len + 1, 0);
        len = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) } as usize;
    }
    if len == 0 || len >= buffer.len() { return Err(invalid_path()); }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len])))
}

#[cfg(unix)]
pub(crate) fn lease_directory(path: &Path) -> io::Result<File> {
    let verified = directory(path)?;
    let file = File::open(&verified)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || is_reparse(&metadata) || opened_path(&file)? != verified {
        return Err(invalid_path());
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    if end == 0 { return Err(invalid_path()); }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(buf[..end].to_vec())))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn opened_path(file: &File) -> io::Result<PathBuf> {
    use std::os::unix::io::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

pub(crate) fn open(root: &Path, path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let root = directory(root)?;
    let parent = directory(path.parent().ok_or_else(invalid_path)?)?;
    if parent != root { return Err(invalid_path()); }
    let name = path.file_name().ok_or_else(invalid_path)?;
    let expected = root.join(name);
    let metadata = fs::symlink_metadata(&expected)?;
    if !metadata.is_file() || is_reparse(&metadata) { return Err(invalid_path()); }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = options.open(&expected)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse(&metadata) { return Err(invalid_path()); }
    if opened_path(&file)?.parent() != Some(root.as_path()) { return Err(invalid_path()); }
    Ok(file)
}

pub(crate) fn create_new(root: &Path, path: &Path) -> io::Result<File> {
    create(root, path, Creation::New)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Creation {
    New,
    #[cfg(windows)]
    Owned,
    #[cfg(windows)]
    Private,
}

fn create(root: &Path, path: &Path, _mode: Creation) -> io::Result<File> {
    let root = directory(root)?;
    if directory(path.parent().ok_or_else(invalid_path)?)? != root {
        return Err(invalid_path());
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
        if _mode != Creation::New {
            use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_GENERIC_WRITE};
            options.access_mode(DELETE.0 | FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0);
        }
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(if _mode == Creation::Private { 0 } else { FILE_SHARE_READ.0 });
    }
    let file = options.open(root.join(path.file_name().ok_or_else(invalid_path)?))?;
    let checked = (|| {
        let metadata = file.metadata()?;
        if !metadata.is_file() || is_reparse(&metadata) { return Err(invalid_path()); }
        if opened_path(&file)?.parent() != Some(root.as_path()) { return Err(invalid_path()); }
        Ok(())
    })();
    if let Err(error) = checked {
        // CREATE_NEW succeeded. This handle is the only safe rollback target,
        // including when the containing directory changed during validation.
        #[cfg(windows)]
        if _mode != Creation::New && (OwnedFile { file, root }).delete().is_err() {
            eprintln!("新文件创建后校验失败，按原句柄清理也失败。");
            return Err(io::Error::other("无法清理未通过校验的新文件。"));
        }
        return Err(error);
    }
    Ok(file)
}

/// Volume serial number and file index of one open handle. A rename keeps
/// this identity; a file created under the same name gets another one.
#[cfg(windows)]
fn identity_of(info: &windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION) -> u128 {
    (u128::from(info.dwVolumeSerialNumber) << 64) | (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow)
}

/// Attributes and identity read from the handle itself, never from the path.
#[cfg(windows)]
fn information(file: &File) -> io::Result<windows::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle}};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.map_err(io::Error::other)?;
    Ok(info)
}

pub(crate) fn require_single_link(file: &File) -> io::Result<()> {
    #[cfg(windows)]
    if information(file)?.nNumberOfLinks != 1 { return Err(invalid_path()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() != 1 { return Err(invalid_path()); }
    }
    Ok(())
}

pub(crate) fn identity(file: &File) -> io::Result<u128> {
    #[cfg(windows)]
    {
        Ok(identity_of(&information(file)?))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok((u128::from(info.dev()) << 64) | u128::from(info.ino()))
    }
}

pub(crate) fn open_image_source(root: &Path, path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        options.share_mode(FILE_SHARE_READ.0);
    }
    open(root, path, &mut options)
}

pub(crate) fn remove(root: &Path, path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
            FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES,
        }};
        let file = open(root, path, OpenOptions::new().access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0))?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe { SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()), FileDispositionInfo, std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        ) }.map_err(io::Error::other)
    }
    #[cfg(not(windows))]
    {
        let _file = open(root, path, OpenOptions::new().read(true))?;
        fs::remove_file(path)
    }
}

/// One non-replaceable name and one checked handle for staged mutations.
#[cfg(windows)]
pub(crate) struct OwnedFile {
    pub file: File,
    root: PathBuf,
}

#[cfg(windows)]
impl OwnedFile {
    pub fn create_private(root: &Path, path: &Path) -> io::Result<Self> {
        let root = directory(root)?;
        Ok(Self { file: create(&root, path, Creation::Private)?, root })
    }

    pub fn create(root: &Path, path: &Path) -> io::Result<Self> {
        let root = directory(root)?;
        Ok(Self { file: create(&root, path, Creation::Owned)?, root })
    }

    pub fn existing(root: &Path, path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_READ, FILE_SHARE_READ};
        let root = directory(root)?;
        let file = open(&root, path, OpenOptions::new()
            .access_mode(DELETE.0 | FILE_GENERIC_READ.0).share_mode(FILE_SHARE_READ.0))?;
        if opened_path(&file)?.file_name() != path.file_name() { return Err(invalid_path()); }
        Ok(Self { file, root })
    }

    pub fn rename(&self, name: &std::ffi::OsStr) -> io::Result<()> {
        use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
        use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
            FileRenameInfo, FILE_RENAME_INFO, SetFileInformationByHandle,
        }};
        if Path::new(name).file_name() != Some(name) || name.to_string_lossy().contains(':')
            || opened_path(&self.file)?.parent() != Some(self.root.as_path()) { return Err(invalid_path()); }
        let target = self.root.join(name);
        let wide: Vec<u16> = target.as_os_str().encode_wide().collect();
        if wide.len() > 32767 || wide.contains(&0) { return Err(invalid_path()); }
        let bytes = wide.len() * 2;
        let size = std::mem::size_of::<FILE_RENAME_INFO>() + bytes;
        // Aligned trailing array. Zero flags mean never replace another file.
        let mut storage = vec![0u64; size.div_ceil(8)];
        let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        unsafe {
            (*info).FileNameLength = bytes as u32;
            std::ptr::copy_nonoverlapping(wide.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast(), wide.len());
            SetFileInformationByHandle(HANDLE(self.file.as_raw_handle()), FileRenameInfo,
                info.cast(), size as u32).map_err(io::Error::other)
        }
    }

    pub fn delete(self) -> io::Result<()> {
        mark_deletion(&self.file)
    }
}

/// Exclusive, disposable output. Set the delete disposition before writing
/// anything private. An error or process exit closes the sole handle, even
/// when the final history/permission check never ran. Only the caller that
/// finished checking the output can clear the disposition for publication.
#[cfg(windows)]
pub(crate) struct PrivateStage(OwnedFile);

#[cfg(windows)]
impl PrivateStage {
    pub fn create(root: &Path, path: &Path) -> io::Result<Self> {
        let owned = OwnedFile::create_private(root, path)?;
        if let Err(error) = require_single_link(&owned.file).and_then(|_| mark_deletion(&owned.file)) {
            owned.delete()?;
            return Err(error);
        }
        Ok(Self(owned))
    }

    pub fn file(&mut self) -> &mut File { &mut self.0.file }

    pub fn publish(self, name: &std::ffi::OsStr) -> io::Result<()> {
        set_deletion(&self.0.file, false)?;
        let result = require_single_link(&self.0.file).and_then(|_| self.0.rename(name));
        if result.is_err() { self.0.delete()?; }
        result
    }
}

#[cfg(windows)]
pub(crate) fn remove_identical(root: &Path, path: &Path, expected: u128) -> io::Result<()> {
    let owned = OwnedFile::existing(root, path)?;
    if identity(&owned.file)? != expected { return Err(invalid_path()); }
    owned.delete()
}

#[cfg(windows)]
pub(crate) fn mark_deletion(file: &File) -> io::Result<()> {
    set_deletion(file, true)
}

#[cfg(windows)]
fn set_deletion(file: &File, delete: bool) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    }};
    let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
    unsafe { SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileDispositionInfo,
        std::ptr::from_ref(&info).cast(), std::mem::size_of_val(&info) as u32) }.map_err(io::Error::other)
}

#[cfg(unix)]
pub(crate) struct OwnedFile {
    pub file: File,
    root: PathBuf,
    path: PathBuf,
}

#[cfg(unix)]
impl OwnedFile {
    pub fn create_private(root: &Path, path: &Path) -> io::Result<Self> {
        Self::create(root, path)
    }

    pub fn create(root: &Path, path: &Path) -> io::Result<Self> {
        let root = directory(root)?;
        let file = create(&root, path, Creation::New)?;
        Ok(Self { path: root.join(path.file_name().ok_or_else(invalid_path)?), file, root })
    }

    pub fn existing(root: &Path, path: &Path) -> io::Result<Self> {
        let root = directory(root)?;
        let file = open(&root, path, OpenOptions::new().read(true).write(true))?;
        if opened_path(&file)?.file_name() != path.file_name() { return Err(invalid_path()); }
        Ok(Self { path: opened_path(&file)?, file, root })
    }

    pub fn rename(&mut self, name: &std::ffi::OsStr) -> io::Result<()> {
        if Path::new(name).file_name() != Some(name) { return Err(invalid_path()); }
        if opened_path(&self.file)?.parent() != Some(self.root.as_path()) { return Err(invalid_path()); }
        let target = self.root.join(name);
        fs::rename(&self.path, &target)?;
        self.path = target;
        Ok(())
    }

    pub fn delete(self) -> io::Result<()> {
        if opened_path(&self.file)? != self.path { return Err(invalid_path()); }
        fs::remove_file(&self.path)
    }
}

#[cfg(unix)]
pub(crate) struct PrivateStage(OwnedFile);

#[cfg(unix)]
impl PrivateStage {
    pub fn create(root: &Path, path: &Path) -> io::Result<Self> {
        let owned = OwnedFile::create_private(root, path)?;
        require_single_link(&owned.file)?;
        Ok(Self(owned))
    }

    pub fn file(&mut self) -> &mut File { &mut self.0.file }

    pub fn publish(mut self, name: &std::ffi::OsStr) -> io::Result<()> {
        require_single_link(&self.0.file)?;
        self.0.rename(name)
    }
}

#[cfg(unix)]
pub(crate) fn remove_identical(root: &Path, path: &Path, expected: u128) -> io::Result<()> {
    let owned = OwnedFile::existing(root, path)?;
    if identity(&owned.file)? != expected { return Err(invalid_path()); }
    owned.delete()
}

/// One handle opened for the verified removal of a managed image attachment.
/// Write sharing is denied while it lives, so the bytes read through it cannot
/// change before the delete mark is set through the same handle.
pub(crate) struct RemovalHandle {
    file: File,
    identity: u128,
    path: PathBuf,
}

#[cfg(windows)]
impl RemovalHandle {
    /// Opens the managed attachment `path`, a direct child of `root`, exactly
    /// once. std issues `CreateFileW(FILE_READ_DATA | FILE_READ_ATTRIBUTES |
    /// DELETE, FILE_SHARE_READ | FILE_SHARE_DELETE, OPEN_EXISTING,
    /// FILE_FLAG_OPEN_REPARSE_POINT)`: `FILE_SHARE_WRITE` is deliberately
    /// absent. On that handle the file is neither a directory nor a reparse
    /// point, its final parent is `root`, its real name is the managed image
    /// name that was requested, and its identity equals `expected` when a
    /// registered cleanup is retried. Every failed check is `InvalidData`;
    /// only a failed open can report `NotFound`.
    pub(crate) fn open(root: &Path, path: &Path, expected: Option<u128>) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let name = path.file_name().ok_or_else(invalid_path)?;
        if !managed_image_name(path) { return Err(invalid_path()); }
        let root = directory(root)?;
        if directory(path.parent().ok_or_else(invalid_path)?)? != root { return Err(invalid_path()); }
        let file = OpenOptions::new()
            .access_mode(FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0 | DELETE.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(root.join(name))?;
        let info = information(&file)?;
        let actual = opened_path(&file)?;
        if info.nNumberOfLinks != 1
            || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0
            || actual.parent() != Some(root.as_path())
            || actual.file_name() != Some(name)
            || expected.is_some_and(|expected| identity_of(&info) != expected)
        {
            return Err(invalid_path());
        }
        Ok(Self { file, identity: identity_of(&info), path: actual })
    }

    /// Marks deletion through the handle that was verified. The caller has
    /// read and checked the bytes through [`Self::source`] first.
    pub(crate) fn delete(self) -> io::Result<()> {
        // The no-write handle may span a database commit. A rename must
        // not transfer the removal authorization to another directory.
        if opened_path(&self.file)? != self.path { return Err(invalid_path()); }
        require_single_link(&self.file)?;
        mark_deletion(&self.file)
    }
}

#[cfg(not(windows))]
impl RemovalHandle {
    pub(crate) fn open(root: &Path, path: &Path, expected: Option<u128>) -> io::Result<Self> {
        if path.file_name().is_none_or(|name| !managed_image_name(Path::new(name))) {
            return Err(invalid_path());
        }
        let file = open_image_source(root, path)?;
        let identity = identity(&file)?;
        if expected.is_some_and(|expected| expected != identity) { return Err(invalid_path()); }
        Ok(Self { file, identity, path: path.to_path_buf() })
    }

    pub(crate) fn delete(self) -> io::Result<()> {
        remove(self.path.parent().ok_or_else(invalid_path)?, &self.path)
    }
}

impl RemovalHandle {
    pub(crate) fn identity(&self) -> u128 {
        self.identity
    }

    /// The verified handle itself. Reading it never reopens the path.
    pub(crate) fn source(&self) -> &File {
        &self.file
    }
}
