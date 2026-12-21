//! A process-local FTS index over stored, public payloads. The index shares
//! SQLite transactions with history updates and never enters the database file.
use rusqlite::{params, Connection, OptionalExtension, Result};
use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, mpsc, Arc};
use std::time::{Duration, Instant};

use crate::database::{public_history_payload_sql, DbState};
use crate::shutdown::WriteLifecycle;

use super::migrations::PRUNABLE_HISTORY;

const BATCH: i64 = 96;
const INDEX_BYTES: i64 = 96 * 1024 * 1024;
const BATCH_BYTES: i64 = 512 * 1024;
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

fn setup(conn: &Connection, wake: mpsc::SyncSender<()>, available: Arc<AtomicBool>) -> Result<()> {
    conn.execute_batch("ATTACH DATABASE ':memory:' AS tiez_search;")?;
    conn.create_scalar_function("tiez_search_available", 0, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |_| {
        Ok(available.load(Ordering::Acquire))
    })?;
    conn.create_scalar_function("tiez_search_wake", 0, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |_| {
        let _ = wake.try_send(());
        Ok(0i64)
    })?;
    let tx = conn.unchecked_transaction()?;
    let public_payload = public_history_payload_sql();
    tx.execute_batch(&format!(
        "CREATE VIRTUAL TABLE tiez_search.tiez_postings USING fts5(
             content, source_app, tokenize='trigram', detail=none,
             content='', contentless_delete=1
         );
         CREATE TABLE tiez_search.tiez_scan(id INTEGER PRIMARY KEY, protected INTEGER);
         CREATE TABLE tiez_search.tiez_dirty(id INTEGER PRIMARY KEY);
         CREATE TABLE tiez_search.tiez_progress(cursor INTEGER, ready INTEGER NOT NULL, prunable INTEGER);
         INSERT INTO tiez_search.tiez_progress VALUES (NULL, 0, NULL);
         CREATE TEMP VIEW tiez_search_source AS
             SELECT ch.id, ch.content, ch.source_app, NOT {public_payload} AS protected,
                    ({public_payload}
                      AND length(CAST(ch.content AS BLOB)) <= 32768
                      AND length(CAST(COALESCE(ch.html_content, '') AS BLOB)) <= 32768
                      AND ltrim(ch.content) NOT LIKE 'data:%'
                      AND length(CAST(ch.source_app AS BLOB)) <= 8192
                      AND instr(ch.content, char(0)) = 0
                      AND instr(ch.source_app, char(0)) = 0) AS eligible
             FROM main.clipboard_history ch;"
    ))?;

    let refresh = |id: &str| format!(
        "DELETE FROM tiez_postings WHERE rowid = {id};
         DELETE FROM tiez_scan WHERE id = {id};
         INSERT OR IGNORE INTO tiez_dirty(id) VALUES ({id});
         SELECT tiez_search_wake();"
    );
    let tracked = |id: &str| format!("(CASE WHEN tiez_search_available() THEN (SELECT ready OR {id} <= cursor FROM tiez_progress) ELSE 0 END)");
    let new = refresh("new.id");
    let old = "DELETE FROM tiez_postings WHERE rowid = old.id;
        DELETE FROM tiez_scan WHERE id = old.id; DELETE FROM tiez_dirty WHERE id = old.id;";
    let (new_tracked, old_tracked) = (tracked("new.id"), tracked("old.id"));
    tx.execute_batch(&format!(
        "CREATE TEMP TRIGGER tiez_search_insert AFTER INSERT ON main.clipboard_history
         WHEN {new_tracked} BEGIN {new} END;
         CREATE TEMP TRIGGER tiez_search_update AFTER UPDATE OF id, content, preview, html_content, source_app, tags ON main.clipboard_history
         WHEN {new_tracked} AND (old.id IS NOT new.id OR old.content IS NOT new.content OR old.preview IS NOT new.preview
             OR old.html_content IS NOT new.html_content OR old.source_app IS NOT new.source_app
             OR old.tags IS NOT new.tags) BEGIN {new} END;
         CREATE TEMP TRIGGER tiez_search_move_id AFTER UPDATE OF id ON main.clipboard_history
         WHEN {old_tracked} AND old.id IS NOT new.id BEGIN {old} END;
         CREATE TEMP TRIGGER tiez_search_delete AFTER DELETE ON main.clipboard_history
         WHEN {old_tracked} BEGIN {old} END;"
    ))?;

    // Handle normalized sensitive tags even before the JSON copy is updated.
    // Treat an UPDATE as removal of the old association and addition of the new one.
    for (name, event, row) in [
        ("tag_insert", "INSERT", "new"), ("tag_delete", "DELETE", "old"),
        ("tag_update_old", "UPDATE", "old"), ("tag_update_new", "UPDATE", "new"),
    ] {
        let id = format!("{row}.entry_id");
        tx.execute_batch(&format!(
            "CREATE TEMP TRIGGER tiez_search_{name} AFTER {event} ON main.entry_tags
             WHEN {}
             BEGIN {} END;",
            tracked(&id), refresh(&id)
        ))?;
    }
    let has_prunable_index: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name = 'idx_clipboard_history_prunable')",
        [], |row| row.get(0)
    )?;
    if !has_prunable_index {
        let prunable = |row: &str| format!("({row}.is_pinned = 0 AND ({row}.tags = '[]' OR {row}.tags IS NULL))");
        let (old_prunable, new_prunable) = (prunable("old"), prunable("new"));
        // Older databases gain the same exact retention count along with
        // their search index, without building a permanent index at startup.
        tx.execute_batch(&format!(
            "UPDATE tiez_progress SET prunable = 0;
             CREATE TEMP TRIGGER tiez_search_prune_add AFTER INSERT ON main.clipboard_history
             WHEN {new_tracked} AND {new_prunable} BEGIN UPDATE tiez_progress SET prunable = prunable + 1; END;
             CREATE TEMP TRIGGER tiez_search_prune_remove AFTER DELETE ON main.clipboard_history
             WHEN {old_tracked} AND {old_prunable} BEGIN UPDATE tiez_progress SET prunable = prunable - 1; END;
             CREATE TEMP TRIGGER tiez_search_prune_update AFTER UPDATE OF is_pinned, tags ON main.clipboard_history
             WHEN {new_tracked} AND ({new_prunable} != {old_prunable})
             BEGIN UPDATE tiez_progress SET prunable = prunable + {new_prunable} - {old_prunable}; END;"
        ))?;
    }
    tx.commit()
}

