//! In-process panel operations. Keep database and session references together.
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::error::AppResult;
use crate::services::{clipboard_ops, entries, history, settings};
use crate::Core;
use std::sync::atomic::Ordering;

#[derive(Debug, Clone)]
pub struct EntrySnapshot {
    pub entry: ClipboardEntry,
    revision: Option<crate::infrastructure::repository::tag_repo::TagRevision>,
}

impl EntrySnapshot {
    pub fn protected(&self) -> bool {
        crate::database::has_sensitive_tag(&self.entry.tags)
            || crate::domain::models::reserved_payload(&self.entry.content, &self.entry.preview, self.entry.html_content.as_deref())
            || self.revision.as_ref().is_some_and(|revision| revision.encrypted)
    }
}

impl Core {
    /// The offset counts persistent rows only. Page zero also includes all session rows.
    pub fn history(
        &self,
        limit: i32,
        offset: i32,
        content_type: Option<String>,
    ) -> AppResult<Vec<ClipboardEntry>> {
        history::get_clipboard_history(
            &self.db,
            &self.session,
            limit,
            offset,
            content_type,
            Some(true),
        )
    }

    pub fn search(
        &self,
        term: String,
        limit: i32,
        tag_only: bool,
    ) -> AppResult<Vec<ClipboardEntry>> {
        history::search_clipboard_history(&self.db, &self.session, term, limit, Some(tag_only))
    }

    pub fn search_with_status(&self, term: String, limit: i32, tag_only: bool) -> AppResult<(Vec<ClipboardEntry>, bool)> {
        history::search_clipboard_history_with_status(&self.db, &self.session, term, limit, Some(tag_only))
    }

