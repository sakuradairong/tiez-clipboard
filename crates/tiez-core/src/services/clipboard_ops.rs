// Clipboard operations module
use crate::app_state::SessionHistory;
use crate::database::{calc_image_hash_from_rgba, is_text_type, DbState};
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use crate::services::clipboard::{
    attach_rich_image_fallback, attach_rich_named_formats,
    capture_preserved_named_formats_from_clipboard, clipboard_image_fallback_data_url,
    extract_animated_image_data_url_from_html, extract_first_image_data_url_from_html,
    parse_cf_html, split_rich_html_and_image_fallback, split_rich_html_and_named_formats,
};
#[cfg(not(target_os = "windows"))]
use base64::{engine::general_purpose, Engine as _};
use chrono::Utc;
use regex::Regex;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::AttachThreadInput;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
};

#[derive(Clone, PartialEq, Eq)]
enum ClipboardSnapshot {
    Empty,
    Text { text: String, html: Option<String> },
    Image { data_url: String },
    Files { paths: Vec<String> },
}

#[cfg(any(not(target_os = "windows"), test))]
fn should_restore_direct_text_clipboard(
    paste_succeeded: bool,
    current: &ClipboardSnapshot,
    temporary: &ClipboardSnapshot,
) -> bool {
    paste_succeeded && current == temporary
}

fn resolve_rich_image_fallback_bytes(payload: &str) -> Option<Vec<u8>> {
    let value = payload.trim();
    let (header, _) = value.split_once(',')?;
    if !header.starts_with("data:image/") || !header.ends_with(";base64") { return None; }
    let bytes = crate::database::decode_image_payload(value)?;
    crate::database::bounded_image_format(&bytes)?;
    Some(bytes)
}

#[cfg(target_os = "windows")]
fn capture_clipboard_snapshot() -> ClipboardSnapshot {
    #[cfg(target_os = "windows")]
    unsafe {
        if let Some(files) =
            crate::infrastructure::windows_api::win_clipboard::get_clipboard_files()
        {
            if !files.is_empty() {
                return ClipboardSnapshot::Files { paths: files };
            }
        }
    }

    let text = arboard::Clipboard::new()
        .ok()
        .and_then(|mut clipboard| clipboard.get_text().ok())
        .filter(|value| !value.is_empty());

    #[cfg(target_os = "windows")]
    {
        if let Some(text_value) = text.clone() {
            if let Some(html_raw) = unsafe {
                crate::infrastructure::windows_api::win_clipboard::get_clipboard_raw_format(
                    "HTML Format",
                )
            } {
                if let Some(html) =
                    parse_cf_html(&html_raw).filter(|value| !value.trim().is_empty())
                {
                    let html_animated_gif_fallback =
                        extract_animated_image_data_url_from_html(&html);
                    let mut html_to_store = html;

                    if let Some(data_url) =
                        html_animated_gif_fallback.or_else(clipboard_image_fallback_data_url)
                    {
                        html_to_store = attach_rich_image_fallback(&html_to_store, &data_url);
                    }

                    let preserved_named_formats =
                        capture_preserved_named_formats_from_clipboard(None);
                    if !preserved_named_formats.is_empty() {
                        html_to_store =
                            attach_rich_named_formats(&html_to_store, &preserved_named_formats);
                    }

                    return ClipboardSnapshot::Text {
                        text: text_value,
                        html: Some(html_to_store),
                    };
                }
            }
        }

        if let Some(data_url) = clipboard_image_fallback_data_url() {
            return ClipboardSnapshot::Image { data_url };
        }
    }

    if let Some(text_value) = text {
        return ClipboardSnapshot::Text {
            text: text_value,
            html: None,
        };
    }

    ClipboardSnapshot::Empty
}

#[cfg(not(target_os = "windows"))]
fn capture_clipboard_snapshot() -> ClipboardSnapshot {
    let mut clipboard = match arboard::Clipboard::new() {
        Ok(value) => value,
        Err(_) => return ClipboardSnapshot::Empty,
    };

    if let Ok(paths) = clipboard.get().file_list() {
        if !paths.is_empty() {
            return ClipboardSnapshot::Files {
                paths: paths
                    .into_iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect(),
            };
        }
    }

    let text = clipboard.get_text().ok().filter(|value| !value.is_empty());
    {
        use clipboard_rs::{Clipboard as _, ClipboardContext};
        if let Ok(context) = ClipboardContext::new() {
            if let Ok(html) = context.get_html() {
                if !html.trim().is_empty() {
                    return ClipboardSnapshot::Text {
                        text: text.clone().unwrap_or_default(),
                        html: Some(html),
                    };
                }
            }
        }
    }

    if let Ok(image) = clipboard.get_image() {
        if let Some(buffer) = image::RgbaImage::from_raw(
            image.width as u32,
            image.height as u32,
            image.bytes.into_owned(),
        ) {
            let mut png = Vec::new();
            if buffer
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
            {
                return ClipboardSnapshot::Image {
                    data_url: format!(
                        "data:image/png;base64,{}",
                        general_purpose::STANDARD.encode(png)
                    ),
                };
            }
        }
    }

    text.map_or(ClipboardSnapshot::Empty, |text| ClipboardSnapshot::Text {
        text,
        html: None,
    })
}

async fn restore_clipboard_snapshot(snapshot: ClipboardSnapshot) -> AppResult<()> {
    match snapshot {
        ClipboardSnapshot::Empty => {
            #[cfg(target_os = "windows")]
            unsafe {
                crate::infrastructure::windows_api::win_clipboard::clear_clipboard()
                    .map_err(AppError::Internal)?;
            }

            #[cfg(not(target_os = "windows"))]
            {
                let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
                clipboard
                    .clear()
                    .map_err(|e| AppError::Internal(format!("Clipboard error: {}", e)))?;
            }

            Ok(())
        }
        ClipboardSnapshot::Text { text, html } => {
            if let Some(html_content) = html {
                prepare_clipboard_payload(&text, "rich_text", Some(&html_content), true).await
            } else {
                prepare_clipboard_payload(&text, "text", None, false).await
            }
        }
        ClipboardSnapshot::Image { data_url } => {
            prepare_clipboard_payload(&data_url, "image", None, false).await
        }
        ClipboardSnapshot::Files { paths } => {
            prepare_clipboard_payload(&paths.join("\n"), "file", None, false).await
        }
    }
}

#[cfg(target_os = "windows")]
use crate::infrastructure::windows_api::window_tracker::PasteTarget;

#[cfg(target_os = "windows")]
#[derive(Clone, Debug)]
pub struct PanelPaste {
    target: PasteTarget,
    panel: usize,
    sequence: std::sync::Arc<std::sync::atomic::AtomicU32>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(not(target_os = "windows"))]
type PanelPaste = ();

#[cfg(target_os = "windows")]
impl PanelPaste {
    pub fn new(
        target: PasteTarget, panel: usize, sequence: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self { target, panel, sequence: std::sync::Arc::new(sequence.into()), cancelled }
    }

