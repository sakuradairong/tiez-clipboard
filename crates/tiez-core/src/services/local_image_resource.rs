//! Bounded reads of actual images from explicitly trusted local directories.

use image::ImageFormat;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub struct LocalImageResource {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub mime: &'static str,
}

pub fn managed_image_roots(data_dir: &Path) -> [PathBuf; 2] {
    [
        data_dir.join("attachments"),
        data_dir.join("emoji_favorites"),
    ]
}

#[cfg(test)]
pub fn clipboard_image_roots(data_dir: &Path) -> Vec<PathBuf> {
    let mut roots = managed_image_roots(data_dir).to_vec();
    // Office and chat applications publish delayed images from temporary caches.
    roots.push(std::env::temp_dir());
    roots
}

fn content_name(prefix: &str, image: &LocalImageResource) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    image.bytes.hash(&mut hasher);
    format!("{prefix}_{:x}.{}", hasher.finish(), image.extension)
}

pub fn read_attachment(path: &Path, root: &Path, limit: usize) -> Option<LocalImageResource> {
    if root.file_name()? != "attachments" || !crate::managed_file::managed_image_name(path) {
        return None;
    }
    let image = read_managed_image(path, &[root.to_owned()], limit)?;
    (path.file_name()?.to_str()? == content_name("img", &image)).then_some(image)
}

/// Only an explicitly managed attachment can cross the sync boundary.
pub fn read_managed_image(
    path: &Path,
    roots: &[PathBuf],
    max_bytes: usize,
) -> Option<LocalImageResource> {
    let root = roots
        .iter()
        .find(|root| path.parent() == Some(root.as_path()))?;
    let file = crate::managed_file::open_image_source(root, path).ok()?;
    read_image_handle(&file, max_bytes)
}

/// An attachment opened once and proven, through that same handle, to be the
/// image its managed name was derived from. Nothing else can write the file
/// before [`Self::delete`].
pub(crate) struct VerifiedAttachment {
    handle: crate::managed_file::RemovalHandle,
}

impl VerifiedAttachment {
    /// `path` is the managed attachment under `root`, and `expected` the
    /// identity recorded when a registered cleanup was created. A failed open
    /// is returned as is, so `NotFound` means nothing is left to remove; a
    /// failed check is `InvalidData` and removes nothing.
    pub(crate) fn open(root: &Path, path: &Path, expected: Option<u128>) -> io::Result<Self> {
        let handle = crate::managed_file::RemovalHandle::open(root, path, expected)?;
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Unverified managed attachment"));
        };
        // Whole file, bounded like every other managed image read, decoded,
        // and named again from its real format and content hash.
        read_image_handle(handle.source(), crate::database::MAX_ENCODED_IMAGE_BYTES)
            .filter(|image| name == content_name("img", image))
            .map(|_| Self { handle })
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Unverified managed attachment"))
    }

    pub(crate) fn identity(&self) -> u128 {
        self.handle.identity()
    }

    pub(crate) fn delete(self) -> io::Result<()> {
        self.handle.delete()
    }
}

pub fn read_local_image(
    path: &Path,
    trusted_roots: &[PathBuf],
    max_bytes: usize,
) -> Option<LocalImageResource> {
    let path = path.canonicalize().ok()?;
    if !trusted_roots.iter().any(|root| {
        root.canonicalize()
            .ok()
            .is_some_and(|root| path.starts_with(root))
    }) {
        return None;
    }

    let file = File::open(&path).ok()?;
    read_image_handle(&file, max_bytes)
}

/// An explicit picker/drop grants read access to one source only. Validate the
/// bytes before storing them under an extension selected by the decoder.
pub fn read_selected_image(path: &Path, max_bytes: usize) -> Option<LocalImageResource> {
    if !path.is_absolute() {
        return None;
    }
    let file = File::open(path).ok()?;
    read_image_handle(&file, max_bytes)
}

pub const FAVORITE_LIMIT: usize = 8 * 1024 * 1024;

fn favorite_path(root: &Path, path: &Path) -> bool {
    root.file_name().is_some_and(|n| n == "emoji_favorites")
        && path.parent() == Some(root)
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !n.contains(':'))
        && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            )
        })
}

/// Only normalize a registered direct child. Never follow an outside path to
/// turn it into a managed registration. Use the handle spelling for aliases.
#[cfg(windows)]
pub fn favorite_reference(root: &Path, path: &Path) -> Option<(PathBuf, u128)> {
    if !favorite_path(root, path) || crate::managed_file::ambiguous_component(path) {
        return None;
    }
    let file = crate::managed_file::open_image_source(root, path).ok()?;
    let actual = crate::managed_file::opened_path(&file).ok()?;
    let name = actual.file_name()?;
    let normalized = root.components().collect::<PathBuf>().join(name);
    Some((normalized, crate::managed_file::identity(&file).ok()?))
}

