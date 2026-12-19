//! Background operation worker: UI requests serialize `tiez-core` database
//! calls here (transfer tasks also share its `Arc<Mutex<Connection>>`), plus paste calls
//! that must run on the Tokio runtime (time driver required by the core's
//! settle sleeps).
//!
//! Every request posts exactly one reply to the UI channel; the UI never
//! blocks on storage.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};

use tiez_core::domain::models::ClipboardEntry;
use tiez_core::services::clipboard::ClipboardData;
use tiez_core::Core;

use crate::UiMsg;

#[derive(Debug, Clone)]
pub enum OpRequest {
    /// FIFO shutdown barrier: complete queued operations before exiting.
    Shutdown { attempt: u64, deadline: std::time::Instant },
    CancelShutdown { attempt: u64 },
    /// Paged history load. `offset` counts persistent DB rows only.
    /// `epoch` lets the model drop replies that predate a newer request.
    LoadHistory { limit: i32, offset: i32, content_type: Option<String>, epoch: u64 },
    Search { term: String, limit: i32, tag_only: bool, epoch: u64 },
    TagItems { tag: String, epoch: u64 },
    Content { id: i64 },
    Pin { id: i64, pinned: bool },
    SetTags { id: i64, tags: Vec<String> },
    ReorderPins { orders: Vec<(i64, i64)> },
    Delete { id: i64 },
    ClearHistory,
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
    /// Full paste closed loop via `core.copy_entry(entry, true, rich)`.
    /// Must run on the Tokio runtime (core sleeps with tokio::time).
    PasteEntry { entry: ClipboardEntry, rich: bool },
    /// Stage 3C extension work. UI requests still serialize on this thread.
    Ext(crate::extensions::Request),
}

#[derive(Debug)]
pub enum OpReply {
    ShutdownReady { attempt: u64, error: Option<String> },
    ShutdownCancelled,
    History {
        entries: Vec<ClipboardEntry>,
        limit: i32,
        offset: i32,
        content_type: Option<String>,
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
    },
    TagItemsDone { tag: String, entries: Vec<ClipboardEntry>, epoch: u64, error: Option<String> },
    ContentDone { id: i64, text: String, error: Option<String> },
    PinDone { old_id: i64, new_id: i64, pinned: bool, error: Option<String> },
    TagsDone { old_id: i64, new_id: i64, tags: Vec<String>, error: Option<String> },
    ReorderDone { error: Option<String> },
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
    PasteDone { entry_id: i64, rich: bool, error: Option<String> },
    Ext(crate::extensions::Reply),
}

fn err_string(e: &tiez_core::error::AppError) -> String {
    format!("{e:?}")
}

