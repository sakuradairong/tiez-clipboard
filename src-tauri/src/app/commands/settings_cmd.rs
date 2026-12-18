use crate::app_state::SettingsState;
use crate::database::DbState;
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, State};

use tiez_core::services::settings::{self, normalize_quick_paste_modifier};

fn update_hotkey_setting(
    app_handle: &AppHandle,
    slot: &std::sync::Mutex<String>,
    key: &str,
    hotkey: String,
) -> AppResult<()> {
    let previous = slot
        .lock()
        .map_err(|e| AppError::Internal(e.to_string()))?
        .clone();
    *slot.lock().map_err(|e| AppError::Internal(e.to_string()))? = hotkey.clone();

    let db = app_handle.state::<DbState>();
    if let Err(error) = db.settings_repo.set(key, &hotkey) {
        *slot.lock().map_err(|e| AppError::Internal(e.to_string()))? = previous;
        return Err(AppError::from(error));
    }

    if let Err(registration_error) =
        crate::app::commands::hotkey_cmd::sync_registered_hotkeys(app_handle)
    {
        *slot.lock().map_err(|e| AppError::Internal(e.to_string()))? = previous.clone();
        let persistence_rollback = db.settings_repo.set(key, &previous);
        let registration_rollback =
            crate::app::commands::hotkey_cmd::sync_registered_hotkeys(app_handle);
        if let Err(error) = persistence_rollback {
            return Err(AppError::Internal(format!(
                "{registration_error}; failed to restore setting: {error}"
            )));
        }
        if let Err(error) = registration_rollback {
            return Err(AppError::Internal(format!(
                "{registration_error}; failed to restore hotkeys: {error}"
            )));
        }
        return Err(registration_error);
    }
    Ok(())
}

#[tauri::command]
pub fn set_sequential_mode(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    enabled: bool,
) -> AppResult<()> {
    let previous = state.sequential_mode.load(Ordering::Relaxed);
    state.sequential_mode.store(enabled, Ordering::Relaxed);
    let db = app_handle.state::<DbState>();
    if let Err(error) = db
        .settings_repo
        .set("app.sequential_mode", &enabled.to_string())
    {
        state.sequential_mode.store(previous, Ordering::Relaxed);
        return Err(AppError::from(error));
    }
    if let Err(registration_error) =
        crate::app::commands::hotkey_cmd::sync_registered_hotkeys(&app_handle)
    {
        state.sequential_mode.store(previous, Ordering::Relaxed);
        let persistence_rollback = db
            .settings_repo
            .set("app.sequential_mode", &previous.to_string());
        let registration_rollback =
            crate::app::commands::hotkey_cmd::sync_registered_hotkeys(&app_handle);
        if let Err(error) = persistence_rollback {
            return Err(AppError::Internal(format!(
                "{registration_error}; failed to restore setting: {error}"
            )));
        }
        if let Err(error) = registration_rollback {
            return Err(AppError::Internal(format!(
                "{registration_error}; failed to restore hotkeys: {error}"
            )));
        }
        return Err(registration_error);
    }
    Ok(())
}

#[tauri::command]
pub fn set_sequential_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.sequential_paste_hotkey,
        "app.sequential_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_rich_paste_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.rich_paste_hotkey,
        "app.rich_paste_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_plain_paste_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.plain_paste_hotkey,
        "app.plain_paste_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_search_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.search_hotkey,
        "app.search_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_relay_send_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.relay_send_hotkey,
        "app.relay_send_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_relay_fetch_hotkey(
    app_handle: AppHandle,
    state: State<'_, SettingsState>,
    hotkey: String,
) -> AppResult<()> {
    update_hotkey_setting(
        &app_handle,
        &state.relay_fetch_hotkey,
        "app.relay_fetch_hotkey",
        hotkey,
    )
}

#[tauri::command]
pub fn set_deduplication(
    app_handle: AppHandle,
    state: State<'_, crate::app_state::SettingsState>,
    enabled: bool,
) {
    let _ = settings::set_deduplication(&state, &app_handle.state::<DbState>(), enabled);
}

#[tauri::command]
pub fn save_setting(
    app_handle: AppHandle,
    db_state: State<'_, DbState>,
    settings_state: State<'_, crate::app_state::SettingsState>,
    key: String,
    value: String,
) -> AppResult<()> {
    if key == "app.custom_background" {
        // The picker only authorizes the file for this process; keep the
        // asset protocol grant alive for the current session too (#5).
        crate::app::asset_scope::authorize_custom_background_file(&app_handle, &value)?;
    }
    settings::save_setting(&db_state, &settings_state, key, value)
}

#[tauri::command]
pub fn save_appearance_settings(
    app_handle: AppHandle,
    db_state: State<'_, DbState>,
    settings: HashMap<String, String>,
) -> AppResult<()> {
    settings::save_appearance_settings(&db_state, settings, |background| {
        crate::app::asset_scope::authorize_custom_background_file(&app_handle, background)
    })
}

#[tauri::command]
pub fn set_ignore_blur(ignore: bool) {
    crate::IGNORE_BLUR.store(ignore, Ordering::Relaxed);
}