    pub fn search_interruptible(
        &self, term: String, limit: i32, tag_only: bool, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> AppResult<Option<(Vec<ClipboardEntry>, bool)>> {
        let result = history::search_interruptible(&self.db, &self.session, term, limit, tag_only, cancel);
        if cancel.load(Ordering::Acquire) { Ok(None) } else { result.map(Some) }
    }

    pub fn search_cache_status(&self) -> String {
        self.db.repo.index.status()
    }

    /// Includes the boundary row so callers can discard a stale append.
    pub fn history_from(
        &self,
        limit: i32,
        content_type: Option<String>,
        anchor: (i32, i64, i64, i64),
    ) -> AppResult<Vec<ClipboardEntry>> {
        let rows = self.db.repo.get_history_page(limit, 0, content_type.as_deref(), Some(anchor))?;
        Ok(rows.into_iter().map(history::prepare_panel_entry).collect())
    }

    pub fn content(&self, id: i64) -> AppResult<String> {
        history::get_clipboard_content(&self.db, &self.session, id)
    }

    pub fn preview_content(&self, id: i64) -> AppResult<String> {
        self.preview_parts(id, false).map(|(text, _)| text)
    }

    /// The worker can derive a native layout from this same public
    /// snapshot. Never pass private format markers, bitmaps or paths
    /// from rich fallbacks to the layout parser.
    pub fn preview_parts(&self, id: i64, layout: bool) -> AppResult<(String, Option<String>)> {
        let mut entry = self.public_snapshot(id)?.entry;
        let mut markup = None;
        if entry.content_type == "rich_text" {
            let plain = crate::services::clipboard::derive_rich_text_content(&entry.content, entry.html_content.as_deref());
            if !plain.trim().is_empty() { entry.content = plain; }
            if layout && entry.content.len() <= 32 * 1024 {
                markup = entry.html_content.as_deref().filter(|s| s.len() <= 128 * 1024)
                    .and_then(crate::services::clipboard::strip_sync_rich_markers);
            }
        }
        Ok((entry.content, markup))
    }

    fn persistent_snapshot(&self, conn: &rusqlite::Connection, id: i64) -> AppResult<(ClipboardEntry, crate::infrastructure::repository::tag_repo::TagRevision)> {
        use crate::error::AppError;
        let revision = crate::infrastructure::repository::tag_repo::SqliteTagRepository::current_tags(conn, id)?;
        let mut entry = self.db.repo.get_entry_by_id_with_conn(conn, id)?
            .ok_or_else(|| AppError::Validation("原条目已移除，请刷新历史".into()))?;
        let (content, _, html) = self.db.repo.get_entry_content_with_html_with_conn(conn, id)?
            .ok_or_else(|| AppError::Validation("原条目已移除，请刷新历史".into()))?;
        entry.content = content;
        entry.html_content = html;
        Ok((entry, revision))
    }

    /// Full payload and row revision, without retaining database or image handles.
    pub fn entry_snapshot(&self, id: i64) -> AppResult<EntrySnapshot> {
        let (entry, revision) = if id < 0 {
            (entries::session_snapshot(&self.session, id)?, None)
        } else {
            let conn = self.db.conn.lock()?;
            let (entry, revision) = self.persistent_snapshot(&conn, id)?;
            (entry, Some(revision))
        };
        Ok(EntrySnapshot { entry, revision })
    }

    pub(crate) fn public_snapshot(&self, id: i64) -> AppResult<EntrySnapshot> {
        use crate::error::AppError;
        let snapshot = if id < 0 {
            let entry = entries::session_snapshot_for_persistence(&self.session, id)?;
            EntrySnapshot { entry, revision: None }
        } else {
            self.entry_snapshot(id).map_err(|_| AppError::Validation("无法读取原条目或核对标签，请刷新后重试。".into()))?
        };
        if snapshot.protected() {
            return Err(AppError::Validation("敏感或受保护的条目不能导出或编辑。".into()));
        }
        Ok(snapshot)
    }

    pub fn exportable_entry(&self, id: i64) -> AppResult<ClipboardEntry> {
        use crate::domain::models::{export_origin, ExportOrigin};
        use crate::error::AppError;
        let entry = self.public_snapshot(id)?.entry;
        if export_origin(&entry.source_app, entry.source_app_path.as_deref(), &entry.content_type,
            entry.is_external, &entry.content, &entry.preview, entry.html_content.as_deref()) == ExportOrigin::Unknown {
            return Err(AppError::Validation("无法确认条目来源或内容归属，已阻止导出。".into()));
        }
        if entry.content_type == "image" {
            if entry.is_external {
                let root = self.data_dir.0.lock().map_err(|_| AppError::Internal("无法读取附件目录。".into()))?.join("attachments");
                let path = std::path::Path::new(&entry.content);
                if path.parent() != Some(root.as_path()) || !crate::managed_file::managed_image_name(path)
                    || crate::managed_file::open_image_source(&root, path).is_err() {
                    return Err(AppError::Validation("无法确认图片的受管附件身份。".into()));
                }
            } else if crate::database::sync_inline_image_hash(&entry.content).is_none() {
                return Err(AppError::Validation("内嵌图片格式无效或超过尺寸限制。".into()));
            }
        }
        Ok(entry)
    }

    pub fn editable_text(&self, id: i64) -> AppResult<EntrySnapshot> {
        let snapshot = self.public_snapshot(id)?;
        let entry = &snapshot.entry;
        if !matches!(entry.content_type.as_str(), "text" | "code") || entry.is_external
            || entry.html_content.is_some() || entry.content.len() > 256 * 1024 {
            return Err(crate::error::AppError::Validation("仅支持编辑 256 KiB 以内的纯文本和代码。".into()));
        }
        Ok(snapshot)
    }

    /// Manual saves are independent from opening an external, disposable copy.
    pub fn save_text_edit(&self, expected: &EntrySnapshot, text: String) -> AppResult<()> {
        use crate::error::AppError;
        use crate::services::clipboard;
        let id = expected.entry.id;
        let changed = || AppError::Validation("条目或隐私设置已变更，请重新打开编辑器。".into());
        if expected.protected() || !matches!(expected.entry.content_type.as_str(), "text" | "code")
            || expected.entry.is_external || expected.entry.html_content.is_some() {
            return Err(changed());
        }
        if text.trim().is_empty() || text.len() > 256 * 1024 || text.contains('\0')
            || ["dpapi:", "enc:"].iter().any(|p| text.trim_start().get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p))) {
            return Err(AppError::Validation("正文为空、格式无效或超过 256 KiB。".into()));
        }
        let generation = clipboard::scan_text_edit(self, &text)
            .ok_or_else(|| AppError::Validation("正文未通过隐私检查，已保留原内容。".into()))?;
        let preview = clipboard::build_entry_preview(&expected.entry.content_type, &text, None);
        if id < 0 {
            let mut session = self.session.0.lock().map_err(|_| changed())?;
            if session.is_privacy_pending(id) { return Err(changed()); }
            let entry = session.iter_mut().find(|e| e.id == id && **e == expected.entry).ok_or_else(changed)?;
            if self.settings.capture_notice_generation.load(Ordering::Acquire) != generation { return Err(changed()); }
            entry.content = text;
            entry.preview = preview;
        } else {
            let mut conn = self.db.conn.lock().map_err(|_| changed())?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let (entry, revision) = self.persistent_snapshot(&tx, id)?;
            if entry != expected.entry || Some(revision) != expected.revision
                || self.settings.capture_notice_generation.load(Ordering::Acquire) != generation {
                return Err(changed());
            }
            self.db.repo.update_entry_content_with_conn(&tx, id, &text, &preview)
                .map_err(|_| AppError::Validation("正文保存失败，请检查是否与其他条目重复。".into()))?;
            tx.commit()?;
        }
        clipboard::invalidate_capture_dedup();
        self.host.publish(crate::Event::ClipboardChanged);
        if id > 0 { self.host.publish(crate::Event::SyncRequested); }
        Ok(())
    }

    pub fn delete_confirmed(&self, expected: &EntrySnapshot) -> AppResult<()> {
        use crate::error::AppError;
        let id = expected.entry.id;
        let changed = || AppError::Validation("待删除条目已变更，请刷新后重新确认。".into());
        if id < 0 {
            let mut session = self.session.0.lock()?;
            let index = session.iter().position(|entry| entry.id == id && entry == &expected.entry)
                .ok_or_else(changed)?;
            session.remove(index);
        } else {
            let root = self.data_dir.0.lock()?.join("attachments");
            let mut conn = self.db.conn.lock()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let (entry, revision) = self.persistent_snapshot(&tx, id)?;
            if entry != expected.entry || Some(revision) != expected.revision {
                return Err(changed());
            }
            let mut pending = crate::infrastructure::repository::clipboard_repo::PendingAttachments::default();
            self.db.repo.delete_with_conn(&tx, id, Some(&mut pending))?;
            tx.commit()?;
            drop(conn);
            pending.finish(&self.db.repo, &root);
        }
        crate::services::clipboard::invalidate_capture_dedup();
        self.host.publish(crate::Event::ClipboardRemoved(id));
        if id > 0 { self.host.publish(crate::Event::SyncRequested); }
        Ok(())
    }

    /// Use the returned ID: pinning or tagging can persist a session-only entry.
    pub fn pin(&self, id: i64, pinned: bool) -> AppResult<i64> {
        self.pin_with_result(id, pinned).map(|mutation| mutation.id)
    }

    pub fn pin_with_result(&self, id: i64, pinned: bool) -> AppResult<entries::EntryMutation> {
        entries::toggle_clipboard_pin(self, &self.db, &self.session, &self.data_dir, id, pinned)
    }

    pub fn reorder_pins(&self, orders: Vec<(i64, i64)>) -> AppResult<()> {
        history::update_pinned_order(self, &self.db, orders)
    }

    pub fn entry_tag_revision(&self, id: i64) -> AppResult<entries::EntryTagRevision> {
        if id < 0 {
            return entries::session_snapshot(&self.session, id).map(entries::EntryTagRevision::Session);
        }
        Ok(entries::EntryTagRevision::Persisted(self.db.tag_repo.entry_revision(id)?))
    }

    pub fn set_tags(&self, expected: &entries::EntryTagRevision, tags: Vec<String>) -> AppResult<entries::EntryMutation> {
        entries::update_tags(self, &self.db, &self.session, &self.data_dir, expected, tags)
    }

    pub fn delete(&self, id: i64) -> AppResult<()> {
        history::delete_clipboard_entry(self, &self.db, &self.session, &self.data_dir, id)
    }

    /// Returns the canonical hash and whether a new row was inserted.
    pub fn import_sync_entry(&self, kind: &str, content: &str, html: Option<&str>, tags: &[String]) -> AppResult<Option<(i64, bool)>> {
        crate::services::clipboard::import_sync_entry(self, kind, content, html, tags)
    }

    /// Apply the same protected retention rules used by local capture.
    pub fn enforce_sync_retention(&self) -> AppResult<()> {
        let directory = self.data_dir.0.lock()?.clone();
        let conn = self.db.conn.lock()?;
        let mut pending = crate::infrastructure::repository::clipboard_repo::PendingAttachments::default();
        let removed = self.db.repo.enforce_limit_with_conn(&conn, Some(&mut pending))?;
        drop(conn);
        pending.finish(&self.db.repo, &directory.join("attachments"));
        if !removed.is_empty() {
            crate::services::clipboard::invalidate_capture_dedup();
            for id in removed { self.host.publish(crate::Event::ClipboardRemoved(id)); }
        }
        Ok(())
    }

    /// Applies one remote deletion, identified by `(kind, hash, hash_version,
    /// deleted_at)`. Replaying an applied deletion resumes only its attachment
    /// cleanup and returns `Ok(false)` without selecting another row.
    pub fn delete_from_sync(
        &self, kind: &str, hash: i64, hash_version: i64, deleted_at: i64,
    ) -> AppResult<bool> {
        let directory = self.data_dir.0.lock()?.clone();
        let removed = self.db.repo.delete_for_sync(kind, hash, hash_version, deleted_at, &directory)?;
        let Some((id, cleanup)) = removed else { return Ok(false); };
        crate::services::clipboard::invalidate_capture_dedup();
        self.host.publish(crate::Event::ClipboardRemoved(id));
        cleanup.map_err(crate::error::AppError::IO)?;
        Ok(true)
    }

    pub fn clear_history(&self) -> AppResult<()> {
        history::clear_clipboard_history(self, &self.db, &self.session, &self.data_dir)
    }

    pub fn save_setting(&self, key: String, value: String) -> AppResult<()> {
        settings::save_setting(&self.db, &self.settings, key, value)
    }

    /// Resolve full clipboard formats by ID, even when the list only carries a preview.
    /// Run on a Tokio runtime with time enabled.
    pub async fn copy_entry(
        &self,
        entry: &ClipboardEntry,
        paste: bool,
        rich: bool,
    ) -> AppResult<()> {
        clipboard_ops::copy_to_clipboard(
            self,
            &self.db,
            &self.session,
            entry.content.clone(),
            entry.content_type.clone(),
            paste,
            entry.id,
            self.settings.delete_after_paste.load(Ordering::Relaxed),
            Some(rich),
            None,
        )
        .await
    }

    pub async fn paste_panel_entry(
        &self,
        entry_id: i64,
        rich: bool,
        destination: clipboard_ops::PanelPaste,
    ) -> AppResult<()> {
        use crate::error::AppError;
        if entry_id < 0 {
            let code = {
                let session = self.session.0.lock().map_err(|_| AppError::Internal("会话列表不可用。".into()))?;
                session.code.as_ref().is_some_and(|c| c.id == entry_id)
            };
            if code {
                #[cfg(windows)]
                {
                    return clipboard_ops::paste_verification_code(self, entry_id, destination);
                }
                #[cfg(not(windows))]
                {
                    let _ = destination;
                    return Err(AppError::Validation("macOS 验证码粘贴尚未完成辅助功能授权闭环。".into()));
                }
            }
        }
        #[cfg(windows)]
        {
            clipboard_ops::copy_to_clipboard_for_panel(
                self, &self.db, &self.session, String::new(), String::new(), true, entry_id,
                self.settings.delete_after_paste.load(Ordering::Relaxed), Some(rich), None,
                Some(destination),
            ).await
        }
        #[cfg(not(windows))]
        {
            destination.validate_target().map_err(AppError::Validation)?;
            clipboard_ops::copy_to_clipboard(
                self, &self.db, &self.session, String::new(), String::new(), true, entry_id,
                self.settings.delete_after_paste.load(Ordering::Relaxed), Some(rich), None,
            ).await
        }
    }
}
