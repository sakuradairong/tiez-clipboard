//! Independent, disposable FTS5 accelerator. A lookup snapshots bounded ID
//! lists before opening a WAL reader. Validate both epochs, pin the snapshot,
//! then include all dirty rows before applying the original filters.
mod disk;
mod erasure;
mod tracking;

use crate::database::DbState;
use crate::shutdown::WriteLifecycle;
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc, Mutex, OnceLock, TryLockError,
};
use std::time::{Duration, Instant};

pub(crate) use disk::{source_stamp, DIRECTORY};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const BATCH: i64 = 96;
const BATCH_BYTES: usize = 512 * 1024;
const LOCK_BUDGET: Duration = Duration::from_millis(8);
static INTERACTIVE_SEARCHES: AtomicUsize = AtomicUsize::new(0);

pub(super) struct InteractiveSearch;
impl InteractiveSearch {
    pub(super) fn begin() -> Self {
        INTERACTIVE_SEARCHES.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for InteractiveSearch {
    fn drop(&mut self) {
        INTERACTIVE_SEARCHES.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Payload {
    text: String,
    app: String,
    html: String,
    preview: String,
}

enum Change {
    Deleted,
    Scan(bool),
    Index(Payload),
}

enum Batch {
    Idle,
    Rows { dirty: bool, changes: Vec<(i64, i64, Change)> },
}

struct Privacy {
    key: i64,
    enabled: bool,
    kinds: Vec<String>,
    custom: Vec<regex::Regex>,
}

impl Privacy {
    fn parse(raw: [String; 3]) -> Result<Self> {
        let key = crate::database::calc_text_hash(&serde_json::to_string(&raw)?) as i64;
        let [enabled, kinds, rules] = raw;
        if !matches!(enabled.as_str(), "true" | "false") || rules.len() > 65536 || kinds.len() > 1024 {
            return Err("无法确认搜索隐私策略".into());
        }
        let mut custom = Vec::new();
        for pattern in rules.lines().map(str::trim).filter(|p| !p.is_empty()) {
            if custom.len() == 32 || pattern.len() > 512 { return Err("搜索隐私规则超限".into()); }
            custom.push(regex::RegexBuilder::new(pattern).size_limit(512 * 1024).build()?);
        }
        let kinds = kinds.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
        if kinds.iter().any(|k| !matches!(k.as_str(), "phone" | "idcard" | "email" | "secret" | "password" | "url")) {
            return Err("无法确认搜索隐私类型".into());
        }
        Ok(Self {
            key, enabled: enabled == "true", kinds, custom,
        })
    }

    fn accepts(&self, data: &Payload) -> bool {
        if crate::domain::models::reserved_payload(&data.text, &data.preview, Some(&data.html)) {
            return false;
        }
        !self.enabled || [&data.text, &data.app, &data.html, &data.preview].into_iter().all(|text| {
            text.is_empty() || (crate::services::clipboard::indexable_text(text, &self.kinds)
                && !self.custom.iter().any(|re| re.is_match(text)))
        })
    }
}

struct Cache {
    conn: Connection,
    lease: disk::Lease,
    erasure: Arc<erasure::Erasure>,
    version: (i64, i64),
    privacy: Privacy,
    watermark: i64,
    cursor: Option<i64>,
    ready: bool,
    reviewing: bool,
    reader: Option<Connection>,
}

impl Cache {
    fn apply(&mut self, dirty: bool, changes: &[(i64, i64, Change)]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut prior = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM postings_docsize WHERE id=?1)")?;
        let mut forget = tx.prepare_cached("DELETE FROM postings WHERE rowid=?1")?;
        let mut remove = tx.prepare_cached("DELETE FROM erasure WHERE id=?1")?;
        let mut remember = tx.prepare_cached("INSERT INTO erasure(id,payload) VALUES(?1,?2)")?;
        let mut unmark = tx.prepare_cached("DELETE FROM scan WHERE id=?1")?;
        let mut mark = tx.prepare_cached("INSERT INTO scan(id, protected) VALUES(?1,?2)")?;
        let mut insert = tx.prepare_cached("INSERT INTO postings(rowid, content, source_app) VALUES(?1,?2,?3)")?;
        let mut excluded = tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM scan WHERE id=?1)")?;
        let mut pending = Vec::new();
        let mut removed = false;
        for (id, _, item) in changes {
            let eligible = matches!(item, Change::Index(data) if self.privacy.accepts(data));
            if self.reviewing && !dirty {
                // A rule change requires checking the text, but no retokenizing
                // or rewriting rows whose admission remains the same.
                let was_excluded: bool = excluded.query_row([id], |r| r.get(0))?;
                let was_eligible = !was_excluded;
                if was_eligible == eligible { continue; }
            }
            if dirty || self.reviewing {
                let indexed = prior.query_row([id], |r| r.get::<_, bool>(0))?;
                let deleted = forget.execute([id])?;
                if deleted != usize::from(indexed) || remove.execute([id])? != deleted {
                    return Err("无法确认待删除索引".into());
                }
                removed |= deleted != 0;
                unmark.execute([id])?;
                if !self.ready && !self.reviewing && self.cursor.is_none_or(|cursor| *id > cursor) {
                    continue;
                }
            }
            match item {
                Change::Deleted => {}
                Change::Index(data) if eligible => pending.push((*id, data)),
                _ => {
                    let protected = matches!(item, Change::Scan(true));
                    mark.execute(params![id, protected])?;
                }
            }
        }
        // With detail=none the bundled FTS5 packs a delete/reinsert pair
        // specially. Finish the delete list before any replacement can share
        // its trigrams, while keeping the entire change atomic.
        if removed && !pending.is_empty() {
            tx.execute("INSERT INTO postings(postings) VALUES('flush')", [])?;
        }
        for (id, data) in pending {
            let bytes = self.erasure.encode(id, &data.text, &data.app)?;
            remember.execute(params![id, bytes])?;
            insert.execute(params![id, self.erasure.trigrams(&data.text), self.erasure.trigrams(&data.app)])?;
        }
        drop((insert, mark, unmark, forget, excluded, prior, remove, remember));
        let mut cursor = self.cursor;
        let mut ready = self.ready;
        if !dirty {
            if let Some((id, _, _)) = changes.last() { cursor = Some(*id); }
            else { ready = true; }
        }
        let watermark = self.watermark.checked_add(changes.len() as i64).ok_or("索引水位超出范围")?;
        tx.execute("UPDATE stamp SET watermark=?1, cursor=?2, ready=?3, policy=?4",
                   params![watermark, cursor, ready, self.privacy.key])?;
        tx.commit()?;
        self.watermark = watermark;
        self.cursor = cursor;
        self.ready = ready;
        if ready { self.reviewing = false; }
        Ok(())
    }

    fn candidates(&self, term: &str, tag_only: bool, serial: u64) -> Result<Option<Snapshot>> {
        if !self.ready { return Ok(None); }
        let mut hits = Vec::new();
        if !tag_only {
            let Some(expr) = match_expression(term, &self.erasure) else { return Ok(None); };
            let mut query = self.conn.prepare_cached(
                "SELECT rowid FROM postings WHERE postings MATCH ?1 LIMIT 4097",
            )?;
            let ids = query.query_map([expr], |r| r.get::<_, i64>(0))?;
            for id in ids { hits.push(id?); }
            if hits.len() > 4096 { return Ok(None); }
        }
        // Never hydrate a copy of every exception on the history writer.
        // Only a bounded list of IDs crosses to the query's WAL snapshot.
        let mut protected = Vec::new();
        let mut scan = self.conn.prepare_cached("SELECT id, protected FROM scan LIMIT 32769")?;
        let mut rows = scan.query([])?;
        let mut scan_count = 0;
        while let Some(row) = rows.next()? {
            scan_count += 1;
            if row.get::<_, bool>(1)? { protected.push(row.get::<_, i64>(0)?); }
            else if !tag_only { hits.push(row.get(0)?); }
        }
        // The cap applies to rows read, including public exceptions skipped
        // during a tag-only search.
        if scan_count >= 32769 { return Ok(None); }
        Ok(Some(Snapshot { version: self.version, serial, hits, protected }))
    }
}

struct Snapshot {
    version: (i64, i64),
    serial: u64,
    hits: Vec<i64>,
    protected: Vec<i64>,
}

pub(super) struct Candidates {
    pub(super) hits: Option<String>,
    pub(super) protected: String,
}

impl Snapshot {
    fn merge(mut self, dirty: Vec<i64>, tag_only: bool) -> Option<Candidates> {
        // A dirty ID may have moved to either class. SQL re-evaluates the
        // privacy predicate and actual body on the same snapshot in both.
        self.protected.extend_from_slice(&dirty);
        self.hits.extend(dirty);
        let encode = |mut ids: Vec<i64>| {
            ids.sort_unstable();
            ids.dedup();
            serde_json::to_string(&ids).ok()
        };
        Some(Candidates {
            hits: if tag_only { None } else { Some(encode(self.hits)?) },
            protected: encode(self.protected)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct Index {
    dir: OnceLock<PathBuf>,
    history: OnceLock<disk::History>,
    initial: Mutex<Option<String>>,
    cache: Mutex<Option<Cache>>,
    serial: AtomicU64,
    broken: AtomicBool,
    progress: Mutex<Progress>,
    accelerated: AtomicU64,
    direct: AtomicU64,
}

/// Process-only observations. Never include a query, row ID, term or path.
#[derive(Default, Clone, Copy)]
struct Progress {
    phase: &'static str,
    resumed: bool,
    scanned: u64,
    changed: u64,
}

impl Index {
    fn phase(&self, message: &'static str) {
        if let Ok(mut state) = self.progress.lock() { state.phase = message; }
    }

    pub(super) fn record_search(&self, accelerated: bool) {
        let counter = if accelerated { &self.accelerated } else { &self.direct };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn status(&self) -> String {
        let state = self.progress.lock().map(|s| *s).unwrap_or_default();
        let phase = if state.phase.is_empty() {
            "未启用或无法确认，使用数据库搜索"
        } else { state.phase };
        format!("索引最近状态 · {phase}\n本次运行累计扫描 {} 行，处理 {} 项变更。正文搜索使用索引 {} 次，直接查询数据库 {} 次。",
            state.scanned, state.changed, self.accelerated.load(Ordering::Relaxed),
            self.direct.load(Ordering::Relaxed))
    }

    /// File-bound reads do not depend on the derived index being usable.
    pub(crate) fn history_reader(&self) -> Option<Connection> {
        self.history.get()?.reader()
    }

    /// A backup must never monopolize the capture connection.
    pub(crate) fn backup_reader(&self) -> Option<Connection> {
        let reader = self.history_reader()?;
        // VACUUM INTO writes to the destination, not to the read-only main.
        reader.pragma_update(None, "query_only", false).ok()?;
        Some(reader)
    }

    /// Keep the public, tag, analysis and protected queries on one WAL
    /// snapshot when the accelerator cannot safely provide a candidate set.
    fn fallback_reader(&self) -> Option<Connection> {
        let reader = self.history_reader()?;
        reader.execute_batch("BEGIN DEFERRED").ok()?;
        reader.query_row("SELECT EXISTS(SELECT 1 FROM main.clipboard_history)", [], |_| Ok(())).ok()?;
        Some(reader)
    }

    fn candidates(&self, term: &str, tag_only: bool, cancel: &Arc<AtomicBool>) -> Option<Snapshot> {
        let cache = self.cache.try_lock().ok()?;
        if self.broken.load(Ordering::Acquire) || cancel.load(Ordering::Acquire) { return None; }
        let cache = cache.as_ref()?;
        // The cache mutex excludes all index writes until we remove the
        // callback. A cancelled lookup is not evidence of corruption.
        let stop = cancel.clone();
        cache.conn.progress_handler(2048, Some(move || stop.load(Ordering::Acquire)));
        let result = cache.candidates(term, tag_only, self.serial.load(Ordering::Acquire));
        cache.conn.progress_handler(0, None::<fn() -> bool>);
        result.unwrap_or_else(|err| {
            let interrupted = err.downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()) == Some(rusqlite::ErrorCode::OperationInterrupted);
            if !interrupted || !cancel.load(Ordering::Acquire) {
                self.broken.store(true, Ordering::Release);
            }
            None
        })
    }

    fn revision(&self, conn: &Connection, ids: &Snapshot) -> Option<i64> {
        if self.serial.load(Ordering::Acquire) != ids.serial || self.broken.load(Ordering::Acquire)
            || tracking::version(conn).ok()?? != ids.version { return None; }
        conn.query_row("SELECT revision FROM temp.tiez_state", [], |r| r.get(0)).ok()
    }

    /// Bracket snapshot acquisition with two short checks on the writer.
    /// Opening files, pinning the WAL, JSON encoding, OCR/tag queries and
    /// DPAPI all run without the write lock. On a race keep the already
    /// consistent reader, discard acceleration and use the original SQL.
    pub(super) fn reader(
        &self, writer: &Mutex<Connection>, term: &str, tag_only: bool, cancel: &Arc<AtomicBool>,
    ) -> std::result::Result<Option<(Connection, Option<Candidates>)>, String> {
        if self.history.get().is_none() { return Ok(None); }
        let before = self.candidates(term, tag_only, cancel).and_then(|ids| {
            let conn = writer.try_lock().ok()?;
            let revision = self.revision(&conn, &ids)?;
            Some((ids, revision))
        });
        if cancel.load(Ordering::Acquire) { return Ok(None); }
        // A short WAL transition should not turn a large SQL fallback into
        // a scan (or a decrypt loop) under the capture mutex. Retry only
        // an independently validated reader, never a new database.
        let reader = self.fallback_reader().or_else(|| {
            std::thread::sleep(Duration::from_millis(8));
            self.fallback_reader()
        }).ok_or("无法取得历史只读快照，请稍后重新搜索。")?;
        let ids = before.and_then(|(ids, revision)| {
            let dirty = {
                let conn = writer.try_lock().ok()?;
                if self.revision(&conn, &ids)? != revision { return None; }
                let mut stmt = conn.prepare_cached("SELECT id FROM temp.tiez_dirty LIMIT 1025").ok()?;
                let values = stmt.query_map([], |r| r.get::<_, i64>(0)).ok()?;
                let dirty = values.collect::<rusqlite::Result<Vec<_>>>().ok()?;
                if dirty.len() > 1024 { return None; }
                dirty
            };
            ids.merge(dirty, tag_only)
        });
        Ok(Some((reader, ids)))
    }

    fn forget(&self, slot: &mut Option<Cache>) -> Result<()> {
        self.phase("缓存不可复用，使用数据库搜索");
        self.serial.fetch_add(1, Ordering::Release);
        self.initial.lock().map_err(|_| "搜索缓存状态不可用")?.take();
        if let Some(cache) = slot.take() {
            disk::discard(cache)?;
        } else if let Some(dir) = self.dir.get() {
            disk::invalidate(dir)?;
        }
        Ok(())
    }

    // Take bounded snapshots and publish IDs under the history lock. Open,
    // validate, tokenize and commit the side database with that lock released.
    // Lookups never wait for the cache mutex.
    fn step(&self, db: &DbState, batch: &mut i64, worker: Option<&Arc<WriteLifecycle>>) -> Result<bool> {
        let finishing = worker.is_none();
        let mut slot = self.cache.lock().map_err(|_| "搜索缓存锁不可用")?;
        let conn = match db.conn.try_lock() {
            Ok(conn) => conn,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(_) => return Err("数据库锁不可用".into()),
        };
        let Some(version) = tracking::version(&conn)? else {
            // Invalidate outstanding snapshots *before* clearing the dirty
            // set. Lookups can be waiting for this very connection.
            self.serial.fetch_add(1, Ordering::Release);
            tracking::reset(&conn)?;
            drop(conn);
            self.forget(&mut slot)?;
            return Ok(finishing);
        };
        if (self.broken.swap(false, Ordering::AcqRel) && slot.is_some())
            || slot.as_ref().is_some_and(|cache| cache.version.1 != version.1)
        {
            drop(conn);
            self.forget(&mut slot)?;
            return Ok(finishing);
        }
        let Some(cache) = slot.as_mut() else {
            if finishing {
                drop(conn);
                self.forget(&mut slot)?;
                return Ok(true);
            }
            let (_, raw) = tracking::policy(&conn)?;
            drop(conn);
            let initial = self.initial.lock().map_err(|_| "搜索缓存状态不可用")?.take();
            self.phase("正在核对本地缓存，暂用数据库搜索");
            let (cache, count) = disk::open(
                self.dir.get().ok_or("缺少索引目录")?, initial.as_deref(), version, Privacy::parse(raw)?,
                worker.ok_or("索引正在关闭")?,
            )?;
            let conn = db.conn.lock().map_err(|_| "数据库锁不可用")?;
            tracking::count_start(&conn, count, version.1)?;
            drop(conn);
            if let Ok(mut state) = self.progress.lock() {
                state.resumed = !cache.ready && cache.cursor.is_some();
                state.phase = if cache.ready {
                    "已复用上次完整索引"
                } else if state.resumed {
                    "正在从上次进度续建，暂用数据库搜索"
                } else {
                    "正在新建或重建，暂用数据库搜索"
                };
            }
            *slot = Some(cache);
            return Ok(false);
        };
        if cache.version.0 != version.0 {
            if finishing || (!cache.ready && !cache.reviewing) {
                drop(conn);
                self.forget(&mut slot)?;
                return Ok(finishing);
            }
            let (_, raw) = tracking::policy(&conn)?;
            drop(conn);
            self.serial.fetch_add(1, Ordering::Release);
            cache.privacy = Privacy::parse(raw)?;
            cache.version = version;
            cache.cursor = None;
            cache.ready = false;
            cache.reviewing = true;
            self.phase("正在按新隐私规则复核，暂用数据库搜索");
            return Ok(false);
        }
        let pending = tracking::pending(&conn, *batch)?;
        let count = if finishing || !pending.is_empty() {
            None
        } else {
            tracking::CountWindow::next(&conn)?
        };
        drop(conn);
        if pending.is_empty() && (finishing || (cache.ready && count.is_none())) {
            // Drop the WAL reader when caught up and before any checkpoint.
            cache.reader = None;
            return Ok(true);
        }
        if cache.reader.is_none() {
            cache.reader = self.history.get().and_then(disk::History::reader);
        }
        let reader = cache.reader.as_ref().ok_or("无法取得历史只读连接")?;
        let started = Instant::now();
        let counted = if let Some(window) = count {
            let part = window.read(reader)?;
            match db.conn.try_lock() {
                Ok(writer) => window.publish(&writer, part)?,
                Err(TryLockError::WouldBlock) => false,
                Err(_) => return Err("数据库锁不可用".into()),
            }
        } else { true };
        // The tickets were copied before this WAL read. A subsequent edit
        // either appears in this statement or is seen later, and its newer
        // revision always survives publish(). No cursor or read transaction
        // spans tokenization, an idle wait, or the final checkpoint.
        let rows = tracking::read(reader, cache.cursor, cache.ready, *batch, &pending)?;
        let elapsed = started.elapsed();
        if elapsed > LOCK_BUDGET {
            *batch = (*batch / 2).max(1);
        } else if elapsed < LOCK_BUDGET / 2 {
            *batch = (*batch + 8).min(BATCH);
        }
        let Batch::Rows { dirty, changes } = rows else {
            if counted { cache.reader = None; }
            return Ok(counted);
        };
        let reviewing = cache.reviewing;
        cache.apply(dirty, &changes)?;
        if let Ok(mut state) = self.progress.lock() {
            if dirty {
                state.changed = state.changed.saturating_add(changes.len() as u64);
            } else {
                state.scanned = state.scanned.saturating_add(changes.len() as u64);
                if cache.ready {
                    state.phase = if reviewing {
                        "隐私复核完成，索引已就绪"
                    } else if state.resumed {
                        "续建完成，索引已就绪"
                    } else {
                        "构建完成，索引已就绪"
                    };
                }
            }
        }
        // Publish before the dirty IDs disappear. A lookup racing with this
        // commit will either include the dirty rows or discard its snapshot.
        self.serial.fetch_add(1, Ordering::Release);
        if dirty {
            let conn = db.conn.lock().map_err(|_| "数据库锁不可用")?;
            tracking::publish(&conn, &changes)?;
        }
        Ok(false)
    }

    fn failed(&self) {
        self.broken.store(true, Ordering::Release);
        if let Ok(mut slot) = self.cache.lock() {
            let _ = self.forget(&mut slot);
        }
    }

    pub(crate) fn drain(&self, db: &DbState, deadline: Instant) {
        if self.dir.get().is_none() { return; }
        let mut batch = BATCH;
        while deadline.saturating_duration_since(Instant::now()) > Duration::from_millis(300) {
            match self.step(db, &mut batch, None) {
                Ok(true) => return,
                Ok(false) => std::thread::yield_now(),
                Err(_) => break,
            }
        }
        // A removable cache must not delay history durability or publish a
        // stale clean marker. The next launch can safely rebuild from SQL.
        self.failed();
    }

    pub(crate) fn close(&self, db: &DbState, checkpointed: bool, deadline: Instant) -> Result<()> {
        let Some(dir) = self.dir.get() else { return Ok(()); };
        let mut slot = self.cache.lock().map_err(|_| "搜索缓存锁不可用")?;
        let Some(cache) = slot.as_ref() else { return Ok(()); };
        let (unchanged, count) = {
            let conn = db.conn.lock().map_err(|_| "数据库锁不可用")?;
            let valid = checkpointed && !cache.reviewing && tracking::version(&conn)? == Some(cache.version)
                && !tracking::has_dirty(&conn)? && !self.broken.load(Ordering::Acquire);
            (valid, prunable_count(&conn))
        };
        let Some(source) = unchanged.then(|| source_stamp(dir)).flatten() else {
            return self.forget(&mut slot);
        };
        self.serial.fetch_add(1, Ordering::Release);
        if let Some(cache) = slot.take() {
            disk::seal(cache, &source, count, deadline)?;
            // A cancelled shutdown may reopen this very same connection.
            *self.initial.lock().map_err(|_| "搜索缓存状态不可用")? = Some(source);
        }
        Ok(())
    }
}

pub(crate) fn spawn(
    db: &Arc<DbState>, lifecycle: &Arc<WriteLifecycle>, dir: &Path, stamp: Option<String>,
) {
    let (wake, requests) = mpsc::sync_channel(1);
    let index = &db.repo.index;
    // SQLite can decline journal_mode=WAL without returning an error.
    // Retain ordinary SQL for those hosts instead of retrying a WAL reader.
    let wal = db.conn.lock().is_ok_and(|conn| {
        conn.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
            .is_ok_and(|mode| mode.eq_ignore_ascii_case("wal"))
    });
    if !wal {
        let _ = disk::invalidate(dir);
        return;
    }
    if let Some(history) = disk::History::bind(dir) { let _ = index.history.set(history); }
    #[cfg(windows)]
    if crate::managed_file::local_volume(dir).is_err() {
        eprintln!("当前数据目录不在本机磁盘，已停用本地搜索缓存。");
        return;
    }
    // Install before alignment, capture or extensions can make a first edit.
    if !db.conn.lock().is_ok_and(|conn| tracking::install(&conn, wake).is_ok()) {
        let _ = disk::invalidate(dir);
        return;
    }
    if let Ok(mut initial) = index.initial.lock() { *initial = stamp; }
    if index.dir.set(dir.to_owned()).is_err() { return; }
    index.phase("等待后台核对，暂用数据库搜索");
    let db = Arc::downgrade(db);
    let lifecycle = Arc::downgrade(lifecycle);
    let task = std::thread::Builder::new().name("tiez-search-index".into()).spawn(move || {
        let mut batch = BATCH;
        let mut delay = Duration::ZERO;
        let mut failures = 0u32;
        let mut yielded = None;
        loop {
            if failures > 0 {
                // A bad path or a full disk must not retry on every capture.
                std::thread::sleep(delay);
            } else if delay > Duration::ZERO
                && matches!(requests.recv_timeout(delay), Err(mpsc::RecvTimeoutError::Disconnected))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
            let (Some(db), Some(lifecycle)) = (db.upgrade(), lifecycle.upgrade()) else { return; };
            let busy = lifecycle.has_active_work() || INTERACTIVE_SEARCHES.load(Ordering::Acquire) != 0;
            // Prefer capture and interactive reads. Still service a small
            // batch under sustained traffic so private transitions and
            // deletes do not wait for a completely idle application.
            if busy && failures == 0 && yielded.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(150) {
                delay = Duration::from_millis(10);
                continue;
            }
            yielded = None;
            let Some(_work) = lifecycle.begin() else {
                if failures == 0 { delay = Duration::from_millis(150); }
                continue;
            };
            let index = &db.repo.index;
            let mut small_batch = batch.min(8);
            let limit = if busy { &mut small_batch } else { &mut batch };
            delay = match index.step(&db, limit, Some(&lifecycle)) {
                Ok(idle) => {
                    failures = 0;
                    if idle { Duration::from_millis(500) } else { Duration::ZERO }
                }
                Err(error) => {
                    index.failed();
                    // A deterministic max_page_count failure must not rebuild
                    // the same large cache over and over on a busy machine.
                    if error.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code())
                        == Some(rusqlite::ErrorCode::DiskFull)
                    {
                        index.phase("已达容量上限或磁盘空间不足，本次运行使用数据库搜索");
                        eprintln!("搜索缓存达到容量上限或磁盘空间不足，本次运行使用数据库搜索。");
                        return;
                    }
                    failures = failures.saturating_add(1);
                    index.phase("缓存暂不可用，后台将重试，暂用数据库搜索");
                    if failures == 1 { eprintln!("本地全文索引不可用，已回退到数据库搜索。"); }
                    Duration::from_secs(1 << failures.min(6))
                }
            };
        }
    });
    if task.is_err() {
        index.failed();
        eprintln!("无法启动索引任务，已回退到数据库搜索。");
    }
}

pub(super) fn prunable_count(conn: &Connection) -> Option<i32> {
    let (_, version) = tracking::version(conn).ok()??;
    conn.prepare_cached("SELECT prunable FROM temp.tiez_state WHERE phase=2 AND prunable>=0 AND data_version=?1")
        .and_then(|mut statement| statement.query_row([version], |row| row.get(0))).ok()
}

/// SQLite LIKE uses '%' and '_' as wildcards. Only trigrams guaranteed to
/// appear in a true LIKE match enter MATCH. The original LIKE rechecks them.
fn match_expression(term: &str, key: &erasure::Erasure) -> Option<String> {
    if term.contains('\0') { return None; }
    let chars: Vec<_> = term.split(['%', '_']).max_by_key(|part| part.chars().count())?.chars().collect();
    if chars.len() < 3 { return None; }
    let last = chars.len() - 3;
    let offsets = [0, last / 2, last];
    let mut grams = Vec::new();
    for offset in offsets {
        let gram: String = chars[offset..offset + 3].iter().collect();
        let token = key.trigrams(&gram);
        if !grams.contains(&token) { grams.push(token); }
    }
    Some(grams.join(" AND "))
}
