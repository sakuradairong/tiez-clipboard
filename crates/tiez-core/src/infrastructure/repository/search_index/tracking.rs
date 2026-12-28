//! Only connection-local tables and triggers live on the writer. A cache
//! failure must never abort a clipboard, tag, retention or sync transaction.
use super::{Batch, Change, Payload, BATCH_BYTES};
use crate::database::public_history_payload_sql;
use rusqlite::{params, Connection, Result};
use std::sync::mpsc::SyncSender;

pub(super) fn install(conn: &Connection, wake: SyncSender<()>) -> Result<()> {
    conn.create_scalar_function(
        "tiez_search_wake", 0, rusqlite::functions::FunctionFlags::SQLITE_UTF8,
        move |_| {
            let _ = wake.try_send(());
            Ok(0i64)
        },
    )?;
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TEMP TABLE tiez_dirty(id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
         CREATE TEMP TABLE tiez_state(revision INTEGER, policy INTEGER,
             prunable INTEGER, phase INTEGER, bound INTEGER, remaining INTEGER, data_version INTEGER);
         INSERT INTO temp.tiez_state VALUES(0, 0, 0, 0, NULL, 16384, NULL);",
    )?;
    // The revision is transactional. An edit while another batch is being
    // tokenized cannot be acknowledged by that batch, even if an ID is reused.
    for (name, table, event, id, when) in [
        ("add", "clipboard_history", "INSERT", "new.id", "1"),
        ("remove", "clipboard_history", "DELETE", "old.id", "1"),
        ("move", "clipboard_history", "UPDATE OF id", "old.id", "old.id IS NOT new.id"),
        ("edit", "clipboard_history", "UPDATE OF id, content, preview, html_content, source_app, tags",
         "new.id", "old.id IS NOT new.id OR old.content IS NOT new.content
              OR old.preview IS NOT new.preview OR old.html_content IS NOT new.html_content
              OR old.source_app IS NOT new.source_app OR old.tags IS NOT new.tags"),
        ("tag_add", "entry_tags", "INSERT", "new.entry_id", "1"),
        ("tag_remove", "entry_tags", "DELETE", "old.entry_id", "1"),
        ("tag_old", "entry_tags", "UPDATE", "old.entry_id", "1"),
        ("tag_new", "entry_tags", "UPDATE", "new.entry_id", "1"),
    ] {
        tx.execute_batch(&format!(
            "CREATE TEMP TRIGGER tiez_search_{name} AFTER {event} ON main.{table}
             WHEN ({when}) BEGIN
                UPDATE tiez_state SET revision=revision+1, remaining=remaining-1 WHERE remaining>0;
                INSERT INTO tiez_dirty(id, revision)
                    SELECT {id}, revision FROM tiez_state WHERE remaining>0
                    ON CONFLICT(id) DO UPDATE SET revision = excluded.revision;
                SELECT tiez_search_wake() FROM tiez_state WHERE remaining>0;
             END;"
        ))?;
    }
    for (name, event, key) in [
        ("insert", "INSERT", "new.key"), ("delete", "DELETE", "old.key"),
        ("old", "UPDATE", "old.key"), ("new", "UPDATE", "new.key"),
    ] {
        tx.execute_batch(&format!(
            "CREATE TEMP TRIGGER tiez_search_policy_{name} AFTER {event} ON main.settings
             WHEN {key} IN ('app.privacy_protection','app.privacy_protection_kinds',
                            'app.privacy_protection_custom_rules') BEGIN
                UPDATE tiez_state SET policy = policy + 1;
                SELECT tiez_search_wake();
             END;"
        ))?;
    }
    // phase 0 measures the delta since open, 1 counts a bounded prefix,
    // 2 maintains the complete upper bound used by local retention.
    for (name, event, row, delta) in [
        ("add", "INSERT", "new", 1), ("remove", "DELETE", "old", -1),
        ("before", "UPDATE OF id, is_pinned, tags", "old", -1),
        ("after", "UPDATE OF id, is_pinned, tags", "new", 1),
    ] {
        tx.execute_batch(&format!(
            "CREATE TEMP TRIGGER tiez_search_prune_{name} AFTER {event} ON main.clipboard_history
             WHEN {row}.is_pinned = 0 AND ({row}.tags = '[]' OR {row}.tags IS NULL)
             BEGIN UPDATE tiez_state SET prunable = prunable + ({delta})
                WHERE phase != 1 OR {row}.id <= bound; END;"
        ))?;
    }
    tx.commit()
}

pub(super) fn policy(conn: &Connection) -> Result<(i64, [String; 3])> {
    conn.query_row(
        "SELECT policy,
            (SELECT value FROM main.settings WHERE key='app.privacy_protection'),
            (SELECT value FROM main.settings WHERE key='app.privacy_protection_kinds'),
            (SELECT value FROM main.settings WHERE key='app.privacy_protection_custom_rules')
         FROM temp.tiez_state", [],
        |r| Ok((r.get(0)?, [r.get(1)?, r.get(2)?, r.get(3)?])),
    )
}

// Bound trigger work even if the cache is offline during a bulk operation.
// Exhaustion disables lookup synchronously, before the worker can reset it.
pub(super) fn version(conn: &Connection) -> Result<Option<(i64, i64)>> {
    let changes = conn.pragma_query_value(None, "data_version", |r| r.get(0))?;
    let (policy, remaining): (i64, i64) = conn.query_row(
        "SELECT policy, remaining FROM temp.tiez_state", [], |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((remaining > 0).then_some((policy, changes)))
}

pub(super) fn reset(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM temp.tiez_dirty", [])?;
    tx.execute("UPDATE temp.tiez_state SET remaining=16384, phase=0, prunable=0, bound=NULL", [])?;
    tx.commit()
}

pub(super) fn count_start(conn: &Connection, saved: Option<i64>, data_version: i64) -> Result<()> {
    conn.execute("UPDATE temp.tiez_state SET data_version=?1", [data_version])?;
    if let Some(count) = saved {
        conn.execute(
            "UPDATE temp.tiez_state SET phase=2, prunable=prunable+?1 WHERE phase=0", [count],
        )?;
    } else {
        conn.execute("UPDATE temp.tiez_state SET phase=1, prunable=0, bound=NULL", [])?;
    }
    Ok(())
}

/// Counting is independent of the tokenizer cursor. A partly built cache can
/// resume at any ID without skipping the prefix for retention purposes.
pub(super) struct CountWindow {
    bound: Option<i64>,
    changes: i64,
}

impl CountWindow {
    pub(super) fn next(writer: &Connection) -> Result<Option<Self>> {
        use rusqlite::OptionalExtension;
        writer.prepare_cached("SELECT bound, total_changes() FROM temp.tiez_state WHERE phase=1")?
            .query_row([], |r| Ok(Self { bound: r.get(0)?, changes: r.get(1)? })).optional()
    }

    pub(super) fn read(&self, reader: &Connection) -> Result<(Option<i64>, i64)> {
        let from = if self.bound.is_some() { "WHERE id > ?1" } else { "" };
        reader.prepare_cached(&format!(
            "SELECT max(id), coalesce(sum({}),0) FROM
                (SELECT id, is_pinned, tags FROM main.clipboard_history NOT INDEXED
                 {from} ORDER BY id LIMIT 256)", super::super::migrations::PRUNABLE_HISTORY,
        ))?.query_row(rusqlite::params_from_iter(self.bound), |r| Ok((r.get(0)?, r.get(1)?)))
    }

    pub(super) fn publish(self, writer: &Connection, (last, delta): (Option<i64>, i64)) -> Result<bool> {
        // A concurrent pin/unpin need not change the search revision.
        // total_changes() also covers those writes and trigger side effects.
        // If anything raced the WAL read, retry this prefix next time.
        let published = writer.prepare_cached(
            "UPDATE temp.tiez_state SET prunable=prunable+?1, bound=?2, phase=1+(?2 IS NULL)
             WHERE phase=1 AND bound IS ?3 AND remaining>0 AND total_changes()=?4",
        )?.execute(params![delta, last, self.bound, self.changes])?;
        Ok(published == 1 && last.is_none())
    }
}

pub(super) fn has_dirty(conn: &Connection) -> Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM temp.tiez_dirty)", [], |r| r.get(0))
}

