//! Resolve references and verify managed bytes without the history writer.
//! A deletion owns the file handoff only from its last revision check to the
//! final handle disposition. It must release that handoff before taking any
//! database lock again. A writer that can create a reference crosses the same
//! barrier with its connection locked, before publishing that row. Managed
//! images staged outside SQLite deny delete access through the commit.
use super::*;
use crate::services::local_image_resource::VerifiedAttachment;
use std::collections::BTreeMap;
use std::path::Path;

const RETRY: &str = "核对附件期间历史已变化或无法确认，已保留文件，请稍后重试。";
const UNAVAILABLE: &str = "无法核对同步删除记录，请稍后重试。";
static HANDOFF: Mutex<()> = Mutex::new(());

pub(crate) fn before_reference_write() -> Result<(), String> {
    drop(HANDOFF.lock().map_err(|_| RETRY)?);
    Ok(())
}

// Compare data_version on the same reader outside any read transaction.
// For an in-memory host there is only one connection, so check its own
// total_changes() as well. A concurrent write can only decline cleanup.
pub(super) struct ReferenceCheck {
    reader: Option<Connection>,
    version: (i64, Option<i64>),
}

impl ReferenceCheck {
    fn start(repo: &SqliteClipboardRepository) -> Result<Self, String> {
        let reader = repo.index.history_reader();
        let version = match reader.as_ref() {
            Some(conn) => Self::version(conn, false)?,
            None => Self::version(&*repo.conn.lock().map_err(|_| RETRY)?, true)?,
        };
        Ok(Self { reader, version })
    }

    fn version(conn: &Connection, writer: bool) -> Result<(i64, Option<i64>), String> {
        let version = conn.pragma_query_value(None, "data_version", |row| row.get(0))
            .map_err(|_| RETRY)?;
        let changes = if writer {
            Some(conn.query_row("SELECT total_changes()", [], |r| r.get(0)).map_err(|_| RETRY)?)
        } else { None };
        Ok((version, changes))
    }

    fn confirm(&self, writer: &Connection) -> Result<(), String> {
        let current = Self::version(self.reader.as_ref().unwrap_or(writer), self.reader.is_none())?;
        if current != self.version { return Err(RETRY.into()); }
        Ok(())
    }

    pub(super) fn visit(
        &self, repo: &SqliteClipboardRepository, skip: Option<i64>, mut visit: impl FnMut(&Path),
    ) -> Result<(), String> {
        // Only external values and HTML can name files. Do not hydrate large
        // inline image data or plain text while walking the history.
        let mut cursor = None;
        let mut last = None;
        loop {
            let page = {
                let writer;
                let conn = if let Some(reader) = self.reader.as_ref() { reader } else {
                    writer = repo.conn.lock().map_err(|_| RETRY)?;
                    &*writer
                };
                if last.is_none() {
                    last = conn.query_row("SELECT max(id) FROM clipboard_history", [],
                        |r| r.get::<_, Option<i64>>(0)).map_err(|_| RETRY)?;
                }
                let Some(bound) = last else { return Ok(()); };
                let after = if cursor.is_some() { "AND id > ?2" } else { "" };
                let mut query = conn.prepare_cached(&format!(
                    "SELECT id, CASE WHEN is_external=1 THEN content ELSE '' END,
                     html_content, is_external, content_type, source_app
                     FROM clipboard_history WHERE id <= ?1 {after} ORDER BY id LIMIT 256"
                )).map_err(|_| RETRY)?;
                let mut rows = query.query(rusqlite::params_from_iter(std::iter::once(bound).chain(cursor)))
                    .map_err(|_| RETRY)?;
                let mut page = Vec::new();
                let mut bytes = 0usize;
                while let Some(row) = rows.next().map_err(|_| RETRY)? {
                    let id = row.get::<_, i64>(0).map_err(|_| RETRY)?;
                    let content = row.get::<_, String>(1).map_err(|_| RETRY)?;
                    let html = row.get::<_, Option<String>>(2).map_err(|_| RETRY)?;
                    let external = match row.get::<_, i32>(3).map_err(|_| RETRY)? {
                        0 => false, 1 => true, _ => return Err(RETRY.into()),
                    };
                    let kind = row.get::<_, String>(4).map_err(|_| RETRY)?;
                    let source = row.get::<_, String>(5).map_err(|_| RETRY)?;
                    bytes += content.len() + html.as_ref().map_or(0, String::len) + kind.len() + source.len();
                    page.push((id, content, html, external, kind, source));
                    if bytes >= 512 * 1024 { break; }
                }
                page
            };
            if page.is_empty() { return Ok(()); }
            for (id, content, html, external, kind, source) in page {
                cursor = Some(id);
                if skip != Some(id) && !repo.visit_attachment_references(
                    &content, html.as_deref(), external, &kind, &source, &mut visit,
                ) {
                    return Err("无法读取其他历史的附件引用。".into());
                }
            }
        }
    }
}

