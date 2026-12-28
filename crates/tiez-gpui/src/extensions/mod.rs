//! Stage 3C extension hub.
//!
//! The main panel only opens a lane, posts a [`Request`], and paints
//! [`render_lane`]. Cloud sync, LAN transfer, emoji, and OCR do not call each
//! other. Handoff details are in `docs/stage3c-gpui-extensions-handoff.md`.

mod cloud;
mod cloud_protocol;
pub(crate) use cloud_protocol::normalize_id as normalize_device_id;
mod emoji;
mod emoji_view;
mod ocr;
mod relay;
pub(crate) mod relay_protocol;
pub mod shutdown;
mod transfer;
mod view;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use gpui::{AnyElement, Context, Entity, IntoElement, Window};
use gpui_component::input::InputState;
use tiez_core::Core;

use crate::model::PanelModel;
use crate::ops::OpRequest;

pub use cloud::Status as CloudStatus;
pub use emoji::{EmojiGroup, EmojiRequest, perform_emoji};
pub use ocr::Snapshot as OcrSnapshot;
pub use transfer::Status as TransferStatus;

static PULSE_ARMED: AtomicBool = AtomicBool::new(false);
static PULSE_NEEDED: AtomicBool = AtomicBool::new(false);
static PULSE_QUEUED: AtomicBool = AtomicBool::new(false);
static PULSE_SETTINGS: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Which extension surface is covering the history list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Cloud,
    Transfer,
    Emoji,
    Ocr,
}

/// Each edit owns a fresh input, including its undo history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    WebdavUrl,
    WebdavUser,
    WebdavPassword,
    WebdavBase,
    Interval,
    Snapshot,
    TransferPort,
    TransferPath,
    TransferChat,
    TransferFile,
    RelayKey,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::WebdavUrl => "WebDAV 地址",
            Field::WebdavUser => "WebDAV 用户名",
            Field::WebdavPassword => "WebDAV 密码",
            Field::WebdavBase => "同步目录",
            Field::Interval => "增量间隔（秒）",
            Field::Snapshot => "全量间隔（分钟）",
            Field::TransferPort => "端口",
            Field::TransferPath => "保存目录",
            Field::TransferChat => "发给手机的文字",
            Field::TransferFile => "发给手机的文件路径",
            Field::RelayKey => "接力密钥",
        }
    }

    pub fn setting_key(self) -> Option<&'static str> {
        match self {
            Field::WebdavUrl => Some("cloud_sync_webdav_url"),
            Field::WebdavUser => Some("cloud_sync_webdav_username"),
            Field::WebdavPassword => None,
            Field::WebdavBase => Some("cloud_sync_webdav_base_path"),
            Field::Interval => Some("cloud_sync_interval_sec"),
            Field::Snapshot => Some("cloud_sync_snapshot_interval_min"),
            Field::TransferPort => Some("file_server_port"),
            Field::TransferPath => Some("file_transfer_path"),
            Field::TransferChat | Field::TransferFile | Field::RelayKey => None,
        }
    }
}

/// Explicit credential. Debug output never includes the value.
#[derive(Clone)]
pub struct Secret(String);

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret")
    }
}

/// Work the ops thread may run. The UI never touches `Core` itself.
#[derive(Debug, Clone)]
pub enum Request {
    Boot,
    Pulse,
    Save { key: String, value: String },
    WebdavPassword(Secret),
    CloudNow,
    TransferToggle { enabled: bool, port: u16 },
    TransferIp { ip: String },
    TransferRefresh,
    TransferCopy { id: u64 },
    TransferLocation { id: Option<u64> },
    TransferSend { text: String },
    TransferShare { path: String },
    EmojiRefresh,
    EmojiAdd { paths: Vec<std::path::PathBuf> },
    EmojiCollect { id: i64 },
    EmojiRemove { path: String },
    Ocr { id: i64, force: bool },
    Copy { text: String },
    RelayStatus,
    RelayGenerate,
    RelayStore { value: Secret },
    RelayClear,
    RelayMigrate,
}

#[derive(Debug)]
pub struct Reply {
    pub hint: Option<String>,
    pub reload_history: bool,
    pub cloud: Option<CloudStatus>,
    pub transfer: Option<TransferStatus>,
    pub favorites: Option<Vec<String>>,
    pub ocr: Option<OcrSnapshot>,
    pub relay: Option<String>,
    pub refresh_settings: bool,
}