pub(super) fn pending(writer: &Connection, limit: i64) -> Result<Vec<(i64, i64)>> {
    let mut query = writer.prepare_cached("SELECT id, revision FROM temp.tiez_dirty ORDER BY id LIMIT ?1")?;
    let rows = query.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

pub(super) fn read(conn: &Connection, cursor: Option<i64>, ready: bool, limit: i64,
                   pending: &[(i64, i64)]) -> Result<Batch> {
    let dirty = !pending.is_empty();
    if !dirty && ready { return Ok(Batch::Idle); }
    let (columns, source) = if dirty {
        ("json_extract(d.value,'$[0]'), json_extract(d.value,'$[1]')",
         "json_each(?2) d LEFT JOIN main.clipboard_history ch ON ch.id=json_extract(d.value,'$[0]')")
    } else if cursor.is_some() {
        ("ch.id, 0", "main.clipboard_history ch WHERE ch.id > ?2 ORDER BY ch.id")
    } else {
        ("ch.id, 0", "main.clipboard_history ch ORDER BY ch.id")
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {columns}, ch.id, {},
             CASE WHEN length(CAST(ch.content AS BLOB))<=32768 THEN ch.content END,
             CASE WHEN length(CAST(ch.source_app AS BLOB))<=8192 THEN ch.source_app END,
             CASE WHEN length(CAST(coalesce(ch.html_content,'') AS BLOB))<=32768
                  THEN coalesce(ch.html_content,'') END,
             CASE WHEN length(CAST(ch.preview AS BLOB))<=32768 THEN ch.preview END
         FROM {source} LIMIT ?1", public_history_payload_sql(),
    ))?;
    let mut rows = if dirty {
        let ids = serde_json::to_string(pending).map_err(|_| rusqlite::Error::InvalidQuery)?;
        stmt.query(params![limit, ids])?
    } else if cursor.is_some() {
        stmt.query(params![limit, cursor])?
    } else {
        stmt.query([limit])?
    };
    let mut changes = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        let revision = row.get(1)?;
        let item = if row.get::<_, Option<i64>>(2)?.is_none() {
            Change::Deleted
        } else if !row.get::<_, Option<bool>>(3)?.unwrap_or(false) {
            Change::Scan(true)
        } else {
            let text = row.get_ref(4)?.as_str().ok();
            let app = row.get_ref(5)?.as_str().ok();
            let html = row.get_ref(6)?.as_str().ok();
            let preview = row.get_ref(7)?.as_str().ok();
            match (text, app, html, preview) {
                (Some(text), Some(app), Some(html), Some(preview))
                    if text.len() <= 32768 && app.len() <= 8192 && html.len() <= 32768
                        && preview.len() <= 32768 && !text.contains('\0') && !app.contains('\0')
                        && !text.trim_start().get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:")) =>
                {
                    let size = text.len() + app.len() + html.len() + preview.len();
                    if !changes.is_empty() && bytes + size > BATCH_BYTES { break; }
                    bytes += size;
                    Change::Index(Payload {
                        text: text.to_owned(), app: app.to_owned(), html: html.to_owned(), preview: preview.to_owned(),
                    })
                }
                _ => Change::Scan(false),
            }
        };
        changes.push((id, revision, item));
    }
    if dirty {
        if changes.is_empty() { return Err(rusqlite::Error::InvalidQuery); }
        changes.sort_unstable_by_key(|&(id, _, _)| id);
    }
    Ok(Batch::Rows { dirty, changes })
}

pub(super) fn publish(conn: &Connection, dirty: &[(i64, i64, Change)]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    let mut clear = tx.prepare_cached("DELETE FROM temp.tiez_dirty WHERE id=?1 AND revision=?2")?;
    for (id, revision, _) in dirty {
        clear.execute(params![id, revision])?;
    }
    if !dirty.is_empty() {
        tx.execute("UPDATE temp.tiez_state SET remaining=16384 WHERE remaining>0
                    AND NOT EXISTS (SELECT 1 FROM temp.tiez_dirty)", [])?;
    }
    drop(clear);
    tx.commit()
}
