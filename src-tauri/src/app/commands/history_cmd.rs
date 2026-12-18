use crate::app_state::{AppDataDir, SessionHistory};
use crate::database::DbState;
use crate::domain::models::ClipboardEntry;
use crate::error::AppResult;
use tauri::{AppHandle, Manager, State};
use tiez_core::services::history;

#[tauri::command]
pub fn get_clipboard_history(
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    limit: i32,
    offset: i32,
    content_type: Option<String>,
    include_all_session: Option<bool>,
) -> AppResult<Vec<ClipboardEntry>> {
    history::get_clipboard_history(
        &state,
        &session,
        limit,
        offset,
        content_type,
        include_all_session,
    )
}

#[tauri::command]
pub fn search_clipboard_history(
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    search_term: String,
    limit: i32,
    tag_only: Option<bool>,
) -> AppResult<Vec<ClipboardEntry>> {
    history::search_clipboard_history(&state, &session, search_term, limit, tag_only)
}

#[tauri::command]
pub fn delete_clipboard_entry(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    app_data: State<'_, AppDataDir>,
    id: i64,
) -> AppResult<()> {
    history::delete_clipboard_entry(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        &app_data,
        id,
    )
}

#[tauri::command]
pub fn clear_clipboard_history(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    app_data: State<'_, AppDataDir>,
) -> AppResult<()> {
    history::clear_clipboard_history(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        &app_data,
    )
}

#[tauri::command]
pub fn get_tag_items(state: State<'_, DbState>, tag: String) -> AppResult<Vec<ClipboardEntry>> {
    history::get_tag_items(&state, tag)
}

#[tauri::command]
pub fn get_all_tags_info(
    state: State<'_, DbState>,
) -> AppResult<std::collections::HashMap<String, i32>> {
    history::get_all_tags_info(&state)
}

#[tauri::command]
pub fn rename_tag_globally(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    old_name: String,
    new_name: String,
) -> AppResult<()> {
    history::rename_tag_globally(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        old_name,
        new_name,
    )
}

#[tauri::command]
pub fn delete_tag_from_all(
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    app_data: State<'_, AppDataDir>,
    tag_name: String,
) -> AppResult<()> {
    history::delete_tag_from_all(&state, &session, &app_data, tag_name)
}

#[tauri::command]
pub fn create_new_tag(state: State<'_, DbState>, tag_name: String) -> AppResult<()> {
    history::create_new_tag(&state, tag_name)
}

#[tauri::command]
pub fn get_clipboard_content(
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    id: i64,
) -> AppResult<String> {
    history::get_clipboard_content(&state, &session, id)
}

#[tauri::command]
pub fn update_pinned_order(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    orders: Vec<(i64, i64)>,
) -> AppResult<()> {
    history::update_pinned_order(&app_handle.state::<tiez_core::Core>(), &state, orders)
}

#[tauri::command]
pub fn get_db_count(state: State<'_, DbState>) -> AppResult<i64> {
    history::get_db_count(&state)
}