impl Reply {
    fn empty() -> Self {
        Self {
            hint: None, reload_history: false, cloud: None, transfer: None, favorites: None,
            ocr: None, relay: None, refresh_settings: false,
        }
    }

    pub fn has_update(&self) -> bool {
        self.hint.is_some() || self.reload_history || self.cloud.is_some() || self.transfer.is_some()
            || self.favorites.is_some() || self.ocr.is_some() || self.relay.is_some()
    }
}
/// Panel-owned extension state. Background work goes through [`perform`].
pub struct Hub {
    pub lane: Option<Lane>,
    pub editing: Option<(Field, Entity<InputState>)>,
    pub booted: bool,
    pub cloud_enabled: bool,
    pub cloud_auto: bool,
    pub interval: String,
    pub snapshot_min: String,
    pub webdav_url: String,
    pub webdav_user: String,
    pub webdav_password_set: bool,
    pub webdav_base: String,
    pub sync_text: bool,
    pub sync_image: bool,
    pub sync_file: bool,
    pub sync_emoji: bool,
    pub cloud: CloudStatus,
    pub transfer_enabled: bool,
    pub transfer_port: String,
    pub transfer_auto_open: bool,
    pub transfer_auto_close: bool,
    pub transfer_auto_copy: bool,
    pub transfer: TransferStatus,
    pub chat_page: Option<usize>,
    pub emoji_enabled: bool,
    pub emoji_tab: String,
    pub favorites: Vec<String>,
    pub groups: Vec<EmojiGroup>,
    pub remove_target: Option<String>,
    pub(crate) previews: crate::thumbnails::Cache,
    char_scroll: gpui::ScrollHandle,
    favorite_scroll: gpui::UniformListScrollHandle,
    pub ocr: OcrSnapshot,
    pub relay_status: String,
}

impl Hub {
    pub fn new() -> Self {
        Self {
            lane: None,
            editing: None,
            booted: false,
            cloud_enabled: false,
            cloud_auto: true,
            interval: "120".into(),
            snapshot_min: "720".into(),
            webdav_url: String::new(),
            webdav_user: String::new(),
            webdav_password_set: false,
            webdav_base: "tiez-sync".into(),
            sync_text: true,
            sync_image: true,
            sync_file: true,
            sync_emoji: true,
            cloud: CloudStatus {
                state: "disabled".into(),
                error: String::new(),
                uploaded: 0,
                received: 0,
                last_sync_at: None,
                apply_generation: 0,
            },
            transfer_enabled: false,
            transfer_port: "12345".into(),
            transfer_auto_open: false,
            transfer_auto_close: false,
            transfer_auto_copy: false,
            chat_page: None,
            transfer: TransferStatus {
                enabled: false,
                port: 0,
                ip: String::new(),
                ips: Vec::new(),
                path: String::new(),
                messages: Vec::new(),
                devices: 0,
                error: String::new(),
            },
            emoji_enabled: true,
            emoji_tab: "emoji".into(),
            favorites: Vec::new(),
            groups: emoji::groups(),
            remove_target: None,
            previews: crate::thumbnails::Cache::gallery(),
            char_scroll: Default::default(),
            favorite_scroll: gpui::UniformListScrollHandle::new(),
            ocr: OcrSnapshot::idle(),
            relay_status: "尚未查询接力密钥。启动和定时脉冲不会打开密钥库。".into(),
        }
    }

    pub fn open(&mut self, lane: Lane) {
        self.editing = None;
        self.chat_page = None;
        self.lane = Some(lane);
    }

    pub fn close(&mut self) {
        self.lane = None;
        self.chat_page = None;
        self.remove_target = None;
        self.editing = None;
    }

