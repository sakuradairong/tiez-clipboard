//! Background operation worker: UI requests serialize `tiez-core` database
//! calls here (transfer tasks also share its `Arc<Mutex<Connection>>`), plus paste calls
//! that must run on the Tokio runtime (time driver required by the core's
//! settle sleeps).
//!
//! Every request posts exactly one reply to the UI channel; the UI never
//! blocks on storage. The panel allows one interruptible read-only search
//! at a time. It is admitted here, but does not hold up later paste requests.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};

use tiez_core::domain::models::ClipboardEntry;
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::Core;

use crate::UiMsg;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode { System, Choose, Reveal }

#[derive(Debug, Clone)]
pub enum OpRequest {
    /// FIFO shutdown barrier: complete queued operations before exiting.
    Shutdown { attempt: u64, deadline: std::time::Instant, install: Option<crate::desktop::updater::UpdateConfig> },
    CancelShutdown { attempt: u64 },
    /// Paged history load. `offset` counts persistent DB rows only.
    /// `epoch` lets the model drop replies that predate a newer request.
    LoadHistory {
        limit: i32, offset: i32, content_type: Option<String>,
        anchor: Option<(i32, i64, i64, i64)>, epoch: u64,
    },
    Search {
        term: String, limit: i32, tag_only: bool, epoch: u64,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    TagItems { tag: String, epoch: u64 },
    Content { id: i64, ticket: u64, rich: bool },
    CopyEntry { id: i64, epoch: u32 },
    Assistant(crate::assistant::Job),
    CheckModel(crate::assistant::Profile, std::sync::Arc<std::sync::atomic::AtomicBool>),
    CopyAnswer { output: crate::assistant::Output, epoch: u32, sequence: u32 },
    PasteAnswer { output: crate::assistant::Output, destination: tiez_core::services::clipboard_ops::PanelPaste },
    LoadTextEdit { id: i64, token: u64 },
    SaveTextEdit { expected: std::sync::Arc<tiez_core::EntrySnapshot>, text: String, token: u64 },
    OpenDefault { id: i64, epoch: u32, active: bool, mode: OpenMode },
    Pin { id: i64, pinned: bool },
    LoadTagEdit { id: i64, token: u64 },
    SetTags { token: u64, id: i64, expected: tiez_core::services::entries::EntryTagRevision, tags: Vec<String> },
    ReorderPins { orders: Vec<(i64, i64)> },
    Delete { id: i64 },
    LoadDelete { id: i64, token: u64 },
    DeleteConfirmed { expected: std::sync::Arc<tiez_core::EntrySnapshot> },
    ClearHistory,
    CardThumbnail(crate::thumbnails::DiskRequest),
    /// `get_all_tags_info` + `TagRepository::get_colors` in one reply.
    TagsInfo,
    SaveSetting { key: String, value: String },
    /// Snapshot of all settings (theme, hotkey, window size…).
    GetSettings,
    /// Batch appearance save through `save_appearance_settings` (validated,
    /// single observer pass): presets apply/save/delete and customization.
    SaveAppearance { settings: HashMap<String, String> },
    /// Persist a tag color via `TagRepository::set_color`.
    SetTagColor { tag: String, color: String },
    /// Smoke-only: inject a new entry through the real pipeline.
    InjectEntry { data: ClipboardData, source: String },
    /// Resolve and paste the full stored entry to the captured external target.
    /// Must run on the Tokio runtime (core sleeps with tokio::time).
    PasteEntry { entry_id: i64, rich: bool, code_hint: bool, destination: tiez_core::services::clipboard_ops::PanelPaste },
    PasteEmoji(crate::extensions::EmojiRequest),
    LoadGlobalTagEdit { name: String, deleting: bool, token: u64 },
    ManageTag { token: u64, expected: Option<tiez_core::services::history::GlobalTagEdit>, name: String },
    DeleteTag { token: u64, expected: tiez_core::services::history::GlobalTagEdit },
    PasteShortcut {
        action: crate::win32::hotkeys::Action,
        parked: Option<tiez_core::services::clipboard_ops::ParkedText>,
        destination: tiez_core::services::clipboard_ops::PanelPaste,
    },
    Configure(crate::settings::Command),
    Relay { send: bool, sequence: u32, at: std::time::Instant },
    ResetPreferences,
    Backup { path: String, action: BackupAction },
    /// Stage 3C extension work. UI requests still serialize on this thread.
    Ext(crate::extensions::Request),
}

#[derive(Debug, Clone)]
pub enum BackupAction { Create, Inspect, Restore(tiez_core::services::backup::BackupInfo) }

#[derive(Debug)]
pub enum OpReply {
    ShutdownReady { attempt: u64, error: Option<String> },
    ShutdownCancelled { attempt: u64 },
    History {
        entries: Vec<ClipboardEntry>,
        limit: i32,
        offset: i32,
        db_rows: usize,
        epoch: u64,
        error: Option<String>,
    },
    SearchDone {
        entries: Vec<ClipboardEntry>,
        term: String,
        tag_only: bool,
        epoch: u64,
        error: Option<String>,
        incomplete: bool,
    },
    TagItemsDone { tag: String, entries: Vec<ClipboardEntry>, epoch: u64, error: Option<String> },
    ContentDone { id: i64, ticket: u64, result: Result<std::sync::Arc<crate::preview::Content>, String> },
    Copied { epoch: u32, result: Result<(), String> },
    Assistant(crate::assistant::Response),
    Mqtt { generation: u64, text: String, notify: bool },
    Relay(String),
    TextEditLoaded { token: u64, result: Result<tiez_core::EntrySnapshot, String> },
    TextEditSaved { token: u64, result: Result<(), String> },
    Opened { epoch: u32, active: bool, choosing: bool, result: Result<(), String> },
    PinDone { old_id: i64, new_id: i64, pinned: bool, session_conflict: bool, error: Option<String> },
    TagEditLoaded { token: u64, expected: Result<tiez_core::services::entries::EntryTagRevision, String> },
    GlobalTagEditLoaded { token: u64, deleting: bool, expected: Result<tiez_core::services::history::GlobalTagEdit, String> },
    TagsDone { token: u64, old_id: i64, new_id: i64, tags: Vec<String>, session_conflict: bool, error: Option<String> },
    ReorderDone { error: Option<String> },
    DeleteLoaded { token: u64, entry: Result<tiez_core::EntrySnapshot, String> },
    Deleted { id: i64, error: Option<String> },
    Cleared { error: Option<String> },
    TagsInfoDone {
        counts: HashMap<String, i32>,
        colors: HashMap<String, String>,
        error: Option<String>,
    },
    SettingSaved { key: String, value: String, error: Option<String> },
    Settings(HashMap<String, String>),
    AppearanceSaved { error: Option<String> },
    Injected { kind: &'static str, error: Option<String> },
    PasteDone { result: Result<String, String> },
    TagManaged { token: u64, session_conflict: bool, error: Option<String> },
    Configured { result: Result<String, String>, settings: Option<HashMap<String, String>> },
    PreferencesReset { error: Option<String> },
    BackupDone { action: BackupAction, result: Result<tiez_core::services::backup::BackupInfo, String> },
    Ext(crate::extensions::Reply),
}

fn tag_managed(core: &Core, token: u64, result: Result<bool, String>) -> OpReply {
    match result {
        Ok(session_conflict) => {
            core.host.publish(tiez_core::Event::ClipboardChanged);
            core.host.publish(tiez_core::Event::SyncRequested);
            OpReply::TagManaged { token, session_conflict, error: None }
        }
        Err(error) => OpReply::TagManaged { token, session_conflict: false, error: Some(error) },
    }
}

fn save_preference(core: &Core, key: String, value: String) -> Result<(), String> {
    if key == "app.deduplicate" {
        tiez_core::services::settings::set_deduplication(&core.settings, &core.db, value == "true").map_err(|e| e.to_string())
    } else {
        core.save_setting(key, value).map_err(|e| e.to_string())
    }
}

/// `get_all_tags_info` (AppError) + `get_colors` (String) have different
/// error types: normalize both to `String` for the reply.
fn tags_info_reply(core: &Core) -> OpReply {
    let counts = tiez_core::services::history::get_all_tags_info(&core.db);
    let counts = counts.map_err(|e| e.to_string());
    let colors = tiez_core::infrastructure::repository::tag_repo::TagRepository::get_colors(
        &core.db.tag_repo,
    ).map_err(|error| tiez_core::error::AppError::from(error).to_string());
    match (counts, colors) {
        (Ok(counts), Ok(colors)) => OpReply::TagsInfoDone { counts, colors, error: None },
        (Err(e), _) | (_, Err(e)) => OpReply::TagsInfoDone {
            counts: HashMap::new(),
            colors: HashMap::new(),
            error: Some(e),
        },
    }
}

/// Entry point of the ops worker thread.
pub fn spawn_worker(
    core: Core,
    tx: Sender<OpRequest>,
    rx: Receiver<OpRequest>,
    ui_tx: smol::channel::Sender<UiMsg>,
    runtime: &'static tokio::runtime::Runtime,
) {
    std::thread::Builder::new()
        .name("tiez-gpui-ops".into())
        .spawn(move || worker_loop(core, tx, rx, ui_tx, runtime))
        .expect("spawn ops worker");
}

fn worker_loop(
    core: Core,
    tx: Sender<OpRequest>,
    rx: Receiver<OpRequest>,
    ui_tx: smol::channel::Sender<UiMsg>,
    runtime: &'static tokio::runtime::Runtime,
) {
    while let Ok(req) = rx.recv() {
        if let OpRequest::Search { term, limit, tag_only, epoch, cancel } = req {
            use crate::extensions::shutdown::{self, WriteKind};
            // Keep admission up to and including the last WAL reader drop.
            // Always send the completion, even on cancellation: the panel
            // coalesces any intervening events into one replacement load.
            let guard = shutdown::try_enter(WriteKind::Other);
            let ui = ui_tx.clone();
            let source = core.clone();
            runtime.spawn_blocking(move || {
                let result = if guard.is_some() && !shutdown::requested() {
                    source.search_interruptible(term.clone(), limit, tag_only, &cancel)
                } else { Ok(None) };
                let (entries, incomplete, error) = match result {
                    Ok(Some((entries, incomplete))) => (entries, incomplete, None),
                    Ok(None) => (Vec::new(), false, None),
                    Err(e) => (Vec::new(), false, Some(e.to_string())),
                };
                let _ = ui.try_send(UiMsg::Op(OpReply::SearchDone {
                    entries, term, tag_only, epoch, error, incomplete,
                }));
                drop(guard);
            });
            continue;
        }
        if let OpRequest::OpenDefault { id, epoch, active, mode: OpenMode::Choose } = req {
            // The modal Windows picker must not monopolize the ops queue.
            // Hold admission through the shell call and its temp cleanup.
            use crate::extensions::shutdown::{self, WriteKind};
            use tiez_core::error::AppError;
            let reply = move |result| UiMsg::Op(OpReply::Opened { epoch, active, choosing: true, result });
            let work = shutdown::try_enter(WriteKind::Other).and_then(|guard| {
                let ui = ui_tx.clone();
                let core = core.clone();
                std::thread::Builder::new().name("tiez-open-with".into()).spawn(move || {
                    let _guard = guard;
                    let result = core.open_with_default(id, |path| {
                        if shutdown::requested() {
                            return Err(AppError::Validation("正在退出，已取消选择打开方式。".into()));
                        }
                        crate::win32::choose_app(path)
                    });
                    let _ = ui.send_blocking(reply(result.map_err(|e| e.to_string())));
                }).ok()
            });
            if work.is_none() {
                let error = AppError::Internal("暂时无法启动打开方式选择器。".into());
                let _ = ui_tx.send_blocking(reply(Err(error.to_string())));
            }
            continue;
        }
        if let OpRequest::Relay { send, sequence, at } = req {
            crate::extensions::relay_protocol::start(core.clone(), runtime, send, sequence, at, ui_tx.clone());
            continue;
        }
        if let OpRequest::CheckModel(profile, cancel) = req {
            crate::assistant::check_model(core.clone(), runtime, profile, cancel, ui_tx.clone());
            continue;
        }
        if let OpRequest::Assistant(job) = req {
            crate::assistant::start(core.clone(), runtime, job, ui_tx.clone());
            continue;
        }
        if let OpRequest::CardThumbnail(request) = req {
            request.run(&core);
            continue;
        }
        if let OpRequest::Ext(crate::extensions::Request::Ocr { id, force }) = req {
            crate::extensions::start_ocr(core.clone(), runtime, id, force, ui_tx.clone());
            continue;
        }
        let reply = handle(&core, req, runtime, &tx);
        if matches!(&reply, OpReply::Ext(reply) if !reply.refresh_settings && !reply.has_update()) {
            continue;
        }
        // UI loop is long-lived; send never blocks on an unbounded channel.
        let _ = ui_tx.send_blocking(UiMsg::Op(reply));
    }
}

fn handle(
    core: &Core,
    req: OpRequest,
    runtime: &'static tokio::runtime::Runtime,
    requeue: &Sender<OpRequest>,
) -> OpReply {
    match req {
        OpRequest::Assistant(_) | OpRequest::CheckModel(..) | OpRequest::Search { .. }
        | OpRequest::Relay { .. } => unreachable!("handled in the worker loop"),
        OpRequest::CopyAnswer { output, epoch, sequence } => OpReply::Copied {
            epoch, result: runtime.block_on(core.copy_assistant_result(&output.origin, &output.text, sequence))
                .map_err(|e| e.to_string()),
        },
        OpRequest::PasteAnswer { output, destination } => {
            let result = runtime.block_on(core.paste_assistant_result(&output.origin, output.text, destination))
                .map(|()| "AI 结果已发送粘贴按键。".into()).map_err(|e| e.to_string());
            OpReply::PasteDone { result }
        }
        OpRequest::Configure(command) => {
            use crate::settings::Command;
            let preview = matches!(command, Command::Preview(..) | Command::PreviewSource { .. }
                | Command::PreviewPrivacy { .. } | Command::SearchStatus);
            OpReply::Configured {
                result: command.execute(core).map_err(|e| e.to_string()),
                settings: if preview { None } else { crate::assistant::ui_settings(core).ok() },
            }
        }
        OpRequest::PasteShortcut { action, parked, destination } => {
            use crate::win32::hotkeys::Action;
            let result = runtime.block_on(tiez_core::services::clipboard_ops::paste_shortcut(
                core, action == Action::Next, action != Action::Plain, parked, destination,
            ));
            OpReply::PasteDone { result: result.map(|_| "已发送粘贴按键".to_owned()).map_err(|e| e.to_string()) }
        }
        OpRequest::CardThumbnail(_) => unreachable!("handled by the worker loop"),
        OpRequest::LoadGlobalTagEdit { name, deleting, token } => OpReply::GlobalTagEditLoaded {
            token, deleting, expected: tiez_core::services::history::global_tag_edit(&core.db, &core.session, &name).map_err(|err| err.to_string()),
        },
        OpRequest::ManageTag { token, expected, name } => {
            let name = name.trim();
            let result = if name.is_empty() || name.chars().any(char::is_control) {
                Err("标签名不能为空或包含控制字符".into())
            } else if let Some(expected) = expected {
                tiez_core::services::history::apply_global_tag_edit(core, &expected, Some(name)).map_err(|err| err.to_string())
            } else {
                tiez_core::services::history::create_new_tag(&core.db, name.to_owned()).map(|()| false).map_err(|err| err.to_string())
            };
            tag_managed(core, token, result)
        }
        OpRequest::DeleteTag { token, expected } => tag_managed(core, token,
            tiez_core::services::history::apply_global_tag_edit(core, &expected, None).map_err(|err| err.to_string())),
        OpRequest::ResetPreferences => {
            // Deliberate allowlist: never clear the settings table, credentials,
            // network configuration, identity, user presets, history or OS state.
            let appearance = crate::settings::initial_appearance();
            let result = tiez_core::services::settings::save_appearance_settings(&core.db, appearance, |_| Ok(()))
                .map_err(|e| e.to_string()).and_then(|_| {
                    for (key, value) in crate::settings::INITIAL_PREFERENCES {
                        save_preference(core, key.into(), value.into())?;
                    }
                    for (_, key, _) in crate::panel_options::ASK_APPS {
                        save_preference(core, key.into(), "false".into())?;
                    }
                    Ok(())
                });
            OpReply::PreferencesReset { error: result.err() }
        }
        OpRequest::Backup { path, action } => {
            use tiez_core::services::backup;
            let result = match &action {
                BackupAction::Create => backup::create_backup(&core.db, &core.data_dir, path, env!("CARGO_PKG_VERSION")).map_err(|e| e.to_string()),
                BackupAction::Inspect => backup::inspect_backup(path).map_err(|e| e.to_string()),
                BackupAction::Restore(info) => backup::schedule_backup_restore(&core.data_dir, info).map_err(|e| e.to_string()),
            };
            OpReply::BackupDone { action, result }
        }
        OpRequest::Shutdown { attempt, deadline, install } => {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let error = if !crate::extensions::shutdown::is_current(attempt) || remaining.is_zero() {
                Some("退出已取消或等待时间已用完，未启动 Core 写入屏障".into())
            } else if install.as_ref().is_some_and(|config| !config.current_for_install(core)) {
                Some("更新设置已更改或安装授权不可用，请重新检查。".into())
            } else if install.is_some() {
                core.flush_for_update(deadline.saturating_duration_since(std::time::Instant::now())).err()
            } else {
                core.flush_pending_writes(remaining).err()
            };
            OpReply::ShutdownReady { attempt, error }
        }
        OpRequest::CancelShutdown { attempt } => {
            if crate::extensions::shutdown::is_current(attempt) {
                core.resume_after_shutdown();
            }
            // Reopen admission only after Core recovery. Otherwise a queued
            // pulse could apply entries while the old barrier still closes
            // capture. The token keeps an old recovery out of a newer exit.
            crate::extensions::shutdown::resume_after_shutdown(attempt);
            if !crate::extensions::shutdown::requested() {
                crate::extensions::resume_after_shutdown(core, runtime);
            }
            OpReply::ShutdownCancelled { attempt }
        }
        OpRequest::LoadHistory { limit, offset, content_type, anchor, epoch } => {
            let result = if let Some(anchor) = anchor {
                core.history_from(limit, content_type, anchor)
            } else {
                core.history(limit, offset, content_type)
            };
            match result {
                Ok(entries) => {
                    let db_rows = entries.iter().filter(|e| e.id > 0).count();
                    OpReply::History {
                        entries,
                        limit,
                        offset,
                        db_rows,
                        epoch,
                        error: None,
                    }
                }
                Err(e) => OpReply::History {
                    entries: Vec::new(),
                    limit,
                    offset,
                    db_rows: 0,
                    epoch,
                    error: Some(e.to_string()),
                },
            }
        }
        OpRequest::TagItems { tag, epoch } => {
            match tiez_core::services::history::get_tag_items(&core.db, tag.clone()) {
                Ok(entries) => OpReply::TagItemsDone { tag, entries, epoch, error: None },
                Err(e) => OpReply::TagItemsDone { tag, entries: Vec::new(), epoch, error: Some(e.to_string()) },
            }
        }
        OpRequest::Content { id, ticket, rich } => OpReply::ContentDone {
            id, ticket,
            result: crate::preview::Content::read(core, id, rich).map_err(|e| e.to_string()),
        },
        OpRequest::CopyEntry { id, epoch } => OpReply::Copied {
            epoch, result: runtime.block_on(core.copy_public_entry(id))
                .map_err(|e| e.to_string()),
        },
        OpRequest::LoadTextEdit { id, token } => OpReply::TextEditLoaded {
            token, result: core.editable_text(id).map_err(|e| e.to_string()),
        },
        OpRequest::SaveTextEdit { expected, text, token } => OpReply::TextEditSaved {
            token, result: core.save_text_edit(&expected, text).map_err(|e| e.to_string()),
        },
        OpRequest::OpenDefault { id, epoch, active, mode } => OpReply::Opened {
            epoch, active, choosing: false, result: match mode {
                OpenMode::System => core.open_with_default(id, crate::win32::open_default),
                OpenMode::Reveal => core.reveal_entry(id, crate::win32::reveal),
                OpenMode::Choose => unreachable!("handled in worker loop"),
            }.map_err(|error| error.to_string()),
        },
        OpRequest::Pin { id, pinned } => match core.pin_with_result(id, pinned) {
            Ok(result) => OpReply::PinDone { old_id: id, new_id: result.id, pinned, session_conflict: result.session_conflict, error: None },
            Err(e) => OpReply::PinDone { old_id: id, new_id: id, pinned, session_conflict: false, error: Some(e.to_string()) },
        },
        OpRequest::LoadTagEdit { id, token } => OpReply::TagEditLoaded {
            token, expected: core.entry_tag_revision(id).map_err(|err| err.to_string()),
        },
        OpRequest::SetTags { token, id, expected, tags } => match core.set_tags(&expected, tags.clone()) {
            Ok(result) => OpReply::TagsDone { token, old_id: id, new_id: result.id, tags, session_conflict: result.session_conflict, error: None },
            Err(e) => OpReply::TagsDone { token, old_id: id, new_id: id, tags, session_conflict: false, error: Some(e.to_string()) },
        },
        OpRequest::ReorderPins { orders } => match core.reorder_pins(orders) {
            Ok(()) => OpReply::ReorderDone { error: None },
            Err(e) => OpReply::ReorderDone { error: Some(e.to_string()) },
        },
        OpRequest::LoadDelete { id, token } => OpReply::DeleteLoaded {
            token, entry: core.entry_snapshot(id).map_err(|err| err.to_string()),
        },
        OpRequest::DeleteConfirmed { expected } => OpReply::Deleted {
            id: expected.entry.id, error: core.delete_confirmed(&expected).err().map(|err| err.to_string()),
        },
        OpRequest::Delete { id } => match core.delete(id) {
            Ok(()) => OpReply::Deleted { id, error: None },
            Err(e) => OpReply::Deleted { id, error: Some(e.to_string()) },
        },
        OpRequest::ClearHistory => match core.clear_history() {
            Ok(()) => OpReply::Cleared { error: None },
            Err(e) => OpReply::Cleared { error: Some(e.to_string()) },
        },
        OpRequest::TagsInfo => {
            tags_info_reply(core)
        }
        OpRequest::SaveSetting { key, value } => match save_preference(core, key.clone(), value.clone()) {
            Ok(()) => OpReply::SettingSaved { key, value, error: None },
            Err(e) => OpReply::SettingSaved { key, value, error: Some(e) },
        },
        OpRequest::GetSettings => {
            OpReply::Settings(crate::assistant::ui_settings(core).unwrap_or_default())
        }
        OpRequest::SaveAppearance { settings } => {
            // No Tauri asset scope in this host: the GPUI panel reads the
            // background file from disk in-process, so every path is fine.
            let result = tiez_core::services::settings::save_appearance_settings(
                &core.db,
                settings,
                |_| Ok(()),
            );
            OpReply::AppearanceSaved {
                error: result.err().map(|e| e.to_string()),
            }
        }
        OpRequest::SetTagColor { tag, color } => {
            let result = tiez_core::infrastructure::repository::tag_repo::TagRepository::set_color(
                &core.db.tag_repo,
                &tag,
                Some(color),
            );
            match result {
                Ok(()) => tags_info_reply(core),
                Err(e) => OpReply::TagsInfoDone {
                    counts: HashMap::new(),
                    colors: HashMap::new(),
                    error: Some(tiez_core::error::AppError::from(e).to_string()),
                },
            }
        }
        OpRequest::InjectEntry { data, source } => {
            let kind: &'static str = match &data {
                ClipboardData::Text(_) => "text",
                ClipboardData::RichText { .. } => "rich_text",
                ClipboardData::Image { .. } => "image",
                ClipboardData::Files(_) => "file",
            };
            tiez_core::services::clipboard::process_new_entry(core, data, Some(source), None);
            OpReply::Injected { kind, error: None }
        }
        OpRequest::PasteEntry { entry_id, rich, code_hint, destination } => {
            let result = runtime.block_on(core.paste_panel_entry(entry_id, rich, destination));
            let result = result.map(|()| if code_hint {
                "已发送验证码输入按键。".to_owned()
            } else if rich {
                format!("已发送富文本粘贴按键，条目 #{entry_id}")
            } else {
                format!("已发送纯文本粘贴按键，条目 #{entry_id}")
            }).map_err(|error| error.to_string());
            OpReply::PasteDone { result }
        }
        OpRequest::PasteEmoji(request) => OpReply::PasteDone {
            result: crate::extensions::perform_emoji(core, runtime, request),
        },
        OpRequest::Ext(request) => OpReply::Ext(crate::extensions::perform(core, request, runtime, requeue)),
    }
}

/// Convenience constructor for `Arc` receivers shared with the UI loop.
pub fn channel() -> (std::sync::mpsc::Sender<OpRequest>, Receiver<OpRequest>) {
    std::sync::mpsc::channel::<OpRequest>()
}
