use crate::app_state::{AppDataDir, SessionHistory};
use crate::database::DbState;
use crate::domain::models::ClipboardEntry;
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::infrastructure::repository::tag_repo::TagRepository;
use crate::services::clipboard::{
    build_entry_preview, derive_rich_text_content, truncate_entry_for_ui,
};
use std::collections::HashSet;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};

pub(crate) fn prepare_panel_entry(mut item: ClipboardEntry) -> ClipboardEntry {
    if item.is_code_placeholder() {
        item.preview = "验证码 · 点击粘贴".into();
        return item;
    }
    normalize_rich_text_item_content(&mut item);
    let mut item = truncate_entry_for_ui(item);
    if matches!(item.content_type.as_str(), "text" | "code" | "url" | "rich_text") {
        item.preview = build_entry_preview(
            &item.content_type,
            &item.content,
            item.html_content.as_deref(),
        );
    }
    item
}

fn normalize_rich_text_item_content(item: &mut ClipboardEntry) {
    if item.content_type != "rich_text" {
        return;
    }

    let normalized = derive_rich_text_content(&item.content, item.html_content.as_deref());
    if !normalized.trim().is_empty() {
        item.content = normalized;
    }
}

pub fn get_clipboard_history(
    state: &DbState,
    session: &SessionHistory,
    limit: i32,
    offset: i32,
    content_type: Option<String>,
    include_all_session: Option<bool>,
) -> AppResult<Vec<ClipboardEntry>> {
    // 1. Get history from repository
    let mut history = state
        .repo
        .get_history(limit, offset, content_type.as_deref())?;

    let db_rows = history.len();
    // 2. Add session history items (non-persisted) ONLY on the first page
    if offset == 0 {
        let session_items = session.0.lock().unwrap();
        let mut seen = HashSet::new();
        if !session_items.is_empty() {
            seen.extend(history.iter().map(|item| item.id));
        }
        for item in session_items.iter().rev() {
            if let Some(ct) = content_type.as_deref() {
                if item.content_type != ct {
                    continue;
                }
            }
            // Avoid duplicates: if item is already in DB, it will have id > 0
            if item.id == 0 || seen.insert(item.id) {
                history.push(item.clone());
            }
        }
    }

    // 3. Apply stable sorting: Pinned -> Pinned Order -> Timestamp -> ID
    // This MUST match the repository's logic to maintain pagination stability
    // The repository already ordered persistent rows. Only a merged first
    // page can contain rows whose positions need to be recomputed.
    if history.len() != db_rows {
        history.sort_by(|a, b| {
            b.is_pinned
                .cmp(&a.is_pinned)
                .then_with(|| b.pinned_order.cmp(&a.pinned_order))
                .then_with(|| b.timestamp.cmp(&a.timestamp))
                .then_with(|| b.id.cmp(&a.id))
        });
    }

    // List pagination returns all bounded session-only rows alongside the DB page.
    // Native quick-paste callers retain the original merged limit by default.
    limit_history_page(&mut history, limit, include_all_session.unwrap_or(false));

    Ok(history.into_iter().map(prepare_panel_entry).collect())
}

fn limit_history_page(history: &mut Vec<ClipboardEntry>, limit: i32, include_all_session: bool) {
    let limit = limit.max(0) as usize;
    if include_all_session {
        let mut db_count = 0;
        history.retain(|item| {
            if item.id < 0 {
                return true;
            }
            db_count += 1;
            db_count <= limit
        });
    } else {
        history.truncate(limit);
    }
}

#[cfg(test)]
mod history_page_tests {
    use super::limit_history_page;
    use crate::domain::models::ClipboardEntry;

    fn entry(id: i64) -> ClipboardEntry {
        ClipboardEntry {
            id,
            content_type: "text".to_string(),
            content: format!("entry {id}"),
            html_content: None,
            source_app: "test".to_string(),
            source_app_path: None,
            timestamp: id,
            preview: String::new(),
            is_pinned: false,
            tags: Vec::new(),
            use_count: 0,
            is_external: false,
            pinned_order: 0,
            file_preview_exists: true,
        }
    }

    #[test]
    fn full_session_page_retains_every_session_row_and_db_lookahead() {
        let mut history: Vec<_> = (-200..0).chain(1..=82).map(entry).collect();
        limit_history_page(&mut history, 81, true);
        assert_eq!(history.iter().filter(|item| item.id < 0).count(), 200);
        assert_eq!(history.iter().filter(|item| item.id > 0).count(), 81);
        assert_eq!(history.last().unwrap().id, 81);
    }