/// `get_all_tags_info` (AppError) + `get_colors` (String) have different
/// error types: normalize both to `String` for the reply.
fn tags_info_reply(core: &Core) -> OpReply {
    let counts = tiez_core::services::history::get_all_tags_info(&core.db);
    let counts = counts.map_err(|e| e.to_string());
    let colors = tiez_core::infrastructure::repository::tag_repo::TagRepository::get_colors(
        &core.db.tag_repo,
    );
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
        let reply = handle(&core, req, runtime, &tx);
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
        OpRequest::Shutdown { attempt, deadline } => {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let error = if !crate::extensions::shutdown::is_current(attempt) || remaining.is_zero() {
                Some("退出已取消或等待时间已用完，未启动 Core 写入屏障".into())
            } else {
                core.flush_pending_writes(remaining).err()
            };
            OpReply::ShutdownReady { attempt, error }
        }
        OpRequest::CancelShutdown { attempt } => {
            core.resume_after_shutdown();
            // Reopen admission only after Core recovery. Otherwise a queued
            // pulse could apply entries while the old barrier still closes
            // capture. The token keeps an old recovery out of a newer exit.
            crate::extensions::shutdown::resume_after_shutdown(attempt);
            if !crate::extensions::shutdown::requested() {
                crate::extensions::resume_after_shutdown(core, runtime);
            }
            OpReply::ShutdownCancelled
        }
        OpRequest::LoadHistory { limit, offset, content_type, epoch } => {
            match core.history(limit, offset, content_type.clone()) {
                Ok(entries) => {
                    let db_rows = entries.iter().filter(|e| e.id > 0).count();
                    OpReply::History {
                        entries,
                        limit,
                        offset,
                        content_type,
                        db_rows,
                        epoch,
                        error: None,
                    }
                }
                Err(e) => OpReply::History {
                    entries: Vec::new(),
                    limit,
                    offset,
                    content_type,
                    db_rows: 0,
                    epoch,
                    error: Some(err_string(&e)),
                },
            }
        }
        OpRequest::Search { term, limit, tag_only, epoch } => {
            match core.search(term.clone(), limit, tag_only) {
                Ok(entries) => OpReply::SearchDone { entries, term, tag_only, epoch, error: None },
                Err(e) => OpReply::SearchDone {
                    entries: Vec::new(),
                    term,
                    tag_only,
                    epoch,
                    error: Some(err_string(&e)),
                },
            }
        }
        OpRequest::TagItems { tag, epoch } => {
            match tiez_core::services::history::get_tag_items(&core.db, tag.clone()) {
                Ok(entries) => OpReply::TagItemsDone { tag, entries, epoch, error: None },
                Err(e) => OpReply::TagItemsDone { tag, entries: Vec::new(), epoch, error: Some(err_string(&e)) },
            }
        }
        OpRequest::Content { id } => match core.content(id) {
            Ok(text) => OpReply::ContentDone { id, text, error: None },
            Err(e) => OpReply::ContentDone { id, text: String::new(), error: Some(err_string(&e)) },
        },
        OpRequest::Pin { id, pinned } => match core.pin(id, pinned) {
            Ok(new_id) => OpReply::PinDone { old_id: id, new_id, pinned, error: None },
            Err(e) => OpReply::PinDone { old_id: id, new_id: id, pinned, error: Some(err_string(&e)) },
        },
        OpRequest::SetTags { id, tags } => match core.set_tags(id, tags.clone()) {
            Ok(new_id) => OpReply::TagsDone { old_id: id, new_id, tags, error: None },
            Err(e) => OpReply::TagsDone { old_id: id, new_id: id, tags, error: Some(err_string(&e)) },
        },
        OpRequest::ReorderPins { orders } => match core.reorder_pins(orders) {
            Ok(()) => OpReply::ReorderDone { error: None },
            Err(e) => OpReply::ReorderDone { error: Some(err_string(&e)) },
        },
        OpRequest::Delete { id } => match core.delete(id) {
            Ok(()) => OpReply::Deleted { id, error: None },
            Err(e) => OpReply::Deleted { id, error: Some(err_string(&e)) },
        },
        OpRequest::ClearHistory => match core.clear_history() {
            Ok(()) => OpReply::Cleared { error: None },
            Err(e) => OpReply::Cleared { error: Some(err_string(&e)) },
        },
        OpRequest::TagsInfo => {
            tags_info_reply(core)
        }
        OpRequest::SaveSetting { key, value } => match core.save_setting(key.clone(), value.clone()) {
            Ok(()) => OpReply::SettingSaved { key, value, error: None },
            Err(e) => OpReply::SettingSaved { key, value, error: Some(err_string(&e)) },
        },
        OpRequest::GetSettings => {
            OpReply::Settings(tiez_core::services::settings::get_settings(&core.db).unwrap_or_default())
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
                    error: Some(e),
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
        OpRequest::PasteEntry { entry, rich } => {
            let entry_id = entry.id;
            let core_for_paste = core.clone();
            let result = runtime.block_on(async move {
                core_for_paste.copy_entry(&entry, true, rich).await
            });
            match result {
                Ok(()) => OpReply::PasteDone { entry_id, rich, error: None },
                Err(e) => OpReply::PasteDone { entry_id, rich, error: Some(err_string(&e)) },
            }
        }
        OpRequest::Ext(request) => OpReply::Ext(crate::extensions::perform(core, request, runtime, requeue)),
    }
}

/// Convenience constructor for `Arc` receivers shared with the UI loop.
pub fn channel() -> (std::sync::mpsc::Sender<OpRequest>, Receiver<OpRequest>) {
    std::sync::mpsc::channel::<OpRequest>()
}