    pub fn ingest(&mut self, map: &std::collections::HashMap<String, String>) {
        let flag = |key: &str, default: bool| {
            map.get(key).map(|v| v == "true").unwrap_or(default)
        };
        let cloud_enabled = flag("cloud_sync_enabled", false);
        if self.cloud_enabled && !cloud_enabled {
            self.cloud = cloud::Status::disabled();
        }
        self.cloud_enabled = cloud_enabled;
        self.cloud_auto = map.get("cloud_sync_auto").map(|v| v != "false").unwrap_or(true);
        self.interval = map.get("cloud_sync_interval_sec").cloned().unwrap_or_else(|| "120".into());
        self.snapshot_min = map.get("cloud_sync_snapshot_interval_min").cloned().unwrap_or_else(|| "720".into());
        self.webdav_url = map.get("cloud_sync_webdav_url").cloned().unwrap_or_default();
        self.webdav_user = map.get("cloud_sync_webdav_username").cloned().unwrap_or_default();
        self.webdav_password_set = flag("runtime.webdav_password_set", false);
        self.webdav_base = map.get("cloud_sync_webdav_base_path").cloned().filter(|v| !v.is_empty()).unwrap_or_else(|| "tiez-sync".into());
        if let Some(raw) = map.get("cloud_sync_content_prefs") {
            if let Ok(prefs) = serde_json::from_str::<serde_json::Value>(raw) {
                self.sync_text = prefs.get("text").and_then(|v| v.as_bool()).unwrap_or(true);
                self.sync_image = prefs.get("image").and_then(|v| v.as_bool()).unwrap_or(true);
                self.sync_file = prefs.get("file_path").and_then(|v| v.as_bool()).unwrap_or(true);
                self.sync_emoji = prefs.get("emoji").and_then(|v| v.as_bool()).unwrap_or(true);
            }
        }
        self.transfer_enabled = flag("file_server_enabled", false);
        let pulse_needed = (self.cloud_enabled && self.cloud_auto) || self.transfer_enabled;
        if PULSE_NEEDED.swap(pulse_needed, Ordering::AcqRel) != pulse_needed {
            PULSE_SETTINGS.notify_one();
        }
        self.transfer_port = map.get("file_server_port").cloned().unwrap_or_else(|| "12345".into());
        self.transfer_auto_open = flag("file_transfer_auto_open", false);
        self.transfer_auto_close = flag("file_transfer_auto_close", false);
        self.transfer_auto_copy = flag("file_transfer_auto_copy", false);
        self.emoji_enabled = map.get(emoji::ENABLED_KEY).map(|v| v != "false").unwrap_or(true);
        self.emoji_tab = map.get(emoji::TAB_KEY).cloned().unwrap_or_else(|| "emoji".into());
        if self.cloud.state == "disabled" && self.cloud_enabled {
            self.cloud.state = "idle".into();
        }
    }

    pub fn field_value(&self, field: Field) -> String {
        match field {
            Field::WebdavUrl => self.webdav_url.clone(),
            Field::WebdavUser => self.webdav_user.clone(),
            Field::WebdavPassword => String::new(),
            Field::WebdavBase => self.webdav_base.clone(),
            Field::Interval => self.interval.clone(),
            Field::Snapshot => self.snapshot_min.clone(),
            Field::TransferPort => self.transfer_port.clone(),
            Field::TransferPath => self.transfer.path.clone(),
            Field::TransferChat | Field::TransferFile | Field::RelayKey => String::new(),
        }
    }

    pub fn content_prefs_json(&self) -> String {
        serde_json::json!({
            "text": self.sync_text,
            "image": self.sync_image,
            "file_path": self.sync_file,
            "emoji": self.sync_emoji,
        })
        .to_string()
    }

    pub fn apply(&mut self, reply: Reply) -> (Option<String>, bool) {
        if let Some(status) = reply.cloud {
            if status.state != "unchanged" {
                let generation = status.apply_generation;
                self.cloud = status;
                if generation != 0 && generation == cloud::generation() {
                    cloud::clear_apply();
                }
            }
        }
        if let Some(status) = reply.transfer {
            // transfer_enabled is the persisted boot/retry preference, while
            // transfer.enabled reflects the listener actually bound now.
            if status.port > 0 {
                self.transfer_port = status.port.to_string();
            }
            self.transfer = status;
        }
        if let Some(paths) = reply.favorites {
            self.favorites = paths;
        }
        if let Some(ocr) = reply.ocr {
            self.ocr = ocr;
        }
        if let Some(relay) = reply.relay {
            self.relay_status = relay;
        }
        (reply.hint, reply.reload_history)
    }
}