fn index_rows(predicate: &str) -> String {
    format!(
        "INSERT INTO tiez_postings(rowid, content, source_app)
         SELECT id, content, source_app FROM tiez_search_source WHERE ({predicate}) AND eligible;
         INSERT INTO tiez_scan(id, protected)
         SELECT id, protected FROM tiez_search_source WHERE ({predicate}) AND NOT COALESCE(eligible, 0);"
    )
}

fn bounded_last(mut rows: rusqlite::Rows<'_>) -> Result<Option<i64>> {
    let mut last = None;
    let mut bytes = 0i64;
    while let Some(row) = rows.next()? {
        let size: i64 = row.get(1)?;
        if last.is_some() && bytes.saturating_add(size) > BATCH_BYTES { break; }
        bytes = bytes.saturating_add(size);
        last = Some(row.get(0)?);
    }
    Ok(last)
}

const SOURCE_BYTES: &str = "length(CAST(ch.content AS BLOB)) + length(CAST(ch.source_app AS BLOB))
    + length(CAST(COALESCE(ch.tags, '') AS BLOB)) + length(CAST(COALESCE(ch.html_content, '') AS BLOB))";

fn step(conn: &Connection, batch: i64) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let cursor: Option<i64> = tx.query_row("SELECT cursor FROM tiez_progress", [], |row| row.get(0))?;
    let last = if let Some(cursor) = cursor {
        let mut query = tx.prepare_cached(&format!(
            "SELECT ch.id, {SOURCE_BYTES} FROM clipboard_history ch WHERE ch.id > ?1 ORDER BY ch.id LIMIT ?2"
        ))?;
        let rows = query.query(params![cursor, batch])?;
        bounded_last(rows)?
    } else {
        let mut query = tx.prepare_cached(&format!(
            "SELECT ch.id, {SOURCE_BYTES} FROM clipboard_history ch ORDER BY ch.id LIMIT ?1"
        ))?;
        let rows = query.query([batch])?;
        bounded_last(rows)?
    };
    if let Some(last) = last {
        let predicate = cursor.map_or_else(|| format!("id <= {last}"), |cursor| format!("id > {cursor} AND id <= {last}"));
        tx.execute_batch(&index_rows(&predicate))?;
        // The rowid range is already bounded. A pin-first index would scan
        // the unpinned history again on every batch of a large predecessor.
        tx.execute_batch(&format!("UPDATE tiez_progress SET prunable = prunable + (
            SELECT COUNT(*) FROM main.clipboard_history NOT INDEXED WHERE ({predicate}) AND ({PRUNABLE_HISTORY})
        ) WHERE prunable IS NOT NULL;"))?;
        tx.execute("UPDATE tiez_progress SET cursor = ?1", [last])?;
    } else {
        tx.execute("UPDATE tiez_progress SET ready = 1", [])?;
    }
    tx.commit()?;
    Ok(last.is_none())
}

