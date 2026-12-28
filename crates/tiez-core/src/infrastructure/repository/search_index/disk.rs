//! Disposable side database. No ATTACH, and no reference to this directory in
//! the backup or sync formats. Holds a Windows no-delete lease for its lifetime.
use crate::managed_file;
use rusqlite::{params, Connection, OpenFlags};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{erasure::Erasure, Cache, Privacy, Result};

pub(crate) const DIRECTORY: &str = "search-cache";
const FILE: &str = "history.fts5";
const PROOF: &str = "history.seal";
const FORMAT: i64 = 7;
const MAX_BYTES: u64 = 512 * 1024 * 1024;
// The trigram window is formed before SQLite sees it. Each keyed gram is
// exactly one ASCII token, including grams made from punctuation or spaces.
const FTS: &str = "CREATE VIRTUAL TABLE postings USING fts5(
    content, source_app, tokenize='ascii', detail=none, content='erase_source', content_rowid='id'
)";
const META: &str = "CREATE TABLE stamp(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), format INTEGER NOT NULL,
    source TEXT, policy INTEGER NOT NULL, watermark INTEGER NOT NULL,
    cursor INTEGER, ready INTEGER NOT NULL, prunable INTEGER,
    indexed_rows INTEGER, scanned_rows INTEGER
)";
const SCAN: &str = "CREATE TABLE scan(id INTEGER PRIMARY KEY, protected INTEGER NOT NULL)";
const ERASURE: &str = "CREATE TABLE erasure(id INTEGER PRIMARY KEY, payload BLOB NOT NULL)";

// Use an external-content view so ordinary DELETE drives FTS5's secure
// format upgrade too. Never expose new history text as the old delete input.
const SOURCE: &str = "CREATE VIEW erase_source AS SELECT id,
    tiez_erase_field(id,payload,0) AS content,
    tiez_erase_field(id,payload,1) AS source_app FROM erasure";

fn invalid() -> io::Error {
    io::Error::other("本地搜索缓存无法确认")
}

/// A separate WAL reader can scan large histories without retaining the writer
/// mutex. Never use a URI, immutable mode (which ignores WAL) or CREATE here.
pub(super) struct History {
    root: PathBuf,
    id: u128,
}

impl History {
    pub(super) fn bind(dir: &Path) -> Option<Self> {
        let root = managed_file::directory(dir).ok()?;
        let db = managed_file::open(&root, &root.join("clipboard.db"), OpenOptions::new().read(true)).ok()?;
        managed_file::require_single_link(&db).ok()?;
        let id = managed_file::identity(&db).ok()?;
        Some(Self { root, id })
    }

    pub(super) fn reader(&self) -> Option<Connection> {
        let root = &self.root;
        #[cfg(windows)]
        let _directory = managed_file::lease_directory(root).ok()?;
        let path = root.join("clipboard.db");
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
            opts.share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0);
        }
        let db = managed_file::open(root, &path, &mut opts).ok()?;
        managed_file::require_single_link(&db).ok()?;
        if managed_file::identity(&db).ok()? != self.id { return None; }
        for name in ["clipboard.db-wal", "clipboard.db-shm", "clipboard.db-journal"] {
            match fs::symlink_metadata(root.join(name)) {
                Ok(meta) if meta.is_file() && !managed_file::is_reparse(&meta) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => return None,
            }
        }
        let reader = Connection::open_with_flags(&path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
        // This read-only connection never owns the capture mutex.
        reader.busy_timeout(Duration::from_millis(24)).ok()?;
        reader.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;
             PRAGMA cache_size=-2048; PRAGMA mmap_size=0;",
        ).ok()?;
        let mode: String = reader.pragma_query_value(None, "journal_mode", |r| r.get(0)).ok()?;
        mode.eq_ignore_ascii_case("wal").then_some(reader)
    }
}

