use crate::database::{clean_tags, has_sensitive_tag, known_history_tags_sql, ENCRYPTED_PAYLOAD_SQL, ENCRYPT_PREFIX};
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::encryption;
use crate::infrastructure::repository::clipboard_repo::SqliteClipboardRepository;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub trait TagRepository {
    fn set_color(&self, name: &str, color: Option<String>) -> Result<(), String>;
    fn get_colors(&self) -> Result<HashMap<String, String>, String>;
    fn get_all_with_counts(&self) -> Result<HashMap<String, i32>, String>;
    fn create(&self, name: &str) -> Result<(), String>;
    fn rename(&self, old_name: &str, new_name: &str) -> Result<(), String>;
    fn delete_globally(&self, name: &str, data_dir: Option<&std::path::Path>)
        -> Result<(), String>;
    fn get_entries_by_tag(&self, tag: &str) -> Result<Vec<ClipboardEntry>, String>;
    fn update_entry_tags(&self, id: i64, tags: Vec<String>) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagRevision {
    pub id: i64,
    pub tags: Vec<String>,
    timestamp: i64,
    version: i64,
    author: String,
    content_hash: i64,
    encrypted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalTagRevision {
    name: String,
    saved: Option<Option<String>>,
    entries: Vec<TagRevision>,
}

pub struct SqliteTagRepository {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteTagRepository {
    pub fn new(conn: Arc<Mutex<Connection>>) -> Self {
        Self { conn }
    }

    fn maybe_decrypt_text(&self, value: &str) -> String {
        if value.starts_with(ENCRYPT_PREFIX) {
            encryption::decrypt_value(value).unwrap_or_else(|| value.to_string())
        } else {
            value.to_string()
        }
    }

    pub(crate) fn current_tags(conn: &Connection, id: i64) -> Result<TagRevision, String> {
        let (tags, timestamp, version, author, content_hash, encrypted, known):
            (Option<String>, i64, i64, String, i64, bool, bool) = conn.query_row(
                &format!("SELECT ch.tags, ch.timestamp, ch.sync_updated_at, ch.sync_updated_by,
                                 ch.content_hash, {ENCRYPTED_PAYLOAD_SQL}, COALESCE({}, 0)
                          FROM clipboard_history ch WHERE ch.id = ?1", known_history_tags_sql()),
                [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
            ).map_err(|_| "条目无法读取或已更改，请刷新后重新打开标签编辑器。".to_string())?;
        if !known { return Err("两份标签无法核对，已保留当前保护状态。".into()); }
        let tags = serde_json::from_str(tags.as_deref().unwrap_or_default()).map_err(|err| err.to_string())?;
        Ok(TagRevision { id, tags, timestamp, version, author, content_hash, encrypted })
    }

    pub fn entry_revision(&self, id: i64) -> Result<TagRevision, String> {
        let conn = self.conn.lock().map_err(|err| err.to_string())?;
        Self::current_tags(&conn, id)
    }

    fn global_revision_with_conn(conn: &Connection, name: &str) -> Result<GlobalTagRevision, String> {
        use rusqlite::OptionalExtension;
        let saved = conn.query_row("SELECT color FROM saved_tags WHERE name = ?1", [name], |row| row.get(0))
            .optional().map_err(|err| err.to_string())?;
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM clipboard_history ch WHERE ch.id IN
                (SELECT entry_id FROM entry_tags WHERE tag = ?1)
                OR EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(ch.tags) THEN ch.tags ELSE '[]' END)
                    WHERE type = 'text' AND value = ?1) ORDER BY id",
        ).map_err(|err| err.to_string())?;
        let rows = stmt.query_map([name], |row| row.get(0)).map_err(|err| err.to_string())?;
        let entries = rows.map(|row| {
            let id = row.map_err(|err| err.to_string())?;
            Self::current_tags(conn, id)
        }).collect::<Result<Vec<_>, _>>()?;
        Ok(GlobalTagRevision { name: name.to_owned(), saved, entries })
    }

    pub fn global_revision(&self, name: &str) -> Result<GlobalTagRevision, String> {
        let conn = self.conn.lock().map_err(|err| err.to_string())?;
        Self::global_revision_with_conn(&conn, name)
    }

    pub fn update_entry_tags_checked(&self, expected: &TagRevision, tags: Vec<String>) -> Result<(), String> {
        let mut conn = self.conn.lock().map_err(|err| err.to_string())?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|err| err.to_string())?;
        self.write_entry_tags(&tx, expected, tags)?;
        tx.commit().map_err(|err| err.to_string())
    }

    fn write_entry_tags(&self, tx: &Connection, expected: &TagRevision, tags: Vec<String>) -> Result<(), String> {
        let id = expected.id;
        let current = Self::current_tags(tx, id)?;
        if &current != expected {
            return Err("标签编辑期间条目或保护状态已更改，请刷新后重试。".into());
        }
        let TagRevision { tags: old_tags, version, author, encrypted, .. } = current;
        let tags = clean_tags(&tags);
        let sensitive = has_sensitive_tag(&tags);
        let repo = SqliteClipboardRepository::new(self.conn.clone());
        if sensitive || encrypted || has_sensitive_tag(&old_tags) {
            tx.execute("DELETE FROM clipboard_image_analysis WHERE entry_id = ?1", [id])
                .map_err(|err| err.to_string())?;
        }
        if sensitive {
            repo.encrypt_entry_with_conn(tx, id)?;
        } else if has_sensitive_tag(&old_tags) {
            repo.decrypt_entry_with_conn(tx, id)?;
        }

        tx.execute("DELETE FROM entry_tags WHERE entry_id = ?1", [id])
            .map_err(|err| err.to_string())?;
        let mut insert = tx.prepare_cached("INSERT INTO entry_tags (entry_id, tag) VALUES (?1, ?2)")
            .map_err(|err| err.to_string())?;
        for tag in &tags {
            insert.execute(params![id, tag]).map_err(|err| err.to_string())?;
        }
        let json = serde_json::to_string(&tags).map_err(|err| err.to_string())?;
        let next_version = now_ms().max(version.checked_add(1).ok_or("Clipboard tag version overflow")?);
        let changed = tx.execute(
            "UPDATE clipboard_history SET tags = ?1, sync_updated_at = ?3,
                sync_updated_by = COALESCE((SELECT value FROM settings WHERE key = 'app.anon_id'), '')
             WHERE id = ?2 AND sync_updated_at = ?4 AND sync_updated_by = ?5",
            params![json, id, next_version, version, author],
        ).map_err(|err| err.to_string())?;
        if changed != 1 { return Err("Clipboard entry changed during the tag edit".into()); }
        Ok(())
    }

}

impl SqliteTagRepository {
    pub fn rename_checked(&self, expected: &GlobalTagRevision, new_name: &str) -> Result<(), String> {
        let old_name = expected.name.as_str();
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("Tag name must not be empty".to_string());
        }
        if old_name == new_name {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
        if &Self::global_revision_with_conn(&tx, old_name)? != expected {
            return Err("全局标签或关联条目已更改，请刷新后重试。".into());
        }

        // Update saved_tags table: merge color info if exists
        let old_color: Option<String> = tx
            .query_row(
                "SELECT color FROM saved_tags WHERE name = ?",
                params![old_name],
                |row| row.get(0),
            )
            .ok();

        tx.execute(
            "INSERT OR IGNORE INTO saved_tags (name, color) VALUES (?1, ?2)",
            params![new_name, old_color],
        )
        .map_err(|e| e.to_string())?;

        tx.execute("DELETE FROM saved_tags WHERE name = ?", params![old_name])
            .map_err(|e| e.to_string())?;

        for revision in &expected.entries {
            let mut tags = revision.tags.clone();
            for tag in &mut tags {
                if tag.trim().eq_ignore_ascii_case(old_name) {
                    *tag = new_name.to_owned();
                }
            }
            self.write_entry_tags(&tx, revision, tags)?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn delete_globally_checked(
        &self,
        expected: &GlobalTagRevision,
        data_dir: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let name = expected.name.as_str();
        let mut conn = self.conn.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e| e.to_string())?;
        if &Self::global_revision_with_conn(&tx, name)? != expected {
            return Err("全局标签或关联条目已更改，请刷新后重试。".into());
        }


        let entries = {
            let mut stmt = tx
                .prepare(
                    "SELECT h.id, h.content, h.html_content, h.is_external
                     FROM clipboard_history h
                     INNER JOIN entry_tags t ON t.entry_id = h.id
                     WHERE t.tag = ?",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![name], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i32>(3)? == 1,
                    ))
                })
                .map_err(|e| e.to_string())?;
            let mut entries = Vec::new();
            for row in rows {
                entries.push(row.map_err(|e| e.to_string())?);
            }
            entries
        };

        let clipboard_repo = SqliteClipboardRepository::new(self.conn.clone());
        let mut cleanup_paths = HashSet::new();
        if let Some(dir) = data_dir {
            let attachments_dir = dir.join("attachments");
            for (_, content, html, is_external) in &entries {
                cleanup_paths.extend(clipboard_repo.collect_attachment_paths_for_cleanup(
                    content,
                    html.as_deref(),
                    *is_external,
                    &attachments_dir,
                ));
            }
        }

        // Tombstones, entry metadata/history, normalized tags, and the saved tag
        // are one database unit. Filesystem cleanup is deliberately deferred until
        // after commit so a database rollback never leaves retained rows without files.
        for (id, _, _, _) in &entries {
            Self::current_tags(&tx, *id)?;
            clipboard_repo.delete_with_conn(&tx, *id, None)?;
        }
        tx.execute("DELETE FROM saved_tags WHERE name = ?", params![name])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;

        if let Some(dir) = data_dir {
            clipboard_repo.cleanup_unreferenced_attachment_paths_with_conn(
                &conn,
                cleanup_paths,
                &dir.join("attachments"),
            );
        }
        Ok(())
    }

}

