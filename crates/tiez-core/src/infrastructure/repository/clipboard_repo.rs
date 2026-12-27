use crate::database::{clean_tags, known_history_tags_sql, ENCRYPTED_PAYLOAD_SQL, CLEARABLE_HISTORY_SQL};
use crate::database::{
    calc_image_hash, calc_legacy_text_hash, calc_text_hash, has_sensitive_tag, is_text_type,
    stage_image_file, uses_text_content_hash, ENCRYPT_PREFIX,
};
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::encryption;
use crate::infrastructure::repository::settings_repo::SqliteSettingsRepository;
use super::migrations::PRUNABLE_HISTORY;
use rusqlite::params;
use rusqlite::Connection;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use urlencoding::decode;

const RICH_IMAGE_FALLBACK_PREFIX: &str = "<!--TIEZ_RICH_IMAGE:";
const RICH_IMAGE_FALLBACK_SUFFIX: &str = "-->";

const SYNC_ATTACHMENT_UNVERIFIED: &str = "待删除历史的受管附件无法核对：文件被占用或已被替换，或图片格式、内容哈希与文件名不符。已停止删除并保留文件，稍后重试。";
const SYNC_ATTACHMENT_RETAINED: &str = "历史已删除，附件被占用、身份或内容已变化而无法核对。文件和清理进度都保留，下次收到同一删除时重试。";

/// Local receipt of one applied remote logical deletion. The key is the
/// quadruple `(content_type, hash_version, content_hash, deleted_at)` as every
/// operation log and history snapshot carries it, so a strictly later deletion
/// of the same content is a different receipt. It is not a syncable setting.
fn sync_delete_receipt(kind: &str, hash_version: i64, hash: i64, deleted_at: i64) -> String {
    format!("cloud_sync_delete_applied:{kind}:{hash_version}:{hash}:{deleted_at}")
}

/// Managed attachments still to remove for a committed remote deletion.
fn sync_cleanup_key(kind: &str, hash: i64, deleted_at: i64) -> String {
    format!("cloud_sync_pending_cleanup:{kind}:{hash}:{deleted_at}")
}

fn setting_value(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    use rusqlite::OptionalExtension;
    conn.query_row("SELECT value FROM settings WHERE key=?1", [key], |row| row.get(0))
        .optional().map_err(|err| err.to_string())
}

#[derive(Clone, Copy)]
enum BatchDeletion {
    Explicit,
    LocalRetention,
}

/// Surviving references to managed files, collected from every remaining row.
struct RemainingReferences {
    paths: HashSet<PathBuf>,
    names: HashSet<String>,
    extensions: HashSet<String>,
}

impl RemainingReferences {
    /// True when a remaining row of any type still names the managed file
    /// `path`, resolved to `identity`. `Err` means a surviving reference may
    /// denote it through a name that cannot be resolved, which also keeps it.
    fn has_remaining_references(
        &self, path: &std::path::Path, identity: &std::path::Path,
    ) -> Result<bool, String> {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_ascii_lowercase();
        if self.names.contains(&name)
            || name.rsplit_once('.').is_some_and(|(_, ext)| {
                self.extensions.contains(ext)
                    || ext.get(..3).is_some_and(|short| self.extensions.contains(short))
            })
        {
            return Err("无法确认其他历史是否仍在引用待清理附件。".into());
        }
        Ok(self.paths.contains(identity))
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Read and update under the same transaction, including nested savepoints.
/// New capture timestamps may move independently of the HTTP watermark.
pub(super) fn next_row_revision(conn: &Connection, id: i64, timestamp: i64) -> Result<i64, String> {
    if conn.is_autocommit() { return Err("同步版本必须在写入事务内计算。".into()); }
    let previous: i64 = conn.query_row(
        "SELECT MAX(timestamp, COALESCE(sync_updated_at, 0), ?2,
           COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key='cloud_sync_cursor'), 0))
         FROM clipboard_history WHERE id=?1", params![id, timestamp], |row| row.get(0),
    ).map_err(|e| e.to_string())?;
    Ok(now_ms().max(previous.checked_add(1).ok_or("同步版本超出范围。")?))
}

fn with_repository_savepoint<T, F>(conn: &Connection, operation: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String>,
{
    const SAVEPOINT: &str = "tiez_clipboard_repository_write";
    conn.execute_batch(&format!("SAVEPOINT {SAVEPOINT};"))
        .map_err(|e| e.to_string())?;

    match operation() {
        Ok(value) => match conn.execute_batch(&format!("RELEASE SAVEPOINT {SAVEPOINT};")) {
            Ok(()) => Ok(value),
            Err(release_error) => {
                let rollback = conn.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {SAVEPOINT}; RELEASE SAVEPOINT {SAVEPOINT};"
                ));
                match rollback {
                    Ok(()) => Err(release_error.to_string()),
                    Err(rollback_error) => Err(format!(
                        "{release_error}; savepoint rollback also failed: {rollback_error}"
                    )),
                }
            }
        },
        Err(operation_error) => {
            let rollback = conn.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {SAVEPOINT}; RELEASE SAVEPOINT {SAVEPOINT};"
            ));
            match rollback {
                Ok(()) => Err(operation_error),
                Err(rollback_error) => Err(format!(
                    "{operation_error}; savepoint rollback also failed: {rollback_error}"
                )),
            }
        }
    }
}

fn is_syncable_content_type(content_type: &str) -> bool {
    matches!(
        content_type,
        "text" | "code" | "url" | "rich_text" | "image" | "file" | "video" | "emoji_sync"
    )
}

pub(crate) struct StoredClipboardContent {
    pub content: String,
    pub content_type: String,
    pub html: Option<String>,
    pub source_app: String,
    pub is_external: bool,
}

pub trait ClipboardRepository {
    fn save(
        &self,
        entry: &ClipboardEntry,
        data_dir: Option<&std::path::Path>,
    ) -> Result<i64, String>;
    fn get_history(
        &self,
        limit: i32,
        offset: i32,
        content_type: Option<&str>,
    ) -> Result<Vec<ClipboardEntry>, String> {
        self.get_history_page(limit, offset, content_type, None)
    }
    fn get_history_page(
        &self,
        limit: i32,
        offset: i32,
        content_type: Option<&str>,
        inclusive_anchor: Option<(i32, i64, i64, i64)>,
    ) -> Result<Vec<ClipboardEntry>, String>;
    fn search(
        &self,
        query: &str,
        limit: i32,
        tag_only: bool,
    ) -> Result<Vec<ClipboardEntry>, String>;
    fn delete(&self, id: i64, data_dir: Option<&std::path::Path>) -> Result<(), String>;
    fn clear(&self, data_dir: Option<&std::path::Path>) -> Result<(), String>;
    fn get_count(&self) -> Result<i64, String>;
    fn increment_use_count(&self, id: i64) -> Result<(), String>;
    fn touch_entry(&self, id: i64, timestamp: i64) -> Result<(), String>;
    fn toggle_pin(&self, id: i64, is_pinned: bool) -> Result<(), String>;
    fn update_pinned_order(&self, orders: Vec<(i64, i64)>) -> Result<(), String>;
    fn get_entry_by_id(&self, id: i64) -> Result<Option<ClipboardEntry>, String>;
    fn get_entry_by_content(
        &self,
        content: &str,
        content_type: Option<&str>,
    ) -> Result<Option<i64>, String>;
    fn update_entry_content(&self, id: i64, content: &str, preview: &str) -> Result<(), String>;
    fn get_entry_content(&self, id: i64) -> Result<Option<String>, String>;
    fn get_entry_content_full(&self, id: i64) -> Result<Option<(String, String)>, String>;
    fn get_entry_content_with_html(
        &self,
        id: i64,
    ) -> Result<Option<(String, String, Option<String>)>, String>;
}

pub type SyncHistoryRow = (
    String, String, i64, Option<String>, String, i64, i64, String, String, i32, String, i32, i64, i64, Option<String>, bool,
);

pub struct SqliteClipboardRepository {
    pub(crate) index: super::search_index::Index,
    conn: Arc<Mutex<Connection>>,
}