#[derive(PartialEq, Eq)]
enum SyncAction {
    Skip,
    Replay(String),
    Delete { id: i64, revision: i64, paths: Vec<PathBuf> },
}

struct RemoteDeletion<'a> {
    kind: &'a str,
    hash: i64,
    deleted_at: i64,
    receipt: String,
    cleanup_key: String,
    root: PathBuf,
}

impl RemoteDeletion<'_> {
    // Always check the idempotency receipt first, including in the final
    // transaction. A replay cannot select another row with the same content.
    fn action(&self, conn: &Connection) -> Result<SyncAction, String> {
        if setting_value(conn, &self.receipt).map_err(|_| UNAVAILABLE)?.is_some() {
            return Ok(setting_value(conn, &self.cleanup_key).map_err(|_| UNAVAILABLE)?
                .map(SyncAction::Replay).unwrap_or(SyncAction::Skip));
        }
        use rusqlite::OptionalExtension;
        let selected = conn.prepare_cached(&format!(
            "SELECT ch.id, ({} AND ch.is_pinned = 0), MAX(ch.timestamp, ch.sync_updated_at)
             FROM clipboard_history ch WHERE ch.content_type = ?1 AND ch.content_hash = ?2
             ORDER BY ch.id DESC LIMIT 1", crate::database::public_history_payload_sql(),
        )).and_then(|mut stmt| stmt.query_row(params![self.kind, self.hash], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?))
        }).optional()).map_err(|_| UNAVAILABLE)?;
        let Some((id, true, revision)) = selected else { return Ok(SyncAction::Skip); };
        if revision > self.deleted_at { return Ok(SyncAction::Skip); }
        let paths = if self.kind == "image" {
            attachment_reference(conn, id)?.map(PathBuf::from)
                .filter(|p| p.starts_with(&self.root)).into_iter().collect()
        } else { Vec::new() };
        Ok(SyncAction::Delete { id, revision, paths })
    }
}

type Registered = BTreeMap<String, String>;

impl SqliteClipboardRepository {
    /// Apply a remote deletion exactly once. Only a committed cleanup record
    /// can authorize a replay. Never hold a connection during image decoding,
    /// canonicalization, the delete disposition, or handle close.
    pub(crate) fn delete_for_sync(
        &self, kind: &str, hash: i64, hash_version: i64, deleted_at: i64, data_dir: &Path,
    ) -> Result<Option<(i64, Result<(), String>)>, String> {
        let op = RemoteDeletion {
            kind, hash, deleted_at, root: data_dir.join("attachments"),
            receipt: sync_delete_receipt(kind, hash_version, hash, deleted_at),
            cleanup_key: sync_cleanup_key(kind, hash, deleted_at),
        };
        let intended = {
            let conn = self.conn.lock().map_err(|_| UNAVAILABLE)?;
            op.action(&conn)?
        };
        let mut registered = Registered::new();
        let (skip, paths, failure) = match &intended {
            SyncAction::Skip => return Ok(None),
            SyncAction::Delete { id, paths, .. } => (Some(*id), paths.clone(), SYNC_ATTACHMENT_UNVERIFIED),
            SyncAction::Replay(raw) => {
                if raw.len() > 65536 { return Err(SYNC_ATTACHMENT_RETAINED.into()); }
                registered = serde_json::from_str(raw).map_err(|_| SYNC_ATTACHMENT_RETAINED)?;
                if registered.is_empty() || registered.len() > 128 { return Err(SYNC_ATTACHMENT_RETAINED.into()); }
                let mut paths = Vec::new();
                for name in registered.keys() {
                    let path = Path::new(name);
                    if path.file_name() != Some(std::ffi::OsStr::new(name))
                        || !crate::managed_file::managed_image_name(path)
                    { return Err(SYNC_ATTACHMENT_RETAINED.into()); }
                    paths.push(op.root.join(name));
                }
                (None, paths, SYNC_ATTACHMENT_RETAINED)
            }
        };
        let mut handles = Vec::new();
        let check = if paths.is_empty() { None } else {
            let check = ReferenceCheck::start(self)?;
            for path in self.unreferenced_paths(&check, paths, &op.root, true, skip)? {
                let name = path.file_name().and_then(|s| s.to_str()).ok_or(failure)?;
                let expected = if skip.is_none() {
                    Some(registered.get(name).and_then(|v| v.parse::<u128>().ok()).ok_or(failure)?)
                } else { None };
                match VerifiedAttachment::open(&op.root, &path, expected) {
                    Ok(file) => {
                        registered.insert(name.to_owned(), file.identity().to_string());
                        handles.push(file);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(failure.into()),
                }
            }
            Some(check)
        };
        let cleanup = match &intended {
            SyncAction::Replay(raw) => Some(raw.clone()),
            _ if registered.is_empty() => None,
            _ => Some(serde_json::to_string(&registered).map_err(|_| UNAVAILABLE)?),
        };
        let handoff = {
            let mut conn = self.conn.lock().map_err(|_| UNAVAILABLE)?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|_| UNAVAILABLE)?;
            if op.action(&tx)? != intended { return Err(RETRY.into()); }
            if let Some(check) = &check { check.confirm(&tx)?; }
            if let Some(id) = skip {
                self.delete_with_conn(&tx, id, None).map_err(|_| UNAVAILABLE)?;
                tx.execute("INSERT INTO settings(key,value) VALUES (?1,?2)",
                    params![op.receipt, now_ms().to_string()]).map_err(|_| UNAVAILABLE)?;
                if let Some(raw) = &cleanup {
                    tx.execute("INSERT INTO settings(key,value) VALUES (?1,?2)",
                        params![op.cleanup_key, raw]).map_err(|_| UNAVAILABLE)?;
                }
            }
            let handoff = if handles.is_empty() { None } else { Some(HANDOFF.lock().map_err(|_| RETRY)?) };
            tx.commit().map_err(|_| UNAVAILABLE)?;
            handoff
        };
        // A changed identity or failed removal retains the registration.
        // Drop the handoff before reentering SQLite, even on failure.
        let result = handles.into_iter().try_for_each(|file| file.delete()
            .map_err(|_| SYNC_ATTACHMENT_RETAINED.to_string()));
        drop(handoff);
        let result = result.and_then(|_| {
            let Some(raw) = cleanup else { return Ok(()); };
            let conn = self.conn.lock().map_err(|_| SYNC_ATTACHMENT_RETAINED)?;
            conn.execute("DELETE FROM settings WHERE key=?1 AND value=?2", params![op.cleanup_key, raw])
                .map_err(|_| SYNC_ATTACHMENT_RETAINED)?;
            Ok(())
        });
        if let Some(id) = skip { Ok(Some((id, result))) } else { result.map(|_| None) }
    }
}