impl TagRepository for SqliteTagRepository {
    fn set_color(&self, name: &str, color: Option<String>) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        if let Some(c) = color {
            conn.execute(
                "INSERT INTO saved_tags (name, color) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET color = ?2",
                params![name, c],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "UPDATE saved_tags SET color = NULL WHERE name = ?1",
                params![name],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn get_colors(&self) -> Result<HashMap<String, String>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT name, color FROM saved_tags WHERE color IS NOT NULL AND color != ''")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;

        let mut map = HashMap::new();
        for row in rows {
            if let Ok((name, color)) = row {
                map.insert(name, color);
            }
        }
        Ok(map)
    }

    fn get_all_with_counts(&self) -> Result<HashMap<String, i32>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT tag, COUNT(*) FROM entry_tags GROUP BY tag")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?))
            })
            .map_err(|e| e.to_string())?;

        let mut tag_counts: HashMap<String, i32> = HashMap::new();
        for row in rows {
            if let Ok((tag, count)) = row {
                tag_counts.insert(tag, count);
            }
        }

        // Also include saved tags with 0 count if not present
        let mut stmt_saved = conn
            .prepare("SELECT name FROM saved_tags")
            .map_err(|e| e.to_string())?;
        let saved_rows = stmt_saved
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;

        for row in saved_rows {
            if let Ok(name) = row {
                tag_counts.entry(name).or_insert(0);
            }
        }

        Ok(tag_counts)
    }

    fn create(&self, name: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO saved_tags (name) VALUES (?)",
            params![name],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn rename(&self, old_name: &str, new_name: &str) -> Result<(), String> {
        self.rename_checked(&self.global_revision(old_name)?, new_name)
    }

    fn delete_globally(&self, name: &str, data_dir: Option<&std::path::Path>) -> Result<(), String> {
        self.delete_globally_checked(&self.global_revision(name)?, data_dir)
    }

    fn get_entries_by_tag(&self, tag: &str) -> Result<Vec<ClipboardEntry>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare(
            "SELECT ch.id, ch.content_type, ch.content, ch.html_content, ch.source_app, ch.timestamp, ch.preview, ch.is_pinned, ch.tags, ch.use_count, ch.is_external, ch.pinned_order, ch.source_app_path 
             FROM clipboard_history ch
             INNER JOIN entry_tags et ON ch.id = et.entry_id
             WHERE et.tag = ? 
             ORDER BY ch.is_pinned DESC, ch.pinned_order DESC, ch.timestamp DESC",
        ).map_err(|e| e.to_string())?;

        let rows = stmt
            .query_map([tag], |row| {
                let tags_str: String = row.get(8).unwrap_or_else(|_| "[]".to_string());
                let tags: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
                let content_raw: String = row.get(2)?;
                let html_raw: Option<String> = row.get(3).ok();
                let preview_raw: String = row.get(6)?;
                let content = self.maybe_decrypt_text(&content_raw);
                let preview = self.maybe_decrypt_text(&preview_raw);
                let html_content = html_raw.map(|v| self.maybe_decrypt_text(&v));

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
                    file_preview_exists: true, // simplified
                })
            })
            .map_err(|e| e.to_string())?;

        let mut history = Vec::new();
        for row in rows {
            if let Ok(entry) = row {
                history.push(entry);
            }
        }
        Ok(history)
    }

    fn update_entry_tags(&self, id: i64, tags: Vec<String>) -> Result<(), String> {
        self.update_entry_tags_checked(&self.entry_revision(id)?, tags)
    }

}

