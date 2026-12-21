//! Disposable card previews for public, managed image attachments.
use rusqlite::{params, Connection, OptionalExtension};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::database::{public_history_payload_sql, sensitive_tags_sql};
use crate::Core;

const DIRECTORY: &str = "card-thumbnails-v1";
const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Key {
    id: i64,
    path: PathBuf,
    width: u32,
    height: u32,
    stamp: (u64, u128),
}

fn stamp(path: &Path) -> Option<(u64, u128)> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    metadata.is_file().then_some((metadata.len(), modified.as_nanos()))
}

impl Key {
    pub fn new(id: i64, path: &Path, width: u32, height: u32) -> Option<Self> {
        let name = path.file_stem()?.to_str()?.strip_prefix("img_")?;
        let extension = path.extension()?.to_str()?;
        if id <= 0 || name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !matches!(extension, "png" | "jpg" | "gif" | "webp" | "bmp") {
            return None;
        }
        Some(Self { id, path: path.into(), width, height, stamp: stamp(path)? })
    }

    fn file(&self, root: &Path) -> Option<PathBuf> {
        let (len, modified) = self.stamp;
        let name = self.path.file_name()?.to_str()?;
        Some(root.join(format!("{}_{}_{len:x}_{modified:x}_{}x{}.card", self.id, name, self.width, self.height)))
    }
}

fn public_image(conn: &Connection, key: &Key) -> Option<()> {
    let public_payload = public_history_payload_sql();
    conn.prepare_cached(&format!(
        "SELECT 1 FROM clipboard_history ch WHERE id = ?1 AND content = ?2 AND content_type = 'image'
           AND is_external = 1 AND {public_payload}"
    )).and_then(|mut statement| statement.query_row(params![key.id, key.path.to_str()], |_| Ok(())).optional())
        .ok().flatten()
}

impl Core {
    /// Look up an image only while the raw row is eligible. UI-provided paths
    /// can come from a snapshot taken before a tag or encryption change.
    pub fn read_card_thumbnail(&self, key: &Key, cancelled: &AtomicBool) -> Option<Vec<u8>> {
        self.with_card_cache(key, cancelled, |root| {
            let path = key.file(root)?;
            let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
            let mut data = Vec::new();
            (&file).take(MAX_FILE_BYTES + 1).read_to_end(&mut data).ok()?;
            if data.len() as u64 > MAX_FILE_BYTES || cancelled.load(Ordering::Acquire) { return None; }
            let _ = file.set_modified(SystemTime::now());
            Some(data)
        })
    }

    pub fn write_card_thumbnail(&self, key: &Key, data: &[u8], cancelled: &AtomicBool) {
        if data.len() as u64 > MAX_FILE_BYTES { return; }
        let _ = self.with_card_cache(key, cancelled, |root| {
            let destination = key.file(root)?;
            fs::create_dir_all(root).ok()?;
            if !make_room(root, &destination, data.len() as u64).ok()? { return None; }
            let temporary = root.join(format!("{}.card.tmp", uuid::Uuid::new_v4()));
            let mut file = File::create_new(&temporary).ok()?;
            let written = file.write_all(data).is_ok();
            drop(file);
            if written && !cancelled.load(Ordering::Acquire) && fs::rename(&temporary, &destination).is_ok() {
                return Some(());
            }
            let _ = fs::remove_file(temporary);
            None
        });
    }

    fn with_card_cache<T>(&self, key: &Key, cancelled: &AtomicBool, access: impl FnOnce(&Path) -> Option<T>) -> Option<T> {
        if !self.thumbnail_cache || cancelled.load(Ordering::Acquire) { return None; }
        let _work = self.shutdown.begin()?;
        let dir = self.data_dir.0.lock().ok()?.canonicalize().ok()?;
        let source = key.path.canonicalize().ok()?;
        // Paths outside the managed attachment directory can change independently.
        if source.parent()? != dir.join("attachments") || stamp(&source)? != key.stamp { return None; }
        let conn = self.db.conn.lock().ok()?;
        public_image(&conn, key)?;
        let root = dir.join(DIRECTORY);
        if let Ok(actual) = root.canonicalize() {
            if actual != root { return None; }
        }
        if cancelled.load(Ordering::Acquire) { return None; }
        access(&root)
    }
}

