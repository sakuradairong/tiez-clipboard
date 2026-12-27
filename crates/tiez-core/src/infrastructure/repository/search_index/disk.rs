//! Disposable side database. No ATTACH, and no reference to this directory in
//! the backup or sync formats. Holds a Windows no-delete lease for its lifetime.
use crate::managed_file;
use rusqlite::{params, Connection, OpenFlags};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{erasure::Erasure, Cache, Privacy, Result};

pub(crate) const DIRECTORY: &str = "search-cache";
const FILE: &str = "history.fts5";
const FORMAT: i64 = 5;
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
    indexed_rows INTEGER, scanned_rows INTEGER, proof TEXT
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

/// Called before the main connection can modify the database, and after a
/// complete checkpoint. Uncheckpointed history must never reuse a seal.
pub(crate) fn source_stamp(dir: &Path) -> Option<String> {
    let root = managed_file::directory(dir).ok()?;
    for name in ["clipboard.db-wal", "clipboard.db-journal"] {
        match fs::symlink_metadata(root.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Ok(m) if !managed_file::is_reparse(&m) && m.is_file() && m.len() == 0 => {}
            _ => return None,
        }
    }
    let mut file = managed_file::open(&root, &root.join("clipboard.db"), OpenOptions::new().read(true)).ok()?;
    let mut header = [0u8; 100];
    file.read_exact(&mut header).ok()?;
    if !header.starts_with(b"SQLite format 3\0") { return None; }
    let id = managed_file::identity(&file).ok()?;
    let meta = file.metadata().ok()?;
    // Includes SQLite's file change counter, schema cookie and version-valid-for.
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{id}:{}:{}:{header:?}", meta.len(), modified.as_nanos()))
}

pub(super) struct Lease {
    path: PathBuf,
    file: File,
    #[cfg(windows)]
    _directories: [File; 2],
}

impl Lease {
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

fn validate(conn: &Connection, source: &str, policy: i64) -> Result<(i64, Option<i64>, bool, Option<i64>, Arc<Erasure>)> {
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
        "SELECT watermark, cursor, ready, prunable, proof, indexed_rows, scanned_rows FROM stamp
         WHERE singleton=1 AND format=?1 AND source=?2 AND policy=?3
           AND ready IN (0,1) AND watermark>=0 AND (prunable IS NULL OR prunable>=0)
           AND indexed_rows=(SELECT count(*) FROM postings_docsize)
           AND indexed_rows=(SELECT count(*) FROM erasure)
           AND (SELECT v FROM postings_config WHERE k='secure-delete')=1
           AND length(proof) BETWEEN 1 AND 16384
           AND scanned_rows=(SELECT count(*) FROM scan)
           AND watermark>=indexed_rows+scanned_rows",
        params![FORMAT, source, policy],
        |r| Ok((r.get::<_,i64>(0)?, r.get::<_,Option<i64>>(1)?, r.get::<_,bool>(2)?,
            r.get::<_,Option<i64>>(3)?, r.get::<_,String>(4)?, r.get::<_,i64>(5)?, r.get::<_,i64>(6)?)),
    )?;
    let context = serde_json::to_string(&(FORMAT, source, policy, state.0, state.1, state.2, state.3, state.5, state.6))?;
    let erasure = Arc::new(Erasure::restore(&state.4, &context)?);
    erasure.install(conn)?;
    // Run in the background, before publishing any candidate IDs.
    if conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(invalid().into());
    }
    conn.execute("INSERT INTO postings(postings) VALUES('integrity-check')", [])?;
    // No clean seal or recoverable deletion key during a live session.
    conn.execute("UPDATE stamp SET source=NULL, proof=NULL", [])?;
    Ok((state.0, state.1, state.2, state.3, erasure))
}

fn cache_path(dir: &Path, create: bool) -> Result<PathBuf> {
    let parent = managed_file::directory(dir)?;
    let root = parent.join(DIRECTORY);
    #[cfg(windows)]
    if !matches!(root.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))) {
        return Err(invalid().into());
    }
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
    match Lease::acquire(&path) {
        Ok(lease) => lease.remove(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn open(
    dir: &Path, source: Option<&str>, version: (i64, i64), privacy: Privacy,
) -> Result<(Cache, Option<i64>)> {
    let path = cache_path(dir, true)?;
    let root = path.parent().ok_or_else(invalid)?;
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
            if let Some(source) = source {
                if let Ok(conn) = lease.connect() {
                    if let Ok((watermark, cursor, ready, count, erasure)) = validate(&conn, source, privacy.key) {
                        return Ok((Cache { conn, lease, erasure, version, privacy, watermark, cursor, ready,
                            hydrated: false, scan_cursor: None, reviewing: false }, count));
                    }
                }
            }
            lease.remove()?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let erasure = Arc::new(Erasure::create()?);
    drop(managed_file::create_new(root, &path)?);
    let lease = Lease::acquire(&path)?;
    let conn = lease.connect()?;
    erasure.install(&conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(&format!("{META};{SCAN};{ERASURE};{SOURCE};{FTS};
        INSERT INTO postings(postings,rank) VALUES('secure-delete',1);"))?;
    tx.execute("INSERT INTO stamp VALUES(1,?1,NULL,?2,0,NULL,0,NULL,NULL,NULL,NULL)", params![FORMAT, privacy.key])?;
    tx.commit()?;
    Ok((Cache { conn, lease, erasure, version, privacy, watermark: 0, cursor: None, ready: false,
        hydrated: true, scan_cursor: None, reviewing: false }, None))
}

pub(super) fn seal(cache: Cache, source: &str, prunable: Option<i32>) -> Result<()> {
    if write_seal(&cache, source, prunable).is_err() { return discard(cache); }
    cache.conn.close().map_err(|(_, e)| e)?;
    Ok(())
}

fn write_seal(cache: &Cache, source: &str, prunable: Option<i32>) -> Result<()> {
    let (indexed, scanned, encrypted): (i64, i64, i64) = cache.conn.query_row(
        "SELECT (SELECT count(*) FROM postings_docsize), (SELECT count(*) FROM scan),
                (SELECT count(*) FROM erasure)", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if indexed != encrypted { return Err(invalid().into()); }
    let context = serde_json::to_string(&(FORMAT, source, cache.privacy.key, cache.watermark,
        cache.cursor, cache.ready, prunable, indexed, scanned))?;
    let proof = cache.erasure.proof(&context)?;
    if cache.conn.execute(
        "UPDATE stamp SET source=?1, watermark=?2, cursor=?3, ready=?4, prunable=?5,
            proof=?6, indexed_rows=?7, scanned_rows=?8 WHERE singleton=1",
        params![source, cache.watermark, cache.cursor, cache.ready, prunable, proof, indexed, scanned],
    )? != 1 { return Err(invalid().into()); }
    Ok(())
}