    #[test]
    fn native_merged_limit_remains_unchanged() {
        let mut history: Vec<_> = (-200..0).chain(1..=81).map(entry).collect();
        limit_history_page(&mut history, 10, false);
        assert_eq!(history.len(), 10);
        assert!(history.iter().all(|item| item.id < 0));
    }

    #[test]
    fn converted_session_ids_count_toward_the_db_limit() {
        let mut history = vec![entry(-3), entry(1), entry(-2), entry(2), entry(3)];
        limit_history_page(&mut history, 2, true);
        assert_eq!(history.iter().map(|item| item.id).collect::<Vec<_>>(), vec![-3, 1, -2, 2]);
    }
}

pub fn search_clipboard_history(
    state: &DbState, session: &SessionHistory, search_term: String, limit: i32, tag_only: Option<bool>,
) -> AppResult<Vec<ClipboardEntry>> {
    search_clipboard_history_with_status(state, session, search_term, limit, tag_only).map(|(entries, _)| entries)
}

pub fn search_clipboard_history_with_status(
    state: &DbState,
    session: &SessionHistory,
    search_term: String,
    limit: i32,
    tag_only: Option<bool>,
) -> AppResult<(Vec<ClipboardEntry>, bool)> {
    search_interruptible(state, session, search_term, limit, tag_only.unwrap_or(false), &Arc::default())
}

pub(crate) fn search_interruptible(
    state: &DbState, session: &SessionHistory, search_term: String, limit: i32,
    is_tag_only: bool, cancel: &Arc<AtomicBool>,
) -> AppResult<(Vec<ClipboardEntry>, bool)> {
    let (mut history, incomplete) = state.repo.search_interruptible(&search_term, limit, is_tag_only, cancel)?;

    if cancel.load(Ordering::Acquire) { return Ok((Vec::new(), false)); }
    let term = search_term.trim().to_lowercase();
    if term.is_empty() || limit <= 0 { return Ok((Vec::new(), incomplete)); }
    let session_items = session.0.lock()?;
    let mut seen = HashSet::new();
    if !session_items.is_empty() {
        seen.extend(history.iter().map(|item| item.id));
    }
    for item in session_items.iter().rev() {
        if cancel.load(Ordering::Acquire) { return Ok((Vec::new(), false)); }
        if item.source_app == super::clipboard::CODE_SOURCE && session_items.is_privacy_pending(item.id) { continue; }
        let matches = if is_tag_only {
            item.tags.iter().any(|t| t.to_lowercase().contains(&term))
        } else {
            item.content.to_lowercase().contains(&term)
                || item.source_app.to_lowercase().contains(&term)
                || item.tags.iter().any(|t| t.to_lowercase().contains(&term))
        };

        if matches && (item.id == 0 || seen.insert(item.id)) {
            history.push(item.clone());
        }
    }
    drop(session_items);

    history.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));
    if history.len() > limit as usize {
        history.truncate(limit as usize);
    }

    let mut cards = Vec::with_capacity(history.len());
    for entry in history {
        if cancel.load(Ordering::Acquire) { return Ok((Vec::new(), false)); }
        cards.push(prepare_panel_entry(entry));
    }
    Ok((cards, incomplete))
}

pub fn delete_clipboard_entry(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    app_data: &AppDataDir,
    id: i64,
) -> AppResult<()> {
    {
        let mut session_items = session.0.lock().unwrap();
        session_items.retain(|item| item.id != id);
    }

    if id > 0 {
        let data_dir = deletion_directory(app_data)?;
        state.repo.delete(id, Some(&data_dir))?;
    }
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    crate::services::clipboard::invalidate_capture_dedup();
    Ok(())
}

fn deletion_directory(app_data: &AppDataDir) -> AppResult<std::path::PathBuf> {
    // The directory is fixed for the lifetime of this Core. Release its
    // mutex before acquiring any repository locks or inspecting attachments.
    app_data.0.lock().map(|path| path.clone())
        .map_err(|_| AppError::Internal("无法读取当前数据目录。".into()))
}

pub fn clear_clipboard_history(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    app_data: &AppDataDir,
) -> AppResult<()> {
    {
        let mut session_items = session.0.lock().unwrap();
        let code = session_items.code.as_ref().map(|c| c.id);
        session_items.retain(|item| code != Some(item.id) && (item.is_pinned || !item.tags.is_empty()));
    }
    let data_dir = deletion_directory(app_data)?;
    state.repo.clear(Some(&data_dir)).map_err(AppError::from)?;
    crate::services::clipboard::invalidate_capture_dedup();
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(())
}