fn hashed_stem(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("fav_"))
        .is_some_and(|s| (1..=16).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn favorite_name(path: &Path) -> bool {
    hashed_stem(path) && matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("png" | "jpg" | "gif" | "webp")
    )
}

fn verified(path: &Path, image: &LocalImageResource) -> bool {
    image.extension != "bmp"
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name == content_name("fav", image))
}

/// The caller supplies only references read from the favorites setting.
/// Legacy names may be displayed, never synced or deleted as owned files.
pub struct FavoriteSource {
    file: File,
    path: PathBuf,
    pub len: usize,
}

impl FavoriteSource {
    pub fn open(root: &Path, path: &Path) -> Option<Self> {
        if !favorite_path(root, path) {
            return None;
        }
        let file = crate::managed_file::open_image_source(root, path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if !(1..=FAVORITE_LIMIT).contains(&len) {
            return None;
        }
        Some(Self {
            file,
            path: path.to_owned(),
            len,
        })
    }

    pub fn read(self, allow_legacy: bool) -> Option<LocalImageResource> {
        self.checked(allow_legacy)
    }

    fn checked(&self, allow_legacy: bool) -> Option<LocalImageResource> {
        let image = read_image_handle(&self.file, self.len)?;
        if image.bytes.len() != self.len || image.extension == "bmp" {
            return None;
        }
        if verified(&self.path, &image) {
            return Some(image);
        }
        let ext = self.path.extension()?.to_str()?.to_ascii_lowercase();
        let ext = if ext == "jpeg" { "jpg" } else { &ext };
        // Older registered aliases (e.g. .jpeg) are read-only. A hash-like
        // name must still identify the actual bytes, even for those aliases.
        let same_stem = !hashed_stem(&self.path)
            || self.path.file_stem()? == Path::new(&content_name("fav", &image)).file_stem()?;
        (allow_legacy && same_stem && ext == image.extension).then_some(image)
    }

    pub fn preview(mut self) -> Option<File> {
        use std::io::Seek;
        self.checked(true)?;
        self.file.rewind().ok()?;
        Some(self.file)
    }
}

#[cfg(windows)]
#[derive(Default)]
pub struct FavoriteBatch {
    created: Vec<(PathBuf, crate::managed_file::OwnedFile)>,
}

#[cfg(windows)]
impl FavoriteBatch {
    pub fn add(&mut self, root: &Path, image: &LocalImageResource) -> Result<PathBuf, String> {
        use std::io::Write;
        if !root.is_absolute()
            || root.file_name().is_none_or(|n| n != "emoji_favorites")
            || image.bytes.len() > FAVORITE_LIMIT
            || !matches!(image.extension, "png" | "jpg" | "gif" | "webp")
        {
            return Err("图片格式或收藏目录无效。".into());
        }
        crate::managed_file::directory(root.parent().ok_or("无法确认数据目录。")?)
            .map_err(|_| "无法确认数据目录。")?;
        match std::fs::create_dir(root) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("无法创建收藏目录。".into()),
        }
        let path = root.components().collect::<PathBuf>().join(content_name("fav", image));
        if let Some((_, owned)) = self.created.iter().find(|(p, _)| p == &path) {
            use std::io::Seek;
            let mut file = owned.file.try_clone().map_err(|_| "无法核对本批图片。")?;
            file.rewind().map_err(|_| "无法重新读取本批图片。")?;
            if read_image_handle(&file, FAVORITE_LIMIT).is_none_or(|old| old.bytes != image.bytes) {
                return Err("收藏名称冲突，已停止导入。".into());
            }
            return Ok(path);
        }
        match crate::managed_file::OwnedFile::create(root, &path) {
            Ok(file) => {
                self.created.push((path.clone(), file));
                let file = &mut self.created.last_mut().unwrap().1.file;
                file.write_all(&image.bytes)
                    .and_then(|_| file.flush())
                    .map_err(|_| "无法写入收藏图片。")?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = FavoriteSource::open(root, &path).and_then(|src| src.read(false));
                if existing.is_none_or(|old| old.bytes != image.bytes) {
                    return Err("同名图片无法核对，已保留原文件。".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Other => {
                return Err("创建或校验失败，可能残留未登记文件。".into());
            }
            Err(_) => return Err("无法在收藏目录中新建文件。".into()),
        }
        Ok(path)
    }

    pub fn rollback(mut self) -> bool {
        let mut complete = true;
        for (_, file) in self.created.drain(..) {
            complete &= file.delete().is_ok();
        }
        complete
    }

    pub fn commit(mut self) {
        self.created.clear();
    }
}

#[cfg(windows)]
impl Drop for FavoriteBatch {
    fn drop(&mut self) {
        for (_, file) in self.created.drain(..) {
            if file.delete().is_err() {
                eprintln!("收藏回滚失败，未登记文件不会进入同步。");
            }
        }
    }
}

#[cfg(windows)]
pub struct PendingRemoval {
    file: crate::managed_file::OwnedFile,
    original: std::ffi::OsString,
}

#[cfg(windows)]
impl PendingRemoval {
    pub fn stage(root: &Path, path: &Path, remaining: &[String]) -> Result<Option<Self>, String> {
        if !favorite_path(root, path) || !favorite_name(path) {
            return Ok(None);
        }
        // Compare the registered names before taking DELETE access. Read-only
        // validation handles intentionally deny sharing for delete/rename.
        let Some((actual, id)) = favorite_reference(root, path) else { return Ok(None); };
        if actual.file_name() != path.file_name() || remaining.iter().any(|other| {
            favorite_reference(root, Path::new(other))
                .is_none_or(|(name, other_id)| name == actual || other_id == id)
        }) {
            return Ok(None);
        }
        let file = match crate::managed_file::OwnedFile::existing(root, path) {
            Ok(file) => file,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                ) =>
            {
                return Ok(None)
            }
            Err(_) => return Err("无法暂存收藏文件，请稍后重试。".into()),
        };
        if crate::managed_file::identity(&file.file).ok() != Some(id) { return Ok(None); }
        let original = path.file_name().ok_or("收藏名称无效。")?.to_owned();
        if read_image_handle(&file.file, FAVORITE_LIMIT).is_none_or(|image| !verified(path, &image)) {
            return Ok(None);
        }
        let staging = format!(".remove-{}.pending", uuid::Uuid::new_v4().simple());
        file.rename(std::ffi::OsStr::new(&staging))
            .map_err(|_| "收藏图片暂存失败，未修改设置。")?;
        Ok(Some(Self { file, original }))
    }
    pub fn restore(self) -> bool {
        self.file.rename(&self.original).is_ok()
    }
    pub fn finish(self) -> bool {
        self.file.delete().is_ok()
    }
}

pub fn favorite_from_data_url(value: &str) -> Option<LocalImageResource> {
    let (header, data) = value.split_once(',')?;
    if data.len() > FAVORITE_LIMIT.div_ceil(3) * 4 {
        return None;
    }
    let bytes = crate::database::decode_image_payload(value)?;
    if bytes.len() > FAVORITE_LIMIT {
        return None;
    }
    let image = validated_image(bytes)?;
    (image.extension != "bmp" && header == format!("data:{};base64", image.mime)).then_some(image)
}

/// Reads through the caller's handle: a cloned or reopened path is never
/// substituted for the file that was checked.
fn read_image_handle(file: &File, max_bytes: usize) -> Option<LocalImageResource> {
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return None;
    }