fn refresh_dirty(conn: &Connection, batch: i64) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let last = {
        let mut query = tx.prepare_cached(&format!(
            "SELECT dirty.id, COALESCE({SOURCE_BYTES}, 0) FROM tiez_dirty dirty
             LEFT JOIN clipboard_history ch ON ch.id = dirty.id ORDER BY dirty.id LIMIT ?1"
        ))?;
        let rows = query.query([batch])?;
        bounded_last(rows)?
    };
    if let Some(last) = last {
        tx.execute_batch(&index_rows(&format!("id IN (SELECT id FROM tiez_dirty WHERE id <= {last})")))?;
        tx.execute("DELETE FROM tiez_dirty WHERE id <= ?1", [last])?;
    }
    tx.commit()?;
    Ok(last.is_none())
}

fn discard(conn: &Connection) -> Result<()> {
    let attached: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name = 'tiez_search')", [], |row| row.get(0),
    )?;
    if !attached { return Ok(()); }
    let disabled = conn.execute("UPDATE tiez_search.tiez_progress SET ready = 0, prunable = NULL", []);
    conn.flush_prepared_statement_cache();
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS tiez_search_insert;
         DROP TRIGGER IF EXISTS tiez_search_update;
         DROP TRIGGER IF EXISTS tiez_search_delete;
         DROP TRIGGER IF EXISTS tiez_search_move_id;
         DROP TRIGGER IF EXISTS tiez_search_tag_insert;
         DROP TRIGGER IF EXISTS tiez_search_tag_delete;
         DROP TRIGGER IF EXISTS tiez_search_tag_update_old;
         DROP TRIGGER IF EXISTS tiez_search_tag_update_new;
         DROP TRIGGER IF EXISTS tiez_search_prune_add;
         DROP TRIGGER IF EXISTS tiez_search_prune_remove;
         DROP TRIGGER IF EXISTS tiez_search_prune_update;
         DROP VIEW IF EXISTS tiez_search_source;
         DETACH DATABASE tiez_search;"
    )?;
    let present: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name = 'tiez_search')
               OR EXISTS(SELECT 1 FROM sqlite_temp_schema WHERE name GLOB 'tiez_search_*')",
        [], |row| row.get(0),
    )?;
    if present { return Err(rusqlite::Error::InvalidQuery); }
    // setup may have failed before creating the progress table. Detaching all
    // objects above still guarantees that no query will see a ready index.
    let _ = disabled;
    Ok(())
}

fn over_budget(conn: &Connection) -> Result<bool> {
    let pages: i64 = conn.pragma_query_value(Some(rusqlite::DatabaseName::Attached("tiez_search")), "page_count", |row| row.get(0))?;
    let page_size: i64 = conn.pragma_query_value(Some(rusqlite::DatabaseName::Attached("tiez_search")), "page_size", |row| row.get(0))?;
    Ok(pages * page_size > INDEX_BYTES)
}