/// Called before the main connection can modify the database, and after a
/// complete checkpoint. Uncheckpointed history must never reuse a seal.
pub(crate) fn source_stamp(dir: &Path) -> Option<String> {
    #[cfg(windows)]
    managed_file::local_volume(dir).ok()?;
    let root = managed_file::directory(dir).ok()?;
    for name in ["clipboard.db-wal", "clipboard.db-journal"] {
        match fs::symlink_metadata(root.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(m) if !managed_file::is_reparse(&m) && m.is_file() && m.len() == 0 => {}
            _ => return None,
        }
    }
    let mut file = managed_file::open(&root, &root.join("clipboard.db"), OpenOptions::new().read(true)).ok()?;
    stamp_of(&mut file)
}

fn stamp_of(file: &mut File) -> Option<String> {
    file.rewind().ok()?;
    managed_file::require_single_link(&file).ok()?;
    let mut header = [0u8; 100];
    file.read_exact(&mut header).ok()?;
    if !header.starts_with(b"SQLite format 3\0") { return None; }
    let id = managed_file::identity(&file).ok()?;
    let meta = file.metadata().ok()?;
    // Includes SQLite's file change counter, schema cookie and version-valid-for.
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{id}:{}:{header:?}:{}", meta.len(), modified.as_nanos()))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Recovery {
    source: String,
    index: String,
    history: Option<String>,
}

pub(super) struct Lease {
    path: PathBuf,
    file: File,
    #[cfg(windows)]
    _directories: [File; 2],
}

impl Lease {
    // Windows may defer the main file's last-write timestamp until after
    // SQLite closes its write handle. A timestamp mismatch alone is never
    // ignored. Permit reuse only with the same identity, size and header
    // and a second, independent tag over the entire checkpointed image.
    // This optional read has its own small slice of the exit budget. The
    // normal fast path never reads the history body at startup.
    fn history_tag(&self, key: &Erasure, stamp: &str, stop: impl Fn() -> bool) -> Result<String> {
        let root = self.path.parent().and_then(Path::parent).ok_or_else(invalid)?;
        let mut db = managed_file::open(root, &root.join("clipboard.db"), OpenOptions::new().read(true))?;
        let len = db.metadata()?.len();
        if stop() || len > MAX_BYTES || stamp_of(&mut db).as_deref() != Some(stamp) {
            return Err(invalid().into());
        }
        db.rewind()?;
        let tag = key.file_tag(db.try_clone()?, len, b"tiez-search-history-v1", stop)?;
        if stamp_of(&mut db).as_deref() != Some(stamp) { return Err(invalid().into()); }
        Ok(tag)
    }

    fn context(
        &self, key: &Erasure, source: &str, policy: i64, interrupt: impl Fn() -> bool,
    ) -> Result<String> {
        // SQLite is closed. Deny writers and renames throughout the read and
        // bind the result to the no-delete lease, not just its pathname.
        let root = self.path.parent().ok_or_else(invalid)?;
        let file = managed_file::open_image_source(root, &self.path)?;
        managed_file::require_single_link(&file)?;
        let id = managed_file::identity(&file)?;
        let len = file.metadata()?.len();
        if len == 0 || len > MAX_BYTES || managed_file::identity(&self.file)? != id {
            return Err(invalid().into());
        }
        let tag = key.file_tag(file, len, b"tiez-search-file-seal-v1", interrupt)?;
        Ok(serde_json::to_string(&(FORMAT, source, policy, id.to_string(), len, tag))?)
    }