pub fn queue_pulse(requeue: &Sender<OpRequest>) {
    if shutdown::requested() || PULSE_QUEUED.swap(true, Ordering::AcqRel) {
        return;
    }
    if requeue.send(OpRequest::Ext(Request::Pulse)).is_err() {
        PULSE_QUEUED.store(false, Ordering::Release);
    }
}

fn arm_background(runtime: &'static tokio::runtime::Runtime, requeue: Sender<OpRequest>) {
    if PULSE_ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    runtime.spawn(async move {
        loop {
            if !PULSE_NEEDED.load(Ordering::Acquire) {
                PULSE_SETTINGS.notified().await;
                continue;
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                    if PULSE_NEEDED.load(Ordering::Acquire) { queue_pulse(&requeue); }
                }
                _ = PULSE_SETTINGS.notified() => {}
            }
        }
    });
}

/// Called by the ops worker after its Core recovery, never from the UI.
/// Rebind only if the listener actually ended while admission was closed.
pub fn resume_after_shutdown(core: &Core, runtime: &'static tokio::runtime::Runtime) {
    if !shutdown::requested() {
        let _ = transfer::boot_if_enabled(core, runtime);
    }
}

pub fn start_ocr(
    core: Core,
    runtime: &'static tokio::runtime::Runtime,
    id: i64,
    force: bool,
    ui: smol::channel::Sender<crate::UiMsg>,
) {
    let result = |ocr: OcrSnapshot| {
        let mut reply = Reply::empty();
        reply.hint = Some(if ocr.error.is_some() { "图片识别失败".into() } else { "图片识别完成".into() });
        reply.ocr = Some(ocr);
        crate::UiMsg::Op(crate::ops::OpReply::Ext(reply))
    };
    let Some(guard) = shutdown::try_enter(shutdown::WriteKind::Ocr) else {
        let _ = ui.try_send(result(OcrSnapshot {
            entry_id: id, error: Some("扩展宿主正在退出".into()), ..OcrSnapshot::idle()
        }));
        return;
    };
    runtime.spawn_blocking(move || {
        let reply = result(ocr::analyze(&core, runtime, id, force));
        let _ = ui.try_send(reply);
        drop(guard);
    });
}

