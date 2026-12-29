// Clipboard operations module
use crate::app_state::SessionHistory;
use crate::database::{calc_image_hash_from_rgba, is_text_type, DbState};
use crate::error::{AppError, AppResult};
use crate::infrastructure::repository::clipboard_repo::ClipboardRepository;
use crate::infrastructure::repository::settings_repo::SettingsRepository;
use crate::services::clipboard::{
    extract_first_image_data_url_from_html, split_rich_html_and_image_fallback,
    split_rich_html_and_named_formats,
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
    GetForegroundWindow, GetWindowThreadProcessId,
};

#[cfg(any(not(windows), test))]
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

#[cfg(not(windows))]
async fn restore_clipboard_snapshot(snapshot: ClipboardSnapshot) -> AppResult<()> {
    match snapshot {
        ClipboardSnapshot::Empty => {
            let mut clipboard = arboard::Clipboard::new().map_err(AppError::from)?;
            clipboard.clear()?;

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

use crate::infrastructure::windows_api::window_tracker::PasteTarget;
#[cfg(windows)]
use crate::infrastructure::windows_api::win_clipboard::{ClipboardWrite, TransientSnapshot};

#[cfg(not(windows))]
trait ClipboardWrite {
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
}
#[cfg(not(windows))]
impl ClipboardWrite for PanelPaste {
    fn check(&self) -> Result<(), String> {
        self.validate_target()
    }
}

#[derive(Clone, Debug)]
pub struct PanelPaste {
    target: PasteTarget,
    panel: usize,
    sequence: std::sync::Arc<std::sync::atomic::AtomicU32>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PanelPaste {
    pub fn new(
        target: PasteTarget, panel: usize, sequence: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            target: target.at_submission(),
            panel,
            sequence: std::sync::Arc::new(sequence.into()),
            cancelled,
        }
    }

    pub fn validate_target(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("粘贴已取消。".into());
        }
        if !self.target.is_foreground() {
            return Err("粘贴目标窗口或输入框已切换，或无法确认窗口身份。请点回目标输入框，再点击条目。".into());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn check(&self) -> Result<(), String> {
        self.validate_target()
    }

    #[cfg(windows)]
    fn validate_input(&self) -> AppResult<()> {
        use windows::Win32::System::DataExchange::GetClipboardOwner;

        self.check().map_err(AppError::Validation)?;
        if unsafe { GetClipboardOwner() }.ok() != Some(self.owner()) {
            return Err(AppError::Validation("系统剪贴板已变化，未继续粘贴。".into()));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl ClipboardWrite for PanelPaste {
    fn owner(&self) -> windows::Win32::Foundation::HWND {
        windows::Win32::Foundation::HWND(self.panel as _)
    }

    fn check(&self) -> Result<(), String> {
        self.validate_target()?;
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

// Worker-local and single-use. Neither the snapshot nor its handles
// travel with the cloneable UI request.
#[cfg(windows)]
struct TransientWrite<'a> {
    destination: &'a PanelPaste,
    original: std::cell::Cell<Option<TransientSnapshot>>,
}

#[cfg(windows)]
impl ClipboardWrite for TransientWrite<'_> {
    fn owner(&self) -> HWND { self.destination.owner() }
    fn check(&self) -> Result<(), String> { self.destination.check() }
    fn written(&self, sequence: u32) { self.destination.written(sequence); }
    fn take_snapshot(&self) -> Option<TransientSnapshot> { self.original.take() }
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
        delete_after_use, paste_with_format, move_to_top, None,
    ).await
}

fn authorize_entry_paste(
    content: String, mut kind: String, mut html: Option<String>, source: &str, external: bool,
) -> AppResult<(String, String, Option<String>)> {
    use crate::domain::models::{is_legacy_sync_image_path, is_sync_source};
    if is_legacy_sync_image_path(&kind, &content, source) {
        return Err(AppError::Validation("旧同步图片的文件来源无法确认。".into()));
    }
    let from_sync = is_sync_source(source);
    if matches!(kind.as_str(), "file" | "video") && (from_sync || !external) {
        kind = "text".into();
    }
    if kind != "rich_text" {
        html = None;
    } else if from_sync {
        html = html.as_deref().and_then(crate::services::clipboard::strip_sync_rich_markers);
    }
    Ok((content, kind, html))
}

// Use the real panel owner. Guarded writes never set the legacy ten-second
// hash markers, even on partial failure. write_clipboard verifies owner and
// sequence after CloseClipboard, and the listener checks both on every notice.
#[cfg(windows)]
struct ExplicitCopy { panel: usize, sequence: std::sync::atomic::AtomicU32 }

#[cfg(windows)]
impl ClipboardWrite for ExplicitCopy {
    fn owner(&self) -> HWND { HWND(self.panel as *mut _) }
    fn check(&self) -> Result<(), String> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(self.owner(), Some(&mut pid)); }
        if pid != std::process::id() { return Err("复制窗口已失效。".into()); }
        let sequence = crate::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number();
        if sequence == 0 || sequence != self.sequence.load(Ordering::Acquire) {
            return Err("剪贴板已变化，已取消本次复制。".into());
        }
        Ok(())
    }
    fn written(&self, sequence: u32) { self.sequence.store(sequence, Ordering::Release); }
}

/// Explicit Copy uses exactly the snapshot that passed the export checks.
/// Never re-resolve a changed row or enter the focus/keystroke paste path.
impl crate::Core {
    pub async fn copy_relay_text(&self, content: &str, sequence: u32) -> AppResult<()> {
        if content.is_empty() || content.len() > 65536 || content.contains('\0') {
            return Err(AppError::Validation("接力文本无效或超限。".into()));
        }
        #[cfg(windows)]
        {
            let owner = ExplicitCopy {
                panel: self.host.panel_hwnd().filter(|h| *h != 0)
                    .ok_or_else(|| AppError::Validation("复制窗口已关闭。".into()))?,
                sequence: sequence.into(),
            };
            prepare_saved_with_guard(self, content, "text", None, false, Some(&owner)).await
        }
        #[cfg(not(windows))]
        {
            let _ = sequence;
            prepare_clipboard_payload(content, "text", None, false).await
        }
    }

    pub async fn copy_assistant_result(
        &self, origin: &super::exchange::AssistantText, text: &str, sequence: u32,
    ) -> AppResult<()> {
        origin.validate(self)?;
        #[cfg(windows)]
        {
            let owner = ExplicitCopy {
                panel: self.host.panel_hwnd().filter(|h| *h != 0)
                    .ok_or_else(|| AppError::Validation("复制窗口已关闭。".into()))?,
                sequence: sequence.into(),
            };
            prepare_saved_with_guard(self, text, "text", None, false, Some(&owner)).await
        }
        #[cfg(not(windows))]
        {
            let _ = sequence;
            prepare_clipboard_payload(text, "text", None, false).await
        }
    }

    pub async fn paste_assistant_result(
        &self, origin: &super::exchange::AssistantText, text: String, destination: PanelPaste,
    ) -> AppResult<()> {
        origin.validate(self)?;
        destination.check().map_err(AppError::Validation)?;
        #[cfg(windows)]
        {
            paste_content_transiently(self, &self.db, &self.session, text, "text".into(), 0, Some(false), destination).await
        }
        #[cfg(not(windows))]
        {
            paste_text_directly(self, text, destination).await
        }
    }

    pub async fn copy_public_entry(&self, id: i64) -> AppResult<()> {
        let mut entry = self.exportable_entry(id)?;
        if entry.content_type == "image" && entry.is_external {
            use base64::Engine;
            let root = self.data_dir.0.lock().map_err(|_| AppError::Internal("无法读取附件目录。".into()))?.join("attachments");
            let image = crate::services::local_image_resource::read_attachment(
                std::path::Path::new(&entry.content), &root, crate::database::MAX_ENCODED_IMAGE_BYTES,
            ).ok_or_else(|| AppError::Validation("无法确认图片的受管附件内容。".into()))?;
            // Pass only the verified bytes downstream. No second path lookup.
            entry.content = format!("data:{};base64,{}", image.mime,
                base64::engine::general_purpose::STANDARD.encode(image.bytes));
            entry.is_external = false;
        }
        let (mut content, kind, html) = authorize_entry_paste(
            entry.content, entry.content_type, entry.html_content, &entry.source_app, entry.is_external,
        )?;
        if kind == "rich_text" {
            let plain = crate::services::clipboard::derive_rich_text_content(&content, html.as_deref());
            if !plain.trim().is_empty() { content = plain; }
        }
        #[cfg(windows)]
        {
            let owner = ExplicitCopy {
                panel: self.host.panel_hwnd().filter(|h| *h != 0)
                    .ok_or_else(|| AppError::Validation("复制窗口已关闭。".into()))?,
                sequence: crate::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number().into(),
            };
            prepare_saved_with_guard(self, &content, &kind, html.as_deref(), true, Some(&owner)).await
        }
        #[cfg(not(windows))]
        {
            prepare_clipboard_payload(&content, &kind, html.as_deref(), true).await
        }
    }
}

/// A hidden numeric shortcut may only refer to complete, visible text.
/// Keep the payload out of diagnostic output. A truncated preview, protected
/// item, verification code or other non-text card cannot authorize a paste.
#[derive(Clone, PartialEq, Eq)]
pub struct ParkedText {
    id: i64,
    at: i64,
    kind: String,
    content: String,
    app: String,
}

impl std::fmt::Debug for ParkedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ParkedText") }
}

impl ParkedText {
    pub fn from_panel(row: &crate::database::ClipboardEntry) -> Option<Self> {
        if !matches!(row.content_type.as_str(), "text" | "code" | "url")
            || row.id == 0 || row.is_external || row.content.trim().is_empty()
            || row.content.len() > 8192 || row.content.chars().nth(2000).is_some()
            || row.source_app.len() > 1024 || row.html_content.is_some() || row.is_code_placeholder()
            || crate::database::has_sensitive_tag(&row.tags)
            || crate::domain::models::reserved_payload(&row.content, &row.preview, None)
        { return None; }
        Some(Self {
            id: row.id, at: row.timestamp, kind: row.content_type.clone(),
            content: row.content.clone(), app: row.source_app.clone(),
        })
    }
}

/// A global hotkey has no card to confirm private content. Bind exactly
/// the public snapshot that was checked, never a replacement row.
pub async fn paste_shortcut(
    core: &crate::Core, sequential: bool, rich: bool, parked: Option<ParkedText>, destination: PanelPaste,
) -> AppResult<()> {
    #[cfg(not(windows))]
    {
        destination.validate_target().map_err(AppError::Validation)?;
        #[cfg(target_os = "macos")]
        if !crate::infrastructure::macos_api::accessibility_trusted() {
            return Err(AppError::Validation(crate::infrastructure::macos_api::accessibility_error()));
        }
        let _ = (sequential, parked);
        return core.paste_panel_entry(
            super::history::get_clipboard_history(&core.db, &core.session, 1, 0, None, None)?
                .first().map(|entry| entry.id).ok_or_else(|| AppError::Validation("暂无可粘贴的历史。".into()))?,
            rich,
            destination,
        ).await;
    }
    #[cfg(windows)]
    {
    use super::paste_queue::revision;
    destination.validate_target().map_err(AppError::Validation)?;
    let head = if sequential {
        let queue = core.paste_queue.0.lock().map_err(|_| AppError::Internal("顺序队列不可用。".into()))?;
        let Some(&ticket) = queue.revisions.front().filter(|(id, _, _)| {
            core.settings.sequential_mode.load(Ordering::Acquire) && queue.items.front() == Some(id)
        }) else { return Err(AppError::Validation("顺序粘贴队列为空，请先复制内容。".into())); };
        Some(ticket)
    } else {
        None
    };
    let id = if let Some(item) = &parked { item.id }
    else if let Some((id, _, _)) = head { id } else {
        super::history::get_clipboard_history(&core.db, &core.session, 1, 0, None, None)?
            .first().map(|entry| entry.id).ok_or_else(|| AppError::Validation("暂无可粘贴的历史。".into()))?
    };
    let snapshot = core.public_snapshot(id);
    if let Some(expected) = head {
        if !snapshot.as_ref().is_ok_and(|s| revision(&s.entry) == expected.1) {
            // A missing, protected or replaced item must never paste the next one instead.
            pop_shortcut(core, expected);
            return Err(AppError::Validation("队首已移除、更改或受保护，已跳过。请重新按键。".into()));
        }
    }
    let entry = snapshot?.entry;
    if let Some(expected) = parked {
        if sequential || ParkedText::from_panel(&entry).as_ref() != Some(&expected) {
            return Err(AppError::Validation("贴边收起后条目有变化，请展开面板再选择。".into()));
        }
    }
    if !rich && !is_text_type(&entry.content_type) {
        return Err(AppError::Validation("首条记录没有可粘贴的纯文本。".into()));
    }
    let (mut text, kind, html) = authorize_entry_paste(
        entry.content, entry.content_type, entry.html_content, &entry.source_app, entry.is_external,
    )?;
    if kind == "rich_text" {
        let plain = super::clipboard::derive_rich_text_content(&text, html.as_deref());
        if !plain.trim().is_empty() { text = plain; }
    }
    if let Some(ticket) = head {
        let queue = core.paste_queue.0.lock().map_err(|_| AppError::Internal("顺序队列不可用。".into()))?;
        if queue.revisions.front() != Some(&ticket) {
            return Err(AppError::Validation("顺序队列已变更，本次未粘贴。".into()));
        }
    }
    destination.validate_target().map_err(AppError::Validation)?;
    prepare_saved_clipboard_payload(core, &text, &kind, html.as_deref(), rich, Some(&destination)).await?;
    perform_paste_action(
        core, &core.db, id, core.settings.delete_after_paste.load(Ordering::Acquire),
        Some(&text), &kind, html.as_deref(), sequential.then_some(false), Some(&destination),
    ).await?;
    if let Some(expected) = head {
        pop_shortcut(core, expected);
        core.host.publish(crate::Event::QueueItemPasted(id));
    }
    Ok(())
    }
}

fn pop_shortcut(core: &crate::Core, expected: (i64, u64, u64)) {
    if let Ok(mut queue) = core.paste_queue.0.lock() {
        if queue.items.front() == Some(&expected.0) && queue.revisions.front() == Some(&expected) {
            queue.items.pop_front();
            queue.revisions.pop_front();
        }
    }
}

pub(crate) fn resolve_entry_paste(
    state: &DbState, session: &SessionHistory, id: i64,
) -> AppResult<Option<(String, String, Option<String>)>> {
    if id > 0 {
        let conn = state.conn.lock()?;
        let entry = state.repo.get_stored_content(&conn, id)?;
        drop(conn);
        return entry.map(|entry| authorize_entry_paste(
            entry.content, entry.content_type, entry.html, &entry.source_app, entry.is_external,
        )).transpose();
    }
    let entries = session.0.lock()?;
    if entries.code.as_ref().is_some_and(|c| c.id == id) {
        return Err(AppError::Validation("请点击验证码卡片直接输入。".into()));
    }
    let entry = entries.iter().find(|entry| entry.id == id).cloned();
    drop(entries);
    entry.map(|entry| authorize_entry_paste(
        entry.content, entry.content_type, entry.html_content, &entry.source_app, entry.is_external,
    )).transpose()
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
        destination.validate_target().map_err(AppError::Validation)?;
    }

    // 0. Resolve full content if ID is provided and content is placeholder/truncated
    let mut current_type = content_type;
    if id != 0 {
        let resolved = resolve_entry_paste(state, session, id)?
            .ok_or_else(|| AppError::Validation("无法读取原条目，请刷新历史后再试。".into()))?;
        (content, current_type, html_content) = resolved;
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
            destination.validate_target().map_err(AppError::Validation)?;
        }
        if panel_paste.is_none() {
            remember_recent_paste(core, &content, &current_type, html_content.as_deref());
            handle_window_focus_for_paste(core).await.map_err(|error| {
                clear_recent_paste_marker(core);
                error
            })?;
        }
    }

    prepare_saved_clipboard_payload(
        core,
        &content,
        &current_type,
        html_content.as_deref(),
        paste_with_format.unwrap_or(current_type == "rich_text" && html_content.is_some()),
        panel_paste.as_ref(),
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

/// Read the live slot after waiting for modifiers. Submit all digits as
/// a single short batch, without touching the clipboard or IME settings.
#[cfg(windows)]
pub(crate) fn paste_verification_code(core: &crate::Core, id: i64, destination: PanelPaste) -> AppResult<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_UNICODE;
    wait_for_modifiers(|| destination.validate_target().map_err(AppError::Validation))?;
    let expired = || AppError::Validation("验证码已过期或已被替换。".into());
    let mut inputs = Vec::with_capacity(16);
    destination.validate_target().map_err(AppError::Validation)?;
    let (connected, unused, expires) = {
        let mut session = core.session.0.lock().map_err(|_| expired())?;
        let position = session.iter().position(|entry| entry.id == id && entry.is_code_placeholder())
            .filter(|_| session.is_privacy_pending(id)).ok_or_else(expired)?;
        let code = session.code.as_ref().filter(|c| c.id == id && c.connected.load(Ordering::Acquire)
            && std::time::Instant::now() < c.expires).ok_or_else(expired)?;
        for digit in code.digits.bytes() {
            for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: digit.into(), dwFlags: flags, ..Default::default() } },
                });
            }
        }
        // Consume before SendInput. Partial input or a late focus failure
        // must never allow this same slot to be replayed.
        let validity = (code.connected.clone(), code.unused.clone(), code.expires);
        session.remove(position).ok_or_else(expired)?;
        core.host.publish(crate::Event::ClipboardRemoved(id));
        validity
    };
    destination.validate_target().map_err(AppError::Validation)?;
    if !unused.swap(false, Ordering::AcqRel) || !connected.load(Ordering::Acquire)
        || std::time::Instant::now() >= expires { return Err(expired()); }
    let mut pending = Vec::new();
    let result = unsafe { send_paste_inputs(&inputs, &mut pending) };
    if !pending.is_empty() {
        let _ = unsafe { send_paste_inputs(&paste_key_cleanup_inputs(&pending), &mut Vec::new()) };
    }
    result.map_err(|_| AppError::Validation(
        "验证码输入被阻止或未完整发送，此条已作废，请核对目标输入框。".into(),
    ))?;
    play_paste_sound_if_enabled(core);
    Ok(())
}

