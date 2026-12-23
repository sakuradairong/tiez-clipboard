//! Bounded reads of actual images from explicitly trusted local directories.

use image::ImageFormat;
use std::fs::File;
use std::io::Read;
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
    if root.file_name()? != "attachments" || !crate::managed_file::managed_image_name(path) { return None; }
    let image = read_managed_image(path, &[root.to_owned()], limit)?;
    (path.file_name()?.to_str()? == content_name("img", &image)).then_some(image)
}

/// Only an explicitly managed attachment can cross the sync boundary.
pub fn read_managed_image(path: &Path, roots: &[PathBuf], max_bytes: usize) -> Option<LocalImageResource> {
    let root = roots.iter().find(|root| path.parent() == Some(root.as_path()))?;
    let file = crate::managed_file::open_image_source(root, path).ok()?;
    read_image_handle(file, max_bytes)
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

    read_image_handle(File::open(&path).ok()?, max_bytes)
}

/// An explicit picker/drop grants read access to one source only. Validate the
/// bytes before storing them under an extension selected by the decoder.
pub fn read_selected_image(path: &Path, max_bytes: usize) -> Option<LocalImageResource> {
    if !path.is_absolute() { return None; }
    read_image_handle(File::open(path).ok()?, max_bytes)
}

pub fn open_favorite(root: &Path, path: &Path) -> std::io::Result<File> {
    crate::managed_file::open_image_source(root, path)
}

pub fn save_favorite(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{self, Write};
    std::fs::create_dir_all(root)?;
    match crate::managed_file::create_new(root, path) {
        Ok(mut file) => {
            let result = file.write_all(bytes);
            drop(file);
            if result.is_err() { let _ = crate::managed_file::remove(root, path); }
            result
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let mut saved = Vec::new();
            open_favorite(root, path)?.take(bytes.len() as u64 + 1).read_to_end(&mut saved)?;
            if saved == bytes { Ok(()) } else { Err(err) }
        }
        Err(err) => Err(err),
    }
}

pub fn remove_favorite(root: &Path, path: &Path) -> std::io::Result<()> {
    crate::managed_file::remove(root, path)
}

fn read_image_handle(file: File, max_bytes: usize) -> Option<LocalImageResource> {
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
    use std::io::Cursor;
    use std::fs;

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
