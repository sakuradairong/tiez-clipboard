//! In-process panel operations. Keep database and session references together.
use crate::domain::models::ClipboardEntry;
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::error::AppResult;
use crate::services::{clipboard_ops, entries, history, settings};
use crate::Core;
use std::sync::atomic::Ordering;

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

    /// Use the returned ID: pinning or tagging can persist a session-only entry.
    pub fn pin(&self, id: i64, pinned: bool) -> AppResult<i64> {
        entries::toggle_clipboard_pin(self, &self.db, &self.session, &self.data_dir, id, pinned)
    }

    pub fn reorder_pins(&self, orders: Vec<(i64, i64)>) -> AppResult<()> {
        history::update_pinned_order(self, &self.db, orders)
    }

    pub fn set_tags(&self, id: i64, tags: Vec<String>) -> AppResult<i64> {
        entries::update_tags(self, &self.db, &self.session, &self.data_dir, id, tags)
    }

    pub fn delete(&self, id: i64) -> AppResult<()> {
        history::delete_clipboard_entry(self, &self.db, &self.session, &self.data_dir, id)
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
    ) -> AppResult<()> {
        clipboard_ops::copy_to_clipboard_for_panel(
            self, &self.db, &self.session, String::new(), String::new(), true, entry_id,
            self.settings.delete_after_paste.load(Ordering::Relaxed), Some(rich), None,
            Some(destination),
        ).await
    }
}