#[cfg(windows)]
pub async fn paste_text_directly(
    core: &crate::Core, content: String, destination: PanelPaste,
) -> AppResult<()> {
    if content.is_empty() { return Ok(()); }
    destination.validate_target().map_err(AppError::Validation)?;
    // Unicode typing leaves the user's clipboard alone. It must never
    // require the panel to own that clipboard.
    send_paste_keystroke_guarded(
        "game_mode", Some(&content), Some("text"), Some(InputGuard::Direct(&destination)),
    )?;
    play_paste_sound_if_enabled(core);
    Ok(())
}

#[cfg(not(windows))]
pub async fn paste_text_directly(core: &crate::Core, content: String, destination: PanelPaste) -> AppResult<()> {
    destination.validate_target().map_err(AppError::Validation)?;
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
        Ok(())
    }
}

pub async fn paste_content_transiently(
    core: &crate::Core,
    state: &DbState,
    session: &SessionHistory,
    mut content: String,
    content_type: String,
    id: i64,
    paste_with_format: Option<bool>,
    mut destination: PanelPaste,
) -> AppResult<()> {
    destination.validate_target().map_err(AppError::Validation)?;
    #[cfg(windows)]
    let (previous_clipboard, sequence) =
        TransientSnapshot::capture()
            .map_err(AppError::Validation)?;
    #[cfg(not(windows))]
    let previous_clipboard = capture_clipboard_snapshot();
    let mut html_content: Option<String> = None;

    let mut current_type = content_type;
    if id != 0 {
        let resolved = resolve_entry_paste(state, session, id)?
            .ok_or_else(|| AppError::Validation("无法读取原条目，请刷新历史后再试。".into()))?;
        (content, current_type, html_content) = resolved;
    }

    if current_type == "rich_text" {
        let normalized =
            crate::services::clipboard::derive_rich_text_content(&content, html_content.as_deref());
        if !normalized.trim().is_empty() {
            content = normalized;
        }
    }

    #[cfg(windows)]
    let guard = {
        // The snapshot belongs to this worker operation. Only its sequence
        // changes here. The target and cancellation token came from the UI.
        destination.sequence = std::sync::Arc::new(sequence.into());
        destination.validate_target().map_err(AppError::Validation)?;
        Some(&destination)
    };
    #[cfg(not(windows))]
    handle_window_focus_for_paste(core).await?;
    #[cfg(not(windows))]
    let guard = None;
    #[cfg(not(windows))]
    remember_recent_paste(core, &content, &current_type, html_content.as_deref());

    #[cfg(windows)]
    let write = TransientWrite {
        destination: &destination,
        original: std::cell::Cell::new(Some(previous_clipboard)),
    };
    #[cfg(windows)]
    let writer = Some(&write);
    #[cfg(not(windows))]
    let writer = guard;
    prepare_saved_with_guard(
        core,
        &content,
        &current_type,
        html_content.as_deref(),
        paste_with_format
            .unwrap_or(current_type == "rich_text" && html_content.as_deref().is_some()),
        writer,
    )
    .await.map_err(|error| {
        clear_recent_paste_marker(core);
        error
    })?;
    #[cfg(not(windows))]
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
        guard,
    )
    .await;

    #[cfg(target_os = "linux")]
    let restore_delay = std::time::Duration::from_millis(600);
    #[cfg(not(target_os = "linux"))]
    let restore_delay = std::time::Duration::from_millis(250);
    tokio::time::sleep(restore_delay).await;

    // Do not overwrite a clipboard value created by the target application or
    // by the user while the transient paste was in flight.
    #[cfg(windows)]
    let restore_result = write.take_snapshot()
        .ok_or_else(|| AppError::Validation("临时粘贴缺少原剪贴板快照。".into()))
        .and_then(|snapshot| snapshot.restore(
            destination.owner(), destination.sequence.load(Ordering::Acquire),
        ).map_err(AppError::Validation));
    #[cfg(not(windows))]
    let restore_result = if capture_clipboard_snapshot() == temporary_clipboard {
        restore_clipboard_snapshot(previous_clipboard).await
    } else {
        Ok(())
    };

    match (paste_result, restore_result) {
        (Err(paste), Err(restore)) => Err(AppError::Validation(format!("{paste} 恢复剪贴板时出错。{restore}"))),
        (paste, restore) => paste.and(restore),
    }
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
    // Legacy callers have no UI-captured destination. Never reactivate an
    // older application on their behalf.
    #[cfg(windows)]
    if core.host.panel_focused() || core.host.panel_hwnd() == Some(unsafe { GetForegroundWindow() }.0 as usize) {
        return Err(AppError::Validation("没有已绑定的粘贴目标，请点回目标窗口再试。".into()));
    }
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