// File lists and rich text may protect an attachment but never own one.
// Only a captured image or a typed, managed cloud image can request removal.
fn attachment_reference(conn: &Connection, id: i64) -> Result<Option<String>, String> {
    use crate::domain::models::{is_sync_source, CLOUD_MANAGED_IMAGE_SOURCE};
    conn.prepare_cached(
        "SELECT CASE WHEN is_external=1 AND content_type='image' THEN content END, source_app
         FROM clipboard_history WHERE id=?1",
    ).and_then(|mut stmt| stmt.query_row([id], |row| {
        let source = row.get::<_, String>(1)?;
        if is_sync_source(&source) && source != CLOUD_MANAGED_IMAGE_SOURCE { return Ok(None); }
        row.get(0)
    })).map_err(|_| "无法核对待删除历史的附件引用。".to_owned())
}

/// During a write, keep only the stored references. Even DPAPI is deferred
/// until after the owning transaction and connection guard are gone.
#[derive(Default)]
pub(crate) struct PendingAttachments(HashSet<String>);
impl PendingAttachments {
    pub(crate) fn collect(&mut self, conn: &Connection, id: i64) -> Result<(), String> {
        if let Some(raw) = attachment_reference(conn, id)? { self.0.insert(raw); }
        Ok(())
    }

    pub(crate) fn finish(self, repo: &SqliteClipboardRepository, root: &Path) {
        if self.0.is_empty() { return; }
        if self.remove(repo, root).is_err() {
            eprintln!("无法确认全部附件引用或文件身份，已保留未核对的文件。");
        }
    }

    fn remove(self, repo: &SqliteClipboardRepository, root: &Path) -> Result<(), String> {
        let paths = self.0.iter().filter_map(|raw| repo.try_decrypt_text(raw)).map(PathBuf::from);
        let check = ReferenceCheck::start(repo)?;
        let paths = repo.unreferenced_paths(&check, paths, root, false, None)?;
        // Limit both handles and time spent excluding new references. An
        // unrelated commit may conservatively retain the rest of the files.
        for group in paths.chunks(8) {
            let mut files = Vec::new();
            for path in group {
                match crate::managed_file::RemovalHandle::open(root, path, None) {
                    Ok(file) => files.push(file),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => eprintln!("无法独占核对附件，已保留文件。"),
                }
            }
            let _handoff = {
                let writer = repo.conn.lock().map_err(|_| RETRY)?;
                check.confirm(&writer)?;
                HANDOFF.lock().map_err(|_| RETRY)?
            };
            for file in files {
                if file.delete().is_err() { eprintln!("无法按已核对的句柄移除附件。"); }
            }
        }
        Ok(())
    }
}