    fn resume(
        &self, source: &str, policy: i64, proof: &str, worker: &Arc<super::WriteLifecycle>,
    ) -> Result<(Connection, i64, Option<i64>, bool, Option<i64>, Arc<Erasure>)> {
        let (key, expected) = Erasure::restore(proof)?;
        let saved: Recovery = serde_json::from_str(&expected)?;
        if source != saved.source {
            let (current, _) = source.rsplit_once(':').ok_or_else(invalid)?;
            let (original, _) = saved.source.rsplit_once(':').ok_or_else(invalid)?;
            if current != original || saved.history.as_ref().ok_or_else(invalid)?
                != &self.history_tag(&key, source, || worker.closing())?
            {
                return Err(invalid().into());
            }
        }
        if self.context(&key, &saved.source, policy, || worker.closing())? != saved.index || worker.closing() {
            return Err(invalid().into());
        }
        // Unauthenticated bytes never reach SQLite, including schema parsing.
        let conn = self.connect()?;
        let key = Arc::new(key);
        key.install(&conn)?;
        // Only this disposable startup validation is interruptible. Do not
        // interrupt committed history, or normal dirty-row work at shutdown.
        let closing = worker.clone();
        conn.progress_handler(2048, Some(move || closing.closing()));
        let (watermark, cursor, ready, count) = validate(&conn, &saved.source, policy)?;
        conn.progress_handler(0, None::<fn() -> bool>);
        Ok((conn, watermark, cursor, ready, count, key))
    }

    fn acquire(path: &Path) -> io::Result<Self> {
        let root = path.parent().ok_or_else(invalid)?;
        #[cfg(windows)]
        let directories = [
            managed_file::lease_directory(root.parent().ok_or_else(invalid)?)?,
            managed_file::lease_directory(root)?,
        ];
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
            opts.share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0);
        }
        let file = managed_file::open(root, path, &mut opts)?;
        managed_file::require_single_link(&file)?;
        #[cfg(windows)]
        if managed_file::opened_path(&file)? != path { return Err(invalid()); }
        Ok(Self {
            path: path.to_owned(), file,
            #[cfg(windows)]
            _directories: directories,
        })
    }

    fn connect(&self) -> Result<Connection> {
        if self.file.metadata()?.len() > MAX_BYTES { return Err(invalid().into()); }
        let conn = Connection::open_with_flags(&self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(std::time::Duration::ZERO)?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF;
             PRAGMA temp_store=MEMORY;
             PRAGMA locking_mode=EXCLUSIVE;
             PRAGMA journal_mode=MEMORY;
             PRAGMA synchronous=FULL;
             PRAGMA secure_delete=ON;
             PRAGMA cache_size=-4096;
             PRAGMA mmap_size=0;",
        )?;
        let size: u64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        conn.execute_batch(&format!("PRAGMA max_page_count={};", MAX_BYTES / size.max(1)))?;
        Ok(conn)
    }

    fn remove(self) -> Result<()> {
        let Self { path, file, .. } = self;
        let root = path.parent().ok_or_else(invalid)?;
        let id = managed_file::identity(&file)?;
        drop(file);
        #[cfg(windows)]
        managed_file::remove_identical(root, &path, id)?;
        #[cfg(not(windows))]
        {
            if managed_file::identity(&Self::acquire(&path)?.file)? != id { return Err(invalid().into()); }
            managed_file::remove(root, &path)?;
        }
        Ok(())
    }
}

pub(super) fn discard(cache: Cache) -> Result<()> {
    let Cache { conn, lease, .. } = cache;
    drop(conn);
    lease.remove()
}