#[cfg(any(windows, test))]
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
    prepare_clipboard_payload_for_panel(content, content_type, html_content, paste_with_format, None::<&PanelPaste>, None).await
}

pub(crate) async fn prepare_saved_clipboard_payload(
    core: &crate::Core, content: &str, content_type: &str, html: Option<&str>, rich: bool,
    panel_paste: Option<&PanelPaste>,
) -> AppResult<()> {
    prepare_saved_with_guard(core, content, content_type, html, rich, panel_paste).await
}

async fn prepare_saved_with_guard(
    core: &crate::Core, content: &str, content_type: &str, html: Option<&str>, rich: bool,
    panel_paste: Option<&impl ClipboardWrite>,
) -> AppResult<()> {
    let root = core.data_dir.0.lock()?.join("attachments");
    prepare_clipboard_payload_for_panel(content, content_type, html, rich, panel_paste, Some(&root)).await
}

async fn prepare_clipboard_payload_for_panel(
    content: &str,
    content_type: &str,
    html_content: Option<&str>,
    paste_with_format: bool,
    panel_paste: Option<&impl ClipboardWrite>,
    attachment_root: Option<&std::path::Path>,
) -> AppResult<()> {
    let (content_hash, current_time) = calculate_content_hash(content);
    let html_content = html_content.filter(|_| content_type == "rich_text");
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
    panel_paste: Option<&impl ClipboardWrite>,
    attachment_root: Option<&std::path::Path>,
) -> AppResult<()> {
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
                            panel_paste.map(|paste| paste as &dyn ClipboardWrite),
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
        "rich_text" => {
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
                                    content, &cf_html, &preserved_named_formats,
                                    panel_paste.map(|paste| paste as &dyn ClipboardWrite),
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
    bytes: Vec<u8>, current_time: u64, panel_paste: Option<&impl ClipboardWrite>,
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
        .map_err(|_| AppError::Internal("无法将图片转换为 PNG，请检查图片格式和尺寸。".into()))?;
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
            panel_paste.map(|paste| paste as &dyn ClipboardWrite),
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

async fn copy_text_with_retry(content: &str, panel_paste: Option<&impl ClipboardWrite>) -> AppResult<()> {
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
            let mut clipboard = arboard::Clipboard::new()?;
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
            Err(e) => return Err(AppError::from(e)),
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
        clear_recent_paste_marker(core);
        return Err(AppError::Validation("面板已获得焦点，已停止粘贴。".into()));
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
        send_paste_keystroke_guarded(&paste_method, content, Some(content_type), panel_paste.map(InputGuard::Clipboard))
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
        core.host.disable_panel_focus();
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

#[derive(Clone, Copy)]
enum InputGuard<'a> {
    Clipboard(&'a PanelPaste),
    #[cfg(windows)]
    Direct(&'a PanelPaste),
}

#[cfg(windows)]
fn wait_for_modifiers(validate: impl Fn() -> AppResult<()>) -> AppResult<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN,
    };
    // Do not synthesize releases for keys the user still holds.
    let modifiers = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN];
    for delay in [0, 15, 30, 45] {
        if delay > 0 { std::thread::sleep(std::time::Duration::from_millis(delay)); }
        validate()?;
        if !modifiers.iter().any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0) {
            return Ok(());
        }
    }
    Err(AppError::Validation("请松开 Ctrl、Shift、Alt 或 Windows 键，再重试粘贴。".into()))
}