    validated_image(bytes)
}

fn validated_image(bytes: Vec<u8>) -> Option<LocalImageResource> {
    let format = crate::database::bounded_image_format(&bytes)?;
    let (extension, mime) = match format {
        ImageFormat::Png => ("png", "image/png"),
        ImageFormat::Jpeg => ("jpg", "image/jpeg"),
        ImageFormat::Gif => ("gif", "image/gif"),
        ImageFormat::WebP => ("webp", "image/webp"),
        ImageFormat::Bmp => ("bmp", "image/bmp"),
        _ => return None,
    };
    crate::database::decode_bounded_image(&bytes)?;
    Some(LocalImageResource {
        bytes,
        extension,
        mime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Cursor;

    fn fixture() -> (PathBuf, PathBuf, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("tiez-image-scope-{}", uuid::Uuid::new_v4()));
        let root = dir.join("trusted");
        fs::create_dir_all(&root).unwrap();
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        (dir, root, bytes.into_inner())
    }

    #[test]
    fn accepts_mislabeled_image_and_preserves_original_bytes() {
        let (dir, root, png) = fixture();
        let path = root.join("cache.jpg");
        fs::write(&path, &png).unwrap();
        let resource = read_local_image(&path, &[root], 1024).unwrap();
        assert_eq!(resource.bytes, png);
        assert_eq!(resource.extension, "png");
        assert_eq!(resource.mime, "image/png");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_non_images_and_truncated_signatures() {
        let (dir, root, _) = fixture();
        for (name, bytes) in [
            ("private.png", b"private text".as_slice()),
            ("broken.gif", b"GIF89a".as_slice()),
        ] {
            let path = root.join(name);
            fs::write(&path, bytes).unwrap();
            assert!(read_local_image(&path, std::slice::from_ref(&root), 1024).is_none());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_parent_escape_and_sibling_prefix_even_for_valid_images() {
        let (dir, root, png) = fixture();
        fs::write(dir.join("private.png"), &png).unwrap();
        let sibling = dir.join("trusted-extra");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("image.png"), &png).unwrap();
        for path in [root.join("../private.png"), sibling.join("image.png")] {
            assert!(read_local_image(&path, std::slice::from_ref(&root), 1024).is_none());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_images_larger_than_the_byte_limit() {
        let (dir, root, png) = fixture();
        let path = root.join("large.png");
        fs::write(&path, &png).unwrap();
        assert!(read_local_image(&path, &[root], png.len() - 1).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