pub fn get_tag_items(state: &DbState, tag: String) -> AppResult<Vec<ClipboardEntry>> {
    let mut history = state
        .tag_repo
        .get_entries_by_tag(&tag)
        .map_err(AppError::from)?;

    for item in &mut history {
        normalize_rich_text_item_content(item);

        if (item.content_type == "text"
            || item.content_type == "code"
            || item.content_type == "url"
            || item.content_type == "rich_text")
            && item.content.chars().count() > 50000
        {
            item.content = format!(
                "{}... [Content Truncated]",
                item.content.chars().take(50000).collect::<String>()
            );
        }

        if item.content_type == "text"
            || item.content_type == "code"
            || item.content_type == "url"
            || item.content_type == "rich_text"
        {
            item.preview = build_entry_preview(
                &item.content_type,
                &item.content,
                item.html_content.as_deref(),
            );
        }
    }

    Ok(history)
}

pub fn get_all_tags_info(
    state: &DbState,
) -> AppResult<std::collections::HashMap<String, i32>> {
    state.tag_repo.get_all_with_counts().map_err(AppError::from)
}

#[derive(Clone, Debug)]
pub struct GlobalTagEdit {
    pub name: String,
    persisted: crate::infrastructure::repository::tag_repo::GlobalTagRevision,
    session: Vec<ClipboardEntry>,
}

fn session_tag_entries(session: &SessionHistory, name: &str) -> AppResult<Vec<ClipboardEntry>> {
    let session = session.0.lock()?;
    Ok(session.iter().filter(|entry| entry.tags.iter().any(|tag| tag == name)).cloned().collect())
}

pub fn global_tag_edit(state: &DbState, session: &SessionHistory, name: &str) -> AppResult<GlobalTagEdit> {
    Ok(GlobalTagEdit {
        name: name.to_owned(),
        persisted: state.tag_repo.global_revision(name)?,
        session: session_tag_entries(session, name)?,
    })
}

pub fn apply_global_tag_edit(core: &crate::Core, edit: &GlobalTagEdit, rename_to: Option<&str>) -> AppResult<bool> {
    if session_tag_entries(&core.session, &edit.name)? != edit.session {
        return Err(AppError::Validation("编辑期间关联会话记录已改变，请刷新后重试。".into()));
    }
    if let Some(name) = rename_to {
        core.db.tag_repo.rename_checked(&edit.persisted, name)?;
    } else {
        let directory = core.data_dir.0.lock()?.clone();
        core.db.tag_repo.delete_globally_checked(&edit.persisted, Some(&directory))?;
        crate::services::clipboard::invalidate_capture_dedup();
    }
    let mut items = core.session.0.lock()?;
    let mut conflict = false;
    items.retain_mut(|entry| {
        if !entry.tags.contains(&edit.name) { return true; }
        if !edit.session.iter().any(|old| old == entry) {
            conflict = true;
            return true;
        }
        let Some(name) = rename_to else { return false; };
        for tag in &mut entry.tags {
            if *tag == edit.name { *tag = name.to_owned(); }
        }
        entry.tags = crate::database::clean_tags(&entry.tags);
        true
    });
    Ok(conflict)
}

pub fn rename_tag_globally(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    old_name: String,
    new_name: String,
) -> AppResult<()> {
    let new_name = new_name.trim();
    rename_tag_then_update_session(session, &old_name, new_name, || {
        state
            .tag_repo
            .rename(&old_name, new_name)
            .map_err(AppError::from)
    })?;
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(())
}

fn rename_tag_then_update_session<F>(
    session: &SessionHistory,
    old_name: &str,
    new_name: &str,
    rename_in_repository: F,
) -> AppResult<()>
where
    F: FnOnce() -> AppResult<()>,
{
    rename_in_repository()?;
    let mut session_items = session.0.lock().unwrap();
    for item in session_items.iter_mut() {
        for tag in &mut item.tags {
            if tag == old_name {
                *tag = new_name.to_string();
            }
        }
        item.tags.sort();
        item.tags.dedup();
    }
    Ok(())
}

fn delete_tag_then_update_session<F>(
    session: &SessionHistory,
    tag_name: &str,
    delete_from_repository: F,
) -> AppResult<()>
where
    F: FnOnce() -> AppResult<()>,
{
    delete_from_repository()?;
    let mut session_items = session.0.lock().unwrap();
    session_items.retain(|item| !item.tags.iter().any(|tag| tag == tag_name));
    Ok(())
}