fn send_paste_keystroke_guarded(
    method: &str,
    content: Option<&str>,
    content_type: Option<&str>,
    destination: Option<InputGuard<'_>>,
) -> AppResult<()> {
    #[cfg(not(target_os = "windows"))]
    let _ = destination;
    println!("[DEBUG] Sending paste keystroke using method: {}", method);
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MapVirtualKeyW, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, VK_CONTROL,
            VK_INSERT, VK_RETURN, VK_SHIFT, VK_V,
        };

        // Non-panel entry points must also reject a shell or an unknown
        // foreground process, including changes during a modifier wait.
        let fallback = if destination.is_none() {
            Some(PasteTarget::capture().ok_or_else(|| AppError::Validation(
                "无法确认前台应用的窗口身份，已取消粘贴。".into()))?.at_submission())
        } else {
            None
        };
        let validate = || -> AppResult<()> {
            match destination {
                Some(InputGuard::Clipboard(paste)) => paste.validate_input(),
                Some(InputGuard::Direct(paste)) => paste.validate_target().map_err(AppError::Validation),
                None if fallback.is_some_and(PasteTarget::is_foreground) => Ok(()),
                None => Err(AppError::Validation("粘贴目标已改变或无法确认，已停止发送按键。".into())),
            }
        };
        wait_for_modifiers(validate)?;
        let send = |inputs: &[INPUT], pending: &mut Vec<PasteKey>| {
            validate()?;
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
                    let target_hwnd = if let Some(InputGuard::Clipboard(paste) | InputGuard::Direct(paste)) = destination {
                        validate()?;
                        paste.target.window_handle()
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        validate()?;
                        let target = fallback.ok_or_else(|| AppError::Validation("粘贴目标已失效。".into()))?;
                        validate_restored_paste_focus(target.window_handle().0 as usize, GetForegroundWindow().0 as usize)?;
                        target.window_handle()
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
        if let Some(InputGuard::Clipboard(paste)) = destination {
            paste.validate_target().map_err(AppError::Validation)?;
            let _ = paste.target.restore_from_owned_window(paste.panel);
        } else if let Some(target) = PasteTarget::capture() {
            let _ = target.restore_from_owned_window(0);
        }
        if let Err(error) = crate::infrastructure::macos_api::send_cmd_v() {
            let output = std::process::Command::new("osascript")
                .args([
                    "-e",
                    "tell application \"System Events\" to keystroke \"v\" using command down",
                ])
                .output()
                .map_err(|err| AppError::Internal(format!("无法发送 macOS 粘贴按键: {err}")))?;
            if !output.status.success() {
                return Err(AppError::Validation(error));
            }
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