#[cfg(test)]
mod tests {
    use super::{SqliteTagRepository, TagRepository};
    use rusqlite::Connection;
    use std::sync::{Arc, Mutex};

    fn setup_rename_db() -> Arc<Mutex<Connection>> {
        let conn = Connection::open_in_memory().expect("open rename test db");
        crate::infrastructure::repository::migrations::run_migrations(&conn)
            .expect("migrate rename db");
        conn.execute_batch(
            "INSERT INTO settings (key, value) VALUES ('app.anon_id', 'rename-device');
             INSERT INTO saved_tags (name, color) VALUES ('ordinary', '#123456');
             INSERT INTO clipboard_history
                (id, content_type, content, html_content, content_hash, source_app,
                 timestamp, preview, tags, sync_updated_at)
             VALUES (1, 'rich_text', 'secret text', '<p>secret</p>', 7, 'test', 1,
                     'secret preview', '[\"ordinary\"]', 1),
                    (2, 'image', 'image.png', NULL, 8, 'test', 1,
                     'image preview', '[\"ordinary\"]', 1);
             INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'ordinary'), (2, 'ordinary');
             INSERT INTO clipboard_image_analysis
                (entry_id, content_hash, ocr_text, qr_codes, analyzed_at)
             VALUES (1, 7, 'old text', '[]', 1), (2, 8, 'secret OCR', '[]', 1);",
        )
        .expect("seed rename fixture");
        Arc::new(Mutex::new(conn))
    }

    #[test]
    fn global_rename_to_sensitive_protects_content_and_removes_ocr() {
        let shared = setup_rename_db();
        let repo = SqliteTagRepository::new(shared.clone());
        repo.rename("ordinary", "Password")
            .expect("rename to sensitive tag");
        let conn = shared.lock().expect("lock renamed db");
        let (content, preview, html, tags, updated_at, updated_by): (
            String,
            String,
            String,
            String,
            i64,
            String,
        ) = conn
            .query_row(
                "SELECT content, preview, html_content, tags, sync_updated_at, sync_updated_by
             FROM clipboard_history WHERE id = 1",
                [],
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
            .expect("read protected entry");
        assert_eq!(tags, "[\"Password\"]");
        assert!(updated_at > 1);
        assert_eq!(updated_by, "rename-device");
        #[cfg(all(windows, not(feature = "portable")))]
        {
            for value in [&content, &preview, &html] {
                assert!(value.starts_with(crate::database::ENCRYPT_PREFIX));
            }
            assert_eq!(
                crate::infrastructure::encryption::decrypt_value(&content).as_deref(),
                Some("secret text")
            );
        }
        #[cfg(any(not(windows), feature = "portable"))]
        assert_eq!(
            (content.as_str(), preview.as_str(), html.as_str()),
            ("secret text", "secret preview", "<p>secret</p>")
        );
        let cached: i64 = conn
            .query_row("SELECT COUNT(*) FROM clipboard_image_analysis", [], |row| {
                row.get(0)
            })
            .expect("count OCR");
        assert_eq!(cached, 0);
        let color: String = conn
            .query_row(
                "SELECT color FROM saved_tags WHERE name = 'Password'",
                [],
                |row| row.get(0),
            )
            .expect("preserve color");
        assert_eq!(color, "#123456");
    }

    #[test]
    fn global_rename_from_sensitive_decrypts_content() {
        let shared = setup_rename_db();
        let repo = SqliteTagRepository::new(shared.clone());
        repo.rename("ordinary", "Password")
            .expect("protect fixture");
        repo.rename("Password", "renamed")
            .expect("remove sensitive tag");
        let conn = shared.lock().expect("lock unprotected db");
        let row: (String, String, String, String) = conn
            .query_row(
                "SELECT content, preview, html_content, tags FROM clipboard_history WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .expect("read unprotected entry");
        assert_eq!(
            row,
            (
                "secret text".into(),
                "secret preview".into(),
                "<p>secret</p>".into(),
                "[\"renamed\"]".into()
            )
        );
    }

    #[test]
    fn failed_global_sensitive_rename_rolls_back_tags_content_and_ocr() {
        let shared = setup_rename_db();
        {
            let conn = shared.lock().expect("lock trigger db");
            conn.execute_batch(
                "CREATE TRIGGER reject_second_ocr_delete BEFORE DELETE ON clipboard_image_analysis
                 WHEN OLD.entry_id = 2 BEGIN SELECT RAISE(ABORT, 'OCR unavailable'); END;",
            )
            .expect("install failure trigger");
        }
        let repo = SqliteTagRepository::new(shared.clone());
        let error = repo
            .rename("ordinary", "Password")
            .expect_err("rename must fail atomically");
        assert!(error.contains("OCR unavailable"));
        let conn = shared.lock().expect("lock rollback db");
        let row: (String, String, i64) = conn
            .query_row(
                "SELECT content, tags, sync_updated_at FROM clipboard_history WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read rolled back content");
        assert_eq!(row, ("secret text".into(), "[\"ordinary\"]".into(), 1));
        let counts: (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM entry_tags WHERE tag = 'ordinary'),
                    (SELECT COUNT(*) FROM clipboard_image_analysis),
                    (SELECT COUNT(*) FROM saved_tags WHERE name = 'ordinary')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read rolled back tags and OCR");
        assert_eq!(counts, (2, 2, 1));
        let new_tag: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM saved_tags WHERE name = 'Password'",
                [],
                |row| row.get(0),
            )
            .expect("count new tag");
        assert_eq!(new_tag, 0);
    }

    #[test]
    fn global_rename_merges_existing_sensitive_tag_and_preserves_protection() {
        let shared = setup_rename_db();
        {
            let conn = shared.lock().expect("lock merge fixture");
            conn.execute_batch(
                "INSERT INTO saved_tags (name, color) VALUES ('Password', '#abcdef');
                 INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'Password');
                 UPDATE clipboard_history SET tags = '[\"ordinary\",\"Password\"]' WHERE id = 1;",
            )
            .expect("seed existing sensitive destination");
        }
        let repo = SqliteTagRepository::new(shared.clone());
        repo.rename("ordinary", "Password")
            .expect("merge sensitive destination");
        let conn = shared.lock().expect("lock merged tags");
        let (tags, content): (String, String) = conn
            .query_row(
                "SELECT tags, content FROM clipboard_history WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read merged entry");
        assert_eq!(tags, "[\"Password\"]");
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entry_tags WHERE entry_id = 1",
                [],
                |row| row.get(0),
            )
            .expect("count merged tags");
        assert_eq!(count, 1);
        #[cfg(all(windows, not(feature = "portable")))]
        assert!(content.starts_with(crate::database::ENCRYPT_PREFIX));
        #[cfg(any(not(windows), feature = "portable"))]
        assert_eq!(content, "secret text");
        let color: String = conn
            .query_row(
                "SELECT color FROM saved_tags WHERE name = 'Password'",
                [],
                |row| row.get(0),
            )
            .expect("preserve destination color");
        assert_eq!(color, "#abcdef");
        let cached: i64 = conn
            .query_row("SELECT COUNT(*) FROM clipboard_image_analysis", [], |row| {
                row.get(0)
            })
            .expect("count merged OCR");
        assert_eq!(cached, 0);
    }

    #[test]
    fn undecryptable_entry_prevents_global_sensitive_tag_removal() {
        let shared = setup_rename_db();
        let repo = SqliteTagRepository::new(shared.clone());
        repo.rename("ordinary", "Password")
            .expect("protect rename fixture");
        {
            let conn = shared.lock().expect("lock unreadable fixture");
            conn.execute(
                "UPDATE clipboard_history SET content = 'dpapi:unreadable' WHERE id = 1",
                [],
            )
            .expect("simulate foreign account ciphertext");
        }
        assert!(repo.rename("Password", "renamed").is_err());
        let conn = shared.lock().expect("lock rejected removal");
        let (tags, content): (String, String) = conn
            .query_row(
                "SELECT tags, content FROM clipboard_history WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("read preserved unreadable entry");
        assert_eq!(tags, "[\"Password\"]");
        assert_eq!(content, "dpapi:unreadable");
        let renamed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM saved_tags WHERE name = 'renamed'",
                [],
                |row| row.get(0),
            )
            .expect("count rolled back name");
        assert_eq!(renamed, 0);
    }

    fn setup_tag_db() -> Arc<Mutex<Connection>> {
        let conn = Connection::open_in_memory().expect("open tag test db");
        conn.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO settings (key, value) VALUES ('app.anon_id', 'device-a');
             CREATE TABLE saved_tags (name TEXT PRIMARY KEY, color TEXT);
             CREATE TABLE clipboard_history (
                id INTEGER PRIMARY KEY,
                content_type TEXT NOT NULL,
                content TEXT NOT NULL,
                html_content TEXT,
                content_hash INTEGER NOT NULL,
                content_hash_version INTEGER NOT NULL DEFAULT 2,
                tags TEXT NOT NULL DEFAULT '[]',
                is_external INTEGER NOT NULL DEFAULT 0,
                sync_updated_at INTEGER NOT NULL DEFAULT 0,
                sync_updated_by TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE entry_tags (
                entry_id INTEGER NOT NULL,
                tag TEXT NOT NULL,
                PRIMARY KEY (entry_id, tag)
             );
             CREATE TABLE cloud_sync_tombstones (
                content_type TEXT NOT NULL,
                content_hash INTEGER NOT NULL,
                hash_version INTEGER NOT NULL DEFAULT 2,
                deleted_at INTEGER NOT NULL,
                PRIMARY KEY (content_type, content_hash, hash_version)
             );",
        )
        .expect("create tag test schema");
        Arc::new(Mutex::new(conn))
    }

    #[test]
    fn deleting_global_tag_records_tombstone_before_removing_entry() {
        let conn = setup_tag_db();
        {
            let guard = conn.lock().expect("lock tag test db");
            guard
                .execute("INSERT INTO saved_tags (name) VALUES ('remove-me')", [])
                .expect("insert saved tag");
            guard
                .execute(
                    "INSERT INTO clipboard_history
                     (id, content_type, content, content_hash, tags)
                     VALUES (1, 'text', 'shared', 4242, '[\"remove-me\"]')",
                    [],
                )
                .expect("insert tagged entry");
            guard
                .execute(
                    "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'remove-me')",
                    [],
                )
                .expect("insert normalized tag");
        }
        let repo = SqliteTagRepository::new(conn.clone());

        repo.delete_globally("remove-me", None)
            .expect("delete global tag");

        let guard = conn.lock().expect("lock result db");
        let history_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
                row.get(0)
            })
            .expect("count history");
        let (content_type, content_hash, deleted_at): (String, i64, i64) = guard
            .query_row(
                "SELECT content_type, content_hash, deleted_at
                 FROM cloud_sync_tombstones",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read tombstone");
        assert_eq!(history_count, 0);
        assert_eq!(content_type, "text");
        assert_eq!(
            content_hash,
            crate::database::calc_text_hash("shared") as i64
        );
        assert!(deleted_at > 0);
    }

    #[test]
    fn tombstone_failure_keeps_tagged_entry() {
        let conn = setup_tag_db();
        {
            let guard = conn.lock().expect("lock tag test db");
            guard
                .execute_batch(
                    "INSERT INTO saved_tags (name) VALUES ('remove-me');
                     INSERT INTO clipboard_history
                        (id, content_type, content, content_hash, tags)
                        VALUES (1, 'text', 'hello', 42, '[\"remove-me\"]');
                     INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'remove-me');
                     CREATE TRIGGER reject_tombstone BEFORE INSERT ON cloud_sync_tombstones
                     BEGIN SELECT RAISE(ABORT, 'tombstone unavailable'); END;",
                )
                .expect("seed failed-delete fixture");
        }

        let error = SqliteTagRepository::new(conn.clone())
            .delete_globally("remove-me", None)
            .expect_err("tombstone insertion must fail");
        assert!(error.contains("tombstone unavailable"));
        let guard = conn.lock().expect("lock tag test db");
        let remaining: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM clipboard_history WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .expect("count retained entry");
        let saved_tag_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM saved_tags WHERE name = 'remove-me'",
                [],
                |row| row.get(0),
            )
            .expect("count retained saved tag");
        let entry_tag_count: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM entry_tags WHERE entry_id = 1 AND tag = 'remove-me'",
                [],
                |row| row.get(0),
            )
            .expect("count retained normalized tag");
        let tombstone_count: i64 = guard
            .query_row("SELECT COUNT(*) FROM cloud_sync_tombstones", [], |row| {
                row.get(0)
            })
            .expect("count rolled-back tombstones");
        assert_eq!(remaining, 1);
        assert_eq!(saved_tag_count, 1);
        assert_eq!(entry_tag_count, 1);
        assert_eq!(tombstone_count, 0);
    }

    #[test]
    fn deleting_global_tag_reuses_attachment_cleanup() {
        let conn = setup_tag_db();
        let root = std::env::temp_dir().join(format!(
            "tiez-tag-delete-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let attachments = root.join("attachments");
        std::fs::create_dir_all(&attachments).expect("create attachments dir");
        let attachment = attachments.join("payload.txt");
        std::fs::write(&attachment, b"payload").expect("write attachment");
        {
            let guard = conn.lock().expect("lock tag test db");
            guard
                .execute("INSERT INTO saved_tags (name) VALUES ('remove-me')", [])
                .expect("insert saved tag");
            guard
                .execute(
                    "INSERT INTO clipboard_history
                     (id, content_type, content, content_hash, tags, is_external)
                     VALUES (1, 'file', ?1, 4242, '[\"remove-me\"]', 1)",
                    [attachment.to_string_lossy().as_ref()],
                )
                .expect("insert external entry");
            guard
                .execute(
                    "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'remove-me')",
                    [],
                )
                .expect("insert normalized tag");
        }

        SqliteTagRepository::new(conn)
            .delete_globally("remove-me", Some(&root))
            .expect("delete global tag");

        assert!(!attachment.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn global_tag_delete_preserves_shared_rich_fallback() {
        let conn = setup_tag_db();
        let root = std::env::temp_dir().join(format!(
            "tiez-tag-shared-rich-delete-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let attachments = root.join("attachments");
        std::fs::create_dir_all(&attachments).expect("create attachments dir");
        let fallback = attachments.join("shared-fallback.png");
        std::fs::write(&fallback, b"shared fallback").expect("write shared fallback");
        let html = format!(
            "<p>shared</p><!--TIEZ_RICH_IMAGE:file://{}-->",
            fallback.to_string_lossy()
        );
        {
            let guard = conn.lock().expect("lock tag test db");
            guard
                .execute_batch("INSERT INTO saved_tags (name) VALUES ('remove-me');")
                .expect("insert saved tag");
            guard
                .execute(
                    "INSERT INTO clipboard_history
                     (id, content_type, content, html_content, content_hash, tags)
                     VALUES (1, 'rich_text', 'delete me', ?1, 41, '[\"remove-me\"]'),
                            (2, 'rich_text', 'keep me', ?1, 42, '[]')",
                    [html],
                )
                .expect("insert shared rich-text entries");
            guard
                .execute(
                    "INSERT INTO entry_tags (entry_id, tag) VALUES (1, 'remove-me')",
                    [],
                )
                .expect("insert normalized tag");
        }

        SqliteTagRepository::new(conn.clone())
            .delete_globally("remove-me", Some(&root))
            .expect("delete global tag");

        assert!(
            fallback.exists(),
            "a surviving row still references the fallback"
        );
        let guard = conn.lock().expect("lock shared fallback result db");
        let remaining: i64 = guard
            .query_row(
                "SELECT COUNT(*) FROM clipboard_history WHERE id = 2",
                [],
                |row| row.get(0),
            )
            .expect("count surviving row");
        assert_eq!(remaining, 1);
        drop(guard);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn updating_entry_tags_advances_sync_revision() {
        let conn = setup_tag_db();
        {
            let guard = conn.lock().expect("lock tag test db");
            guard
                .execute(
                    "INSERT INTO clipboard_history
                     (id, content_type, content, content_hash, tags, sync_updated_at)
                     VALUES (1, 'text', 'shared', 4242, '[]', 1)",
                    [],
                )
                .expect("insert entry");
        }
        let repo = SqliteTagRepository::new(conn.clone());

        repo.update_entry_tags(1, vec!["new-tag".to_string()])
            .expect("update tags");

        let guard = conn.lock().expect("lock result db");
        let (tags, updated_at, updated_by): (String, i64, String) = guard
            .query_row(
                "SELECT tags, sync_updated_at, sync_updated_by
                 FROM clipboard_history WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read sync revision");
        assert_eq!(tags, "[\"new-tag\"]");
        assert!(updated_at > 1);
        assert_eq!(updated_by, "device-a");
    }
}
