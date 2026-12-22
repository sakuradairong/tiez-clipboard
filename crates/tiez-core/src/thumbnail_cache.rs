//! Disposable card previews for public, managed image attachments.
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::database::public_history_payload_sql;
use crate::managed_file;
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
    identity: u128,
    source: Arc<File>,
}

fn stamp(file: &File) -> Option<(u64, u128)> {
    let metadata = file.metadata().ok()?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    metadata.is_file().then_some((metadata.len(), modified.as_nanos()))
}

impl Key {
    pub fn new(id: i64, path: &Path, width: u32, height: u32) -> Option<Self> {
        if id <= 0 || !managed_file::managed_image_name(path) { return None; }
        let parent = path.parent()?;
        if parent.file_name()? != "attachments" { return None; }
        let source = managed_file::open_image_source(parent, path).ok()?;
        Some(Self {
            id, path: path.into(), width, height, stamp: stamp(&source)?,
            identity: managed_file::identity(&source).ok()?, source: Arc::new(source),
        })
    }

    /// Decode from the handle that supplied the cache key and file identity.
    pub fn source_for_decode(&self) -> Option<File> {
        self.source.try_clone().ok()
    }

    fn file(&self, root: &Path) -> Option<PathBuf> {
        let (len, modified) = self.stamp;
        let name = self.path.file_name()?.to_str()?;
        Some(root.join(format!("{}_{}_{len:x}_{modified:x}_{:x}_{}x{}.card", self.id, name, self.identity, self.width, self.height)))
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

pub(crate) struct Cards {
    root: PathBuf,
    entries: Mutex<HashMap<i64, HashSet<PathBuf>>>,
    writes: Mutex<()>,
}

impl Core {
    pub fn read_card_thumbnail(&self, key: &Key, cancelled: &AtomicBool) -> Option<Vec<u8>> {
        let cache = self.thumbnail_cache.as_ref()?;
        let _work = self.shutdown.begin()?;
        if cancelled.load(Ordering::Acquire) { return None; }
        self.verify_card_source(key)?;
        public_image(&*self.db.conn.lock().ok()?, key)?;
        let path = key.file(&cache.root)?;
        if !cache.entries.lock().ok()?.get(&key.id)?.contains(&path) { return None; }
        let file = managed_file::open(&cache.root, &path, OpenOptions::new().read(true).write(true)).ok()?;
        let mut data = Vec::new();
        (&file).take(MAX_FILE_BYTES + 1).read_to_end(&mut data).ok()?;
        if data.len() as u64 > MAX_FILE_BYTES || cancelled.load(Ordering::Acquire) { return None; }
        self.verify_card_source(key)?;
        public_image(&*self.db.conn.lock().ok()?, key)?;
        let _ = file.set_modified(SystemTime::now());
        Some(data)
    }

    pub fn write_card_thumbnail(&self, key: &Key, data: &[u8], cancelled: &AtomicBool) {
        let Some(cache) = &self.thumbnail_cache else { return; };
        let Some(_work) = self.shutdown.begin() else { return; };
        if data.len() as u64 > MAX_FILE_BYTES || cancelled.load(Ordering::Acquire) { return; }
        let _ = (|| {
            self.verify_card_source(key)?;
            public_image(&*self.db.conn.lock().ok()?, key)?;
            let _writer = cache.writes.lock().ok()?;
            let destination = key.file(&cache.root)?;
            let root = managed_file::directory(&cache.root).ok()?;
            if !make_room(cache, &destination, data.len() as u64).ok()? { return None; }
            let temporary = root.join(format!("{}.card.tmp", uuid::Uuid::new_v4()));
            let mut file = managed_file::create_new(&root, &temporary).ok()?;
            let written = file.write_all(data).is_ok();
            drop(file);

            let published = (|| {
                if !written || cancelled.load(Ordering::Acquire) { return None; }
                self.verify_card_source(key)?;
                managed_file::directory(&cache.root).ok()?;
                let conn = self.db.conn.lock().ok()?;
                public_image(&conn, key)?;
                let mut entries = cache.entries.lock().ok()?;
                match fs::symlink_metadata(&destination) {
                    Ok(meta) if !meta.is_file() || managed_file::is_reparse(&meta) => return None,
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
                fs::rename(&temporary, &destination).ok()?;
                entries.entry(key.id).or_default().insert(destination);
                Some(())
            })();
            if published.is_none() && managed_file::remove(&root, &temporary).is_err() {
                eprintln!("Could not remove an unpublished card cache file.");
            }
            published
        })();
    }

    fn verify_card_source(&self, key: &Key) -> Option<()> {
        let root = self.data_dir.0.lock().ok()?.join("attachments");
        let image = managed_file::open_image_source(&root, &key.path).ok()?;
        (stamp(&key.source)? == key.stamp && stamp(&image)? == key.stamp
            && managed_file::identity(&image).ok()? == key.identity).then_some(())

    }
}

fn card_id(path: &Path) -> Option<i64> {
    let mut parts = path.file_stem()?.to_str()?.split('_');
    let id = parts.next()?.parse::<i64>().ok().filter(|id| *id > 0)?;
    if parts.next()? != "img" { return None; }
    let image = format!("img_{}", parts.next()?);
    if !managed_file::managed_image_name(Path::new(&image)) { return None; }
    u64::from_str_radix(parts.next()?, 16).ok()?;
    u128::from_str_radix(parts.next()?, 16).ok()?;
    let size_or_identity = parts.next()?;
    let size = if size_or_identity.contains('x') {
        size_or_identity
    } else {
        u128::from_str_radix(size_or_identity, 16).ok()?;
        parts.next()?
    };
    let (width, height) = size.split_once('x')?;
    width.parse::<u32>().ok().filter(|value| *value > 0)?;
    height.parse::<u32>().ok().filter(|value| *value > 0)?;
    (parts.next().is_none() && path.extension()? == "card").then_some(id)
}

fn temporary_card(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".card.tmp"))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

fn cache_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let root = match managed_file::directory(root) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for entry in fs::read_dir(&root)? {
        let path = entry?.path();
        if card_id(&path).is_none() && !temporary_card(&path) {
            if path.extension().is_some_and(|extension| extension == "card") {
                eprintln!("Skipped card cleanup for an unmanaged file name.");
            }
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_file() && !managed_file::is_reparse(&metadata) {
            files.push(path);
        } else {
            eprintln!("Skipped card cleanup for a redirected or unexpected file.");
        }
    }
    Ok(files)
}

fn make_room(cache: &Cards, destination: &Path, incoming: u64) -> io::Result<bool> {
    let root = &cache.root;
    let mut entries = Vec::new();
    let mut bytes = incoming;
    for file in cache_files(root)? {
        if file == destination { continue; }
        if file.extension().is_some_and(|extension| extension == "tmp") {
            managed_file::remove(root, &file)?;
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
        match managed_file::remove(root, &path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        if let Some(id) = card_id(&path) {
            let mut entries = cache.entries.lock().map_err(|_| io::Error::other("Card cache lock poisoned"))?;
            if let Some(files) = entries.get_mut(&id) {
                files.remove(&path);
                if files.is_empty() { entries.remove(&id); }
            }
        }
        count -= 1;
        bytes -= size;
    }
    Ok(count <= MAX_FILES && bytes <= MAX_BYTES)
}

pub(crate) fn purge_for_restore(dir: &Path) -> io::Result<()> {
    let root = dir.join(DIRECTORY);
    for path in cache_files(&root)? {
        managed_file::remove(&root, &path)?;
    }
    Ok(())
}

pub(crate) fn set_retention_card_deferral(conn: &Connection, defer: bool) -> rusqlite::Result<bool> {
    let installed = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE type = 'table' AND name = 'tiez_card_retention')",
        [], |row| row.get::<_, bool>(0),
    )?;
    if installed {
        conn.execute("UPDATE temp.tiez_card_retention SET defer = ?1", [defer])?;
    }
    Ok(installed)
}

/// Only called after the retention savepoint commits. Cache I/O cannot undo
/// the eviction. An orphaned cache entry can be removed on the next startup.
pub(crate) fn purge_evicted_cards(conn: &Connection, ids: &[i64]) {
    let Ok(mut purge) = conn.prepare_cached("SELECT tiez_forget_card(?1)") else {
        eprintln!("Could not prepare thumbnail cleanup after local retention.");
        return;
    };
    for &id in ids {
        if purge.query_row([id], |row| row.get::<_, i64>(0)).is_err() {
            eprintln!("Could not remove a thumbnail after local retention.");
        }
    }
}

pub(crate) fn install(conn: &Connection, dir: &Path) -> rusqlite::Result<Arc<Cards>> {
    let setup = (|| -> io::Result<Cards> {
        let root = managed_file::directory(dir)?.join(DIRECTORY);
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        let root = managed_file::directory(&root)?;
        let mut entries = HashMap::<i64, HashSet<PathBuf>>::new();
        let mut public = conn.prepare(&format!(
            "SELECT EXISTS(SELECT 1 FROM clipboard_history ch
               WHERE ch.id = ?1 AND ch.content_type = 'image' AND ch.is_external = 1 AND {})",
            public_history_payload_sql(),
        )).map_err(io::Error::other)?;
        for file in cache_files(&root)? {
            if let Some(id) = card_id(&file) {
                let has_identity = file.file_stem().and_then(|stem| stem.to_str())
                    .is_some_and(|stem| stem.split('_').count() == 7);
                if has_identity && public.query_row([id], |row| row.get::<_, bool>(0)).map_err(io::Error::other)? {
                    entries.entry(id).or_default().insert(file);
                } else {
                    managed_file::remove(&root, &file)?;
                }
            } else {
                managed_file::remove(&root, &file)?;
            }
        }
        Ok(Cards { root, entries: Mutex::new(entries), writes: Mutex::new(()) })
    })().map_err(|err| rusqlite::Error::UserFunctionError(Box::new(err)))?;
    let cache = Arc::new(setup);
    let purge = cache.clone();
    conn.create_scalar_function("tiez_forget_card", 1, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |ctx| {
        let id = ctx.get::<i64>(0)?;
        let mut entries = purge.entries.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        if let Some(paths) = entries.get(&id) {
            for path in paths {
                match managed_file::remove(&purge.root, path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(rusqlite::Error::UserFunctionError(Box::new(err))),
                }
            }
            entries.remove(&id);
        }
        Ok(0i64)
    })?;
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TEMP TABLE tiez_card_retention (defer INTEGER NOT NULL);
         INSERT INTO temp.tiez_card_retention VALUES (0);
         CREATE TEMP TRIGGER tiez_card_delete BEFORE DELETE ON main.clipboard_history
         WHEN old.content_type = 'image' AND NOT (SELECT defer FROM temp.tiez_card_retention)
         BEGIN SELECT tiez_forget_card(old.id); END;
         CREATE TEMP TRIGGER tiez_card_update BEFORE UPDATE OF id, content_type, content, preview, html_content, tags, is_external ON main.clipboard_history
         WHEN old.content_type = 'image' AND (old.id IS NOT new.id OR old.content_type IS NOT new.content_type
           OR old.content IS NOT new.content OR old.preview IS NOT new.preview OR old.html_content IS NOT new.html_content
           OR old.tags IS NOT new.tags OR old.is_external IS NOT new.is_external)
         BEGIN SELECT tiez_forget_card(old.id); END;
         CREATE TEMP TRIGGER tiez_card_tag_insert BEFORE INSERT ON main.entry_tags
         WHEN (SELECT content_type FROM clipboard_history WHERE id = new.entry_id) = 'image'
         BEGIN SELECT tiez_forget_card(new.entry_id); END;
         CREATE TEMP TRIGGER tiez_card_tag_update BEFORE UPDATE ON main.entry_tags
         WHEN (SELECT content_type FROM clipboard_history WHERE id = new.entry_id) = 'image'
         BEGIN SELECT tiez_forget_card(new.entry_id); END;
         CREATE TEMP TRIGGER tiez_card_tag_delete BEFORE DELETE ON main.entry_tags
         WHEN (SELECT content_type FROM clipboard_history WHERE id = old.entry_id) = 'image'
         BEGIN SELECT tiez_forget_card(old.entry_id); END;"
    )?;
    tx.commit()?;
    Ok(cache)
}
