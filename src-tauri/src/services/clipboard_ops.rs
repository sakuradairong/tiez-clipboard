use crate::app_state::SessionHistory;
use crate::database::DbState;
use crate::error::AppResult;
use tauri::{Manager, State};
use tiez_core::services::clipboard_ops;
pub use tiez_core::services::clipboard_ops::{read_plain_text_exact, set_plain_text_from_app};

#[tauri::command]
pub async fn copy_to_clipboard(
    app_handle: tauri::AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    content: String,
    content_type: String,
    paste: bool,
    id: i64,
    delete_after_use: bool,
    paste_with_format: Option<bool>,
    move_to_top: Option<bool>,
) -> AppResult<()> {
    clipboard_ops::copy_to_clipboard(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        content,
        content_type,
        paste,
        id,
        delete_after_use,
        paste_with_format,
        move_to_top,
    )
    .await
}

#[tauri::command]
pub async fn paste_text_directly(app_handle: tauri::AppHandle, content: String) -> AppResult<()> {
    clipboard_ops::paste_text_directly(&app_handle.state::<tiez_core::Core>(), content).await
}

#[tauri::command]
pub async fn paste_content_transiently(
    app_handle: tauri::AppHandle,
    state: State<'_, DbState>,
    session: State<'_, SessionHistory>,
    content: String,
    content_type: String,
    id: i64,
    paste_with_format: Option<bool>,
) -> AppResult<()> {
    clipboard_ops::paste_content_transiently(
        &app_handle.state::<tiez_core::Core>(),
        &state,
        &session,
        content,
        content_type,
        id,
        paste_with_format,
    )
    .await
}

#[tauri::command]
pub fn paste_latest_rich(app_handle: tauri::AppHandle) {
    let core = app_handle.state::<tiez_core::Core>().inner().clone();
    tauri::async_runtime::spawn(async move {
        clipboard_ops::paste_latest(&core, true, false).await;
    });
}

#[tauri::command]
pub fn paste_latest_plain(app_handle: tauri::AppHandle) {
    let core = app_handle.state::<tiez_core::Core>().inner().clone();
    tauri::async_runtime::spawn(async move {
        clipboard_ops::paste_latest(&core, false, true).await;
    });
}

pub async fn paste_history_item_by_index(
    app_handle: tauri::AppHandle,
    index: usize,
) -> AppResult<bool> {
    clipboard_ops::paste_history_item_by_index(&app_handle.state::<tiez_core::Core>(), index).await
}