pub fn perform(
    core: &Core,
    request: Request,
    runtime: &'static tokio::runtime::Runtime,
    requeue: &Sender<OpRequest>,
) -> Reply {
    let mut reply = Reply::empty();
    let pulse = matches!(request, Request::Pulse);
    if pulse { PULSE_QUEUED.store(false, Ordering::Release); }
    let Some(_guard) = shutdown::try_enter(write_kind(&request)) else {
        if !pulse { reply.hint = Some("扩展宿主正在退出，已拒绝新的云同步、识别和传输任务".into()); }
        return reply;
    };
    reply.refresh_settings = !pulse;
    match request {
        Request::Boot => {
            arm_background(runtime, requeue.clone());
            let status = transfer::boot_if_enabled(core, runtime);
            if !status.error.is_empty() { reply.hint = Some(format!("启动接收服务失败：{}", status.error)); }
            reply.transfer = Some(status);
        }
        Request::Pulse => {
            let status = cloud::pulse(core, runtime);
            if !matches!(status.state.as_str(), "disabled" | "unchanged") {
                reply.cloud = Some(status);
            }
            // Reconcile persisted admission after cancelled shutdown too.
            // The old accept task may have finished just after recovery.
            reply.hint = transfer::take_idle_note();
            reply.transfer = if reply.hint.is_some() {
                Some(transfer::snapshot(core))
            } else {
                transfer::refresh_if_enabled(core, runtime)
            };
            reply.reload_history = reply.cloud.as_ref().is_some_and(|s| s.received > 0);
        }
        Request::WebdavPassword(Secret(value)) => {
            use tiez_core::error::AppError;
            reply.hint = Some(if value.len() > 4096 || value.chars().any(char::is_control)
                || value.starts_with("plain:") || value.starts_with("dpapi:") {
                AppError::Validation("请检查 WebDAV 密码格式，最长 4096 字节。".into()).to_string()
            } else {
                let clear = value.is_empty();
                match core.save_setting("cloud_sync_webdav_password".into(), value) {
                    Ok(()) if clear => "已清除 WebDAV 密码，保留原有同步 API 密钥。".into(),
                    Ok(()) => "已保存 WebDAV 密码。".into(),
                    Err(_) => AppError::Encryption("无法保护或保存 WebDAV 密码，原值已保留。".into()).to_string(),
                }
            });
        }
        Request::Save { key, value } if key == "file_server_port" => {
            let status = transfer::set_port(core, runtime, &value);
            reply.hint = Some(if !status.error.is_empty() {
                format!("设置端口失败：{}", status.error)
            } else if status.enabled {
                format!("接收服务正在使用端口 {}。", status.port)
            } else {
                "已保存端口，接收服务保持关闭。".into()
            });
            reply.transfer = Some(status);
        }
        Request::Save { key, value } => {
            let saved = save_setting(core, &key, &value);
            if key == "file_transfer_path" { reply.transfer = Some(transfer::snapshot(core)); }
            reply.hint = Some(match saved {
                Ok(()) => "设置已保存。".into(),
                Err(err) => format!("保存失败: {err}"),
            });
        }
        Request::CloudNow => {
            reply.cloud = Some(cloud::sync_now(core, runtime));
            reply.reload_history = reply.cloud.as_ref().is_some_and(|s| s.received > 0);
            reply.hint = Some("云同步已执行".into());
        }
        Request::TransferToggle { enabled, port } => {
            let status = transfer::toggle(core, runtime, enabled, port);
            reply.hint = Some(if !status.error.is_empty() {
                format!("更改接收服务失败：{}", status.error)
            } else if status.enabled {
                format!("局域网接收已打开，实际端口为 {}。", status.port)
            } else { "局域网接收已关闭。".into() });
            reply.transfer = Some(status);
        }
        Request::TransferIp { ip } => {
            transfer::set_display_ip(ip);
            reply.transfer = Some(transfer::snapshot(core));
        }
        Request::TransferRefresh => {
            reply.refresh_settings = false;
            reply.transfer = Some(transfer::snapshot(core));
        }
        Request::TransferCopy { id } => {
            reply.refresh_settings = false;
            reply.hint = Some(match transfer::copy_text(runtime, id) {
                Ok(()) => "已复制完整传输文字。".into(),
                Err(error) => format!("复制失败：{error}"),
            });
        }
        Request::TransferLocation { id } => {
            reply.refresh_settings = false;
            if let Err(error) = transfer::locate(core, id) { reply.hint = Some(format!("定位失败：{error}")); }
        }
        Request::TransferSend { text } => {
            reply.hint = Some(match transfer::send_text(text) {
                Ok(()) => "已放入传输记录，手机轮询后可见。".into(),
                Err(error) => format!("发送失败：{error}"),
            });
            reply.transfer = Some(transfer::snapshot(core));
        }
        Request::TransferShare { path } => {
            reply.hint = Some(match transfer::share_file(core, path) {
                Ok(_) => "已共享该文件".into(),
                Err(err) => format!("共享失败：{err}"),
            });
            reply.transfer = Some(transfer::snapshot(core));
        }
        Request::EmojiRefresh => {
            reply.refresh_settings = false;
            match emoji::refresh(core) {
                Ok(paths) => reply.favorites = Some(paths),
                Err(error) => reply.hint = Some(format!("读取收藏失败：{error}")),
            }
        }
        Request::EmojiAdd { .. } | Request::EmojiCollect { .. } | Request::EmojiRemove { .. } => {
            let change = match request {
                Request::EmojiAdd { paths } => emoji::add_files(core, paths),
                Request::EmojiCollect { id } => emoji::collect_entry(core, id),
                Request::EmojiRemove { path } => emoji::remove_favorite(core, &path).map(|paths| (paths, 0)),
                _ => unreachable!(),
            };
            match change {
                Ok((paths, skipped)) => {
                    reply.favorites = Some(paths);
                    // Deliver the local grid before the optional network round trip.
                    cloud::request_soon();
                    queue_pulse(requeue);
                    reply.hint = Some(if skipped == 0 { "已更新表情收藏".into() } else {
                        format!("{skipped} 项导入失败，请选择 8 MiB 以内的 PNG、JPG、GIF 或 WebP。")
                    });
                }
                Err(err) => reply.hint = Some(format!("更新收藏失败：{err}")),
            }
        }
        Request::Ocr { .. } => unreachable!("OCR is dispatched before synchronous extension work"),
        Request::Copy { text } => {
            reply.hint = Some(match emoji::copy_text(runtime, text) {
                Ok(()) => "已复制到剪贴板".into(),
                Err(err) => format!("复制失败: {err}"),
            });
        }
        Request::RelayStatus => {
            let text = relay::status(core);
            reply.relay = Some(text.clone());
            reply.hint = Some(text);
        }
        Request::RelayGenerate => {
            let text = relay::generate(core);
            reply.relay = Some(text.clone());
            reply.hint = Some(text);
        }
        Request::RelayStore { value } => {
            let text = relay::store(core, &value.0);
            reply.relay = Some(text.clone());
            reply.hint = Some(text);
        }
        Request::RelayClear => {
            let text = relay::clear(core);
            reply.relay = Some(text.clone());
            reply.hint = Some(text);
        }
        Request::RelayMigrate => {
            let text = relay::migrate(core);
            reply.relay = Some(text.clone());
            reply.hint = Some(text);
        }
    }
    if let Some(status) = &reply.cloud {
        if status.state == "error" {
            reply.hint = Some(format!("云同步有步骤失败：{}", status.error));
        }
        if status.apply_generation != 0 {
            reply.favorites = emoji::refresh(core).ok();
        }
    }
    reply
}

