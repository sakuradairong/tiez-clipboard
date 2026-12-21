use crate::app_state::{AppDataDir, SessionHistory};
use crate::database::{self, clean_tags, DbState};
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::infrastructure::repository::tag_repo::TagRepository;

fn truncate_chars_with_suffix(text: &str, max_chars: usize, suffix: &str) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut = text
        .char_indices()
        .nth(max_chars)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&text[..cut]);
    out.push_str(suffix);
    out
}

pub fn toggle_clipboard_pin(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    app_data_dir: &AppDataDir,
    id: i64,
    is_pinned: bool,
) -> AppResult<i64> {
    if id > 0 {
        let conn = state.conn.lock().map_err(|err| AppError::Database(err.to_string()))?;
        state.repo.toggle_pin_with_conn(&conn, id, is_pinned)?;
        drop(conn);
        core.host.publish(crate::Event::ClipboardChanged);
        core.host.publish(crate::Event::SyncRequested);
        return Ok(id);
    }

    if !is_pinned {
        let mut items = session.0.lock().map_err(|err| AppError::Internal(err.to_string()))?;
        let item = items.iter_mut().find(|item| item.id == id)
            .ok_or_else(|| AppError::Validation("Session clipboard entry is missing".into()))?;
        item.is_pinned = false;
        drop(items);
        core.host.publish(crate::Event::ClipboardChanged);
        return Ok(id);
    }

    let original = session_snapshot(session, id)?;
    let data_dir = app_data_dir.0.lock().map_err(|err| AppError::Internal(err.to_string()))?.clone();
    let new_id = {
        let mut conn = state.conn.lock().map_err(|err| AppError::Database(err.to_string()))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let new_id = state.repo.save_with_conn(&tx, &original, Some(&data_dir))?;
        state.repo.toggle_pin_with_conn(&tx, new_id, true)?;
        tx.commit()?;
        new_id
    };
    let replaced = remove_confirmed_session_copy(session, &original)?;
    if replaced {
        core.host.publish(crate::Event::ClipboardRemoved(id));
    }
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(if replaced { new_id } else { id })
}

fn session_snapshot(session: &SessionHistory, id: i64) -> AppResult<database::ClipboardEntry> {
    session.0.lock().map_err(|err| AppError::Internal(err.to_string()))?.iter()
        .find(|item| item.id == id).cloned()
        .ok_or_else(|| AppError::Validation("Session clipboard entry is missing".into()))
}

fn remove_confirmed_session_copy(session: &SessionHistory, original: &database::ClipboardEntry) -> AppResult<bool> {
    let mut items = session.0.lock().map_err(|err| AppError::Internal(err.to_string()))?;
    if let Some(index) = items.iter().position(|item| item.id == original.id && item == original) {
        items.remove(index);
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn update_tags(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    app_data_dir: &AppDataDir,
    id: i64,
    tags: Vec<String>,
) -> AppResult<i64> {
    let tags = clean_tags(&tags);
    if id < 0 {
        let original = session_snapshot(session, id)?;
        let mut item = original.clone();
        item.tags = tags;
        let data_dir = app_data_dir.0.lock().map_err(|err| AppError::Internal(err.to_string()))?.clone();
        let new_id = state.repo.save(&item, Some(&data_dir))?;
        let replaced = remove_confirmed_session_copy(session, &original)?;
        if replaced {
            core.host.publish(crate::Event::ClipboardRemoved(id));
        }
        core.host.publish(crate::Event::ClipboardChanged);
        core.host.publish(crate::Event::SyncRequested);
        return Ok(if replaced { new_id } else { id });
    }
    state.tag_repo.update_entry_tags(id, tags).map_err(AppError::from)?;
    core.host.publish(crate::Event::SyncRequested);
    Ok(id)
}

pub async fn add_manual_item(
    core: &crate::Core,
    state: &DbState,
    content: String,
    content_type: String,
    tags: Vec<String>,
) -> AppResult<i64> {
    let preview = truncate_chars_with_suffix(&content, 200, "...");

    let entry = database::ClipboardEntry {
        id: 0,
        content_type,
        content,
        html_content: None,
        source_app: "Manual".to_string(),
        source_app_path: None,
        timestamp: chrono::Utc::now().timestamp_millis(),
        preview,
        is_pinned: false,
        tags,
        use_count: 0,
        is_external: false,
        pinned_order: 0,
        file_preview_exists: true,
    };

    let app_data_dir = &core.data_dir;
    let data_dir = app_data_dir.0.lock().unwrap().clone();
    let new_id = state.repo.save(&entry, Some(&data_dir))?;
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(new_id)
}

pub async fn update_item_content(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    id: i64,
    new_content: String,
) -> AppResult<()> {
    let preview = truncate_chars_with_suffix(&new_content, 500, "...");

    {
        let mut session_items = session.0.lock().unwrap();
        if let Some(item) = session_items.iter_mut().find(|i| i.id == id) {
            item.content = new_content.clone();
            item.preview = preview.clone();
        }
    }

    state
        .repo
        .update_entry_content(id, &new_content, &preview)
        .map_err(AppError::from)?;
    core.host.publish(crate::Event::ClipboardChanged);
    core.host.publish(crate::Event::SyncRequested);
    Ok(())
}