#[tauri::command]
pub fn set_window_pinned(app_handle: AppHandle, state: State<'_, DbState>, pinned: bool) {
    crate::WINDOW_PINNED.store(pinned, Ordering::Relaxed);
    if let Some(window) = app_handle.get_webview_window("main") {
        let _ = window.set_always_on_top(pinned);
        let _ = window.set_focusable(false);
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
            };
            if let Ok(hwnd) = window.hwnd() {
                unsafe {
                    let ex_style = GetWindowLongPtrW(HWND(hwnd.0), GWL_EXSTYLE);
                    let _ = SetWindowLongPtrW(
                        HWND(hwnd.0),
                        GWL_EXSTYLE,
                        ex_style | WS_EX_NOACTIVATE.0 as isize,
                    );
                }
            }
        }
    }
    let _ = state
        .settings_repo
        .set("app.window_pinned", &pinned.to_string());
}

#[tauri::command]
pub fn get_settings(
    app_handle: AppHandle,
    state: State<'_, DbState>,
) -> AppResult<std::collections::HashMap<String, String>> {
    let mut settings = settings::get_settings(&state)?;

    if let Some(background) = settings.get("app.custom_background").cloned() {
        if let Err(error) =
            crate::app::asset_scope::authorize_custom_background_file(&app_handle, &background)
        {
            // Preserve the saved path in SQLite so a temporarily unavailable
            // drive can recover later, but keep this webview on the safe
            // default background and surface the reason to the user.
            settings.insert("app.custom_background".to_string(), String::new());
            settings.insert(
                "runtime.custom_background_error".to_string(),
                error.to_string(),
            );
        }
    }
    Ok(settings)
}