fn write_kind(request: &Request) -> shutdown::WriteKind {
    match request {
        Request::Pulse | Request::CloudNow | Request::EmojiRefresh | Request::EmojiCollect { .. } | Request::EmojiAdd { .. } | Request::EmojiRemove { .. } => {
            shutdown::WriteKind::Cloud
        }
        Request::Ocr { .. } => shutdown::WriteKind::Ocr,
        Request::Boot
        | Request::TransferToggle { .. }
        | Request::TransferIp { .. }
        | Request::TransferRefresh
        | Request::TransferCopy { .. }
        | Request::TransferLocation { .. }
        | Request::TransferSend { .. }
        | Request::TransferShare { .. } => shutdown::WriteKind::Transfer,
        Request::Save { key, .. } if key.starts_with("file_") => shutdown::WriteKind::Transfer,
        Request::Save { .. }
        | Request::WebdavPassword(_)
        | Request::Copy { .. }
        | Request::RelayStatus
        | Request::RelayGenerate
        | Request::RelayStore { .. }
        | Request::RelayClear
        | Request::RelayMigrate => shutdown::WriteKind::Other,
    }
}

fn save_setting(core: &Core, key: &str, value: &str) -> Result<(), String> {
    match key {
        "file_transfer_path" => {
            let folder = value.trim();
            if !folder.is_empty() {
                tiez_core::transfer_file::receive_directory(core, std::path::Path::new(folder))
                    .map_err(|e| e.to_string())?;
            }
            core.save_setting(key.into(), folder.into()).map_err(|e| e.to_string())
        }
        "file_transfer_auto_close" => {
            let enabled = value == "true";
            let saved = tiez_core::services::settings::set_file_server_auto_close(
                &core.settings,
                &core.db,
                enabled,
            )
            .map_err(|e| e.to_string());
            if saved.is_ok() {
                transfer::set_auto_close(enabled);
            }
            saved
        }
        "file_transfer_auto_copy" => {
            tiez_core::services::settings::set_auto_copy_file(&core.settings, &core.db, value == "true")
                .map_err(|e| e.to_string())
        }
        "file_transfer_auto_open" => {
            tiez_core::services::settings::set_file_transfer_auto_open(&core.db, value == "true")
                .map_err(|e| e.to_string())
        }
        _ => core.save_setting(key.to_string(), value.to_string()).map_err(|e| e.to_string()),
    }
}

pub fn render_lane(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> AnyElement {
    view::render_lane(model, window, cx).into_any_element()
}

pub fn field_label(field: Field) -> &'static str {
    field.label()
}

pub fn cloud_apply_active() -> bool {
    cloud::apply_active()
}

pub fn request_cloud_soon() {
    cloud::request_soon();
}

pub fn emoji_tab_key() -> &'static str {
    emoji::TAB_KEY
}
