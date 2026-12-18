use crate::app_state::{AppDataDir, SessionHistory};
use crate::database::DbState;
use crate::error::AppResult;
use tauri::{AppHandle, Manager, State};
use tiez_core::services::entries;

#[tauri::command]
pub fn toggle_clipboard_pin(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    app_data_dir: State<'_, AppDataDir>,
    id: i64,
    is_pinned: bool,
) -> AppResult<i64> {
    entries::toggle_clipboard_pin(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        &app_data_dir,
        id,
        is_pinned,
    )
}

#[tauri::command]
pub fn update_tags(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    app_data_dir: State<'_, AppDataDir>,
    id: i64,
    tags: Vec<String>,
) -> AppResult<i64> {
    entries::update_tags(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        &app_data_dir,
        id,
        tags,
    )
}

#[tauri::command]
pub async fn add_manual_item(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    content: String,
    content_type: String,
    tags: Vec<String>,
) -> AppResult<i64> {
    entries::add_manual_item(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        content,
        content_type,
        tags,
    )
    .await
}

#[tauri::command]
pub async fn update_item_content(
    app_handle: AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    id: i64,
    new_content: String,
) -> AppResult<()> {
    entries::update_item_content(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        id,
        new_content,
    )
    .await
}