fn validate(conn: &Connection, source: &str, policy: i64) -> Result<(i64, Option<i64>, bool, Option<i64>)> {
    for (name, sql) in [("postings", FTS), ("stamp", META), ("scan", SCAN), ("erasure", ERASURE), ("erase_source", SOURCE)] {
        let actual: String = conn.query_row("SELECT sql FROM sqlite_schema WHERE name=?1", [name], |r| r.get(0))?;
        if actual != sql { return Err(invalid().into()); }
    }
    let unexpected: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE NOT (
            (type='view' AND name='erase_source') OR
            (type='table' AND name IN ('postings','stamp','scan','erasure','postings_data','postings_idx',
                                        'postings_config','postings_docsize'))))", [], |r| r.get(0),
    )?;
    if unexpected { return Err(invalid().into()); }
    let state = conn.query_row(
        "SELECT watermark, cursor, ready, prunable FROM stamp
         WHERE singleton=1 AND format=?1 AND source=?2 AND policy=?3
           AND ready IN (0,1) AND watermark>=0 AND (prunable IS NULL OR prunable>=0)
           AND indexed_rows=(SELECT count(*) FROM postings_docsize)
           AND indexed_rows=(SELECT count(*) FROM erasure)
           AND (SELECT v FROM postings_config WHERE k='secure-delete')=1
           AND scanned_rows=(SELECT count(*) FROM scan)
           AND watermark>=indexed_rows+scanned_rows",
        params![FORMAT, source, policy],
        |r| Ok((r.get::<_,i64>(0)?, r.get::<_,Option<i64>>(1)?, r.get::<_,bool>(2)?,
            r.get::<_,Option<i64>>(3)?)),
    )?;
    // The locked SQLite 3.45 FTS5 module implements xIntegrity (v4).
    // quick_check already calls its integrity-check command, including a
    // linear pass over postings. A second explicit pass would duplicate it.
    if conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(invalid().into());
    }
    conn.execute("UPDATE stamp SET source=NULL", [])?;
    Ok(state)
}

// Consume the only recovery proof before opening a live index. Even a malformed
// or truncated proof is removed by its own handle, never through a redirect.
fn take_proof(root: &Path) -> Result<Option<String>> {
    let path = root.join(PROOF);
    #[cfg(windows)]
    let opened = managed_file::OwnedFile::existing(root, &path);
    #[cfg(not(windows))]
    let opened = managed_file::open_image_source(root, &path);
    let mut owned = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    let file = &mut owned.file;
    #[cfg(not(windows))]
    let file = &mut owned;
    managed_file::require_single_link(file)?;
    let mut bytes = Vec::new();
    file.take(16385).read_to_end(&mut bytes)?;
    #[cfg(windows)]
    owned.delete()?;
    #[cfg(not(windows))]
    managed_file::remove(root, &path)?;
    Ok(String::from_utf8(bytes).ok().filter(|s| !s.is_empty() && s.len() <= 16384))
}

fn store_proof(root: &Path, proof: &str) -> Result<()> {
    let path = root.join(PROOF);
    #[cfg(windows)]
    {
        let mut owned = managed_file::OwnedFile::create(root, &path)?;
        if let Err(error) = owned.file.write_all(proof.as_bytes()).and_then(|_| owned.file.sync_all()) {
            owned.delete()?;
            return Err(error.into());
        }
    }
    #[cfg(not(windows))]
    {
        let mut file = managed_file::create_new(root, &path)?;
        file.write_all(proof.as_bytes())?;
        file.sync_all()?;
    }
    Ok(())
}