fn cache_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name.ends_with(".card") || name.ends_with(".card.tmp")) {
            files.push(entry.path());
        }
    }
    Ok(files)
}

fn make_room(root: &Path, destination: &Path, incoming: u64) -> io::Result<bool> {
    let mut entries = Vec::new();
    let mut bytes = incoming;
    for file in cache_files(root)? {
        if file == destination { continue; }
        if file.extension().is_some_and(|extension| extension == "tmp") {
            fs::remove_file(file)?;
            continue;
        }
        let metadata = file.metadata()?;
        bytes += metadata.len();
        entries.push((metadata.modified().unwrap_or(UNIX_EPOCH), metadata.len(), file));
    }
    entries.sort_unstable_by_key(|(used, _, _)| *used);
    let mut count = entries.len() + 1;
    for (_, size, path) in entries {
        if count <= MAX_FILES && bytes <= MAX_BYTES { break; }
        fs::remove_file(path)?;
        count -= 1;
        bytes -= size;
    }
    Ok(count <= MAX_FILES && bytes <= MAX_BYTES)
}

fn purge(root: &Path, id: Option<i64>) -> io::Result<()> {
    let prefix = id.map(|id| format!("{id}_"));
    for file in cache_files(root)? {
        if prefix.as_ref().is_none_or(|prefix| file.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(prefix))) || file.extension().is_some_and(|ext| ext == "tmp") {
            fs::remove_file(file)?;
        }
    }
    Ok(())
}

pub(crate) fn purge_for_restore(dir: &Path) -> io::Result<()> {
    purge(&dir.join(DIRECTORY), None)
}

pub(crate) fn install(conn: &Connection, dir: &Path) -> rusqlite::Result<()> {
    let root = dir.join(DIRECTORY);
    conn.create_scalar_function("tiez_forget_card", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
        let id = ctx.get::<i64>(0)?;
        purge(&root, Some(id)).map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
        Ok(0i64)
    })?;
    let tags = sensitive_tags_sql();
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(&format!(
        "CREATE TEMP TRIGGER tiez_card_delete BEFORE DELETE ON main.clipboard_history
         WHEN old.content_type = 'image' BEGIN SELECT tiez_forget_card(old.id); END;
         CREATE TEMP TRIGGER tiez_card_update BEFORE UPDATE OF id, content_type, content, preview, html_content, tags, is_external ON main.clipboard_history
         WHEN old.content_type = 'image' AND (old.id IS NOT new.id OR old.content_type IS NOT new.content_type
           OR old.content IS NOT new.content OR old.preview IS NOT new.preview OR old.html_content IS NOT new.html_content
           OR old.tags IS NOT new.tags OR old.is_external IS NOT new.is_external)
         BEGIN SELECT tiez_forget_card(old.id); END;
         CREATE TEMP TRIGGER tiez_card_tag_insert BEFORE INSERT ON main.entry_tags
         WHEN new.tag COLLATE NOCASE IN ({tags}) AND (SELECT content_type FROM clipboard_history WHERE id = new.entry_id) = 'image'
         BEGIN SELECT tiez_forget_card(new.entry_id); END;
         CREATE TEMP TRIGGER tiez_card_tag_update BEFORE UPDATE ON main.entry_tags
         WHEN new.tag COLLATE NOCASE IN ({tags}) AND (SELECT content_type FROM clipboard_history WHERE id = new.entry_id) = 'image'
         BEGIN SELECT tiez_forget_card(new.entry_id); END;"
    ))?;
    tx.commit()
}