pub fn delete_tag_from_all(
    state: &DbState,
    session: &SessionHistory,
    app_data: &AppDataDir,
    tag_name: String,
) -> AppResult<()> {
    let data_dir = deletion_directory(app_data)?;
    delete_tag_then_update_session(session, &tag_name, || {
        state.tag_repo.delete_globally(&tag_name, Some(&data_dir)).map_err(AppError::from)
    })?;
    crate::services::clipboard::invalidate_capture_dedup();
    Ok(())
}

pub fn create_new_tag(state: &DbState, tag_name: String) -> AppResult<()> {
    state.tag_repo.create(&tag_name).map_err(AppError::from)
}

pub fn get_clipboard_content(
    state: &DbState,
    session: &SessionHistory,
    id: i64,
) -> AppResult<String> {
    {
        let session_items = session.0.lock().unwrap();
        if let Some(item) = session_items.iter().find(|i| i.id == id) {
            if item.source_app == super::clipboard::CODE_SOURCE && session_items.is_privacy_pending(id) {
                return Ok(item.preview.clone());
            }
            if item.content_type == "rich_text" {
                let normalized =
                    derive_rich_text_content(&item.content, item.html_content.as_deref());
                if !normalized.trim().is_empty() {
                    return Ok(normalized);
                }
            }
            return Ok(item.content.clone());
        }
    }

    if let Some((content, content_type, html_content)) = state
        .repo
        .get_entry_content_with_html(id)
        .map_err(AppError::from)?
    {
        if content_type == "rich_text" {
            let normalized = derive_rich_text_content(&content, html_content.as_deref());
            if !normalized.trim().is_empty() {
                return Ok(normalized);
            }
        }
        return Ok(content);
    }

    Err(AppError::Validation("条目已移除，请刷新后重试。".to_string()))
}

pub fn update_pinned_order(
    core: &crate::Core,
    state: &DbState,
    orders: Vec<(i64, i64)>,
) -> AppResult<()> {
    state
        .repo
        .update_pinned_order(orders)
        .map_err(AppError::from)?;
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(())
}

pub fn get_db_count(state: &DbState) -> AppResult<i64> {
    state.repo.get_count().map_err(AppError::from)
}

#[cfg(test)]
mod tests {
    use super::{delete_tag_then_update_session, rename_tag_then_update_session};
    use crate::app_state::SessionHistory;
    use crate::domain::models::ClipboardEntry;
    use crate::error::AppError;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[test]
    fn failed_global_tag_rename_keeps_session_tags_then_success_merges_them() {
        let entry = ClipboardEntry {
            id: -1,
            content_type: "text".to_string(),
            content: "session item".to_string(),
            html_content: None,
            source_app: "test".to_string(),
            timestamp: 1,
            preview: "session item".to_string(),
            is_pinned: false,
            tags: vec!["ordinary".to_string(), "Password".to_string()],
            use_count: 0,
            is_external: false,
            pinned_order: 0,
            source_app_path: None,
            file_preview_exists: true,
        };
        let session = SessionHistory(Mutex::new(VecDeque::from([entry]).into()));
        let failed = rename_tag_then_update_session(&session, "ordinary", "Password", || {
            Err(AppError::Internal("repository failed".to_string()))
        });
        assert!(failed.is_err());
        assert_eq!(
            session.0.lock().expect("read failed rename")[0].tags,
            vec!["ordinary", "Password"]
        );
        rename_tag_then_update_session(&session, "ordinary", "Password", || Ok(()))
            .expect("successful rename");
        assert_eq!(
            session.0.lock().expect("read merged rename")[0].tags,
            vec!["Password"]
        );
    }

    #[test]
    fn failed_global_tag_delete_keeps_session_history_consistent() {
        let entry = ClipboardEntry {
            id: -1,
            content_type: "text".to_string(),
            content: "session item".to_string(),
            html_content: None,
            source_app: "test".to_string(),
            timestamp: 1,
            preview: "session item".to_string(),
            is_pinned: false,
            tags: vec!["remove-me".to_string()],
            use_count: 0,
            is_external: false,
            pinned_order: 0,
            source_app_path: None,
            file_preview_exists: true,
        };
        let session = SessionHistory(Mutex::new(VecDeque::from([entry]).into()));

        let result = delete_tag_then_update_session(&session, "remove-me", || {
            Err(AppError::Internal("repository failed".to_string()))
        });

        assert!(result.is_err());
        let items = session.0.lock().expect("lock retained session");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].tags, vec!["remove-me"]);
    }
}