pub(crate) fn spawn(db: &Arc<DbState>, lifecycle: &Arc<WriteLifecycle>) {
    let db = Arc::downgrade(db);
    let lifecycle = Arc::downgrade(lifecycle);
    let (wake, requests) = mpsc::sync_channel(1);
    if let Err(error) = std::thread::Builder::new().name("tiez-search-index".into()).spawn(move || {
        let mut setup_wake = Some(wake);
        let mut indexed = false;
        let mut batch = BATCH;
        let available = Arc::new(AtomicBool::new(true));
        loop {
            if indexed {
                if requests.recv().is_err() { return; }
                // Coalesce capture bursts and defer text tokenization until
                // an idle interval. Dirty rows are searchable by LIKE meanwhile.
                let started = Instant::now();
                while started.elapsed() < Duration::from_millis(750)
                    && requests.recv_timeout(Duration::from_millis(100)).is_ok() {}
            }
            loop {
                std::thread::sleep(Duration::from_millis(2));
                let (Some(db), Some(lifecycle)) = (db.upgrade(), lifecycle.upgrade()) else { return };
                if lifecycle.has_active_work() || INTERACTIVE_SEARCHES.load(Ordering::Acquire) != 0 {
                    continue;
                }
                let Some(_work) = lifecycle.begin() else { continue };
                let Ok(conn) = db.conn.try_lock() else { continue };
                let locked_at = Instant::now();
                let result = if let Some(wake) = setup_wake.take() {
                    setup(&conn, wake, available.clone()).map(|()| false)
                } else if indexed {
                    refresh_dirty(&conn, batch)
                } else {
                    step(&conn, batch)
                };
                let result = result.and_then(|ready| over_budget(&conn).map(|over| (ready, over)));
                let elapsed = locked_at.elapsed();
                if elapsed > LOCK_BUDGET {
                    batch = (batch / 2).max(1);
                } else if elapsed < LOCK_BUDGET / 2 {
                    batch = (batch + 8).min(BATCH);
                }
                match result {
                    Ok((true, false)) => {
                        indexed = true;
                        break;
                    }
                    Ok((false, false)) => {}
                    failure => {
                        available.store(false, Ordering::Release);
                        eprintln!("Search index unavailable: {failure:?}");
                        if let Err(err) = discard(&conn) {
                            eprintln!("Search index cleanup deferred: {err}");
                            drop(conn);
                            drop(_work);
                            for _ in 0..3 {
                                std::thread::sleep(Duration::from_millis(100));
                                let Some(_work) = lifecycle.begin() else { return; };
                                if let Ok(conn) = db.conn.try_lock() {
                                    if discard(&conn).is_ok() { return; }
                                }
                            }
                            eprintln!("Search index remains disabled after cleanup retries.");
                        }
                        return;
                    }
                }
            }
        }
    }) {
        eprintln!("Could not start search indexing: {error}");
    }
}

pub(super) fn ready(conn: &Connection) -> bool {
    conn.prepare_cached("SELECT ready AND tiez_search_available() FROM tiez_search.tiez_progress")
        .and_then(|mut statement| statement.query_row([], |row| row.get(0)))
        .unwrap_or(false)
}

pub(super) fn prunable_count(conn: &Connection) -> Option<i32> {
    conn.prepare_cached("SELECT prunable FROM tiez_search.tiez_progress WHERE ready AND tiez_search_available()")
        .and_then(|mut statement| statement.query_row([], |row| row.get(0)))
        .ok().flatten()
}

/// SQLite LIKE uses '%' and '_' as wildcards. Only trigrams guaranteed to
/// appear in a true LIKE match enter MATCH. The original LIKE rechecks them.
pub(super) fn match_expression(term: &str) -> Option<String> {
    if term.contains('\0') { return None; }
    let chars: Vec<_> = term.split(['%', '_']).max_by_key(|part| part.chars().count())?.chars().collect();
    if chars.len() < 3 { return None; }
    let last = chars.len() - 3;
    let offsets = [0, last / 2, last];
    let mut grams = Vec::new();
    for offset in offsets {
        let gram: String = chars[offset..offset + 3].iter().collect();
        let escaped = format!("\"{}\"", gram.replace('"', "\"\""));
        if !grams.contains(&escaped) { grams.push(escaped); }
    }
    Some(grams.join(" AND "))
}

pub(super) fn use_candidates(conn: &Connection, expression: &str) -> bool {
    // A dense term can stop at LIMIT using the existing timestamp ordering.
    // Avoid materializing a large posting list when that path is cheaper.
    let dense = conn.prepare_cached(
        "SELECT 1 FROM tiez_search.tiez_postings WHERE tiez_postings MATCH ?1 LIMIT 1 OFFSET 4096"
    ).and_then(|mut statement| statement.query_row([expression], |_| Ok(())).optional());
    matches!(dense, Ok(None))
}
