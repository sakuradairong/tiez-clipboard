//! In-process panel operations. Keep database and session references together.
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::error::AppResult;
use crate::services::{clipboard_ops, entries, history, settings};
use crate::Core;
use std::sync::atomic::Ordering;

#[derive(Debug, Clone)]
pub struct DetailSnapshot {
    pub entry: ClipboardEntry,
    revision: Option<crate::infrastructure::repository::tag_repo::TagRevision>,
    image_identity: Option<u128>,
    // On Windows this read handle excludes replacement and in-place writes
    // for the life of the displayed image and its queued paste action.
    _image_handle: Option<std::sync::Arc<std::fs::File>>,
}

impl DetailSnapshot {
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.entry == other.entry && self.revision == other.revision && self.image_identity == other.image_identity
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

    pub fn entry_snapshot(&self, id: i64) -> AppResult<DetailSnapshot> {
        use crate::error::AppError;
        let (entry, revision) = if id < 0 {
            (entries::session_snapshot(&self.session, id)?, None)
        } else {
            let conn = self.db.conn.lock().map_err(|err| AppError::Database(err.to_string()))?;
            let revision = crate::infrastructure::repository::tag_repo::SqliteTagRepository::current_tags(&conn, id)?;
            let mut entry = self.db.repo.get_entry_by_id_with_conn(&conn, id)?
                .ok_or_else(|| AppError::Validation("原条目已移除，请刷新历史".into()))?;
            let (content, _, html) = self.db.repo.get_entry_content_with_html_with_conn(&conn, id)?
                .ok_or_else(|| AppError::Validation("原条目已移除，请刷新历史".into()))?;
            entry.content = content;
            entry.html_content = html;
            (entry, Some(revision))
        };
        let (image_identity, image_handle) = if entry.is_external && entry.content_type == "image" {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
                options.share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
            }
            let file = options.open(&entry.content)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || crate::managed_file::is_reparse(&metadata) {
                return Err(AppError::Validation("详情图片已更改或无法验证。".into()));
            }
            (Some(crate::managed_file::identity(&file)?), Some(std::sync::Arc::new(file)))
        } else {
            (None, None)
        };
        Ok(DetailSnapshot { entry, revision, image_identity, _image_handle: image_handle })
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

    pub fn delete_from_sync(&self, kind: &str, hash: i64, deleted_at: i64) -> AppResult<bool> {
        let directory = self.data_dir.0.lock().map_err(|err| crate::error::AppError::Internal(err.to_string()))?.clone();
        let removed = self.db.repo.delete_for_sync(kind, hash, deleted_at, &directory)?;
        if let Some(id) = removed {
            crate::services::clipboard::invalidate_capture_dedup();
            self.host.publish(crate::Event::ClipboardRemoved(id));
        }
        Ok(removed.is_some())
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

    #[cfg(target_os = "windows")]
    pub async fn paste_panel_entry(
        &self,
        entry_id: i64,
        rich: bool,
        destination: clipboard_ops::PanelPaste,
        expected: Option<DetailSnapshot>,
    ) -> AppResult<()> {
        clipboard_ops::copy_to_clipboard_for_panel(
            self, &self.db, &self.session, String::new(), String::new(), true, entry_id,
            self.settings.delete_after_paste.load(Ordering::Relaxed), Some(rich), None,
            Some(destination), expected,
        ).await
    }
}
