use crate::app_state::AppDataDir;
use crate::database::DbState;
use crate::error::AppResult;
use tauri::State;
use tiez_core::services::backup;
pub use tiez_core::services::backup::apply_pending_restore;
use tiez_core::services::backup::BackupInfo;

#[tauri::command]
pub fn create_backup(
    state: State<'_, DbState>,
    app_data: State<'_, AppDataDir>,
    destination: String,
) -> AppResult<BackupInfo> {
    backup::create_backup(&state, &app_data, destination, env!("CARGO_PKG_VERSION"))
}

#[tauri::command]
pub fn inspect_backup(path: String) -> AppResult<BackupInfo> {
    backup::inspect_backup(path)
}

#[tauri::command]
pub fn schedule_backup_restore(
    app_data: State<'_, AppDataDir>,
    path: String,
) -> AppResult<BackupInfo> {
    backup::schedule_backup_restore(&app_data, path)
}