fn cache_path(dir: &Path, create: bool) -> Result<PathBuf> {
    #[cfg(windows)]
    managed_file::local_volume(dir)?;
    let parent = managed_file::directory(dir)?;
    let root = parent.join(DIRECTORY);
    #[cfg(windows)]
    managed_file::local_volume(&root)?;
    if create {
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let root = managed_file::directory(&root)?;
    if root.parent() != Some(parent.as_path()) { return Err(invalid().into()); }
    Ok(root.join(FILE))
}

/// Also handle a quick exit, a bad privacy setting or an error before the
/// worker claimed the previous session's cache. Never follow or unlink a redirect.
pub(super) fn invalidate(dir: &Path) -> Result<()> {
    let path = match cache_path(dir, false) {
        Ok(path) => path,
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => return Ok(()),
        Err(e) => return Err(e),
    };
    take_proof(path.parent().ok_or_else(invalid)?)?;
    match Lease::acquire(&path) {
        Ok(lease) => lease.remove(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn open(
    dir: &Path, source: Option<&str>, version: (i64, i64), privacy: Privacy,
    worker: &Arc<super::WriteLifecycle>,
) -> Result<(Cache, Option<i64>)> {
    let path = cache_path(dir, true)?;
    let root = path.parent().ok_or_else(invalid)?;
    let proof = take_proof(root)?;
    // A MEMORY journal never needs persistent sidecars. Refuse unexpected
    // ones, including dangling reparse points, before SQLite opens the path.
    for suffix in ["-wal", "-shm", "-journal"] {
        if !matches!(fs::symlink_metadata(root.join(format!("{FILE}{suffix}"))),
                     Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Err(invalid().into());
        }
    }
    match Lease::acquire(&path) {
        Ok(lease) => {
            if let (Some(source), Some(proof)) = (source, proof) {
                if let Ok((conn, watermark, cursor, ready, count, erasure)) =
                    lease.resume(source, privacy.key, &proof, worker)
                {
                    return Ok((Cache { conn, lease, erasure, version, privacy, watermark, cursor, ready,
                        reviewing: false, reader: None }, count));
                }
            }
            lease.remove()?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if worker.closing() { return Err(invalid().into()); }
    let erasure = Arc::new(Erasure::create()?);
    let created = managed_file::create_new(root, &path)?;
    let lease = Lease::acquire(&path)?;
    if managed_file::identity(&created)? != managed_file::identity(&lease.file)? {
        return Err(invalid().into());
    }
    drop(created);
    let conn = lease.connect()?;
    erasure.install(&conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(&format!("{META};{SCAN};{ERASURE};{SOURCE};{FTS};
        INSERT INTO postings(postings,rank) VALUES('secure-delete',1);"))?;
    tx.execute("INSERT INTO stamp VALUES(1,?1,NULL,?2,0,NULL,0,NULL,NULL,NULL)", params![FORMAT, privacy.key])?;
    tx.commit()?;
    Ok((Cache { conn, lease, erasure, version, privacy, watermark: 0, cursor: None, ready: false,
        reviewing: false, reader: None }, None))
}

pub(super) fn seal(cache: Cache, source: &str, prunable: Option<i32>, deadline: Instant) -> Result<()> {
    let stopping = move || deadline.saturating_duration_since(Instant::now()) < Duration::from_millis(200);
    cache.conn.progress_handler(2048, Some(stopping));
    if stopping() || write_stamp(&cache, source, prunable).is_err() { return discard(cache); }
    cache.conn.close().map_err(|(_, e)| e)?;
    let seal = || -> Result<()> {
        let index = cache.lease.context(&cache.erasure, source, cache.privacy.key, stopping)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let until = Instant::now() + (remaining / 4).min(Duration::from_millis(900));
        let history = if remaining > Duration::from_millis(600) {
            cache.lease.history_tag(&cache.erasure, source, || Instant::now() >= until).ok()
        } else { None };
        let context = serde_json::to_string(&Recovery { source: source.to_owned(), index, history })?;
        let root = cache.lease.path.parent().ok_or_else(invalid)?;
        let proof = cache.erasure.proof(&context)?;
        if stopping() { return Err(invalid().into()); }
        store_proof(root, &proof)
    };
    if seal().is_err() { return cache.lease.remove(); }
    Ok(())
}

fn write_stamp(cache: &Cache, source: &str, prunable: Option<i32>) -> Result<()> {
    let (indexed, scanned, encrypted): (i64, i64, i64) = cache.conn.query_row(
        "SELECT (SELECT count(*) FROM postings_docsize), (SELECT count(*) FROM scan),
                (SELECT count(*) FROM erasure)", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if indexed != encrypted { return Err(invalid().into()); }
    if cache.conn.execute(
        "UPDATE stamp SET source=?1, watermark=?2, cursor=?3, ready=?4, prunable=?5,
            indexed_rows=?6, scanned_rows=?7 WHERE singleton=1",
        params![source, cache.watermark, cache.cursor, cache.ready, prunable, indexed, scanned],
    )? != 1 { return Err(invalid().into()); }
    Ok(())
}