impl SqliteClipboardRepository {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn, index: Default::default() }
    }

    pub fn search_with_status(
        &self,
        query: &str,
        limit: i32,
        tag_only: bool,
    ) -> Result<(Vec<ClipboardEntry>, bool), String> {
        let _interactive = super::search_index::InteractiveSearch::begin();
        let term = query.trim().to_lowercase();
        if term.is_empty() {
            return Ok((Vec::new(), false));
        }

        let candidates = self.index.candidates(&term, tag_only);
        if let Some(ids) = candidates.filter(|ids| tag_only || ids.hits.is_some()) {
            let conn = self.conn.lock().map_err(|e| e.to_string())?;
            if self.index.valid(&conn, &ids) {
                return self.search_snapshot(&conn, term, limit, tag_only, Some(ids));
            }
        }
        // On cold start, corruption or a common term, a full LIKE scan can
        // take much longer than a capture. Prefer an independent read-only
        // snapshot. In-memory hosts and unavailable WAL retain the old path.
        if let Some(reader) = self.index.fallback_reader() {
            if let Ok(result) = self.search_snapshot(&reader, term.clone(), limit, tag_only, None) {
                return Ok(result);
            }
        }
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.search_snapshot(&conn, term, limit, tag_only, None)
    }

    fn search_snapshot(
        &self, conn: &Connection, term: String, limit: i32, tag_only: bool,
        candidates: Option<super::search_index::Candidates>,
    ) -> Result<(Vec<ClipboardEntry>, bool), String> {
        let mut results: Vec<ClipboardEntry> = Vec::new();
        let mut seen: HashSet<i64> = HashSet::new();
        let hits = candidates.as_ref().and_then(|ids| ids.hits.as_ref());
        let mut incomplete = false;

        let public_payload = crate::database::public_history_payload_sql();
        let known_tags = crate::database::known_history_tags_sql();
        let protected = format!("NOT {public_payload}");
        // 1) SQL search for non-sensitive (plaintext) entries
        let sql_non_sensitive = if tag_only {
            // When enough tags match, walking the timestamp index can
            // satisfy LIMIT without loading every candidate's payload.
            let enough_tags = limit > 0 && conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM entry_tags WHERE tag LIKE '%' || ?1 || '%'
                               LIMIT 1 OFFSET ?2)"
            ).and_then(|mut stmt| stmt.query_row(params![term, limit - 1], |row| row.get::<_, bool>(0)))
                .map_err(|e| e.to_string())?;
            let index = if enough_tags { "INDEXED BY idx_clipboard_history_timestamp" } else { "" };
            format!(
                "SELECT ch.id, ch.content_type, ch.content, ch.html_content, ch.source_app, ch.timestamp, ch.preview, ch.is_pinned, ch.tags, ch.use_count, ch.is_external, ch.pinned_order, ch.source_app_path
                 FROM clipboard_history ch {index}
                 WHERE {public_payload}
                   AND ch.id IN (
                       SELECT entry_id FROM entry_tags WHERE tag LIKE '%' || ?1 || '%'
                   )
                 ORDER BY ch.timestamp DESC, ch.id DESC
                 LIMIT ?2"
            )
        } else {
            let body_matches = "ch.content LIKE '%' || ?1 || '%' OR ch.source_app LIKE '%' || ?1 || '%'";
            let tag_candidates = "SELECT entry_id FROM entry_tags WHERE tag LIKE '%' || ?1 || '%'";
            let analysis_candidates = "SELECT ia.entry_id FROM clipboard_image_analysis ia
                JOIN clipboard_history current ON current.id = ia.entry_id AND current.content_hash = ia.content_hash
                WHERE ia.ocr_text LIKE '%' || ?1 || '%' OR ia.qr_codes LIKE '%' || ?1 || '%'";
            let matches = if hits.is_some() {
                format!("ch.id IN (
                    SELECT ch.id FROM (
                        SELECT value AS id FROM json_each(?3)
                        WHERE value NOT IN (SELECT id FROM temp.tiez_dirty)
                        UNION ALL SELECT id FROM temp.tiez_scan WHERE protected=0
                        UNION ALL SELECT id FROM temp.tiez_dirty
                    ) found CROSS JOIN clipboard_history ch ON ch.id = found.id
                    WHERE {body_matches}
                    UNION ALL {tag_candidates}
                    UNION ALL {analysis_candidates}
                )")
            } else {
                format!("{body_matches} OR ch.id IN ({tag_candidates}) OR ch.id IN ({analysis_candidates})")
            };
            format!(
                "SELECT ch.id, ch.content_type, ch.content, ch.html_content, ch.source_app, ch.timestamp, ch.preview, ch.is_pinned, ch.tags, ch.use_count, ch.is_external, ch.pinned_order, ch.source_app_path
                 FROM clipboard_history ch
                 WHERE ({matches})
                   AND {public_payload}
                 ORDER BY ch.timestamp DESC, ch.id DESC
                 LIMIT ?2"
            )
        };

        let mut stmt = conn
            .prepare_cached(&sql_non_sensitive)
            .map_err(|e| e.to_string())?;
        let arguments: &[&dyn rusqlite::ToSql] = match hits {
            Some(ids) => &[&term, &limit, ids],
            None => &[&term, &limit],
        };
        let rows = stmt
            .query_map(arguments, |row| {
                let tags_str: String = row.get(8)?;
                let tags: Vec<String> = serde_json::from_str(&tags_str).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(err))
                })?;
                let content_raw: String = row.get(2)?;
                let preview_raw: String = row.get(6)?;
                let html_raw: Option<String> = row.get(3).ok();
                let content = self.decrypt_owned(content_raw);
                let preview = self.decrypt_owned(preview_raw);
                let html_content = html_raw.map(|html| self.decrypt_owned(html));

                Ok(ClipboardEntry {
                    id: row.get(0)?,
                    content_type: row.get(1)?,
                    content,
                    html_content,
                    source_app: row.get(4)?,
                    timestamp: row.get(5)?,
                    preview,
                    is_pinned: row.get::<_, i32>(7)? == 1,
                    tags,
                    use_count: row.get(9).unwrap_or(0),
                    is_external: row.get::<_, i32>(10)? == 1,
                    pinned_order: row.get(11).unwrap_or(0),
                    source_app_path: row.get(12).unwrap_or(None),
                    file_preview_exists: true,
                })
            })
            .map_err(|e| e.to_string())?;

        for row in rows {
            let entry = row.map_err(|err| err.to_string())?;
            if seen.insert(entry.id) { results.push(entry); }
        }
        let limit = limit.max(0) as usize;
        let floor = (results.len() == limit).then(|| results.last())
            .flatten().map(|entry| (entry.timestamp, entry.id));
        // A full public page is only a lower bound on the newest matching
        // timestamp. Search protected entries that could beat its last row.
        if limit > 0 {
            let mut cursor = None::<(i64, i64)>;
            let batch_size = 128;
            let candidates = if candidates.is_some() {
                "ch.id IN (SELECT id FROM temp.tiez_scan WHERE protected
                    UNION SELECT id FROM temp.tiez_dirty)"
            } else {
                "1"
            };
            let mut protected_matches = 0;
            let sql_sensitive = format!(
                "SELECT ch.id, ch.content_type, ch.content, ch.html_content, ch.source_app, ch.timestamp, ch.preview, ch.is_pinned, ch.tags, ch.use_count, ch.is_external, ch.pinned_order, ch.source_app_path, COALESCE({known_tags}, 0)
                 FROM clipboard_history ch
                 WHERE ({candidates}) AND {protected}
                   AND (?1 IS NULL OR (ch.timestamp, ch.id) < (?1, ?2))
                   AND (?4 IS NULL OR (ch.timestamp, ch.id) > (?4, ?5))
                 ORDER BY ch.timestamp DESC, ch.id DESC
                 LIMIT ?3"
            );

            loop {
                let mut stmt = conn.prepare_cached(&sql_sensitive).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![cursor.map(|key| key.0), cursor.map(|key| key.1), batch_size,
                        floor.map(|key| key.0), floor.map(|key| key.1)], |row| {
                        let tags_str: Option<String> = row.get(8)?;
                        let tags = tags_str.as_deref().and_then(|raw| serde_json::from_str(raw).ok());
                        let known: bool = row.get(13)?;
                        let entry = ClipboardEntry {
                            id: row.get(0)?,
                            content_type: row.get(1)?,
                            content: row.get(2)?,
                            html_content: row.get(3)?,
                            source_app: row.get(4)?,
                            timestamp: row.get(5)?,
                            preview: row.get(6)?,
                            is_pinned: row.get::<_, i32>(7)? == 1,
                            tags: tags.unwrap_or_default(),
                            use_count: row.get(9)?,
                            is_external: row.get::<_, i32>(10)? == 1,
                            pinned_order: row.get(11)?,
                            source_app_path: row.get(12)?,
                            file_preview_exists: true,
                        };
                        Ok((entry, known))
                    })
                    .map_err(|e| e.to_string())?;

                let mut scanned = false;
                for entry in rows {
                    let (mut entry, known) = entry.map_err(|err| err.to_string())?;
                    cursor = Some((entry.timestamp, entry.id));
                    scanned = true;
                    if !known { incomplete = true; continue; }
                    let tag_match = entry.tags.iter().any(|tag| tag.to_lowercase().contains(&term));
                    let Some(content) = self.try_decrypt_text(&entry.content) else { incomplete = true; continue; };
                    let Some(preview) = self.try_decrypt_text(&entry.preview) else { incomplete = true; continue; };
                    let html = if let Some(raw) = entry.html_content.as_deref() {
                        let Some(html) = self.try_decrypt_text(raw) else { incomplete = true; continue; };
                        Some(html)
                    } else {
                        None
                    };
                    let matches = tag_match || (!tag_only && (content.to_lowercase().contains(&term)
                        || entry.source_app.to_lowercase().contains(&term)));
                    if matches && seen.insert(entry.id) {
                        entry.content = content;
                        entry.preview = preview;
                        entry.html_content = html;
                        results.push(entry);
                        protected_matches += 1;
                        if protected_matches == limit { break; }
                    }
                }
                if !scanned || protected_matches == limit { break; }

            }
        }

        results.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.id.cmp(&a.id)));
        results.truncate(limit);
        Ok((results, incomplete))
    }

    pub fn public_sync_rows(
        &self, conn: &Connection, limit: i64, offset: i64,
    ) -> Result<Vec<SyncHistoryRow>, String> {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT content_type, content, content_hash, html_content, source_app, timestamp,
                    sync_updated_at, sync_updated_by, preview, is_pinned, tags, use_count, pinned_order,
                    content_hash_version, source_app_path, is_external FROM clipboard_history ch WHERE {}
                    ORDER BY id ASC LIMIT ?1 OFFSET ?2", crate::database::public_history_payload_sql()
        )).map_err(|err| err.to_string())?;
        let rows = stmt.query_map(params![limit, offset], |row| Ok((
            row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?,
            row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?, row.get(11)?,
            row.get(12)?, row.get(13)?, row.get(14)?, row.get(15)?,
        ))).map_err(|err| err.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|err| err.to_string())
    }

    /// Applies one remote logical deletion. A committed application is
    /// receipted in the local `settings` table by the quadruple that names the
    /// deletion in every operation log and history snapshot, so a replay of the
    /// same deletion never selects another row holding the same content. The
    /// receipt outlives its attachment cleanup and is never synchronized.
    pub(crate) fn delete_for_sync(
        &self, kind: &str, hash: i64, hash_version: i64, deleted_at: i64, data_dir: &std::path::Path,
    ) -> Result<Option<(i64, Result<(), String>)>, String> {
        let mut conn = self.conn.lock().map_err(|err| err.to_string())?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|err| err.to_string())?;
        let root = data_dir.join("attachments");
        let receipt = sync_delete_receipt(kind, hash_version, hash, deleted_at);
        let cleanup_key = sync_cleanup_key(kind, hash, deleted_at);
        if setting_value(&tx, &receipt)?.is_some() {
            // Already applied, with or without an attachment. Only the
            // registered attachment cleanup is resumed; no row is selected.
            if let Some(raw) = setting_value(&tx, &cleanup_key)? {
                let files = serde_json::from_str(&raw).map_err(|_| "同步附件清理记录无法解析。")?;
                self.finish_sync_cleanup(&tx, &root, &cleanup_key, files, true)?;
                tx.commit().map_err(|err| err.to_string())?;
            }
            return Ok(None);
        }
        let selected = {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT ch.id, ({} AND ch.is_pinned = 0), MAX(ch.timestamp, ch.sync_updated_at)
                 FROM clipboard_history ch WHERE ch.content_type = ?1 AND ch.content_hash = ?2
                 ORDER BY ch.id DESC LIMIT 1", crate::database::public_history_payload_sql()
            )).map_err(|err| err.to_string())?;
            let mut rows = stmt.query(params![kind, hash]).map_err(|err| err.to_string())?;
            rows.next().map_err(|err| err.to_string())?.map(|row| -> rusqlite::Result<_> {
                Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?))
            }).transpose().map_err(|err| err.to_string())?
        };
        let Some((id, true, version)) = selected else { return Ok(None); };
        if version > deleted_at { return Ok(None); }
        let candidates = self.collect_managed_deletion_candidates(&tx, id, &root, true)?;
        self.delete_with_conn(&tx, id, None)?;
        // Register only managed file names with their identities, each proven
        // to be the image its name denotes before this transaction commits. A
        // failed commit must never leave a live history row or a registered
        // file pointing at a deleted one.
        let mut files = std::collections::BTreeMap::new();
        for path in self.unreferenced_paths(&tx, candidates, &root, true)? {
            match crate::services::local_image_resource::VerifiedAttachment::open(&root, &path, None) {
                Ok(attachment) => {
                    let name = path.file_name().and_then(|s| s.to_str()).ok_or("同步附件名称无效。")?;
                    files.insert(name.to_owned(), attachment.identity().to_string());
                }
                // Already gone: nothing is left to remove for this deletion.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                // Occupied, replaced, or not the image its name denotes. The
                // file stays, and the rollback keeps the history row as well.
                Err(_) => return Err(SYNC_ATTACHMENT_UNVERIFIED.into()),
            }
        }
        tx.execute("INSERT INTO settings(key,value) VALUES (?1,?2)", params![receipt, now_ms().to_string()])
            .map_err(|err| err.to_string())?;
        if !files.is_empty() {
            let raw = serde_json::to_string(&files).map_err(|_| "无法登记同步附件清理。")?;
            tx.execute("INSERT INTO settings(key,value) VALUES (?1,?2)", params![cleanup_key, raw])
                .map_err(|err| err.to_string())?;
        }
        tx.commit().map_err(|err| err.to_string())?;
        // Notify the host of the committed row even on a subsequent IO error.
        let cleanup = self.finish_sync_cleanup(&conn, &root, &cleanup_key, files, false);
        Ok(Some((id, cleanup)))
    }

    /// Removes the registered attachments of a committed sync deletion and
    /// then, only on success, its registration. The applied-deletion receipt
    /// is a different `settings` row and is kept.
    fn finish_sync_cleanup(
        &self, conn: &Connection, root: &std::path::Path, key: &str,
        files: std::collections::BTreeMap<String, String>, retry: bool,
    ) -> Result<(), String> {
        if files.is_empty() { return Ok(()); }
        let mut paths = Vec::new();
        for name in files.keys() {
            let path = std::path::Path::new(name);
            if path.file_name() != Some(std::ffi::OsStr::new(name))
                || !crate::managed_file::managed_image_name(path)
            {
                return Err("同步附件清理记录中的文件名无效。".into());
            }
            paths.push(root.join(name));
        }
        // The first pass still holds the same connection lock. On replay
        // another capture may now own a reference to the file.
        if retry { paths = self.unreferenced_paths(conn, paths, root, true)?; }
        for path in paths {
            let name = path.file_name().and_then(|s| s.to_str()).ok_or("同步附件清理记录中的文件名无效。")?;
            let expected = files.get(name).and_then(|s| s.parse::<u128>().ok())
                .ok_or("同步附件清理身份无效，文件保留，清理进度保留。")?;
            // First pass and replay share one check: the handle must be the
            // registered file and still the image its name denotes.
            match crate::services::local_image_resource::VerifiedAttachment::open(root, &path, Some(expected)) {
                Ok(attachment) => attachment.delete().map_err(|_| SYNC_ATTACHMENT_RETAINED.to_owned())?,
                // Already gone: nothing is left to remove for this deletion.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(SYNC_ATTACHMENT_RETAINED.into()),
            }
        }
        conn.execute("DELETE FROM settings WHERE key=?1", [key]).map_err(|err| err.to_string())?;
        Ok(())
    }

    pub fn encrypt_entry_with_conn(&self, conn: &Connection, id: i64) -> Result<(), String> {
        let (content_raw, preview_raw, html_raw, content_type, content_hash, hash_version): (
            String,
            String,
            Option<String>,
            String,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT content, preview, html_content, content_type, content_hash,
                        content_hash_version
                 FROM clipboard_history WHERE id = ?",
                params![id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let already_encrypted = content_raw.starts_with(ENCRYPT_PREFIX)
            && preview_raw.starts_with(ENCRYPT_PREFIX)
            && html_raw
                .as_ref()
                .map(|h| h.starts_with(ENCRYPT_PREFIX))
                .unwrap_or(true);
        if already_encrypted {
            if self.try_decrypt_text(&content_raw).is_none()
                || self.try_decrypt_text(&preview_raw).is_none()
                || html_raw.as_deref().is_some_and(|html| self.try_decrypt_text(html).is_none())
            {
                return Err("Protected clipboard content could not be read; row was preserved".into());
            }
            return Ok(());
        }

        let content_plain = self
            .try_decrypt_text(&content_raw)
            .ok_or_else(|| "failed to decrypt clipboard content; row was preserved".to_string())?;
        let preview_plain = self
            .try_decrypt_text(&preview_raw)
            .ok_or_else(|| "failed to decrypt clipboard preview; row was preserved".to_string())?;
        let html_plain = html_raw
            .as_deref()
            .map(|html| {
                self.try_decrypt_text(html).ok_or_else(|| {
                    "failed to decrypt clipboard HTML; row was preserved".to_string()
                })
            })
            .transpose()?;

        let content_enc = self.maybe_encrypt_text(&content_plain)?;
        let preview_enc = self.maybe_encrypt_text(&preview_plain)?;
        let html_enc = html_plain.as_deref().map(|html| self.maybe_encrypt_text(html)).transpose()?;
        let (new_hash, new_hash_version) = if uses_text_content_hash(&content_type) {
            (calc_text_hash(&content_plain) as i64, 2)
        } else {
            (content_hash, hash_version)
        };

        conn.execute(
            "UPDATE clipboard_history
             SET content = ?, preview = ?, html_content = ?, content_hash = ?, content_hash_version = ?
             WHERE id = ?",
            params![
                content_enc,
                preview_enc,
                html_enc,
                new_hash,
                new_hash_version,
                id
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn decrypt_entry_with_conn(&self, conn: &Connection, id: i64) -> Result<(), String> {
        let (content_raw, preview_raw, html_raw, content_type, content_hash, hash_version): (
            String,
            String,
            Option<String>,
            String,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT content, preview, html_content, content_type, content_hash,
                        content_hash_version
                 FROM clipboard_history WHERE id = ?",
                params![id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let any_encrypted = [Some(content_raw.as_str()), Some(preview_raw.as_str()), html_raw.as_deref()]
            .into_iter().flatten().any(|value| {
                [ENCRYPT_PREFIX, "enc:"].iter().any(|prefix| {
                    value.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                })
            });
        if !any_encrypted {
            return Ok(());
        }

        let content_plain = self
            .try_decrypt_text(&content_raw)
            .ok_or_else(|| "failed to decrypt clipboard content; row was preserved".to_string())?;
        let preview_plain = self
            .try_decrypt_text(&preview_raw)
            .ok_or_else(|| "failed to decrypt clipboard preview; row was preserved".to_string())?;
        let html_plain = html_raw
            .as_deref()
            .map(|html| {
                self.try_decrypt_text(html).ok_or_else(|| {
                    "failed to decrypt clipboard HTML; row was preserved".to_string()
                })
            })
            .transpose()?;
        let (new_hash, new_hash_version) = if uses_text_content_hash(&content_type) {
            (calc_text_hash(&content_plain) as i64, 2)
        } else {
            (content_hash, hash_version)
        };

        conn.execute(
            "UPDATE clipboard_history
             SET content = ?, preview = ?, html_content = ?, content_hash = ?, content_hash_version = ?
             WHERE id = ?",
            params![
                content_plain,
                preview_plain,
                html_plain,
                new_hash,
                new_hash_version,
                id
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn sync_entry_tags_with_conn(
        &self,
        conn: &Connection,
        entry_id: i64,
        tags: &[String],
    ) -> Result<(), String> {
        conn.execute(
            "DELETE FROM entry_tags WHERE entry_id = ?",
            params![entry_id],
        )
        .map_err(|e| e.to_string())?;
        for tag in tags {
            let clean = tag.trim();
            if clean.is_empty() {
                continue;
            }
            conn.execute(
                "INSERT OR IGNORE INTO entry_tags (entry_id, tag) VALUES (?1, ?2)",
                params![entry_id, clean],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn upsert_tombstone_with_conn(
        &self,
        conn: &Connection,
        content_type: &str,
        content_hash: i64,
        hash_version: i64,
        deleted_at: i64,
    ) -> Result<(), String> {
        if !is_syncable_content_type(content_type) || content_hash == 0 {
            return Ok(());
        }

        conn.execute(
            "INSERT INTO cloud_sync_tombstones
                (content_type, content_hash, hash_version, deleted_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(content_type, content_hash, hash_version)
             DO UPDATE SET deleted_at = MAX(cloud_sync_tombstones.deleted_at, excluded.deleted_at)",
            params![content_type, content_hash, hash_version.max(1), deleted_at],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn clear_tombstone_with_conn(
        &self,
        conn: &Connection,
        content_type: &str,
        content: &str,
        content_hash: i64,
    ) -> Result<(), String> {
        if !is_syncable_content_type(content_type) || content_hash == 0 {
            return Ok(());
        }

        let legacy_hash = if uses_text_content_hash(content_type) {
            calc_legacy_text_hash(content) as i64
        } else {
            content_hash
        };
        conn.execute(
            "DELETE FROM cloud_sync_tombstones
             WHERE content_type = ?1
               AND ((hash_version <= 1 AND content_hash IN (?2, ?3))
                 OR (hash_version >= 2 AND content_hash = ?3))",
            params![content_type, legacy_hash, content_hash],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn maybe_encrypt_text(&self, value: &str) -> Result<String, String> {
        if value.starts_with(ENCRYPT_PREFIX) && encryption::decrypt_value(value).is_some() {
            return Ok(value.to_owned());
        }
        encryption::encrypt_value(value).ok_or_else(|| "Could not protect sensitive clipboard content".into())
    }

    fn try_decrypt_text(&self, value: &str) -> Option<String> {
        if value.get(..ENCRYPT_PREFIX.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(ENCRYPT_PREFIX)) {
            encryption::decrypt_value(value).filter(|plain| plain != value)
        } else if value.get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("enc:")) {
            None
        } else {
            Some(value.to_string())
        }
    }

    fn maybe_decrypt_text(&self, value: &str) -> String {
        self.try_decrypt_text(value)
            .unwrap_or_else(|| value.to_string())
    }

    fn decrypt_owned(&self, value: String) -> String {
        if value.starts_with(ENCRYPT_PREFIX) {
            self.try_decrypt_text(&value).unwrap_or(value)
        } else {
            value
        }
    }

    fn extract_rich_image_fallback_payload(html: &str) -> Option<String> {
        if let Some(start) = html.rfind(RICH_IMAGE_FALLBACK_PREFIX) {
            let marker_start = start + RICH_IMAGE_FALLBACK_PREFIX.len();
            if let Some(end_rel) = html[marker_start..].find(RICH_IMAGE_FALLBACK_SUFFIX) {
                let marker_end = marker_start + end_rel;
                let payload = html[marker_start..marker_end].trim();
                if !payload.is_empty() {
                    return Some(payload.to_string());
                }
            }
        }
        None
    }

    fn fallback_payload_to_path(payload: &str) -> Option<PathBuf> {
        let value = payload.trim();
        if value.is_empty() || value.starts_with("data:image/") {
            return None;
        }

        let path_raw = if value.starts_with("file://") {
            value.trim_start_matches("file://")
        } else {
            value
        };

        let path_without_drive_prefix =
            if path_raw.starts_with('/') && path_raw.chars().nth(2) == Some(':') {
                &path_raw[1..]
            } else {
                path_raw
            };

        let decoded_path = decode(path_without_drive_prefix)
            .map(|p| p.into_owned())
            .unwrap_or_else(|_| path_without_drive_prefix.to_string());

        if decoded_path.is_empty() {
            None
        } else {
            Some(PathBuf::from(decoded_path))
        }
    }

    pub(crate) fn attachment_cleanup_paths(
        &self, conn: &Connection, id: i64, root: &std::path::Path,
    ) -> Result<Vec<PathBuf>, String> {
        self.collect_managed_deletion_candidates(conn, id, root, false)
    }

    /// Only a row that itself is a managed image attachment can hand a file to
    /// cleanup: an image this app staged, or one the typed sync importer saved
    /// as managed. File lists and rich text fallbacks still protect the files
    /// they name but never own one; legacy sync image paths stay unverifiable.
    /// `strict` refuses a reference that cannot be read instead of ignoring it.
    fn collect_managed_deletion_candidates(
        &self, conn: &Connection, id: i64, root: &std::path::Path, strict: bool,
    ) -> Result<Vec<PathBuf>, String> {
        use crate::domain::models::{is_sync_source, CLOUD_MANAGED_IMAGE_SOURCE};
        let (content, external, kind, source): (String, bool, String, String) = conn.query_row(
            "SELECT content, is_external, content_type, source_app
             FROM clipboard_history WHERE id = ?1",
            [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).map_err(|err| err.to_string())?;
        if kind != "image" || (is_sync_source(&source) && source != CLOUD_MANAGED_IMAGE_SOURCE) {
            return Ok(Vec::new());
        }
        let mut paths = Vec::new();
        let readable = self.visit_attachment_references(&content, None, external, &kind, &source, |path| {
            if path.starts_with(root) { paths.push(path.to_path_buf()); }
        });
        if strict && !readable { return Err("无法核对待删除历史的附件引用。".into()); }
        Ok(paths)
    }

    /// Deletion candidates and live references both use persisted provenance.
    /// False means at least one authorized reference could not be interpreted.
    fn visit_attachment_references(
        &self, content: &str, html: Option<&str>, external: bool, kind: &str, source: &str,
        mut visit: impl FnMut(&std::path::Path),
    ) -> bool {
        use crate::domain::models::{is_sync_source, CLOUD_MANAGED_IMAGE_SOURCE};
        if external && (!is_sync_source(source) || (kind == "image" && source == CLOUD_MANAGED_IMAGE_SOURCE)) {
            let Some(content) = self.try_decrypt_text(content) else { return false; };
            if matches!(kind, "file" | "video") {
                for path in content.lines().filter(|path| !path.is_empty()) {
                    visit(std::path::Path::new(path));
                }
            } else {
                visit(std::path::Path::new(&content));
            }
        }
        if let Some(html) = html.filter(|_| !is_sync_source(source)) {
            let Some(html) = self.try_decrypt_text(html) else { return false; };
            if let Some(path) = Self::extract_rich_image_fallback_payload(&html)
                .and_then(|payload| Self::fallback_payload_to_path(&payload))
            {
                visit(&path);
            }
        }
        true
    }

    pub fn cleanup_unreferenced_attachment_paths_with_conn(
        &self,
        conn: &Connection,
        cleanup_paths: impl IntoIterator<Item = PathBuf>,
        attachments_dir: &std::path::Path,
    ) {
        let Ok(paths) = self.unreferenced_paths(conn, cleanup_paths, attachments_dir, false) else {
            eprintln!("Attachment cleanup retained files after an unreadable reference.");
            return;
        };
        for path in paths {
            if let Err(err) = crate::managed_file::remove(attachments_dir, &path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("Attachment cleanup could not verify or remove a managed file.");
                }
            }
        }
    }

    fn unreferenced_paths(
        &self, conn: &Connection, cleanup_paths: impl IntoIterator<Item = PathBuf>,
        attachments_dir: &std::path::Path, strict: bool,
    ) -> Result<Vec<PathBuf>, String> {
        let mut removable = Vec::new();
        let cleanup_paths: HashSet<PathBuf> = cleanup_paths
            .into_iter()
            .filter(|path| path.starts_with(attachments_dir))
            .collect();
        if cleanup_paths.is_empty() { return Ok(removable); }
        let root = match crate::managed_file::directory(attachments_dir) {
            Ok(root) => root,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(removable),
            Err(_) => return Err("无法核对附件目录。".into()),
        };
        let references = self.remaining_references(conn, attachments_dir, &root)?;
        for path in cleanup_paths {
            let identity = match std::fs::canonicalize(&path) {
                Ok(identity) => identity,
                // Already gone: nothing is left to remove.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    if strict { return Err("无法核对待清理的同步附件路径。".into()); }
                    eprintln!("Skipped attachment cleanup for an unverified path.");
                    continue;
                }
            };
            match references.has_remaining_references(&path, &identity) {
                Ok(false) => {}
                // A remaining row still names this file.
                Ok(true) => continue,
                Err(err) => {
                    if strict { return Err(err); }
                    eprintln!("Attachment cleanup retained a file with an unverified surviving reference.");
                    continue;
                }
            }
            if !crate::managed_file::managed_image_name(&path) {
                eprintln!("Skipped attachment cleanup for an unmanaged file name.");
                continue;
            }
            removable.push(path);
        }
        Ok(removable)
    }

    /// Managed files that remaining rows still name, by canonical directory
    /// and file name. `paths` holds references inside the attachment directory.
    /// A managed-looking name outside it, or a legacy short alias, may denote
    /// any image of that kind and is kept as uncertain. Every remaining row of
    /// every type is read; one that cannot be interpreted fails the scan.
    fn remaining_references(
        &self, conn: &Connection, attachments_dir: &std::path::Path, root: &std::path::Path,
    ) -> Result<RemainingReferences, String> {
        let mut stmt = conn.prepare(
            "SELECT content, html_content, is_external, content_type, source_app
             FROM clipboard_history",
        ).map_err(|err| err.to_string())?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i32>(2)? == 1,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        }).map_err(|err| err.to_string())?;

        let mut referenced_paths = HashSet::new();
        let mut uncertain_names = HashSet::new();
        let mut uncertain_extensions = HashSet::new();
        let mut record_reference = |path: &std::path::Path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return; };
            let name = name.to_ascii_lowercase();
            let inside_root = path.starts_with(attachments_dir) || path.starts_with(&root);
            if inside_root {
                if let Ok(resolved) = path.canonicalize() {
                    if resolved.parent() == Some(root) {
                        referenced_paths.insert(resolved);
                    }
                    return;
                }
            }
            if crate::managed_file::managed_image_name(std::path::Path::new(&name)) {
                uncertain_names.insert(name);
            } else if name.starts_with("im") && name.contains('~') {
                // A legacy short-path alias may denote any managed image with
                // this extension until Windows resolves the reference.
                if let Some((_, extension)) = name.rsplit_once('.') {
                    uncertain_extensions.insert(extension.to_owned());
                }
            }
        };
        for row in rows {
            let (content, html, external, kind, source) = row.map_err(|err| err.to_string())?;
            if !self.visit_attachment_references(&content, html.as_deref(), external, &kind, &source, &mut record_reference) {
                return Err("无法读取其他历史的附件引用。".into());
            }
        }
        Ok(RemainingReferences { paths: referenced_paths, names: uncertain_names, extensions: uncertain_extensions })
    }

    pub fn save_with_conn(
        &self,
        conn: &Connection,
        entry: &ClipboardEntry,
        data_dir: Option<&std::path::Path>,
    ) -> Result<i64, String> {
        if entry.has_legacy_sync_image_path() {
            return Err("旧同步图片的文件来源无法确认。".into());
        }
        let calculated_hash = if entry.content_type == "image" {
            calc_image_hash(&entry.content).unwrap_or(0)
        } else {
            calc_text_hash(&entry.content) as i64
        };

        self.save_with_verified_hash(conn, entry, data_dir, calculated_hash)
    }

    pub(crate) fn save_with_verified_hash(
        &self,
        conn: &Connection,
        entry: &ClipboardEntry,
        data_dir: Option<&std::path::Path>,
        calculated_hash: i64,
    ) -> Result<i64, String> {
        use std::borrow::Cow;
        let mut final_content = Cow::Borrowed(entry.content.as_str());
        let mut final_is_external = entry.is_external;

        let mut cleaned_tags = clean_tags(&entry.tags);
        let mut was_protected = false;
        if entry.id > 0 {
            let (known, tags_json, encrypted): (bool, String, bool) = conn.query_row(
                &format!("SELECT COALESCE({}, 0), COALESCE(ch.tags, ''), {ENCRYPTED_PAYLOAD_SQL}
                          FROM clipboard_history ch WHERE ch.id = ?1", known_history_tags_sql()),
                [entry.id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).map_err(|err| err.to_string())?;
            if !known { return Err("Existing clipboard tags are inconsistent".into()); }
            let existing_tags: Vec<String> = serde_json::from_str(&tags_json).map_err(|err| err.to_string())?;
            was_protected = encrypted || has_sensitive_tag(&existing_tags);
            if cleaned_tags.is_empty() {
                cleaned_tags = clean_tags(&existing_tags);
            } else if has_sensitive_tag(&existing_tags) && !has_sensitive_tag(&cleaned_tags) {
                return Err("Use a tag edit to remove clipboard protection".into());
            }
        }

        let should_encrypt = was_protected || has_sensitive_tag(&cleaned_tags);
        // Protected images stay inline and are protected by the history
        // transaction. An outer owner transaction must also keep the image
        // inline, since only that owner can confirm its final commit.
        let staged_image = if !should_encrypt && conn.is_autocommit()
            && entry.content_type == "image" && entry.content.starts_with("data:image/")
        {
            data_dir.and_then(|dir| stage_image_file(&entry.content, dir))
        } else {
            None
        };
        if let Some(path) = staged_image.as_ref().and_then(|image| image.path.to_str()) {
            final_content = Cow::Borrowed(path);
            final_is_external = true;
        }
        let store_text = |text: &str| self.maybe_encrypt_text(text);
        let stored_content = should_encrypt.then(|| store_text(&final_content)).transpose()?;
        let stored_preview = should_encrypt.then(|| store_text(&entry.preview)).transpose()?;
        let stored_html = entry.html_content.as_deref().filter(|_| should_encrypt)
            .map(store_text).transpose()?;
        let content = stored_content.as_deref().unwrap_or(&final_content);
        let preview = stored_preview.as_deref().unwrap_or(&entry.preview);
        let html_content = stored_html.as_deref().or(entry.html_content.as_deref());
        let tags_json = serde_json::to_string(&cleaned_tags).unwrap_or_else(|_| "[]".to_string());

        let result = with_repository_savepoint(conn, || {
            // Re-adding an item must clear an older delete tombstone in the same
            // database unit as the history row and normalized tags. Version-1
            // tombstones are ambiguous because pre-version peers emitted both
            // trimmed and exact hashes, so clear either predecessor representation.
            self.clear_tombstone_with_conn(
                conn,
                &entry.content_type,
                &final_content,
                calculated_hash,
            )?;

            if entry.id > 0 {
                let revision = next_row_revision(conn, entry.id, entry.timestamp)?;
                let affected = conn
                    .prepare_cached(
                        "UPDATE clipboard_history SET
                            content_type = ?1,
                            content = ?2,
                            html_content = ?3,
                            source_app = ?4,
                            timestamp = ?5,
                            preview = ?6,
                            content_hash = ?7,
                            content_hash_version = 2,
                            tags = ?8,
                            is_external = ?9,
                            source_app_path = ?10,
                            use_count = use_count + 1,
                            sync_updated_at = ?11,
                            sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                         WHERE id = ?12",
                    )
                    .map_err(|e| e.to_string())?
                    .execute(params![
                            entry.content_type,
                            content,
                            html_content,
                            entry.source_app,
                            entry.timestamp,
                            preview,
                            calculated_hash,
                            tags_json,
                            if final_is_external { 1 } else { 0 },
                            entry.source_app_path.as_deref(),
                            revision,
                            entry.id
                        ])
                    .map_err(|e| e.to_string())?;
                if affected != 1 {
                    return Err(format!(
                        "clipboard entry {} was not found for update",
                        entry.id
                    ));
                }
                self.sync_entry_tags_with_conn(conn, entry.id, &cleaned_tags)?;
                Ok(entry.id)
            } else {
                // Insert new entry
                conn.prepare_cached(
                    "INSERT INTO clipboard_history (content_type, content, html_content, source_app, timestamp, preview, is_pinned, content_hash, tags, is_external, pinned_order, source_app_path, sync_updated_at, sync_updated_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), ''))",
                )
                .map_err(|e| e.to_string())?
                .execute(params![
                        entry.content_type,
                        content,
                        html_content,
                        entry.source_app,
                        entry.timestamp,
                        preview,
                        if entry.is_pinned { 1 } else { 0 },
                        calculated_hash,
                        tags_json,
                        if final_is_external { 1 } else { 0 },
                        entry.pinned_order,
                        entry.source_app_path.as_deref(),
                        entry.timestamp
                    ])
                .map_err(|e| e.to_string())?;

                let new_id = conn.last_insert_rowid();
                self.sync_entry_tags_with_conn(conn, new_id, &cleaned_tags)?;
                Ok(new_id)
            }
        });
        if result.is_ok() {
            if let Some(image) = staged_image { image.keep(); }
        }
        result
    }

    /// A successful capture may reuse an existing row or externalize an
    /// image. Publish its stored ordering and attachment path in the delta.
    pub(crate) fn read_capture_metadata(
        &self,
        conn: &Connection,
        entry: &mut ClipboardEntry,
    ) -> Result<(), rusqlite::Error> {
        let (pinned, order, tags, uses, external, image) = conn.prepare_cached(
            "SELECT is_pinned, pinned_order, tags, use_count, is_external,
                    CASE WHEN content_type = 'image' AND substr(content, 1, 5) <> 'data:'
                         THEN content END
             FROM clipboard_history WHERE id = ?1",
        )?.query_row([entry.id], |row| {
            Ok((
                row.get::<_, i32>(0)? == 1,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i32>(3)?,
                row.get::<_, i32>(4)? == 1,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        entry.is_pinned = pinned;
        entry.pinned_order = order;
        entry.tags = tags.as_deref()
            .and_then(|tags| serde_json::from_str(tags).ok())
            .unwrap_or_default();
        entry.use_count = uses;
        entry.is_external = external;
        if let Some(image) = image {
            entry.content = self.decrypt_owned(image);
        }
        Ok(())
    }

    fn delete_batch_with_conn(
        &self,
        conn: &Connection,
        ids: &[i64],
        data_dir: Option<&std::path::Path>,
        reason: BatchDeletion,
    ) -> Result<(), String> {
        if ids.is_empty() { return Ok(()); }
        let local_retention = matches!(reason, BatchDeletion::LocalRetention);
        if local_retention && !conn.is_autocommit() {
            return Err("Local retention requires an outermost savepoint".into());
        }
        let attachments = data_dir.map(|dir| dir.join("attachments"));
        let mut paths = HashSet::new();
        let deferred_cards = with_repository_savepoint(conn, || {
            let deferred_cards = local_retention
                && crate::thumbnail_cache::set_retention_card_deferral(conn, true)
                    .map_err(|err| err.to_string())?;
            for &id in ids {
                if let Some(root) = &attachments {
                    paths.extend(self.attachment_cleanup_paths(conn, id, root)?);
                }
                match reason {
                    BatchDeletion::Explicit => self.delete_with_conn(conn, id, None)?,
                    // Local limits do not grant authority to delete another device's copy.
                    BatchDeletion::LocalRetention => self.delete_metadata_with_conn(conn, id)?,
                }
            }
            if deferred_cards {
                crate::thumbnail_cache::set_retention_card_deferral(conn, false)
                    .map_err(|err| err.to_string())?;
            }
            Ok(deferred_cards)
        })?;
        if let Some(root) = &attachments {
            self.cleanup_unreferenced_attachment_paths_with_conn(conn, paths, root);
        }
        if deferred_cards {
            crate::thumbnail_cache::purge_evicted_cards(conn, ids);
        }
        Ok(())
    }

    pub fn delete_with_conn(
        &self,
        conn: &Connection,
        id: i64,
        data_dir: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let entry = conn
            .query_row(
                &format!("SELECT content, content_type, content_hash, content_hash_version,
                        {} FROM clipboard_history ch WHERE id = ?1",
                         crate::database::public_history_payload_sql()),
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let cleanup_paths = match data_dir {
            Some(dir) => self.attachment_cleanup_paths(conn, id, &dir.join("attachments"))?,
            None => Vec::new(),
        };
        let may_cleanup_after_savepoint = conn.is_autocommit();

        let readable_content = self.try_decrypt_text(&entry.0);
        let (tombstone_hash, tombstone_hash_version) = if uses_text_content_hash(&entry.1) {
            if let Some(content_plain) = readable_content.as_deref() {
                (calc_text_hash(content_plain) as i64, 2)
            } else {
                (entry.2, entry.3)
            }
        } else {
            (entry.2, entry.3)
        };

        with_repository_savepoint(conn, || {
            // Tombstone, history, and normalized tags are one database unit. If
            // legacy ciphertext cannot be decrypted, retain its stored hash
            // semantics rather than manufacturing a v2 hash from ciphertext bytes.
            if entry.4 {
                self.upsert_tombstone_with_conn(conn, &entry.1, tombstone_hash, tombstone_hash_version, now_ms())?;
            }
            self.delete_metadata_with_conn(conn, id)
        })?;

        // Releasing the outermost savepoint commits the database operation. When
        // called inside an owner transaction (the global-tag path), that owner must
        // keep cleanup deferred until its own commit and therefore passes no data dir.
        if may_cleanup_after_savepoint {
            if let Some(dir) = data_dir {
                self.cleanup_unreferenced_attachment_paths_with_conn(
                    conn,
                    cleanup_paths,
                    &dir.join("attachments"),
                );
            }
        }
        Ok(())
    }

    pub fn delete_metadata_with_conn(&self, conn: &Connection, id: i64) -> Result<(), String> {
        if conn.is_autocommit() {
            return Err(
                "metadata deletion requires an active owner transaction or savepoint".to_string(),
            );
        }
        conn.execute("DELETE FROM clipboard_history WHERE id = ?", params![id])
            .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM entry_tags WHERE entry_id = ?", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn find_by_content_with_conn(
        &self,
        conn: &Connection,
        content: &str,
        content_type: Option<&str>,
    ) -> Result<Option<i64>, String> {
        if content_type == Some("image") {
            if let Some(hash) = calc_image_hash(content) {
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT id FROM clipboard_history \
                     WHERE (content_type = 'image' AND content_hash = ?) OR content = ?",
                    )
                    .map_err(|e| e.to_string())?;
                let mut rows = stmt
                    .query(params![hash, content])
                    .map_err(|e| e.to_string())?;
                if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                    return Ok(Some(row.get(0).map_err(|e| e.to_string())?));
                }
                return Ok(None);
            }
        }

        let hash = calc_text_hash(content) as i64;

        if let Some(ct) = content_type {
            let mut stmt = conn.prepare_cached(
                "SELECT id FROM clipboard_history \
                 WHERE (content_type = ? AND content_hash = ?) OR (content_type = ? AND content = ?)",
            ).map_err(|e| e.to_string())?;
            let mut rows = stmt
                .query(params![ct, hash, ct, content])
                .map_err(|e| e.to_string())?;
            if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                Ok(Some(row.get(0).map_err(|e| e.to_string())?))
            } else {
                Ok(None)
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id FROM clipboard_history \
                 WHERE ((content_type IN ('text', 'rich_text', 'code', 'url')) AND content_hash = ?) OR content = ?",
            ).map_err(|e| e.to_string())?;
            let mut rows = stmt
                .query(params![hash, content])
                .map_err(|e| e.to_string())?;
            if let Some(row) = rows.next().map_err(|e| e.to_string())? {
                Ok(Some(row.get(0).map_err(|e| e.to_string())?))
            } else {
                Ok(None)
            }
        }
    }

    pub fn enforce_limit_with_conn(
        &self,
        conn: &Connection,
        data_dir: Option<&std::path::Path>,
    ) -> Result<Vec<i64>, String> {
        // Check if storage limit is enabled
        if let Ok(Some(limit_enabled_str)) =
            SqliteSettingsRepository::get_raw(conn, "app.persistent_limit_enabled")
        {
            if limit_enabled_str == "false" {
                return Ok(Vec::new());
            }
        }

        // Get the storage limit
        if let Ok(Some(limit_str)) = SqliteSettingsRepository::get_raw(conn, "app.persistent_limit")
        {
            if let Ok(limit) = limit_str.parse::<i32>() {
                // Count non-pinned entries
                let indexed_count = super::search_index::prunable_count(conn);
                let count: i32 = match indexed_count {
                    Some(count) => count,
                    None => conn.prepare_cached(&format!(
                        "SELECT COUNT(*) FROM clipboard_history INDEXED BY idx_clipboard_history_prunable
                         WHERE {PRUNABLE_HISTORY}"
                    )).or_else(|_| conn.prepare_cached(&format!(
                        "SELECT COUNT(*) FROM clipboard_history WHERE {PRUNABLE_HISTORY}"
                    ))).and_then(|mut stmt| stmt.query_row([], |row| row.get(0)))
                        .map_err(|e| e.to_string())?,
                };

                if count > limit {
                    // The index count is a cheap upper bound. Recount the whole
                    // eligible set only if that upper bound exceeds the limit.
                    let eligible: i32 = conn.prepare_cached(&format!(
                        "SELECT COUNT(*) FROM clipboard_history ch
                         WHERE ({PRUNABLE_HISTORY}) AND ({CLEARABLE_HISTORY_SQL})"
                    )).and_then(|mut stmt| stmt.query_row([], |row| row.get(0)))
                        .map_err(|err| err.to_string())?;
                    let to_delete = eligible.saturating_sub(limit.max(0));
                    if to_delete <= 0 { return Ok(Vec::new()); }
                    let deleted_ids: Vec<i64> = {
                        let mut stmt = conn
                            .prepare_cached(&format!(
                                "SELECT ch.id FROM clipboard_history ch WHERE ({PRUNABLE_HISTORY}) AND ({CLEARABLE_HISTORY_SQL})
                                 ORDER BY ch.timestamp ASC, ch.id ASC LIMIT ?"
                            ))
                            .map_err(|e| e.to_string())?;

                        let rows = stmt
                            .query_map([to_delete], |row| row.get(0))
                            .map_err(|e| e.to_string())?;
                        rows.collect::<Result<_, _>>().map_err(|err| err.to_string())?
                    };
                    self.delete_batch_with_conn(conn, &deleted_ids, data_dir, BatchDeletion::LocalRetention)?;
                    return Ok(deleted_ids);
                }
            }
        }

        Ok(Vec::new())
    }
    pub fn toggle_pin_with_conn(
        &self,
        conn: &Connection,
        id: i64,
        is_pinned: bool,
    ) -> Result<(), String> {
        if conn.is_autocommit() {
            return with_repository_savepoint(conn, || self.toggle_pin_with_conn(conn, id, is_pinned));
        }
        let updated_at = next_row_revision(conn, id, 0)?;
        let changed = if is_pinned {
            // Set pinned_order to max + 1 so it appears at top
            conn.execute(
                "UPDATE clipboard_history 
                 SET is_pinned = 1, 
                     pinned_order = (SELECT COALESCE(MAX(pinned_order), 0) + 1 FROM clipboard_history WHERE is_pinned = 1),
                     sync_updated_at = ?2,
                     sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                 WHERE id = ?1",
                params![id, updated_at],
            ).map_err(|e| e.to_string())?
        } else {
            conn.execute(
                "UPDATE clipboard_history
                 SET is_pinned = 0,
                     pinned_order = 0,
                     sync_updated_at = ?2,
                     sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                 WHERE id = ?1",
                params![id, updated_at],
            )
            .map_err(|e| e.to_string())?
        };
        if changed != 1 { return Err("条目已更改或移除，请刷新后重试置顶。".into()); }
        Ok(())
    }

    pub fn update_pinned_order_with_conn(
        &self,
        conn: &Connection,
        orders: Vec<(i64, i64)>,
    ) -> Result<(), String> {
        if conn.is_autocommit() {
            return with_repository_savepoint(conn, || self.update_pinned_order_with_conn(conn, orders));
        }
        for (id, order) in orders {
            let updated_at = next_row_revision(conn, id, 0)?;
            conn.execute(
                "UPDATE clipboard_history
                 SET pinned_order = ?1,
                     sync_updated_at = ?3,
                     sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                 WHERE id = ?2",
                params![order, id, updated_at],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn get_entry_by_id_with_conn(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<Option<ClipboardEntry>, String> {
        let mut stmt = conn.prepare(
            "SELECT id, content_type, content, html_content, source_app, timestamp, preview, is_pinned, tags, use_count, is_external, pinned_order, source_app_path 
             FROM clipboard_history 
             WHERE id = ? 
             LIMIT 1",
        ).map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![id]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let tags_str: String = row.get(8).unwrap_or_else(|_| "[]".to_string());
            let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();

            let content_raw: String = row.get(2).map_err(|e| e.to_string())?;
            let html_raw: Option<String> = row.get(3).map_err(|e| e.to_string()).unwrap_or(None);
            let preview_raw: String = row.get(6).map_err(|e| e.to_string())?;
            let content = self.maybe_decrypt_text(&content_raw);
            let preview = self.maybe_decrypt_text(&preview_raw);
            let html_content = html_raw.map(|v| self.maybe_decrypt_text(&v));

            Ok(Some(ClipboardEntry {
                id: row.get(0).map_err(|e| e.to_string())?,
                content_type: row.get(1).map_err(|e| e.to_string())?,
                content,
                html_content,
                source_app: row.get(4).map_err(|e| e.to_string())?,
                timestamp: row.get(5).map_err(|e| e.to_string())?,
                preview,
                is_pinned: row.get::<_, i32>(7).map_err(|e| e.to_string())? == 1,
                tags,
                use_count: row.get(9).unwrap_or(0),
                is_external: row.get::<_, i32>(10).unwrap_or(0) == 1,
                pinned_order: row.get(11).unwrap_or(0),
                source_app_path: row.get(12).unwrap_or(None),
                file_preview_exists: true,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn update_entry_content_with_conn(
        &self,
        conn: &Connection,
        id: i64,
        content: &str,
        preview: &str,
    ) -> Result<(), String> {
        if conn.is_autocommit() {
            return with_repository_savepoint(conn, || self.update_entry_content_with_conn(conn, id, content, preview));
        }
        let (old_content_raw, content_type, has_html) = conn
            .query_row(
                "SELECT content, content_type, (html_content IS NOT NULL) FROM clipboard_history WHERE id = ?",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let old_content = self.maybe_decrypt_text(&old_content_raw);
        // Procceed if content changed, OR if content is same but we need to transition away from rich text/clear HTML
        if old_content == content && content_type != "rich_text" && !has_html {
            return Ok(());
        }

        let should_encrypt: bool = conn.query_row(
            &format!("SELECT NOT {} FROM clipboard_history ch WHERE ch.id = ?1",
                     crate::database::public_history_payload_sql()),
            [id], |row| row.get(0),
        ).map_err(|err| err.to_string())?;
        let sync_updated_at = next_row_revision(conn, id, 0)?;

        if is_text_type(&content_type) {
            let hash = calc_text_hash(content) as i64;
            let new_type = if content_type == "rich_text" {
                "text"
            } else {
                &content_type
            };
            if should_encrypt {
                let encrypted_content = self.maybe_encrypt_text(content)?;
                let encrypted_preview = self.maybe_encrypt_text(preview)?;
                conn.execute(
                    "UPDATE clipboard_history
                     SET content = ?1,
                         preview = ?2,
                         content_hash = ?3,
                         content_hash_version = 2,
                         html_content = NULL,
                         content_type = ?4,
                         sync_updated_at = ?5,
                         sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                     WHERE id = ?6",
                    params![encrypted_content, encrypted_preview, hash, new_type, sync_updated_at, id],
                ).map_err(|e| e.to_string())?;
            } else {
                conn.execute(
                    "UPDATE clipboard_history
                     SET content = ?1,
                         preview = ?2,
                         content_hash = ?3,
                         content_hash_version = 2,
                         html_content = NULL,
                         content_type = ?4,
                         sync_updated_at = ?5,
                         sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                     WHERE id = ?6",
                    params![content, preview, hash, new_type, sync_updated_at, id],
                ).map_err(|e| e.to_string())?;
                // The caller owns the same write transaction. Revive the new
                // key only. There is no per-row delete in the peer protocol.
                self.clear_tombstone_with_conn(conn, new_type, content, hash)?;
            }
            return Ok(());
        }
        if should_encrypt {
            let encrypted_content = self.maybe_encrypt_text(content)?;
            let encrypted_preview = self.maybe_encrypt_text(preview)?;
            conn.execute(
                "UPDATE clipboard_history
                 SET content = ?1,
                     preview = ?2,
                     html_content = NULL,
                     sync_updated_at = ?3,
                     sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                 WHERE id = ?4",
                params![encrypted_content, encrypted_preview, sync_updated_at, id],
            ).map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "UPDATE clipboard_history
                 SET content = ?1,
                     preview = ?2,
                     html_content = NULL,
                     sync_updated_at = ?3,
                     sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
                 WHERE id = ?4",
                params![content, preview, sync_updated_at, id],
            ).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn get_entry_content_full_with_conn(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<Option<(String, String)>, String> {
        let mut stmt = conn
            .prepare("SELECT content, content_type FROM clipboard_history WHERE id = ?")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![id]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let content: String = row.get(0).map_err(|e| e.to_string())?;
            let content_type: String = row.get(1).map_err(|e| e.to_string())?;
            Ok(Some((self.maybe_decrypt_text(&content), content_type)))
        } else {
            Ok(None)
        }
    }

    pub fn get_entry_content_with_html_with_conn(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<Option<(String, String, Option<String>)>, String> {
        self.get_stored_content(conn, id).map(|entry| {
            entry.map(|entry| (entry.content, entry.content_type, entry.html))
        })
    }

    pub(crate) fn get_stored_content(
        &self, conn: &Connection, id: i64,
    ) -> Result<Option<StoredClipboardContent>, String> {
        let mut stmt = conn
            .prepare(
                "SELECT content, content_type, html_content, source_app, is_external FROM clipboard_history WHERE id = ?",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![id]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let content: String = row.get(0).map_err(|e| e.to_string())?;
            let content_type: String = row.get(1).map_err(|e| e.to_string())?;
            let html_raw: Option<String> = row.get(2).map_err(|e| e.to_string())?;
            let decode = |raw: &str| self.try_decrypt_text(raw)
                .ok_or_else(|| "无法读取受保护的条目，请保留记录并重试。".to_string());
            let html_content = html_raw.as_deref().map(decode).transpose()?;
            Ok(Some(StoredClipboardContent {
                content: decode(&content)?,
                content_type,
                html: html_content,
                source_app: row.get(3).map_err(|e| e.to_string())?,
                is_external: row.get(4).map_err(|e| e.to_string())?,
            }))
        } else {
            Ok(None)
        }
    }
}

impl ClipboardRepository for SqliteClipboardRepository {
    fn save(
        &self,
        entry: &ClipboardEntry,
        data_dir: Option<&std::path::Path>,
    ) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.save_with_conn(&conn, entry, data_dir)
    }

    fn get_history_page(
        &self,
        limit: i32,
        offset: i32,
        content_type: Option<&str>,
        inclusive_anchor: Option<(i32, i64, i64, i64)>,
    ) -> Result<Vec<ClipboardEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let map_row = |row: &rusqlite::Row| -> rusqlite::Result<_> {
            let tags_str: String = row.get(8).unwrap_or_else(|_| "[]".to_string());
            let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
            let content_type: String = row.get(1)?;
            let content_raw: String = row.get(2)?;
            let html_raw: Option<String> = row.get(3).ok();
            let preview_raw: String = row.get(6)?;
            let content = self.decrypt_owned(content_raw);
            let preview = self.decrypt_owned(preview_raw);
            let html_content = html_raw.map(|html| self.decrypt_owned(html));

            Ok(ClipboardEntry {
                    id: row.get(0)?,
                    content_type,
                    content,
                    html_content,
                    source_app: row.get(4)?,
                    timestamp: row.get(5)?,
                    preview,
                    is_pinned: row.get::<_, i32>(7)? == 1,
                    tags,
                    use_count: row.get(9).unwrap_or(0),
                    is_external: row.get::<_, i32>(10)? == 1,
                    pinned_order: row.get(11).unwrap_or(0),
                    source_app_path: row.get(12).unwrap_or(None),
                    // Avoid synchronous filesystem existence checks in history query.
                    // Missing files are still handled by frontend image/file preview error fallback.
                    file_preview_exists: true,
            })
        };

        let mut mapped_rows = Vec::new();
        if let Some((pinned, order, timestamp, id)) = inclusive_anchor {
            let columns = "id, content_type, content, html_content, source_app, timestamp, preview,
                is_pinned, tags, use_count, is_external, pinned_order, source_app_path";
            let sql = format!(
                "SELECT {columns} FROM clipboard_history
                 WHERE (is_pinned, pinned_order, timestamp, id) <= (?1, ?2, ?3, ?4) {}
                 ORDER BY is_pinned DESC, pinned_order DESC, timestamp DESC, id DESC LIMIT ?5",
                if content_type.is_some() { "AND content_type = ?6" } else { "" }
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
            let mut rows = if let Some(ct) = content_type {
                stmt.query(params![pinned, order, timestamp, id, limit, ct])
            } else {
                stmt.query(params![pinned, order, timestamp, id, limit])
            }.map_err(|e| e.to_string())?;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                mapped_rows.push(map_row(row).map_err(|e| e.to_string())?);
            }
        } else if let Some(ct) = content_type {
            let mut stmt = conn.prepare_cached(
                "SELECT id, content_type, content, html_content, source_app, timestamp, preview, is_pinned, tags, use_count, is_external, pinned_order, source_app_path 
                 FROM clipboard_history 
                 WHERE content_type = ? 
                 ORDER BY is_pinned DESC, pinned_order DESC, timestamp DESC, id DESC 
                 LIMIT ? OFFSET ?",
            ).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![ct, limit, offset], map_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                mapped_rows.push(row.map_err(|e| e.to_string())?);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT id, content_type, content, html_content, source_app, timestamp, preview, is_pinned, tags, use_count, is_external, pinned_order, source_app_path 
                 FROM clipboard_history 
                 ORDER BY is_pinned DESC, pinned_order DESC, timestamp DESC, id DESC 
                 LIMIT ? OFFSET ?",
            ).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([limit, offset], map_row)
                .map_err(|e| e.to_string())?;
            for row in rows {
                mapped_rows.push(row.map_err(|e| e.to_string())?);
            }
        }

        Ok(mapped_rows)
    }

    fn search(&self, query: &str, limit: i32, tag_only: bool) -> Result<Vec<ClipboardEntry>, String> {
        self.search_with_status(query, limit, tag_only).map(|(entries, _)| entries)
    }

    fn delete(&self, id: i64, data_dir: Option<&std::path::Path>) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.delete_with_conn(&conn, id, data_dir)
    }

    fn clear(&self, data_dir: Option<&std::path::Path>) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;

        let ids = {
            let mut stmt = conn.prepare(&format!(
                "SELECT ch.id FROM clipboard_history ch WHERE {CLEARABLE_HISTORY_SQL}"
            )).map_err(|err| err.to_string())?;
            let rows = stmt.query_map([], |row| row.get::<_, i64>(0)).map_err(|err| err.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|err| err.to_string())?
        };

        // Delete one-by-one so tombstones are recorded for cloud deletion sync.
        self.delete_batch_with_conn(&conn, &ids, data_dir, BatchDeletion::Explicit)?;

        // VACUUM to reclaim space
        let _ = conn.execute_batch("VACUUM;");
        Ok(())
    }

    fn get_count(&self) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT COUNT(*) FROM clipboard_history")
            .map_err(|e| e.to_string())?;
        let count: i64 = stmt
            .query_row([], |row| row.get(0))
            .map_err(|e| e.to_string())?;
        Ok(count)
    }

    fn increment_use_count(&self, id: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE clipboard_history SET use_count = use_count + 1 WHERE id = ?",
            params![id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn touch_entry(&self, id: i64, timestamp: i64) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let revision = next_row_revision(&tx, id, timestamp)?;
        tx.execute(
            "UPDATE clipboard_history
             SET timestamp = ?1,
                 sync_updated_at = ?3,
                 sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
             WHERE id = ?2",
            params![timestamp, id, revision],
        ).map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }

    fn toggle_pin(&self, id: i64, is_pinned: bool) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.toggle_pin_with_conn(&conn, id, is_pinned)
    }

    fn update_pinned_order(&self, orders: Vec<(i64, i64)>) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        self.update_pinned_order_with_conn(&tx, orders)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    fn get_entry_by_id(&self, id: i64) -> Result<Option<ClipboardEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.get_entry_by_id_with_conn(&conn, id)
    }

    fn get_entry_by_content(
        &self,
        content: &str,
        content_type: Option<&str>,
    ) -> Result<Option<i64>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.find_by_content_with_conn(&conn, content, content_type)
    }

    fn update_entry_content(&self, id: i64, content: &str, preview: &str) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        self.update_entry_content_with_conn(&tx, id, content, preview)?;
        tx.commit().map_err(|e| e.to_string())
    }

    fn get_entry_content(&self, id: i64) -> Result<Option<String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT content FROM clipboard_history WHERE id = ?")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query(params![id]).map_err(|e| e.to_string())?;
        if let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let content: String = row.get(0).map_err(|e| e.to_string())?;
            Ok(Some(self.maybe_decrypt_text(&content)))
        } else {
            Ok(None)
        }
    }

    fn get_entry_content_full(&self, id: i64) -> Result<Option<(String, String)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.get_entry_content_full_with_conn(&conn, id)
    }

    fn get_entry_content_with_html(
        &self,
        id: i64,
    ) -> Result<Option<(String, String, Option<String>)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        self.get_entry_content_with_html_with_conn(&conn, id)
    }
}

#[cfg(test)]
mod tests {
    use super::{ClipboardRepository, SqliteClipboardRepository};
    use crate::domain::models::ClipboardEntry;
    use crate::infrastructure::repository::migrations::run_migrations;
    use rusqlite::{params, Connection};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn search_matches_current_ocr_and_qr_index() {
        let conn = Connection::open_in_memory().expect("open repository test db");
        run_migrations(&conn).expect("run migrations");
        conn.execute(
            "INSERT INTO clipboard_history
                (id, content_type, content, source_app, timestamp, preview, content_hash)
             VALUES (1, 'image', '/tmp/image.png', 'test', 100, 'image', 42)",
            [],
        )
        .expect("insert image entry");
        conn.execute(
            "INSERT INTO clipboard_image_analysis
                (entry_id, content_hash, ocr_text, qr_codes, analyzed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                1,
                42,
                "invoice number 8675",
                "[\"https://tiez.app/qr\"]",
                100
            ],
        )
        .expect("insert image analysis");

        let repo = SqliteClipboardRepository::new(Arc::new(Mutex::new(conn)));
        assert_eq!(repo.search("8675", 10, false).expect("search OCR").len(), 1);
        assert_eq!(
            repo.search("tiez.app", 10, false).expect("search QR").len(),
            1
        );

        {
            let conn = repo.conn.lock().expect("lock repository db");
            conn.execute(
                "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'invoice')",
                [],
            )
            .expect("insert first matching tag");
            conn.execute(
                "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'invoice-archive')",
                [],
            )
            .expect("insert second matching tag");
        }
        assert_eq!(
            repo.search("invoice", 10, true)
                .expect("search multiple matching tags")
                .len(),
            1,
            "one entry must not be duplicated by multiple matching tags"
        );

        let conn = repo.conn.lock().expect("lock repository db");
        conn.execute(
            "UPDATE clipboard_history SET content_hash = 99 WHERE id = 1",
            [],
        )
        .expect("change image hash");
        drop(conn);
        assert!(repo
            .search("8675", 10, false)
            .expect("search stale OCR")
            .is_empty());
    }

    fn setup_repository_db() -> Arc<Mutex<Connection>> {
        let conn = Connection::open_in_memory().expect("open clipboard repository test db");
        run_migrations(&conn).expect("migrate clipboard repository test db");
        Arc::new(Mutex::new(conn))
    }

    fn test_entry(tags: &[&str]) -> ClipboardEntry {
        ClipboardEntry {
            id: 0,
            content_type: "text".to_string(),
            content: "savepoint payload".to_string(),
            html_content: None,
            source_app: "Test".to_string(),
            source_app_path: None,
            timestamp: 100,
            preview: "savepoint payload".to_string(),
            is_pinned: false,
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            use_count: 0,
            is_external: false,
            pinned_order: 0,
            file_preview_exists: true,
        }
    }

    fn make_temp_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tiez-clipboard-repo-{name}-{unique}"));
        fs::create_dir_all(&dir).expect("create clipboard repository temp dir");
        dir
    }

    #[test]
    fn save_rolls_back_cleared_tombstone_and_history_when_tag_insert_fails() {
        let conn = setup_repository_db();
        let entry = test_entry(&["blocked"]);
        let hash = crate::database::calc_text_hash(&entry.content) as i64;
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            guard
                .execute(
                    "INSERT INTO cloud_sync_tombstones
                        (content_type, content_hash, hash_version, deleted_at)
                     VALUES ('text', ?1, 2, 50)",
                    [hash],
                )
                .expect("insert matching tombstone");
            guard
                .execute_batch(
                    "CREATE TRIGGER reject_entry_tag_insert
                     BEFORE INSERT ON entry_tags
                     BEGIN SELECT RAISE(ABORT, 'entry tag unavailable'); END;",
                )
                .expect("install entry-tag failure trigger");
        }

        let error = SqliteClipboardRepository::new(conn.clone())
            .save(&entry, None)
            .expect_err("tag persistence must fail the save");
        assert!(error.contains("entry tag unavailable"));

        let guard = conn.lock().expect("lock failed-save result db");
        let history_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
                row.get(0)
            })
            .expect("count rolled-back history");
        let tombstone_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM cloud_sync_tombstones
                 WHERE content_type = 'text' AND content_hash = ?1 AND hash_version = 2",
                [hash],
                |row| row.get(0),
            )
            .expect("count restored tombstone");
        let tag_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM entry_tags", [], |row| row.get(0))
            .expect("count rolled-back tags");
        assert_eq!(history_count, 0);
        assert_eq!(tombstone_count, 1);
        assert_eq!(tag_count, 0);
    }

    #[test]
    fn save_propagates_tombstone_clear_failure_without_writing_history() {
        let conn = setup_repository_db();
        let entry = test_entry(&[]);
        let hash = crate::database::calc_text_hash(&entry.content) as i64;
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            guard
                .execute(
                    "INSERT INTO cloud_sync_tombstones
                        (content_type, content_hash, hash_version, deleted_at)
                     VALUES ('text', ?1, 2, 50)",
                    [hash],
                )
                .expect("insert matching tombstone");
            guard
                .execute_batch(
                    "CREATE TRIGGER reject_tombstone_clear
                     BEFORE DELETE ON cloud_sync_tombstones
                     BEGIN SELECT RAISE(ABORT, 'tombstone unavailable'); END;",
                )
                .expect("install tombstone failure trigger");
        }

        let error = SqliteClipboardRepository::new(conn.clone())
            .save(&entry, None)
            .expect_err("tombstone failure must fail the save");
        assert!(error.contains("tombstone unavailable"));

        let guard = conn.lock().expect("lock failed-save result db");
        let history_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
                row.get(0)
            })
            .expect("count absent history");
        let tombstone_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count retained tombstone");
        assert_eq!(history_count, 0);
        assert_eq!(tombstone_count, 1);
    }

    #[test]
    fn successful_save_clears_matching_tombstone_and_persists_clean_tags() {
        let conn = setup_repository_db();
        let entry = test_entry(&[" work ", "work", ""]);
        let hash = crate::database::calc_text_hash(&entry.content) as i64;
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            guard
                .execute(
                    "INSERT INTO cloud_sync_tombstones
                        (content_type, content_hash, hash_version, deleted_at)
                     VALUES ('text', ?1, 2, 50)",
                    [hash],
                )
                .expect("insert matching tombstone");
        }

        let id = SqliteClipboardRepository::new(conn.clone())
            .save(&entry, None)
            .expect("save entry atomically");

        let guard = conn.lock().expect("lock successful-save result db");
        let tags_json: String = guard
            .query_row(
                "SELECT tags FROM clipboard_history WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .expect("read saved tag JSON");
        let normalized_tags: Vec<String> = guard
            .prepare("SELECT tag FROM entry_tags WHERE entry_id = ?1 ORDER BY tag")
            .expect("prepare normalized tag query")
            .query_map([id], |row| row.get(0))
            .expect("query normalized tags")
            .collect::<Result<_, _>>()
            .expect("read normalized tags");
        let tombstone_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count cleared tombstones");
        assert_eq!(tags_json, "[\"work\"]");
        assert_eq!(normalized_tags, vec!["work"]);
        assert_eq!(tombstone_count, 0);
    }

    #[test]
    fn update_existing_entry_preserves_tags_when_incoming_tags_empty() {
        let conn = setup_repository_db();
        let repo = SqliteClipboardRepository::new(conn.clone());
        let mut entry = test_entry(&["work"]);
        let id = repo.save(&entry, None).expect("insert tagged entry");

        entry.id = id;
        entry.tags.clear();
        entry.timestamp = 200;
        repo.save_with_conn(
            &conn.lock().expect("lock clipboard repository test db"),
            &entry,
            None,
        )
        .expect("update existing entry without tags");

        let guard = conn.lock().expect("lock clipboard repository test db");
        let tags_json: String = guard
            .query_row(
                "SELECT tags FROM clipboard_history WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .expect("read preserved tags");
        let normalized_tags: Vec<String> = guard
            .prepare("SELECT tag FROM entry_tags WHERE entry_id = ?1 ORDER BY tag")
            .expect("prepare normalized tag query")
            .query_map([id], |row| row.get(0))
            .expect("query normalized tags")
            .collect::<Result<_, _>>()
            .expect("read normalized tags");
        assert_eq!(tags_json, "[\"work\"]");
        assert_eq!(normalized_tags, vec!["work"]);
    }

    #[test]
    fn save_savepoint_nests_without_committing_owner_transaction() {
        let conn = setup_repository_db();
        let entry = test_entry(&["nested"]);
        let hash = crate::database::calc_text_hash(&entry.content) as i64;
        let repo = SqliteClipboardRepository::new(conn.clone());
        let guard = conn.lock().expect("lock clipboard repository test db");
        guard
            .execute(
                "INSERT INTO cloud_sync_tombstones
                    (content_type, content_hash, hash_version, deleted_at)
                 VALUES ('text', ?1, 2, 50)",
                [hash],
            )
            .expect("insert matching tombstone");
        guard
            .execute_batch("BEGIN;")
            .expect("begin owner transaction");

        repo.save_with_conn(&guard, &entry, None)
            .expect("save inside owner transaction");
        let in_transaction_history: i64 = guard
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
                row.get(0)
            })
            .expect("count uncommitted history");
        let in_transaction_tombstones: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count uncommitted tombstones");
        assert_eq!(in_transaction_history, 1);
        assert_eq!(in_transaction_tombstones, 0);

        guard
            .execute_batch("ROLLBACK;")
            .expect("roll back owner transaction");
        let final_history: i64 = guard
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
                row.get(0)
            })
            .expect("count rolled-back history");
        let final_tombstones: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count restored tombstones");
        assert_eq!(final_history, 0);
        assert_eq!(final_tombstones, 1);
    }

    #[test]
    fn stale_positive_id_save_restores_tombstone_and_preserves_tags() {
        let conn = setup_repository_db();
        let mut entry = test_entry(&["new"]);
        entry.id = 999;
        let hash = crate::database::calc_text_hash(&entry.content) as i64;
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            guard
                .execute(
                    "INSERT INTO cloud_sync_tombstones
                        (content_type, content_hash, hash_version, deleted_at)
                     VALUES ('text', ?1, 2, 50)",
                    [hash],
                )
                .expect("insert matching tombstone");
            guard
                .execute(
                    "INSERT INTO entry_tags (entry_id, tag) VALUES (999, 'old')",
                    [],
                )
                .expect("insert pre-existing normalized tag");
        }

        let error = SqliteClipboardRepository::new(conn.clone())
            .save(&entry, None)
            .expect_err("a stale positive id must fail");
        assert!(error.contains("was not found for update"));

        let guard = conn.lock().expect("lock stale-save result db");
        let tombstone_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM cloud_sync_tombstones
                 WHERE content_type = 'text' AND content_hash = ?1 AND hash_version = 2",
                [hash],
                |row| row.get(0),
            )
            .expect("count restored tombstone");
        let tags: Vec<String> = guard
            .prepare("SELECT tag FROM entry_tags WHERE entry_id = 999 ORDER BY tag")
            .expect("prepare retained tag query")
            .query_map([], |row| row.get(0))
            .expect("query retained tags")
            .collect::<Result<_, _>>()
            .expect("read retained tags");
        assert_eq!(tombstone_count, 1);
        assert_eq!(tags, vec!["old"]);
    }

    #[test]
    fn deleting_one_of_two_entries_preserves_shared_image_attachment() {
        let conn = setup_repository_db();
        let root = make_temp_dir("shared-image");
        let attachments = root.join("attachments");
        fs::create_dir_all(&attachments).expect("create attachments dir");
        let attachment = attachments.join("shared.png");
        fs::write(&attachment, b"shared image").expect("write shared attachment");
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            for id in [1, 2] {
                guard
                    .execute(
                        "INSERT INTO clipboard_history
                            (id, content_type, content, source_app, timestamp, preview,
                             content_hash, content_hash_version, tags, is_external,
                             sync_updated_at, sync_updated_by)
                         VALUES (?1, 'image', ?2, 'Test', 100, '[Image Content]',
                                 42, 2, '[]', 1, 100, 'local')",
                        params![id, attachment.to_string_lossy().as_ref()],
                    )
                    .expect("insert shared image entry");
            }
        }
        let repo = SqliteClipboardRepository::new(conn.clone());

        repo.delete(1, Some(&root))
            .expect("delete first image entry");
        assert!(
            attachment.exists(),
            "the surviving row still references the image"
        );

        repo.delete(2, Some(&root))
            .expect("delete second image entry");
        assert!(
            !attachment.exists(),
            "the final deletion may remove the image"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn deleting_one_of_two_entries_preserves_shared_rich_fallback() {
        let conn = setup_repository_db();
        let root = make_temp_dir("shared-rich-fallback");
        let attachments = root.join("attachments");
        fs::create_dir_all(&attachments).expect("create attachments dir");
        let fallback = attachments.join("shared-fallback.png");
        fs::write(&fallback, b"shared fallback").expect("write rich fallback");
        let html = format!(
            "<p>shared</p><!--TIEZ_RICH_IMAGE:file://{}-->",
            fallback.to_string_lossy()
        );
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            for (id, content, hash) in [(1, "first", 41), (2, "second", 42)] {
                guard
                    .execute(
                        "INSERT INTO clipboard_history
                            (id, content_type, content, html_content, source_app, timestamp,
                             preview, content_hash, content_hash_version, tags, is_external,
                             sync_updated_at, sync_updated_by)
                         VALUES (?1, 'rich_text', ?2, ?3, 'Test', 100, ?2,
                                 ?4, 2, '[]', 0, 100, 'local')",
                        params![id, content, html, hash],
                    )
                    .expect("insert shared rich-text entry");
            }
        }
        let repo = SqliteClipboardRepository::new(conn.clone());

        repo.delete(1, Some(&root))
            .expect("delete first rich-text entry");
        assert!(
            fallback.exists(),
            "the surviving row still references the fallback"
        );

        repo.delete(2, Some(&root))
            .expect("delete second rich-text entry");
        assert!(
            !fallback.exists(),
            "the final deletion may remove the fallback"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn failed_local_delete_keeps_database_rows_and_attachment() {
        let conn = setup_repository_db();
        let root = make_temp_dir("failed-delete");
        let attachments = root.join("attachments");
        fs::create_dir_all(&attachments).expect("create attachments dir");
        let attachment = attachments.join("keep.txt");
        fs::write(&attachment, b"keep me").expect("write retained attachment");
        {
            let guard = conn.lock().expect("lock clipboard repository test db");
            guard
                .execute(
                    "INSERT INTO clipboard_history
                        (id, content_type, content, source_app, timestamp, preview,
                         content_hash, content_hash_version, tags, is_external,
                         sync_updated_at, sync_updated_by)
                     VALUES (1, 'file', ?1, 'Test', 100, 'keep.txt', 42, 2,
                             '[\"blocked\"]', 1, 100, 'local')",
                    [attachment.to_string_lossy().as_ref()],
                )
                .expect("insert external clipboard entry");
            guard
                .execute(
                    "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'blocked')",
                    [],
                )
                .expect("insert normalized tag");
            guard
                .execute_batch(
                    "CREATE TRIGGER reject_entry_tag_delete
                     BEFORE DELETE ON entry_tags
                     BEGIN SELECT RAISE(ABORT, 'entry tag delete unavailable'); END;",
                )
                .expect("install delete failure trigger");
        }

        let error = SqliteClipboardRepository::new(conn.clone())
            .delete(1, Some(&root))
            .expect_err("tag deletion must fail the local deletion");
        assert!(error.contains("entry tag delete unavailable"));
        assert!(attachment.exists());

        let guard = conn.lock().expect("lock failed-delete result db");
        let history_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM clipboard_history WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("count retained history");
        let tag_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM entry_tags WHERE entry_id = 1",
                [],
                |row| row.get(0),
            )
            .expect("count retained tag");
        let tombstone_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count rolled-back tombstone");
        assert_eq!(history_count, 1);
        assert_eq!(tag_count, 1);
        assert_eq!(tombstone_count, 0);
        drop(guard);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn deleting_undecryptable_legacy_row_preserves_hash_and_version() {
        let conn = Connection::open_in_memory().expect("open clipboard test db");
        conn.execute_batch(
            "CREATE TABLE clipboard_history (
                id INTEGER PRIMARY KEY,
                content TEXT NOT NULL,
                html_content TEXT,
                is_external INTEGER NOT NULL DEFAULT 0,
                content_type TEXT NOT NULL,
                content_hash INTEGER NOT NULL,
                content_hash_version INTEGER NOT NULL
             );
             CREATE TABLE entry_tags (entry_id INTEGER NOT NULL, tag TEXT NOT NULL);
             CREATE TABLE cloud_sync_tombstones (
                content_type TEXT NOT NULL,
                content_hash INTEGER NOT NULL,
                hash_version INTEGER NOT NULL,
                deleted_at INTEGER NOT NULL,
                PRIMARY KEY (content_type, content_hash, hash_version)
             );
             INSERT INTO clipboard_history
                (id, content, content_type, content_hash, content_hash_version)
             VALUES (1, 'dpapi:not-decryptable', 'text', 4242, 1);",
        )
        .expect("create legacy deletion fixture");
        let conn = Arc::new(Mutex::new(conn));

        SqliteClipboardRepository::new(conn.clone())
            .delete(1, None)
            .expect("delete legacy row");

        let guard = conn.lock().expect("lock result db");
        let (hash, version): (i64, i64) = guard
            .query_row(
                "SELECT content_hash, hash_version FROM cloud_sync_tombstones",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read preserved tombstone");
        assert_eq!((hash, version), (4242, 1));
    }
}