    fn validate(&self, valid: bool) -> AppResult<()> {
        if valid && !self.cancelled.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(AppError::Validation(
                "目标窗口或输入焦点已改变，未继续粘贴。请在目标窗口重新唤出面板。".into(),
            ))
        }
    }

    fn validate_input(&self) -> AppResult<()> {
        use windows::Win32::System::DataExchange::GetClipboardOwner;
        use crate::infrastructure::windows_api::win_clipboard::ClipboardWrite;

        self.check().map_err(AppError::Validation)?;
        if unsafe { GetClipboardOwner() }.ok() != Some(self.owner()) {
            return Err(AppError::Validation("系统剪贴板已变化，未继续粘贴。".into()));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl crate::infrastructure::windows_api::win_clipboard::ClipboardWrite for PanelPaste {
    fn owner(&self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(self.panel as _)
    }

    fn check(&self) -> Result<(), String> {
        self.validate(self.target.is_foreground()).map_err(|err| match err {
            AppError::Validation(message) => message,
            other => other.to_string(),
        })?;
        let sequence = crate::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number();
        if sequence == 0 || sequence != self.sequence.load(Ordering::Acquire) {
            return Err("系统剪贴板已变化，未继续粘贴。".into());
        }
        Ok(())
    }

    fn written(&self, sequence: u32) {
        self.sequence.store(sequence, Ordering::Release);
    }
}

pub async fn copy_to_clipboard(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    content: String,
    content_type: String,
    paste: bool,
    id: i64,
    delete_after_use: bool,
    paste_with_format: Option<bool>,
    move_to_top: Option<bool>,
) -> AppResult<()> {
    copy_to_clipboard_for_panel(
        core, state, session, content, content_type, paste, id,
        delete_after_use, paste_with_format, move_to_top, None, None,
    ).await
}

pub(crate) async fn copy_to_clipboard_for_panel(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    mut content: String,
    content_type: String,
    paste: bool,
    id: i64,
    delete_after_use: bool,
    paste_with_format: Option<bool>,
    move_to_top: Option<bool>,
    panel_paste: Option<PanelPaste>,
    expected: Option<crate::panel::DetailSnapshot>,
) -> AppResult<()> {
    println!(
        "[DEBUG] copy_to_clipboard called: id={}, paste={}, content_type={}, content_len={}",
        id,
        paste,
        content_type,
        content.len()
    );

    let mut html_content: Option<String> = None;
    #[cfg(target_os = "windows")]
    if let Some(destination) = &panel_paste {
        destination.validate(destination.target.is_foreground())?;
    }

    // 0. Resolve full content if ID is provided and content is placeholder/truncated
    let mut current_type = content_type;
    if let Some(expected) = expected.as_ref() {
        if expected.entry.id != id || !expected.same_revision(&core.entry_snapshot(id)?) {
            return Err(AppError::Validation("条目已更改，请重新打开详情。".into()));
        }
        content = expected.entry.content.clone();
        html_content = expected.entry.html_content.clone();
        current_type = expected.entry.content_type.clone();
    } else if id != 0 {
        if id > 0 {
            // Fetch from Database
            if let Ok(Some((full_content, ctype, html))) =
                state.repo.get_entry_content_with_html(id)
            {
                content = full_content;
                html_content = html;
                current_type = ctype;
            } else if panel_paste.is_some() {
                return Err(AppError::Validation("无法读取原条目，请刷新历史后再试。".into()));
            }
        } else {
            // Fetch from Session
            let session_items = session.0.lock().unwrap();
            if let Some(item) = session_items.iter().find(|i| i.id == id) {
                content = item.content.clone();
                html_content = item.html_content.clone();
                current_type = item.content_type.clone();
            } else if panel_paste.is_some() {
                return Err(AppError::Validation("原条目已经移除。".into()));
            }
        }
    }

    if current_type == "rich_text" {
        let normalized =
            crate::services::clipboard::derive_rich_text_content(&content, html_content.as_deref());
        if !normalized.trim().is_empty() {
            content = normalized;
        }
    }

    // 1. Handle Window Visibility and Focus
    if paste {
        #[cfg(target_os = "windows")]
        if let Some(destination) = &panel_paste {
            destination.validate(destination.target.is_foreground())?;
        }
        if panel_paste.is_none() {
            remember_recent_paste(core, &content, &current_type, html_content.as_deref());
            handle_window_focus_for_paste(core).await.map_err(|error| {
                clear_recent_paste_marker(core);
                error
            })?;
        }
    }

    // Synchronized paths are metadata, including when explicitly pasted.
    // Only locally captured file rows can grant a target a CF_HDROP path.
    let copy_type = if matches!(current_type.as_str(), "file" | "video") && id > 0 {
        let external = if let Some(snapshot) = expected.as_ref() {
            snapshot.entry.is_external && snapshot.entry.source_app != "云同步"
        } else {
            let conn = state.conn.lock().map_err(|err| AppError::Database(err.to_string()))?;
            conn.query_row(
                "SELECT is_external = 1 AND source_app != '云同步' FROM clipboard_history WHERE id = ? AND content_type = ?",
                rusqlite::params![id, current_type], |row| row.get::<_, bool>(0),
            )?
        };
        if external { current_type.as_str() } else { "text" }
    } else {
        current_type.as_str()
    };

    // 2. Copy to system clipboard
    let attachment_root = core.data_dir.0.lock().map_err(|err| AppError::Internal(err.to_string()))?.join("attachments");
    prepare_clipboard_payload_for_panel(
        &content,
        copy_type,
        html_content.as_deref(),
        paste_with_format
            .unwrap_or(current_type == "rich_text" && html_content.as_deref().is_some()),
        panel_paste.as_ref(),
        Some(&attachment_root),
    )
    .await.map_err(|error| {
        if paste && panel_paste.is_none() {
            clear_recent_paste_marker(core);
        }
        error
    })?;

    // 3. Perform paste action if requested
    if paste {
        perform_paste_action(
            core,
            state,
            id,
            delete_after_use,
            Some(&content),
            &current_type,
            html_content.as_deref(),
            move_to_top,
            panel_paste.as_ref(),
        )
        .await?;
    }

    Ok(())
}

pub async fn paste_text_directly(core: &crate::Core, content: String) -> AppResult<()> {
    if content.is_empty() {
        return Ok(());
    }

    #[cfg(not(target_os = "windows"))]
    let previous_clipboard = capture_clipboard_snapshot();

    #[cfg(not(target_os = "windows"))]
    remember_recent_paste(core, &content, "text", None);

    handle_window_focus_for_paste(core).await.map_err(|error| {
        clear_recent_paste_marker(core);
        error
    })?;

    #[cfg(not(target_os = "windows"))]
    prepare_clipboard_payload(&content, "text", None, false).await.map_err(|error| {
        clear_recent_paste_marker(core);
        error
    })?;

    #[cfg(not(target_os = "windows"))]
    let temporary_clipboard = capture_clipboard_snapshot();

    let paste_result = send_paste_keystroke("game_mode", Some(&content), Some("text"));

    if paste_result.is_err() {
        clear_recent_paste_marker(core);
    }

    if paste_result.is_ok() {
        hide_window_after_paste(core).await;
        play_paste_sound_if_enabled(core);
    }

    #[cfg(not(target_os = "windows"))]
    {
        #[cfg(target_os = "linux")]
        let restore_delay = std::time::Duration::from_millis(600);
        #[cfg(target_os = "macos")]
        let restore_delay = std::time::Duration::from_millis(250);
        tokio::time::sleep(restore_delay).await;

        let current_clipboard = capture_clipboard_snapshot();
        let restore_result = if should_restore_direct_text_clipboard(
            paste_result.is_ok(),
            &current_clipboard,
            &temporary_clipboard,
        ) {
            restore_clipboard_snapshot(previous_clipboard).await
        } else {
            Ok(())
        };

        paste_result?;
        restore_result?;
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    paste_result?;

    Ok(())
}

pub async fn paste_content_transiently(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    mut content: String,
    content_type: String,
    id: i64,
    paste_with_format: Option<bool>,
) -> AppResult<()> {
    let previous_clipboard = capture_clipboard_snapshot();
    let mut html_content: Option<String> = None;

    let mut current_type = content_type;
    if id != 0 {
        if id > 0 {
            if let Ok(Some((full_content, ctype, html))) =
                state.repo.get_entry_content_with_html(id)
            {
                content = full_content;
                html_content = html;
                current_type = ctype;
            }
        } else {
            let session_items = session.0.lock().unwrap();
            if let Some(item) = session_items.iter().find(|i| i.id == id) {
                content = item.content.clone();
                html_content = item.html_content.clone();
                current_type = item.content_type.clone();
            }
        }
    }

    if current_type == "rich_text" {
        let normalized =
            crate::services::clipboard::derive_rich_text_content(&content, html_content.as_deref());
        if !normalized.trim().is_empty() {
            content = normalized;
        }
    }

    remember_recent_paste(
        core,
        &content,
        &current_type,
        html_content.as_deref(),
    );
    handle_window_focus_for_paste(core).await.map_err(|error| {
        clear_recent_paste_marker(core);
        error
    })?;

    prepare_clipboard_payload(
        &content,
        &current_type,
        html_content.as_deref(),
        paste_with_format
            .unwrap_or(current_type == "rich_text" && html_content.as_deref().is_some()),
    )
    .await.map_err(|error| {
        clear_recent_paste_marker(core);
        error
    })?;
    let temporary_clipboard = capture_clipboard_snapshot();

    let paste_result = perform_paste_action(
        core,
        state,
        id,
        false,
        Some(&content),
        &current_type,
        html_content.as_deref(),
        None,
        None,
    )
    .await;

    #[cfg(target_os = "linux")]
    let restore_delay = std::time::Duration::from_millis(600);
    #[cfg(not(target_os = "linux"))]
    let restore_delay = std::time::Duration::from_millis(250);
    tokio::time::sleep(restore_delay).await;

    // Do not overwrite a clipboard value created by the target application or
    // by the user while the transient paste was in flight.
    let restore_result = if capture_clipboard_snapshot() == temporary_clipboard {
        restore_clipboard_snapshot(previous_clipboard).await
    } else {
        Ok(())
    };

    paste_result?;
    restore_result?;

    Ok(())
}

pub async fn paste_history_item_by_index(
    core: &crate::Core,
    index: usize,
) -> AppResult<bool> {
    let history = crate::services::history::get_clipboard_history(
        &core.db,
        &core.session,
        (index + 1) as i32,
        0,
        None,
        None,
    )?;

    let Some(item) = history.get(index).cloned() else {
        return Ok(false);
    };

    // Only allow quick paste for pinned items
    if !item.is_pinned {
        return Ok(false);
    }

    let delete_after_use = {
        let settings = &core.settings;
        settings.delete_after_paste.load(Ordering::Relaxed)
    };

    copy_to_clipboard(
        core,
        &core.db,
        &core.session,
        item.content,
        item.content_type,
        true,
        item.id,
        delete_after_use,
        Some(false),
        None,
    )
    .await?;

    Ok(true)
}

async fn handle_window_focus_for_paste(core: &crate::Core) -> AppResult<()> {
    // 1. Only restore focus if our window actually took focus; avoids unnecessary focus flips
    // that can force fullscreen apps into windowed mode.
    if core.host.panel_focused() {
        #[cfg(target_os = "windows")]
        restore_focus_before_paste(core).await?;
        #[cfg(not(target_os = "windows"))]
        let _ = restore_focus_before_paste(core).await;
    }

    // 2. Then handle the specific visibility logic based on pinned state
    if core.host.panel_pinned() {
        // In pinned mode, stay visible but ensure window does NOT have focus
        core.host.disable_panel_focus();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    } else {
        // In auto-hide mode, hide the window now
        core.host.hide_panel(false);
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    Ok(())
}

async fn restore_focus_before_paste(_core: &crate::Core) -> AppResult<()> {
    let last_hwnd_val = crate::LAST_ACTIVE_HWND.load(Ordering::Relaxed);
    if last_hwnd_val == 0 {
        return Err(AppError::Internal(
            "No last active window captured".to_string(),
        ));
    }

    {
        #[cfg(target_os = "windows")]
        let target_hwnd = HWND(last_hwnd_val as _);
        #[cfg(target_os = "windows")]
        unsafe {
            if _core.host.panel_hwnd() == Some(last_hwnd_val) {
                return Err(AppError::Internal(
                    "粘贴已中止：目标窗口是 TieZ，历史记录已保留".to_string(),
                ));
            }
            if !IsWindowVisible(target_hwnd).as_bool() {
                return Err(AppError::Internal(
                    "Target window is no longer visible".to_string(),
                ));
            }

            let fg_hwnd = GetForegroundWindow();
            if fg_hwnd.0 != target_hwnd.0 {
                let fg_thread_id = GetWindowThreadProcessId(fg_hwnd, None);
                let target_thread_id = GetWindowThreadProcessId(target_hwnd, None);

                if fg_thread_id != 0 && target_thread_id != 0 && fg_thread_id != target_thread_id {
                    let _ = AttachThreadInput(fg_thread_id, target_thread_id, true);
                    let _ = SetForegroundWindow(target_hwnd);
                    if IsIconic(target_hwnd).as_bool() {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                            target_hwnd,
                            windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                        );
                    }
                    let _ = windows::Win32::UI::WindowsAndMessaging::BringWindowToTop(target_hwnd);
                    let _ = AttachThreadInput(fg_thread_id, target_thread_id, false);
                } else {
                    let _ = SetForegroundWindow(target_hwnd);
                    if IsIconic(target_hwnd).as_bool() {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                            target_hwnd,
                            windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                        );
                    }
                    let _ = windows::Win32::UI::WindowsAndMessaging::BringWindowToTop(target_hwnd);
                }
            }
        }
    }

    // Settling time for Windows to process focus change msg
    // Increased to 150ms for heavy games/apps
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    #[cfg(target_os = "windows")]
    unsafe {
        validate_restored_paste_focus(last_hwnd_val, GetForegroundWindow().0 as usize)?;
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
fn validate_restored_paste_focus(target: usize, foreground: usize) -> AppResult<()> {
    if target != 0 && foreground == target {
        Ok(())
    } else {
        Err(AppError::Internal(
            "粘贴已中止：无法恢复目标窗口焦点，历史记录已保留".to_string(),
        ))
    }
}

fn calculate_content_hash(content: &str) -> (u64, u64) {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut hasher = DefaultHasher::new();
    normalized.hash(&mut hasher);
    let content_hash = hasher.finish();

    let current_time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    (content_hash, current_time)
}

pub fn read_plain_text_exact() -> AppResult<String> {
    let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
    clipboard.get_text().map_err(AppError::from)
}

pub async fn set_plain_text_from_app(content: &str) -> AppResult<()> {
    prepare_clipboard_payload(content, "text", None, false).await
}

pub async fn prepare_clipboard_payload(
    content: &str,
    content_type: &str,
    html_content: Option<&str>,
    paste_with_format: bool,
) -> AppResult<()> {
    prepare_clipboard_payload_for_panel(content, content_type, html_content, paste_with_format, None, None).await
}

async fn prepare_clipboard_payload_for_panel(
    content: &str,
    content_type: &str,
    html_content: Option<&str>,
    paste_with_format: bool,
    panel_paste: Option<&PanelPaste>,
    attachment_root: Option<&std::path::Path>,
) -> AppResult<()> {
    let (content_hash, current_time) = calculate_content_hash(content);
    let rich_alt_hash = if paste_with_format {
        html_content
            .map(crate::services::clipboard::repair_html_fragment)
            .map(|html| calculate_content_hash(&html).0)
            .unwrap_or(0)
    } else {
        0
    };
    // Guarded writes have a TieZ clipboard-owner HWND. The monitor can
    // recognize those writes without treating a coincidentally equal user
    // copy as an echo of an operation that may still be cancelled.
    if panel_paste.is_none() {
        crate::LAST_APP_SET_HASH.store(content_hash, Ordering::SeqCst);
        crate::LAST_APP_SET_HASH_ALT.store(rich_alt_hash, Ordering::SeqCst);
        crate::LAST_APP_SET_IMAGE_VISUAL_HASH.store(0, Ordering::SeqCst);
        crate::LAST_APP_SET_TIMESTAMP.store(current_time, Ordering::SeqCst);
    }

    copy_content_to_system_clipboard(
        content,
        content_type,
        html_content,
        paste_with_format,
        content_hash,
        current_time,
        panel_paste,
        attachment_root,
    )
    .await
}

async fn copy_content_to_system_clipboard(
    content: &str,
    content_type: &str,
    html_content: Option<&str>,
    paste_with_format: bool,
    content_hash: u64,
    current_time: u64,
    panel_paste: Option<&PanelPaste>,
    attachment_root: Option<&std::path::Path>,
) -> AppResult<()> {
    #[cfg(target_os = "windows")]
    let guard = panel_paste.map(|paste| paste as &dyn crate::infrastructure::windows_api::win_clipboard::ClipboardWrite);
    match content_type {
        "image" | "video" | "file" => {
            if panel_paste.is_none() && content_hash == 0 {
                crate::LAST_APP_SET_HASH.store(1, Ordering::SeqCst);
            }

            let image_path = content_type == "image" && std::path::Path::new(content).is_absolute();
            let file_paths = content_type != "image" && !content.is_empty()
                && content.lines().all(|line| std::path::Path::new(line).is_absolute());
            if image_path || file_paths {
                if content_type == "image" {
                    // For image type with local path, read pixels for better compatibility with chat apps
                    let path = std::path::Path::new(content);
                    let managed = attachment_root.filter(|root| path.parent() == Some(*root)
                        && crate::managed_file::managed_image_name(path));
                    let source = if let Some(root) = managed {
                        crate::managed_file::open_image_source(root, path).ok().and_then(|file| {
                            crate::services::clipboard::read_bounded_image_file(
                                file, crate::database::MAX_ENCODED_IMAGE_BYTES as u64, false,
                            )
                        })
                    } else {
                        crate::services::clipboard::bounded_file_image(content, false)
                    };
                    let (_, bytes) = source.ok_or_else(|| AppError::Validation("图片文件无法读取或超过尺寸限制。".into()))?;
                    let (primary_hash, secondary_hash, visual_hash) =
                        copy_image_bytes_to_clipboard(bytes, current_time, panel_paste, None)?;
                    if panel_paste.is_none() {
                        record_image_copy(primary_hash, secondary_hash, visual_hash);
                    }
                } else {
                    #[cfg(target_os = "windows")]
                    unsafe {
                        crate::infrastructure::windows_api::win_clipboard::set_clipboard_files(
                            content.lines().map(str::to_string).collect(),
                            guard,
                        )
                        .map_err(AppError::Validation)?;
                    }

                    #[cfg(not(target_os = "windows"))]
                    {
                        let paths: Vec<std::path::PathBuf> = content
                            .lines()
                            .filter(|path| !path.trim().is_empty())
                            .map(std::path::PathBuf::from)
                            .collect();
                        let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
                        clipboard.set().file_list(&paths).map_err(AppError::from)?;
                    }
                }
            } else if content_type == "image" {
                let b64_data = if content.starts_with("data:image") {
                    content.split(',').nth(1).unwrap_or(content)
                } else {
                    content
                };

                let bytes = crate::database::decode_image_payload(b64_data)
                    .ok_or_else(|| AppError::Validation("图片数据无法读取或超过大小限制。".into()))?;

                let (primary_hash, secondary_hash, visual_hash) =
                    copy_image_bytes_to_clipboard(bytes, current_time, panel_paste, None)?;
                if panel_paste.is_none() {
                    record_image_copy(primary_hash, secondary_hash, visual_hash);
                }
            } else {
                return Err(AppError::Validation("文件列表包含无效路径，无法以文件格式粘贴。".into()));
            }
        }
        ct if ct == "rich_text" || (paste_with_format && html_content.is_some()) => {
            if let Some(html) = html_content {
                if paste_with_format {
                    #[cfg(not(target_os = "windows"))]
                    {
                        let (html_without_named_formats, _) =
                            split_rich_html_and_named_formats(html);
                        let (clean_html, _) =
                            split_rich_html_and_image_fallback(&html_without_named_formats);
                        let html_for_paste = if clean_html.trim().is_empty() {
                            html_without_named_formats
                        } else {
                            clean_html
                        };
                        let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
                        clipboard
                            .set_html(html_for_paste, Some(content.to_string()))
                            .map_err(AppError::from)?;
                    }

                    #[cfg(target_os = "windows")]
                    {
                        let (html_without_named_formats, preserved_named_formats) =
                            split_rich_html_and_named_formats(html);
                        let (clean_html, fallback_image_data_url) =
                            split_rich_html_and_image_fallback(&html_without_named_formats);
                        let html_for_paste = if clean_html.trim().is_empty() {
                            html_without_named_formats.as_str()
                        } else {
                            clean_html.as_str()
                        };
                        let cf_html = generate_cf_html(html_for_paste);
                        let has_pasteable_rich_text =
                            !html_for_paste.trim().is_empty() || !content.trim().is_empty();

                        // Preview-only image fallbacks must not dominate paste when HTML exists.
                        let rich_image_bytes = if has_pasteable_rich_text {
                            None
                        } else {
                            fallback_image_data_url
                                .as_deref()
                                .and_then(resolve_rich_image_fallback_bytes)
                                .or_else(|| {
                                    extract_first_image_data_url_from_html(html_for_paste).and_then(
                                        |data_url| resolve_rich_image_fallback_bytes(&data_url),
                                    )
                                })
                        };

                        if let Some(bytes) = rich_image_bytes {
                            let (primary_hash, secondary_hash, visual_hash) =
                                copy_image_bytes_to_clipboard(bytes, current_time, panel_paste,
                                    Some((content, &cf_html, &preserved_named_formats)))?;
                            if panel_paste.is_none() {
                                record_image_copy(primary_hash, secondary_hash, visual_hash);
                            }
                        } else {
                            unsafe {
                                crate::infrastructure::windows_api::win_clipboard::set_clipboard_text_and_html(
                                    content, &cf_html, &preserved_named_formats, guard,
                                ).map_err(AppError::Validation)?;
                            }
                        }

                    }
                } else {
                    copy_text_with_retry(content, panel_paste).await?;
                }
            } else {
                copy_text_with_retry(content, panel_paste).await?;
            }
        }
        _ => {
            copy_text_with_retry(content, panel_paste).await?;
        }
    }

    Ok(())
}

fn record_image_copy(primary_hash: u64, secondary_hash: u64, visual_hash: u64) {
    crate::LAST_APP_SET_HASH.store(primary_hash, Ordering::SeqCst);
    crate::LAST_APP_SET_HASH_ALT.store(secondary_hash, Ordering::SeqCst);
    crate::LAST_APP_SET_IMAGE_VISUAL_HASH.store(visual_hash, Ordering::SeqCst);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn clear_recent_paste_marker(core: &crate::Core) {
    let queue_state = &core.paste_queue;
    let mut queue = queue_state.0.lock().unwrap();
    queue.last_action_was_paste = false;
    queue.last_pasted_content = None;
    queue.last_pasted_fingerprint = None;
    queue.last_paste_timestamp_ms = 0;
}

pub(crate) fn remember_recent_paste(
    core: &crate::Core,
    content: &str,
    content_type: &str,
    html_content: Option<&str>,
) {
    let fingerprint = crate::services::clipboard::build_clipboard_text_fingerprint(
        content_type,
        content,
        html_content,
    );
    let queue_state = &core.paste_queue;
    let mut queue = queue_state.0.lock().unwrap();
    queue.last_action_was_paste = true;
    queue.last_pasted_content = Some(content.to_string());
    queue.last_pasted_fingerprint = if fingerprint.is_empty() {
        None
    } else {
        Some(fingerprint)
    };
    queue.last_paste_timestamp_ms = now_ms();
}

fn generate_cf_html(html: &str) -> String {
    static BODY_OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static BODY_CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();

    let body_open_re = BODY_OPEN_RE.get_or_init(|| Regex::new(r"(?is)<body\b[^>]*>").unwrap());
    let body_close_re = BODY_CLOSE_RE.get_or_init(|| Regex::new(r"(?is)</body\s*>").unwrap());
    let html_tag_re = HTML_TAG_RE.get_or_init(|| Regex::new(r"(?is)<html\b").unwrap());

    let wrap_with_body = |fragment: &str| {
        format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n</head>\n<body>\n<!--StartFragment-->{}<!--EndFragment-->\n</body>\n</html>",
            fragment
        )
    };

    let mut html_content = crate::services::clipboard::repair_html_fragment(html);
    let has_html_tag = html_tag_re.is_match(&html_content);
    let has_start = html_content.contains("<!--StartFragment-->");
    let has_end = html_content.contains("<!--EndFragment-->");

    if !has_html_tag {
        html_content = wrap_with_body(&html_content);
    } else if !(has_start && has_end) {
        if let Some(open_match) = body_open_re.find(&html_content) {
            let open_end = open_match.end();

            if !has_end {
                if let Some(close_match) = body_close_re.find(&html_content) {
                    if close_match.start() >= open_end {
                        html_content.insert_str(close_match.start(), "<!--EndFragment-->");
                    } else {
                        html_content.push_str("<!--EndFragment-->");
                    }
                } else {
                    html_content.push_str("<!--EndFragment-->");
                }
            }

            if !has_start {
                html_content.insert_str(open_end, "<!--StartFragment-->");
            }
        } else {
            html_content = wrap_with_body(&html_content);
        }
    }

    if !(html_content.contains("<!--StartFragment-->")
        && html_content.contains("<!--EndFragment-->"))
    {
        html_content = wrap_with_body(&html_content);
    }

    let header_template = "Version:1.0\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    let header_len = header_template.len();

    let start_html = header_len;
    let end_html = start_html + html_content.len();
    let start_fragment = start_html
        + html_content.find("<!--StartFragment-->").unwrap_or(0)
        + "<!--StartFragment-->".len();
    let end_fragment = start_html
        + html_content
            .find("<!--EndFragment-->")
            .unwrap_or(html_content.len());

    let header = format!(
        "Version:1.0\r\nStartHTML:{:0>10}\r\nEndHTML:{:0>10}\r\nStartFragment:{:0>10}\r\nEndFragment:{:0>10}\r\n",
        start_html,
        end_html,
        start_fragment,
        end_fragment
    );
    format!("{}{}", header, html_content)
}
fn is_gif_image_bytes(bytes: &[u8]) -> bool {
    bytes.len() > 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
}

fn is_animated_clipboard_image_bytes(bytes: &[u8]) -> bool {
    is_gif_image_bytes(bytes)
        || crate::services::clipboard::is_animated_webp_payload(bytes)
}

/// Decide whether the PNG clipboard format should accompany an image paste.
///
/// Many Windows apps prefer `PNG` / `image/png` over GIF/WebP named formats and
/// CF_HDROP. Attaching a first-frame PNG beside an animated image therefore
/// makes paste targets materialize a static PNG even when the history entry
/// still has the original animation.
fn should_attach_png_clipboard_format(is_animated: bool) -> bool {
    !is_animated
}

fn copy_image_bytes_to_clipboard(
    bytes: Vec<u8>, current_time: u64, panel_paste: Option<&PanelPaste>,
    text: Option<(&str, &str, &[crate::infrastructure::windows_api::win_clipboard::NamedClipboardFormat])>,
) -> AppResult<(u64, u64, u64)> {
    #[cfg(not(windows))]
    let _ = text;
    let is_animated = is_animated_clipboard_image_bytes(&bytes);

    let (width, height, raw_bytes) = {
        let img = crate::database::decode_bounded_image(&bytes)
            .ok_or_else(|| AppError::Validation("图片无法解码或超过尺寸限制。".into()))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        (w, h, img.into_raw())
    };

    if panel_paste.is_none() {
        crate::LAST_APP_SET_TIMESTAMP.store(current_time, Ordering::SeqCst);
    }

    let pixel_hash = {
        let mut hasher = DefaultHasher::new();
        raw_bytes.hash(&mut hasher);
        hasher.finish()
    };
    let visual_hash =
        calc_image_hash_from_rgba(width, height, &raw_bytes).unwrap_or(pixel_hash as i64) as u64;

    let gif_hash = if is_animated {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        Some(hasher.finish())
    } else {
        None
    };

    // PNG is a compatibility format for still images. Never attach it for
    // animated GIF/WebP pastes — see should_attach_png_clipboard_format.
    let mut png_buf: Vec<u8> = Vec::new();
    let png_payload = if should_attach_png_clipboard_format(is_animated) {
        let img = crate::database::decode_bounded_image(&bytes)
            .ok_or_else(|| AppError::Validation("图片无法解码或超过尺寸限制。".into()))?;
        img.write_to(
            &mut std::io::Cursor::new(&mut png_buf),
            image::ImageFormat::Png,
        )
        .map_err(|e| AppError::Internal(format!("编码 PNG 失败: {}", e)))?;
        Some(png_buf.as_slice())
    } else {
        None
    };

    let png_hash = if let Some(png_bytes) = png_payload {
        let mut hasher = DefaultHasher::new();
        png_bytes.hash(&mut hasher);
        hasher.finish()
    } else {
        0
    };

    #[cfg(target_os = "windows")]
    let gif_temp_path = unsafe {
        crate::infrastructure::windows_api::win_clipboard::set_clipboard_image_with_formats(
            crate::infrastructure::windows_api::win_clipboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: raw_bytes,
            },
            if is_animated { Some(&bytes) } else { None },
            png_payload,
            text,
            panel_paste.map(|paste| paste as &dyn crate::infrastructure::windows_api::win_clipboard::ClipboardWrite),
        )
        .map_err(AppError::Validation)?
    };

    #[cfg(not(target_os = "windows"))]
    {
        let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
        clipboard
            .set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Owned(raw_bytes),
            })
            .map_err(AppError::from)?;
    }

    #[cfg(target_os = "windows")]
    if let Some(path) = gif_temp_path {
        // Also hash the temp path to prevent echo on CF_HDROP
        let normalized = path.trim().replace("\r\n", "\n");
        let mut hasher = DefaultHasher::new();
        normalized.hash(&mut hasher);
        let path_hash = hasher.finish();
        return Ok((path_hash, gif_hash.unwrap_or(png_hash), visual_hash));
    }

    Ok((gif_hash.unwrap_or(png_hash), pixel_hash, visual_hash))
}

async fn copy_text_with_retry(content: &str, panel_paste: Option<&PanelPaste>) -> AppResult<()> {
    #[cfg(target_os = "windows")]
    if let Some(destination) = panel_paste {
        return unsafe {
            crate::infrastructure::windows_api::win_clipboard::set_clipboard_text(content, destination)
        }.map_err(AppError::Validation);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = panel_paste;
    println!("[DEBUG] Copying text to clipboard: {} chars", content.len());
    let mut retries = 3;
    while retries > 0 {
        let res = {
            let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
            clipboard.set_text(content.to_string())
        };

        match res {
            Ok(_) => {
                println!("[DEBUG] Text copied to clipboard successfully");
                return Ok(());
            }
            Err(_e) if retries > 1 => {
                retries -= 1;
                println!(
                    "[DEBUG] Clipboard set failed, retrying... ({} left)",
                    retries
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(e) => return Err(AppError::Internal(format!("Clipboard error: {}", e))),
        }
    }
    Ok(())
}

async fn perform_paste_action(
    core: &crate::Core,
    state: &DbState,
    id: i64,
    delete_after_use: bool,
    content: Option<&str>,
    content_type: &str,
    html_content: Option<&str>,
    move_to_top: Option<bool>,
    panel_paste: Option<&PanelPaste>,
) -> AppResult<()> {
    println!(
        "[DEBUG] perform_paste_action: pinned={}",
        core.host.panel_pinned()
    );

    // Settling time is now mostly handled in handle_window_focus_for_paste
    // But we add a small extra buffer here to be absolutely sure the focus is solid
    if panel_paste.is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }

    // Verify foreground window is not our window before pasting
    #[cfg(target_os = "windows")]
    let stole_focus = core.host.panel_hwnd() == Some(unsafe { GetForegroundWindow() }.0 as usize);
    #[cfg(not(target_os = "windows"))]
    let stole_focus = false;

    if stole_focus && panel_paste.is_none() {
        println!("[WARN] Clipboard window STOLE focus back, attempting one last restore...");
        restore_focus_before_paste(core).await.map_err(|error| {
            clear_recent_paste_marker(core);
            error
        })?;
    }

    // Get paste method from settings
    let paste_method = state
        .settings_repo
        .get("app.paste_method")
        .ok()
        .flatten()
        .unwrap_or_else(|| "shift_insert".to_string());

    // Send paste keystroke
    let result = (|| {
        #[cfg(target_os = "windows")]
        if let Some(destination) = panel_paste {
            destination.validate_input()?;
        }
        send_paste_keystroke_guarded(&paste_method, content, Some(content_type), panel_paste)
    })();
    result.map_err(|error| {
        if panel_paste.is_none() {
            clear_recent_paste_marker(core);
        }
        error
    })?;

    // Hide after paste if not pinned
    if panel_paste.is_none() {
        hide_window_after_paste(core).await;
    } else if let Some(content) = content {
        remember_recent_paste(core, content, content_type, html_content);
    }

    // Handle post-paste actions
    handle_post_paste_actions(core, state, id, delete_after_use, move_to_top);

    // Play sound if enabled
    play_paste_sound_if_enabled(core);

    Ok(())
}

async fn hide_window_after_paste(core: &crate::Core) {
    if core.host.panel_pinned() {
        // In pinned mode, keep window non-focusable and restore focus back to last app
        core.host.disable_panel_focus();
        let _ = restore_focus_before_paste(core).await;
        return;
    }

    if core.host.hide_panel(true) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[cfg(any(target_os = "windows", test))]
fn validate_paste_input_count(sent: u32, expected: usize) -> AppResult<()> {
    if sent as usize == expected {
        Ok(())
    } else {
        Err(AppError::Internal(format!(
            "粘贴输入被系统阻止或未完整发送（{}/{}），历史记录已保留",
            sent, expected
        )))
    }
}

#[cfg(target_os = "windows")]
unsafe fn send_paste_inputs(inputs: &[INPUT], pending_keys: &mut Vec<PasteKey>) -> AppResult<()> {
    let sent = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    let keys: Vec<_> = inputs
        .iter()
        .map(|input| {
            debug_assert_eq!(input.r#type, INPUT_KEYBOARD);
            let key = input.Anonymous.ki;
            (
                PasteKey {
                    virtual_key: key.wVk.0,
                    scan_code: key.wScan,
                    flags: key.dwFlags.0 & !KEYEVENTF_KEYUP.0,
                },
                key.dwFlags.0 & KEYEVENTF_KEYUP.0 != 0,
            )
        })
        .collect();
    track_accepted_paste_keys(pending_keys, &keys, sent);
    validate_paste_input_count(sent, inputs.len())
}

#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PasteKey {
    virtual_key: u16,
    scan_code: u16,
    flags: u32,
}

#[cfg(any(target_os = "windows", test))]
fn track_accepted_paste_keys(
    pending_keys: &mut Vec<PasteKey>,
    keys: &[(PasteKey, bool)],
    sent: u32,
) {
    for (key, is_key_up) in keys.iter().take(sent as usize) {
        if *is_key_up {
            pending_keys.retain(|pending| pending != key);
        } else if !pending_keys.contains(key) {
            pending_keys.push(*key);
        }
    }
}

#[cfg(target_os = "windows")]
fn paste_key_cleanup_inputs(pending_keys: &[PasteKey]) -> Vec<INPUT> {
    pending_keys
        .iter()
        .rev()
        .map(|key| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(key.virtual_key),
                    wScan: key.scan_code,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(
                        key.flags | KEYEVENTF_KEYUP.0,
                    ),
                    ..Default::default()
                },
            },
        })
        .collect()
}

pub fn send_paste_keystroke(
    method: &str,
    content: Option<&str>,
    content_type: Option<&str>,
) -> AppResult<()> {
    send_paste_keystroke_guarded(method, content, content_type, None)
}

fn send_paste_keystroke_guarded(
    method: &str,
    content: Option<&str>,
    content_type: Option<&str>,
    destination: Option<&PanelPaste>,
) -> AppResult<()> {
    #[cfg(not(target_os = "windows"))]
    let _ = destination;
    println!("[DEBUG] Sending paste keystroke using method: {}", method);
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, VK_CONTROL,
            VK_INSERT, VK_LWIN, VK_MENU, VK_RETURN, VK_RWIN, VK_SHIFT, VK_V,
        };

        use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // Do not synthesize releases for keys the user still holds.
        let modifiers = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN];
        for delay in [0, 15, 30, 45] {
            if delay > 0 { std::thread::sleep(std::time::Duration::from_millis(delay)); }
            if let Some(destination) = destination { destination.validate_input()?; }
            if !modifiers.iter().any(|key| GetAsyncKeyState(i32::from(key.0)) < 0) { break; }
            if delay == 45 {
                return Err(AppError::Validation("请松开 Ctrl、Shift、Alt 或 Windows 键，再重试粘贴。".into()));
            }
        }
        let send = |inputs: &[INPUT], pending: &mut Vec<PasteKey>| {
            if let Some(destination) = destination {
                destination.validate_input()?;
            }
            send_paste_inputs(inputs, pending)
        };
        let mut pending_keys = Vec::new();
        let can_type = matches!(content_type, Some("text" | "code" | "url" | "rich_text"));
        let effective_method = if method == "game_mode" && !can_type {
            "ctrl_v"
        } else {
            method
        };

        if destination.is_some() && matches!(effective_method, "ctrl_v" | "shift_insert") {
            let (modifier, key, key_flags) = if effective_method == "ctrl_v" {
                (VK_CONTROL, VK_V, Default::default())
            } else {
                (VK_SHIFT, VK_INSERT, KEYEVENTF_EXTENDEDKEY)
            };
            let scan = |key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY, flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT {
                    wScan: MapVirtualKeyW(key.0 as u32, MAPVK_VK_TO_VSC) as u16,
                    dwFlags: KEYEVENTF_SCANCODE | flags,
                    ..Default::default()
                } },
            };
            let inputs = [
                scan(modifier, Default::default()), scan(key, key_flags),
                scan(key, key_flags | KEYEVENTF_KEYUP), scan(modifier, KEYEVENTF_KEYUP),
            ];
            let result = send(&inputs, &mut pending_keys);
            if !pending_keys.is_empty() {
                let _ = send_paste_inputs(&paste_key_cleanup_inputs(&pending_keys), &mut Vec::new());
            }
            return result;
        }
        if destination.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let injection_result = (|| -> AppResult<()> {
            if effective_method == "ctrl_v" {
                let v_scan = MapVirtualKeyW(VK_V.0 as u32, MAPVK_VK_TO_VSC) as u16;
                let ctrl_scan = MapVirtualKeyW(VK_CONTROL.0 as u32, MAPVK_VK_TO_VSC) as u16;

                let inputs = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                wScan: ctrl_scan,
                                dwFlags: KEYEVENTF_SCANCODE,
                                ..Default::default()
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                wScan: v_scan,
                                dwFlags: KEYEVENTF_SCANCODE,
                                ..Default::default()
                            },
                        },
                    },
                ];
                send(&inputs, &mut pending_keys)?;
                std::thread::sleep(std::time::Duration::from_millis(50));

                let inputs_up = [
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                wScan: v_scan,
                                dwFlags: KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP,
                                ..Default::default()
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                wScan: ctrl_scan,
                                dwFlags: KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP,
                                ..Default::default()
                            },
                        },
                    },
                ];
                send(&inputs_up, &mut pending_keys)?;
            } else if effective_method == "game_mode" {
                if let Some(text) = content {
                    let target_hwnd = if let Some(destination) = destination {
                        destination.validate_input()?;
                        destination.target.window_handle()
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        GetForegroundWindow()
                    };
                    let target_thread = GetWindowThreadProcessId(target_hwnd, None);
                    let current_thread = windows::Win32::System::Threading::GetCurrentThreadId();
                    let mut attached = false;

                    if target_thread != 0 && target_thread != current_thread {
                        if AttachThreadInput(current_thread, target_thread, true).as_bool() {
                            attached = true;
                        }
                    }

                    use windows::Win32::UI::Input::Ime::{
                        ImmGetContext, ImmGetConversionStatus, ImmGetOpenStatus, ImmReleaseContext,
                        ImmSetConversionStatus, ImmSetOpenStatus, IME_CMODE_ALPHANUMERIC,
                        IME_CONVERSION_MODE, IME_SENTENCE_MODE, IME_SMODE_NONE,
                    };

                    let himc = ImmGetContext(target_hwnd);
                    let mut ime_open = false;
                    let mut ime_conv = IME_CONVERSION_MODE(0);
                    let mut ime_sentence = IME_SENTENCE_MODE(0);
                    let mut has_himc = false;

                    if !himc.0.is_null() {
                        has_himc = true;
                        ime_open = ImmGetOpenStatus(himc).as_bool();
                        let _ =
                            ImmGetConversionStatus(himc, Some(&mut ime_conv), Some(&mut ime_sentence));

                        if ime_open {
                            let _ = ImmSetOpenStatus(himc, false);
                        }
                        let _ = ImmSetConversionStatus(himc, IME_CMODE_ALPHANUMERIC, IME_SMODE_NONE);
                    }

                    let total_len = text.chars().count();
                    let (down_delay_ms, up_delay_ms, check_interval) = if total_len > 800 {
                        (2u64, 2u64, 40usize)
                    } else if total_len > 200 {
                        (4u64, 4u64, 30usize)
                    } else {
                        (10u64, 10u64, 20usize)
                    };

                    let typing_result = (|| -> AppResult<()> {
                        let mut idx = 0usize;
                        for c in text.encode_utf16() {
                            if idx % check_interval == 0 {
                                let current_hwnd = GetForegroundWindow();
                                if current_hwnd.0 != target_hwnd.0 {
                                    return Err(AppError::Internal(
                                        "粘贴已中止：目标窗口焦点改变，历史记录已保留".to_string(),
                                    ));
                                }
                            }
                            if c == '\r' as u16 {
                                idx += 1;
                                continue;
                            }
                            if c == '\n' as u16 {
                                let enter_scan = MapVirtualKeyW(VK_RETURN.0 as u32, MAPVK_VK_TO_VSC) as u16;
                                let enter_down = INPUT {
                                    r#type: INPUT_KEYBOARD,
                                    Anonymous: INPUT_0 {
                                        ki: KEYBDINPUT {
                                            wVk: VK_RETURN,
                                            wScan: enter_scan,
                                            dwFlags: KEYEVENTF_SCANCODE,
                                            ..Default::default()
                                        },
                                    },
                                };
                                let enter_up = INPUT {
                                    r#type: INPUT_KEYBOARD,
                                    Anonymous: INPUT_0 {
                                        ki: KEYBDINPUT {
                                            wVk: VK_RETURN,
                                            wScan: enter_scan,
                                            dwFlags: KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP,
                                            ..Default::default()
                                        },
                                    },
                                };
                                send(&[enter_down], &mut pending_keys)?;
                                std::thread::sleep(std::time::Duration::from_millis(down_delay_ms));
                                send(&[enter_up], &mut pending_keys)?;
                                std::thread::sleep(std::time::Duration::from_millis(up_delay_ms));
                                idx += 1;
                                continue;
                            }
                            let mut input = INPUT {
                                r#type: INPUT_KEYBOARD,
                                Anonymous: INPUT_0 {
                                    ki: KEYBDINPUT {
                                        wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                        wScan: c,
                                        dwFlags:
                                            windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(
                                                4,
                                            ), // KEYEVENTF_UNICODE
                                        ..Default::default()
                                    },
                                },
                            };
                            send(&[input], &mut pending_keys)?;
                            std::thread::sleep(std::time::Duration::from_millis(down_delay_ms));
                            input.Anonymous.ki.dwFlags |=
                                windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP;
                            send(&[input], &mut pending_keys)?;
                            std::thread::sleep(std::time::Duration::from_millis(up_delay_ms));
                            idx += 1;
                        }
                        Ok(())
                    })();

                if has_himc {
                    let _ = ImmSetConversionStatus(himc, ime_conv, ime_sentence);
                    if ime_open {
                        let _ = ImmSetOpenStatus(himc, true);
                    }
                    let _ = ImmReleaseContext(target_hwnd, himc);
                }

                if attached {
                    let _ = AttachThreadInput(current_thread, target_thread, false);
                }
                typing_result?;
            } else {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let ctrl_scan = MapVirtualKeyW(VK_CONTROL.0 as u32, MAPVK_VK_TO_VSC) as u16;
                let v_scan = MapVirtualKeyW(VK_V.0 as u32, MAPVK_VK_TO_VSC) as u16;

                let mut input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                            wScan: ctrl_scan,
                            dwFlags: KEYEVENTF_SCANCODE,
                            ..Default::default()
                        },
                    },
                };

                send(&[input], &mut pending_keys)?;
                std::thread::sleep(std::time::Duration::from_millis(80));
                input.Anonymous.ki.wScan = v_scan;
                send(&[input], &mut pending_keys)?;
                std::thread::sleep(std::time::Duration::from_millis(120));
                input.Anonymous.ki.dwFlags |= KEYEVENTF_KEYUP;
                send(&[input], &mut pending_keys)?;
                std::thread::sleep(std::time::Duration::from_millis(80));
                input.Anonymous.ki.wScan = ctrl_scan;
                input.Anonymous.ki.dwFlags = KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP;
                send(&[input], &mut pending_keys)?;
            }
        } else {
            let shift_scan = MapVirtualKeyW(VK_SHIFT.0 as u32, MAPVK_VK_TO_VSC) as u16;
            let insert_scan = MapVirtualKeyW(VK_INSERT.0 as u32, MAPVK_VK_TO_VSC) as u16;

            let shift_down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SHIFT,
                        wScan: shift_scan,
                        dwFlags: KEYEVENTF_SCANCODE,
                        ..Default::default()
                    },
                },
            };
            send(&[shift_down], &mut pending_keys)?;
            std::thread::sleep(std::time::Duration::from_millis(10));

            let insert_down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_INSERT,
                        wScan: insert_scan,
                        dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_SCANCODE,
                        ..Default::default()
                    },
                },
            };
            send(&[insert_down], &mut pending_keys)?;
            std::thread::sleep(std::time::Duration::from_millis(10));

            let insert_up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_INSERT,
                        wScan: insert_scan,
                        dwFlags: KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_SCANCODE,
                        ..Default::default()
                    },
                },
            };
            send(&[insert_up], &mut pending_keys)?;
            std::thread::sleep(std::time::Duration::from_millis(10));

            let shift_up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SHIFT,
                        wScan: shift_scan,
                        dwFlags: KEYEVENTF_KEYUP | KEYEVENTF_SCANCODE,
                        ..Default::default()
                    },
                },
            };
            send(&[shift_up], &mut pending_keys)?;
        }
        Ok(())
        })();
        if injection_result.is_err() {
            // Release only keys accepted from this action and still awaiting key-up.
            // Preserve scan-code/Unicode/extended flags so V, Insert and typed characters
            // are cleaned up as well as modifiers, without touching unrelated user keys.
            let cleanup_inputs = paste_key_cleanup_inputs(&pending_keys);
            if !cleanup_inputs.is_empty() {
                let _ = SendInput(&cleanup_inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
        injection_result?;
    }

    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("osascript")
            .args([
                "-e",
                "tell application \"System Events\" to keystroke \"v\" using command down",
            ])
            .output()
            .map_err(|error| {
                AppError::Internal(format!("Failed to run macOS paste command: {error}"))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(AppError::Validation(if stderr.is_empty() {
                "macOS paste permission was denied; enable Accessibility access for TieZ"
                    .to_string()
            } else {
                format!(
                    "macOS paste permission was denied; enable Accessibility access for TieZ: {stderr}"
                )
            }));
        }
    }

    #[cfg(target_os = "linux")]
    send_linux_paste_keystroke(method)?;

    Ok(())
}

#[cfg(target_os = "linux")]
fn send_linux_paste_keystroke(method: &str) -> AppResult<()> {
    let use_shift_insert = method == "shift_insert";
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let x11 = std::env::var_os("DISPLAY").is_some();
    let mut attempts: Vec<(&str, Vec<&str>)> = Vec::new();

    if wayland {
        attempts.push(if use_shift_insert {
            ("wtype", vec!["-M", "shift", "-k", "Insert", "-m", "shift"])
        } else {
            ("wtype", vec!["-M", "ctrl", "-k", "v", "-m", "ctrl"])
        });
    }
    if x11 {
        attempts.push(if use_shift_insert {
            ("xdotool", vec!["key", "--clearmodifiers", "shift+Insert"])
        } else {
            ("xdotool", vec!["key", "--clearmodifiers", "ctrl+v"])
        });
    }

    if attempts.is_empty() {
        return Err(AppError::Validation(
            "No supported Linux desktop session was detected; content was copied, paste it manually"
                .to_string(),
        ));
    }

    let mut errors = Vec::new();
    for (program, args) in attempts {
        match std::process::Command::new(program).args(&args).output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                errors.push(if stderr.is_empty() {
                    format!("{program} exited with {}", output.status)
                } else {
                    format!("{program}: {stderr}")
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                errors.push(format!("{program} is not installed"));
            }
            Err(error) => errors.push(format!("{program}: {error}")),
        }
    }

    Err(AppError::Validation(format!(
        "Linux paste injection failed ({}); content remains on the clipboard for manual paste",
        errors.join("; ")
    )))
}

pub(crate) fn handle_post_paste_actions(
    core: &crate::Core,
    state: &DbState,
    id: i64,
    delete_after_use: bool,
    move_to_top: Option<bool>,
) {
    // SendInput reports enqueueing, with no target-side consumption receipt.
    if delete_after_use && id != 0 {
        core.host.publish(crate::Event::PasteNotice(
            "已发送粘贴按键。条目已保留，确认目标收到后可手动删除。".into(),
        ));
    }
    if id > 0 {
        let _ = state.repo.increment_use_count(id);

        let should_move_to_top = match move_to_top {
            Some(val) => val,
            None => state
                .settings_repo
                .get("app.move_to_top_after_paste")
                .ok()
                .flatten()
                .map(|v| v != "false")
                .unwrap_or(true),
        };

        if should_move_to_top {
            let should_promote = state
                .repo
                .get_entry_by_id(id)
                .ok()
                .flatten()
                .map(|entry| !entry.is_pinned)
                .unwrap_or(true);
            if should_promote {
                let _ = state.repo.touch_entry(id, Utc::now().timestamp_millis());
            }
        }
    }

}

fn play_paste_sound_if_enabled(core: &crate::Core) {
    let settings = &core.settings;
    if settings.sound_enabled.load(Ordering::Relaxed) && settings.sound_paste_enabled.load(Ordering::Relaxed) {
        core.host.publish(crate::Event::PlaySound("paste"));
    }
}

pub async fn paste_latest(core: &crate::Core, paste_with_format: bool, text_only: bool) {
    let delete_after = {
        let settings = &core.settings;
        settings.delete_after_paste.load(Ordering::Relaxed)
    };

    let Ok(items) = crate::services::history::get_clipboard_history(
        &core.db,
        &core.session,
        1,
        0,
        None,
        None,
    ) else {
        return;
    };
    let Some(item) = items.first() else {
        return;
    };
    if text_only && !is_text_type(&item.content_type) {
        return;
    }

    let _ = copy_to_clipboard(
        core,
        &core.db,
        &core.session,
        item.content.clone(),
        item.content_type.clone(),
        true,
        item.id,
        delete_after,
        Some(paste_with_format),
        None,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::{
        is_animated_clipboard_image_bytes, is_gif_image_bytes, should_attach_png_clipboard_format,
        should_restore_direct_text_clipboard, track_accepted_paste_keys,
        validate_paste_input_count, validate_restored_paste_focus, ClipboardSnapshot, PasteKey,
    };

    fn decode_hex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn two_frame_animated_webp() -> Vec<u8> {
        decode_hex("52494646ca00000057454250565038580a00000002000000010000010000414e494d06000000000000000000414e4d464a0000000000000000000100000100005000000256503820320000003001009d012a0200020001402625a000037000fef2eb7ffff9b03ff6f3ff047a01ffffd2e0fffe9707fff4b83ff4a4000000414e4d464c0000000000000000000100000100005000000056503820340000003401009d012a0200020000002625a000037000fee9221ffff79f3fffb9f3fffb9f3fe8cfffff29fbfff238ffff238ffe50200000")
    }

    fn static_webp() -> Vec<u8> {
        decode_hex("524946463a00000057454250565038202e0000009001009d012a0200020001402625a00274ba00039800fefb55e3ffa5c1ffd2e0ffe9707fe9707f1bb2ce1ba40000")
    }

    fn text_snapshot(value: &str) -> ClipboardSnapshot {
        ClipboardSnapshot::Text {
            text: value.to_string(),
            html: None,
        }
    }

    #[test]
    fn paste_input_requires_every_requested_event() {
        assert!(validate_paste_input_count(2, 2).is_ok());
        assert!(validate_paste_input_count(0, 2).is_err());
        assert!(validate_paste_input_count(1, 2).is_err());
        assert!(validate_paste_input_count(0, 1).is_err());
    }

    #[test]
    fn restored_focus_requires_the_actual_target_foreground() {
        assert!(validate_restored_paste_focus(10, 10).is_ok());
        assert!(validate_restored_paste_focus(10, 20).is_err());
        assert!(validate_restored_paste_focus(10, 0).is_err());
        assert!(validate_restored_paste_focus(0, 0).is_err());
    }

    #[test]
    fn partial_paste_tracks_only_accepted_key_downs() {
        let ctrl = PasteKey { virtual_key: 0, scan_code: 0x1d, flags: 8 };
        let v = PasteKey { virtual_key: 0, scan_code: 0x2f, flags: 8 };
        let mut pending = Vec::new();

        track_accepted_paste_keys(&mut pending, &[(ctrl, false), (v, false)], 0);
        assert!(pending.is_empty(), "blocked input must not release unrelated held keys");

        track_accepted_paste_keys(&mut pending, &[(ctrl, false), (v, false)], 1);
        assert_eq!(pending, vec![ctrl], "a rejected V down is not eligible for cleanup");
    }

    #[test]
    fn partial_paste_key_up_retains_only_the_unreleased_key() {
        let ctrl = PasteKey { virtual_key: 0, scan_code: 0x1d, flags: 8 };
        let v = PasteKey { virtual_key: 0, scan_code: 0x2f, flags: 8 };
        let mut pending = Vec::new();

        track_accepted_paste_keys(&mut pending, &[(ctrl, false), (v, false)], 2);
        track_accepted_paste_keys(&mut pending, &[(v, true), (ctrl, true)], 1);
        assert_eq!(pending, vec![ctrl], "successful V up must not be sent twice");

        track_accepted_paste_keys(&mut pending, &[(ctrl, true)], 1);
        assert!(pending.is_empty(), "completed input needs no cleanup");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn paste_cleanup_releases_action_keys_with_their_exact_input_flags() {
        let keys = [
            PasteKey { virtual_key: 0, scan_code: 0x2f, flags: 8 }, // scan-code V
            PasteKey { virtual_key: 0x2d, scan_code: 0x52, flags: 9 }, // extended Insert
            PasteKey { virtual_key: 0x0d, scan_code: 0x1c, flags: 8 }, // Return
            PasteKey { virtual_key: 0, scan_code: 0x4f60, flags: 4 }, // Unicode character
        ];
        let inputs = super::paste_key_cleanup_inputs(&keys);
        assert_eq!(inputs.len(), keys.len());
        for (input, expected) in inputs.iter().zip(keys.iter().rev()) {
            assert_eq!(input.r#type, super::INPUT_KEYBOARD);
            let actual = unsafe { input.Anonymous.ki };
            assert_eq!(actual.wVk.0, expected.virtual_key);
            assert_eq!(actual.wScan, expected.scan_code);
            assert_eq!(actual.dwFlags.0, expected.flags | super::KEYEVENTF_KEYUP.0);
        }
        assert!(super::paste_key_cleanup_inputs(&[]).is_empty());
    }

    #[test]
    fn direct_text_restore_requires_success_and_unchanged_temporary_clipboard() {
        let temporary = text_snapshot("selected emoji");

        assert!(should_restore_direct_text_clipboard(
            true, &temporary, &temporary,
        ));
        assert!(!should_restore_direct_text_clipboard(
            false, &temporary, &temporary,
        ));
        assert!(!should_restore_direct_text_clipboard(
            true,
            &text_snapshot("changed by target"),
            &temporary,
        ));
    }

    #[test]
    fn gif_image_bytes_require_full_signature() {
        assert!(is_gif_image_bytes(b"GIF89a\x01"));
        assert!(is_gif_image_bytes(b"GIF87a\x01"));
        assert!(!is_gif_image_bytes(b"GIF89a"));
        assert!(!is_gif_image_bytes(b"GIF"));
        assert!(!is_gif_image_bytes(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn gif_paste_omits_png_clipboard_format() {
        assert!(!should_attach_png_clipboard_format(true));
        assert!(should_attach_png_clipboard_format(false));
    }

    #[test]
    fn animated_webp_paste_omits_png_and_decodes_preview_frame() {
        let animated = two_frame_animated_webp();
        assert!(is_animated_clipboard_image_bytes(&animated));
        assert!(!should_attach_png_clipboard_format(
            is_animated_clipboard_image_bytes(&animated)
        ));
        assert!(
            image::load_from_memory(&animated).is_ok(),
            "paste still needs a DIB preview frame from the first WebP frame"
        );

        let still = static_webp();
        assert!(!is_animated_clipboard_image_bytes(&still));
        assert!(should_attach_png_clipboard_format(
            is_animated_clipboard_image_bytes(&still)
        ));
        assert!(!is_animated_clipboard_image_bytes(b"\x89PNG\r\n\x1a\n"));
    }
}
