use crate::app_state::PasteQueue;
use crate::error::AppResult;
use tauri::{Manager, State};
use tiez_core::services::paste_queue;

#[tauri::command]
pub fn get_paste_queue(state: State<'_, PasteQueue>) -> Vec<i64> {
    paste_queue::get_paste_queue(&state)
}

#[tauri::command]
pub fn set_paste_queue(
    app_handle: tauri::AppHandle,
    state: State<'_, PasteQueue>,
    item_ids: Vec<i64>,
) -> AppResult<()> {
    paste_queue::set_paste_queue(&app_handle.state::<tiez_core::Core>(), &state, item_ids)
}

#[tauri::command]
pub async fn paste_next_step(app_handle: tauri::AppHandle) {
    paste_queue::paste_next_step(&app_handle.state::<tiez_core::Core>()).await
}
