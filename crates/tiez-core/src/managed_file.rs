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

pub(crate) fn directory(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(invalid_path());
    }
    // Check each directory itself. A canonical target alone would also
    // accept a junction that happens to lead to another readable directory.
    for ancestor in path.ancestors().filter(|path| path.has_root()) {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || is_reparse(&metadata) { return Err(invalid_path()); }
    }
    path.canonicalize()
}

#[cfg(windows)]
fn opened_path(file: &File) -> io::Result<PathBuf> {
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
    #[cfg(windows)]
    if opened_path(&file)?.parent() != Some(root.as_path()) { return Err(invalid_path()); }
    Ok(file)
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