#[tauri::command]
pub fn set_file_server_auto_close(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_file_server_auto_close(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_file_transfer_auto_open(db_state: State<'_, DbState>, enabled: bool) -> AppResult<()> {
    settings::set_file_transfer_auto_open(&db_state, enabled)
}

#[tauri::command]
pub fn set_arrow_key_selection(
    state: State<'_, crate::app_state::SettingsState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_arrow_key_selection(&state, enabled)
}

#[tauri::command]
pub fn set_persistence(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_persistence(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_capture_files(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_capture_files(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_capture_rich_text(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_capture_rich_text(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_auto_copy_file(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_auto_copy_file(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_silent_start(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_silent_start(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_delete_after_paste(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_delete_after_paste(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_privacy_protection(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_privacy_protection(&state, &db_state, enabled)
}

#[tauri::command]
pub fn set_privacy_protection_kinds(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    kinds: Vec<String>,
) -> AppResult<()> {
    settings::set_privacy_protection_kinds(&state, &db_state, kinds)
}

#[tauri::command]
pub fn set_privacy_protection_custom_rules(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    rules: String,
) -> AppResult<()> {
    settings::set_privacy_protection_custom_rules(&state, &db_state, rules)
}

#[tauri::command]
pub fn set_cleanup_rules(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    rules: String,
) -> AppResult<()> {
    settings::set_cleanup_rules(&state, &db_state, rules)
}

#[tauri::command]
pub fn set_app_cleanup_policies(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    policies: String,
) -> AppResult<()> {
    settings::set_app_cleanup_policies(&state, &db_state, policies)
}

#[tauri::command]
pub fn set_sound_enabled(
    state: State<'_, crate::app_state::SettingsState>,
    db_state: State<'_, DbState>,
    enabled: bool,
) -> AppResult<()> {
    settings::set_sound_enabled(&state, &db_state, enabled)
}

#[tauri::command]
pub fn get_mqtt_status() -> bool {
    crate::services::mqtt_sub::get_mqtt_status()
}

#[tauri::command]
pub fn get_mqtt_running() -> bool {
    crate::services::mqtt_sub::get_mqtt_running()
}

#[tauri::command]
pub fn restart_mqtt_client(app_handle: AppHandle) {
    crate::services::mqtt_sub::restart_mqtt_client(app_handle)
}

#[tauri::command]
pub fn get_cloud_sync_status() -> crate::services::cloud_sync::CloudSyncStatus {
    crate::services::cloud_sync::get_cloud_sync_status()
}

#[tauri::command]
pub fn restart_cloud_sync_client(app_handle: AppHandle) {
    crate::services::cloud_sync::restart_cloud_sync_client(app_handle);
}

#[tauri::command]
pub fn request_cloud_sync(app_handle: AppHandle) {
    crate::services::cloud_sync::request_cloud_sync(app_handle);
}

#[tauri::command]
pub async fn cloud_sync_now(
    app_handle: AppHandle,
) -> AppResult<crate::services::cloud_sync::CloudSyncStatus> {
    crate::services::cloud_sync::cloud_sync_now(app_handle).await
}

#[tauri::command]
pub fn reset_settings(
    app: AppHandle,
    state: State<'_, DbState>,
    settings_state: State<'_, crate::app_state::SettingsState>,
) -> AppResult<()> {
    use crate::database::seed_defaults;

    #[cfg(not(feature = "portable"))]
    crate::services::relay_key::clear()?;
    state.settings_repo.clear().map_err(AppError::from)?;
    {
        let conn = state.conn.lock().unwrap();
        seed_defaults(&conn).map_err(AppError::from)?;
    }

    let machine_id = crate::app::system::get_machine_id();
    let new_id = format!("{}-0000-0000-0000-000000000000", machine_id);
    state
        .settings_repo
        .set("app.anon_id", &new_id)
        .map_err(AppError::from)?;

    let main_hotkey = state
        .settings_repo
        .get("app.hotkey")
        .unwrap_or(Some("Alt+C".to_string()))
        .unwrap_or("Alt+C".to_string());
    let sequential_mode = state
        .settings_repo
        .get("app.sequential_mode")
        .unwrap_or(Some("false".to_string()))
        .map(|v| v == "true")
        .unwrap_or(false);
    let seq_hotkey = state
        .settings_repo
        .get("app.sequential_hotkey")
        .unwrap_or(Some("Alt+V".to_string()))
        .unwrap_or("Alt+V".to_string());
    let rich_hotkey = state
        .settings_repo
        .get("app.rich_paste_hotkey")
        .unwrap_or(Some("Ctrl+Shift+Z".to_string()))
        .unwrap_or("Ctrl+Shift+Z".to_string());
    let plain_hotkey = state
        .settings_repo
        .get("app.plain_paste_hotkey")
        .unwrap_or(Some(String::new()))
        .unwrap_or_default();
    let search_hotkey = state
        .settings_repo
        .get("app.search_hotkey")
        .unwrap_or(Some("Alt+F".to_string()))
        .unwrap_or("Alt+F".to_string());
    let relay_send_hotkey = state
        .settings_repo
        .get("app.relay_send_hotkey")
        .unwrap_or(Some(String::new()))
        .unwrap_or_default();
    let relay_fetch_hotkey = state
        .settings_repo
        .get("app.relay_fetch_hotkey")
        .unwrap_or(Some(String::new()))
        .unwrap_or_default();
    let quick_paste_modifier = state
        .settings_repo
        .get("app.quick_paste_modifier")
        .unwrap_or(Some("disabled".to_string()))
        .unwrap_or("disabled".to_string());

    settings_state
        .sequential_mode
        .store(sequential_mode, Ordering::Relaxed);
    {
        let mut guard = settings_state.main_hotkey.lock().unwrap();
        *guard = main_hotkey.clone();
    }
    {
        let mut guard = settings_state.sequential_paste_hotkey.lock().unwrap();
        *guard = seq_hotkey.clone();
    }
    {
        let mut guard = settings_state.rich_paste_hotkey.lock().unwrap();
        *guard = rich_hotkey.clone();
    }
    if let Ok(mut guard) = settings_state.plain_paste_hotkey.lock() {
        *guard = plain_hotkey.clone();
    }
    {
        let mut guard = settings_state.search_hotkey.lock().unwrap();
        *guard = search_hotkey.clone();
    }
    {
        let mut guard = settings_state.relay_send_hotkey.lock().unwrap();
        *guard = relay_send_hotkey;
    }
    {
        let mut guard = settings_state.relay_fetch_hotkey.lock().unwrap();
        *guard = relay_fetch_hotkey;
    }
    {
        let mut guard = settings_state.quick_paste_modifier.lock().unwrap();
        *guard = normalize_quick_paste_modifier(&quick_paste_modifier).to_string();
    }
    {
        let mut guard = crate::global_state::HOTKEY_STRING.lock().unwrap();
        *guard = main_hotkey.clone();
    }

    crate::app::commands::hotkey_cmd::sync_registered_hotkeys(&app)
}

#[tauri::command]
pub fn set_tray_visible(
    app_handle: AppHandle,
    state: State<'_, crate::app_state::SettingsState>,
    visible: bool,
) -> AppResult<()> {
    state.hide_tray_icon.store(!visible, Ordering::Relaxed);
    if let Some(tray) = app_handle.tray_by_id("main_tray") {
        let _ = tray.set_visible(visible);
    }
    let db_state = app_handle.state::<DbState>();
    db_state
        .settings_repo
        .set("app.hide_tray_icon", &(!visible).to_string())
        .map_err(AppError::from)
}

#[tauri::command]
pub fn set_edge_docking(
    app_handle: AppHandle,
    state: State<'_, crate::app_state::SettingsState>,
    enabled: bool,
) -> AppResult<()> {
    state.edge_docking.store(enabled, Ordering::Relaxed);
    let db_state = app_handle.state::<DbState>();
    db_state
        .settings_repo
        .set("app.edge_docking", &enabled.to_string())
        .map_err(AppError::from)
}

#[tauri::command]
pub fn set_follow_mouse(
    app_handle: AppHandle,
    state: State<'_, crate::app_state::SettingsState>,
    enabled: bool,
) -> AppResult<()> {
    state.follow_mouse.store(enabled, Ordering::Relaxed);
    let db_state = app_handle.state::<DbState>();
    db_state
        .settings_repo
        .set("app.follow_mouse", &enabled.to_string())
        .map_err(AppError::from)
}
