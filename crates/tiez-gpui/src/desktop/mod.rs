//! Stage 3A integration boundary. `native` owns OS resources, this module
//! owns presentation/controller state, and settings writes use the ops queue.
//! Never call Core or Windows APIs from the GPUI render path.

#[cfg(windows)]
mod autostart;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod native;
#[cfg(target_os = "macos")]
#[path = "macos/autostart.rs"]
mod autostart;
#[cfg(target_os = "macos")]
#[path = "macos/instance.rs"]
mod instance;
#[cfg(target_os = "macos")]
#[path = "macos/session.rs"]
mod session;
#[cfg(target_os = "macos")]
#[path = "macos/native.rs"]
mod native;
pub(crate) mod updater;

pub use instance::InstanceGuard;
pub use instance::lock_data_dir as instance_data_lock;
pub use native::Runtime;

use crate::i18n::tr;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui::{div, px, AnyElement, Context, SharedString, Window, prelude::*};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use crate::{model::PanelModel, ops::OpRequest, UiMsg};
use native::Command;
use updater::{AvailableUpdate, StagedUpdate, UpdateConfig};

#[derive(Clone, PartialEq, Eq)]
pub struct Preferences {
    pub silent: bool,
    pub notifications: bool,
    pub hide_tray: bool,
}

impl Preferences {
    pub fn from_settings(settings: &HashMap<String, String>) -> Self {
        Self {
            silent: settings.get("app.silent_start").is_none_or(|s| s == "true"),
            notifications: settings.get("app.desktop_notifications").is_none_or(|s| s == "true"),
            hide_tray: settings.get("app.hide_tray_icon").is_some_and(|s| s == "true"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrayHit { Hit, Miss, Unavailable }

pub enum UiEvent {
    Show,
    TrayToggle(Option<tiez_core::infrastructure::windows_api::window_tracker::TrayFocus>,
        Option<crate::win32::outside::Press>, crate::win32::outside::Press),
    TrayAvailabilityChanged,
    OpenSettings,
    OpenDesktopSettings,
    OpenFeedback,
    OpenExtension(crate::extensions::Lane),
    SystemThemeChanged,
    Quit,
    SetAutostart(bool),
    Autostart(Result<bool, String>),
    SavePreference { key: &'static str, enabled: bool },
    CheckUpdates,
    StartupUpdate,
    UpdateChecked { epoch: u64, result: Result<Option<AvailableUpdate>, String> },
    DownloadUpdate,
    CancelDownload,
    DiscardUpdate,
    UpdateProgress { epoch: u64, received: u64, total: u64 },
    UpdateStaged { epoch: u64, result: Result<StagedUpdate, String> },
    UpdateExpired { epoch: u64 },
    RequestInstall,
    ConfirmInstall,
    CancelInstall,
    ExtensionsDrained { attempt: u64, outcome: crate::extensions::shutdown::DrainOutcome },
    WritesDrained { attempt: u64, error: Option<String> },
    CoreResumed { attempt: u64 },
    ShutdownTimeout { attempt: u64 },
    InstallerLaunched { attempt: u64, result: Result<(), String> },
    Status(String),
}

pub struct State {
    pub open: bool,
    pub quitting: bool,
    prefs: Preferences,
    native: Option<native::Handle>,
    ui: smol::channel::Sender<UiMsg>,
    updater: UpdateConfig,
    runtime: &'static tokio::runtime::Runtime,
    autostart: Option<bool>,
    autostart_pending: bool,
    pending_preferences: HashSet<String>,
    checking: bool,
    progress: Option<(u64, u64)>,
    update_epoch: u64,
    available: Option<AvailableUpdate>,
    staged: Option<StagedUpdate>,
    downloading: bool,
    download_cancelled: Arc<AtomicBool>,
    confirm_install: bool,
    shutdown_attempt: u64,
    shutdown_deadline: Option<std::time::Instant>,
    waiting_extensions: bool,
    install_after_drain: bool,
    waiting_writes: bool,
    previously_paused: bool,
    recovering: Option<u64>,
    status: String,
    pub hotkey_available: bool,
}

/// Called before opening the panel. Failure leaves the panel available,
/// rather than silently starting a tray-only process with no working tray.
pub fn start(
    instance: &InstanceGuard,
    ui: smol::channel::Sender<UiMsg>,
    settings: &HashMap<String, String>,
    explicit_data_dir: Option<PathBuf>,
    runtime: &'static tokio::runtime::Runtime,
    startup_check: bool,
) -> (Option<Runtime>, State) {
    let prefs = Preferences::from_settings(settings);
    let native = autostart::Autostart::new(explicit_data_dir).and_then(|autostart| {
        native::start(ui.clone(), instance.activation_event(), prefs.clone(), autostart)
    });
    let (native_runtime, status) = match native {
        Ok(runtime) => (Some(runtime), "左键托盘切换显隐，右键打开菜单".into()),
        Err(e) => (None, format!("桌面集成启动失败: {e}")),
    };
    let state = State {
        open: false, quitting: false, prefs,
        native: native_runtime.as_ref().map(|r| r.handle.clone()),
        ui, updater: UpdateConfig::from_settings(settings), runtime, progress: None,
        autostart: None, autostart_pending: false,
        pending_preferences: HashSet::new(), checking: false, update_epoch: 0,
        available: None, status, hotkey_available: false,
        staged: None, downloading: false, download_cancelled: Arc::new(AtomicBool::new(false)),
        confirm_install: false, shutdown_attempt: 0, install_after_drain: false,
        shutdown_deadline: None, waiting_extensions: false,
        waiting_writes: false, previously_paused: false, recovering: None,
    };
    if startup_check && state.updater.enabled && state.updater.automatic {
        let ui = state.ui.clone();
        state.runtime.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let _ = ui.try_send(UiMsg::Desktop(UiEvent::StartupUpdate));
        });
    }
    (native_runtime, state)
}

impl State {
    pub fn event_sender(&self) -> smol::channel::Sender<UiMsg> {
        self.ui.clone()
    }

    pub fn can_start_hidden(&self) -> bool {
        self.native.as_ref().is_some_and(native::Handle::tray_available)
    }

    pub fn hit_tray(&self, x: i32, y: i32) -> TrayHit {
        self.native.as_ref().filter(|handle| handle.tray_available())
            .map_or(TrayHit::Unavailable, |handle| handle.hit_icon(x, y))
    }

    pub fn can_hide_panel(&self) -> bool {
        self.can_start_hidden() || self.hotkey_available
    }

    pub fn startup_hint(&self) -> Option<String> {
        self.native.is_none().then(|| self.status.clone())
    }

    fn send(&mut self, command: Command) -> bool {
        if let Err(e) = self.native.as_ref().ok_or_else(|| "桌面集成不可用".to_string())
            .and_then(|handle| handle.send(command))
        {
            self.status = e;
            return false;
        }
        true
    }

    pub fn notify(&mut self, title: &str, body: &str) {
        self.send(Command::Notify { title: title.into(), body: body.into() });
    }

    pub fn apply_settings(&mut self, settings: &HashMap<String, String>, language_changed: bool) {
        let prefs = Preferences::from_settings(settings);
        if language_changed || prefs != self.prefs {
            self.prefs = prefs;
            self.send(Command::Preferences(self.prefs.clone()));
        }
        let updater = UpdateConfig::from_settings(settings);
        if updater != self.updater {
            self.updater = updater;
            self.discard_update();
            self.status = self.updater.description();
        }
    }

    fn discard_update(&mut self) {
        self.update_epoch = self.update_epoch.wrapping_add(1);
        self.checking = false;
        self.available = None;
        self.download_cancelled.store(true, Ordering::SeqCst);
        self.downloading = false;
        self.progress = None;
        self.staged = None;
        self.confirm_install = false;
    }

    pub fn dismiss_confirmation(&mut self) { self.confirm_install = false; }

    pub fn setting_saved(&mut self, key: &str, value: &str, error: &Option<String>) {
        if !self.pending_preferences.remove(key) { return; }
        if let Some(e) = error {
            self.status = format!("保存失败: {e}");
            return;
        }
        match key {
            "app.silent_start" => self.prefs.silent = value == "true",
            "app.desktop_notifications" => self.prefs.notifications = value == "true",
            "app.hide_tray_icon" => self.prefs.hide_tray = value == "true",
            _ => return,
        }
        self.send(Command::Preferences(self.prefs.clone()));
        self.status = "设置已保存".into();
    }
}

/// The sole desktop-event entry point on the UI thread. Safe for 3B/3C to
/// reuse via `UiMsg::Desktop`, without depending on the native implementation.
pub fn dispatch(model: &mut PanelModel, event: UiEvent, window: &mut Window, cx: &mut Context<PanelModel>) {
    if model.desktop.quitting && !matches!(event,
        UiEvent::ExtensionsDrained { .. } | UiEvent::WritesDrained { .. }
        | UiEvent::ShutdownTimeout { .. } | UiEvent::InstallerLaunched { .. }
    ) { return; }
    if matches!(&event, UiEvent::OpenSettings | UiEvent::OpenExtension(_)
        | UiEvent::OpenDesktopSettings | UiEvent::CheckUpdates) {
        if let Some(page) = &model.settings_page {
            page.update(cx, |m, cx| m.cancel_recording(cx));
        }
    }
    match event {
        UiEvent::Show => model.show_panel(window, cx),
        UiEvent::TrayToggle(target, down, up) => model.tray_toggle(target, down, up, window, cx),
        UiEvent::TrayAvailabilityChanged => {
            if !model.desktop.can_hide_panel() && !model.visible {
                model.show_panel(window, cx);
            }
        }
        UiEvent::OpenSettings => {
            if !model.visible { model.show_panel(window, cx); }
            model.desktop.open = false;
            model.on_open_settings(&crate::model::OpenSettingsAct, window, cx);
        }
        UiEvent::OpenExtension(lane) => {
            if lane == crate::extensions::Lane::Emoji && !model.extensions.emoji_enabled { return; }
            if model.settings_open && model.extensions.lane == Some(lane) { model.extensions.close(); }
            model.extensions_from_settings = model.settings_open;
            model.settings_open = false;
            model.desktop.open = false;
            model.toggle_lane(lane, cx);
        }
        UiEvent::OpenDesktopSettings => {
            model.release_gallery(cx);
            model.desktop.open = true;
            cx.notify();
        }
        UiEvent::OpenFeedback => {
            model.desktop.send(Command::OpenUrl("https://github.com/sakuradairong/tiez-clipboard/issues".into()));
        }
        UiEvent::SystemThemeChanged => {
            model.surface.invalidate();
            let _ = model.ops_tx.send(OpRequest::GetSettings);
        }
        UiEvent::Quit => {
            begin_shutdown(model, false, window, cx);
        }
        UiEvent::SetAutostart(enabled) => {
            if !model.desktop.autostart_pending && model.desktop.autostart.is_some() {
                model.desktop.autostart_pending = true;
                if !model.desktop.send(Command::SetAutostart(enabled)) {
                    model.desktop.autostart_pending = false;
                }
            }
        }
        UiEvent::Autostart(result) => {
            let was_pending = model.desktop.autostart_pending;
            model.desktop.autostart_pending = false;
            match result {
                Ok(enabled) => {
                    model.desktop.autostart = Some(enabled);
                    if was_pending {
                        model.desktop.status = if enabled { "已开启开机启动" } else { "已关闭开机启动" }.into();
                    }
                }
                Err(e) => { model.desktop.autostart = None; model.desktop.status = format!("自启状态不可用: {e}"); }
            }
        }
        UiEvent::SavePreference { key, enabled } => {
            if !matches!(key, "app.silent_start" | "app.desktop_notifications" | "app.hide_tray_icon") { return; }
            if key == "app.hide_tray_icon" && enabled && !model.desktop.hotkey_available {
                model.desktop.status = "全局热键不可用时不能隐藏托盘".into();
            } else if model.desktop.pending_preferences.insert(key.into()) {
                if model.ops_tx.send(OpRequest::SaveSetting { key: key.into(), value: enabled.to_string() }).is_err() {
                    model.desktop.pending_preferences.remove(key);
                    model.desktop.status = "设置工作线程已停止".into();
                }
            }
        }
        UiEvent::CheckUpdates | UiEvent::StartupUpdate => {
            let auto = matches!(event, UiEvent::StartupUpdate);
            if model.desktop.recovering.is_some() || model.desktop.checking || model.desktop.downloading { return; }
            if auto {
                if !model.desktop.updater.enabled || !model.desktop.updater.automatic
                    || model.desktop.update_epoch != 0 { return; }
            } else {
                if !model.visible { model.show_panel(window, cx); }
                model.release_gallery(cx);
                model.desktop.open = true;
            }
            let desktop = &mut model.desktop;
            desktop.discard_update();
            if !desktop.updater.enabled {
                desktop.status = desktop.updater.description();
            } else {
                desktop.download_cancelled = Arc::new(AtomicBool::new(false));
                desktop.checking = updater::start_check(desktop.runtime, desktop.ui.clone(), desktop.updater.clone(),
                    desktop.update_epoch, desktop.download_cancelled.clone());
                desktop.status = if desktop.checking { "正在检查更新…" } else { "正在退出，未检查更新。" }.into();
            }
        }
        UiEvent::UpdateChecked { epoch, result } => {
            let desktop = &mut model.desktop;
            if epoch != desktop.update_epoch || !desktop.checking { return; }
            desktop.checking = false;
            desktop.status = if desktop.download_cancelled.load(Ordering::SeqCst) {
                "已取消检查更新。".into()
            } else {
                match result {
                    Ok(Some(update)) => {
                        let status = format!("更新源报告版本 {}，请查看更新详情与安装条件。", update.version);
                        desktop.notify("TieZ 更新", &status);
                        desktop.available = Some(update);
                        status
                    }
                    Ok(None) => "当前已是此更新源的最新稳定版本。".into(),
                    Err(e) => format!("检查更新失败。{e}"),
                }
            };
            // No late network reply is allowed to summon or reposition the panel.
        }
        UiEvent::DownloadUpdate => {
            let desktop = &mut model.desktop;
            if desktop.downloading || desktop.checking || desktop.staged.is_some()
                || desktop.recovering.is_some() || !desktop.updater.enabled { return; }
            let Some(update) = desktop.available.clone() else { return; };
            if let Some(reason) = update.install_blocked {
                desktop.status = reason;
            } else {
                desktop.confirm_install = false;
                desktop.progress = None;
                desktop.download_cancelled = Arc::new(AtomicBool::new(false));
                desktop.update_epoch = desktop.update_epoch.wrapping_add(1);
                desktop.downloading = updater::start_download(desktop.runtime, desktop.ui.clone(), update,
                    desktop.update_epoch, desktop.download_cancelled.clone());
                desktop.status = if desktop.downloading { "正在连接安装包服务器…" } else { "正在退出，已取消下载。" }.into();
            }
        }
        UiEvent::CancelDownload => {
            if !model.desktop.downloading && !model.desktop.checking { return; }
            model.desktop.download_cancelled.store(true, Ordering::SeqCst);
            model.desktop.status = "正在取消更新操作…".into();
        }
        UiEvent::DiscardUpdate => {
            model.desktop.discard_update();
            model.desktop.status = "已放弃本次更新，后台将清理暂存文件。".into();
        }
        UiEvent::UpdateExpired { epoch } => {
            if epoch != model.desktop.update_epoch { return; }
            model.desktop.discard_update();
            model.desktop.status = "安装确认已超时，请重新检查更新。".into();
        }
        UiEvent::UpdateProgress { epoch, received, total } => {
            let desktop = &mut model.desktop;
            if epoch == desktop.update_epoch && desktop.downloading && !desktop.download_cancelled.load(Ordering::SeqCst) {
                desktop.progress = Some((received, total));
                desktop.status = if received == total {
                    "下载完成，正在校验签名和文件身份…".into()
                } else {
                    format!("正在下载 {}% · {:.1} / {:.1} MiB", received * 100 / total.max(1),
                        received as f64 / 1048576., total as f64 / 1048576.)
                };
            }
        }
        UiEvent::UpdateStaged { epoch, result } => {
            let desktop = &mut model.desktop;
            if epoch != desktop.update_epoch || !desktop.downloading { return; }
            desktop.downloading = false;
            desktop.progress = None;
            if desktop.download_cancelled.load(Ordering::SeqCst) {
                desktop.status = "下载已取消。".into();
            } else {
                match result {
                    Ok(staged) => {
                        desktop.staged = Some(staged);
                        desktop.status = "签名已校验。请在 15 分钟内确认安装并重启，超时将放弃暂存包。".into();
                    }
                    Err(e) => desktop.status = format!("更新未准备好。{e}"),
                }
            }
        }
        UiEvent::RequestInstall => {
            if model.desktop.staged.is_some() { model.desktop.confirm_install = true; }
        }
        UiEvent::CancelInstall => model.desktop.dismiss_confirmation(),
        UiEvent::ConfirmInstall => {
            if model.desktop.confirm_install && model.desktop.staged.is_some() && model.desktop.open
                && model.desktop.updater.enabled && !model.desktop.download_cancelled.load(Ordering::SeqCst) {
                begin_shutdown(model, true, window, cx);
            }
        }
        UiEvent::ExtensionsDrained { attempt, outcome } => {
            if !model.desktop.quitting || attempt != model.desktop.shutdown_attempt
                || !model.desktop.waiting_extensions { return; }
            model.desktop.waiting_extensions = false;
            if model.desktop.shutdown_deadline.is_none_or(|deadline| std::time::Instant::now() >= deadline) {
                cancel_shutdown(model, "等待扩展收尾已达 8 秒，已取消退出/安装；在途任务继续运行".into(), window, cx);
            } else {
                match outcome {
                    crate::extensions::shutdown::DrainOutcome::Ready => begin_core_shutdown(model, attempt, window, cx),
                    crate::extensions::shutdown::DrainOutcome::StillRunning(snapshot) => {
                        cancel_shutdown(model, format!("扩展尚未收尾，已取消退出/安装：云 {}、识别 {}、传输 {}、其他 {}；在途任务继续运行",
                            snapshot.cloud, snapshot.ocr, snapshot.transfer, snapshot.other), window, cx);
                    }
                }
            }
        }
        UiEvent::WritesDrained { attempt, error } => {
            if !model.desktop.quitting || attempt != model.desktop.shutdown_attempt || !model.desktop.waiting_writes { return; }
            if model.desktop.waiting_extensions { return; }
            model.desktop.waiting_writes = false;
            if model.desktop.shutdown_deadline.is_none_or(|deadline| std::time::Instant::now() >= deadline) {
                cancel_shutdown(model, "后台写入未在 8 秒内收尾，已取消退出/安装".into(), window, cx);
            } else if let Some(error) = error {
                cancel_shutdown(model, format!("退出/安装已取消：{error}"), window, cx);
            } else if !model.desktop.install_after_drain {
                cx.quit();
            } else if let Some(staged) = model.desktop.staged.take() {
                model.desktop.status = "正在启动已确认的 GPUI 安装器…".into();
                if !staged.launch(attempt, model.data_dir.clone()) {
                    cancel_shutdown(model, "更新任务已结束，已取消安装。".into(), window, cx);
                }
            } else {
                cancel_shutdown(model, "没有已校验的 GPUI 安装包，安装已取消".into(), window, cx);
            }
        }
        UiEvent::ShutdownTimeout { attempt } => {
            if model.desktop.quitting && model.desktop.waiting_writes && attempt == model.desktop.shutdown_attempt {
                cancel_shutdown(model, "后台操作未在 8 秒内收尾，已取消退出/安装，请稍后重试".into(), window, cx);
            }
        }
        UiEvent::CoreResumed { attempt } => {
            if model.desktop.recovering != Some(attempt) { return; }
            model.desktop.recovering = None;
            tiez_core::global_state::CLIPBOARD_MONITOR_PAUSED.store(model.desktop.previously_paused, Ordering::SeqCst);
            model.request_list();
            model.request_tags_info();
            let _ = model.ops_tx.send(OpRequest::GetSettings);
        }
        UiEvent::InstallerLaunched { attempt, result } => {
            if !model.desktop.quitting || !model.desktop.install_after_drain || attempt != model.desktop.shutdown_attempt { return; }
            match result {
                Ok(()) => cx.quit(),
                Err(error) => cancel_shutdown(model, error, window, cx),
            }
        }
        UiEvent::Status(text) => {
            model.status_hint = Some(text.clone());
            model.desktop.status = text;
        }
    }
    cx.notify();
}

fn begin_shutdown(model: &mut PanelModel, install: bool, window: &mut Window, cx: &mut Context<PanelModel>) {
    if model.desktop.quitting || model.desktop.recovering.is_some() { return; }
    let deadline = std::time::Instant::now() + crate::extensions::shutdown::EXIT_DRAIN_TIMEOUT;
    model.desktop.quitting = true;
    model.stop_search();
    model.set_aux_quitting(true, cx);
    model.release_gallery(cx);
    model.desktop.open = true;
    model.desktop.waiting_writes = true;
    model.desktop.install_after_drain = install;
    model.desktop.shutdown_attempt = crate::extensions::shutdown::begin_shutdown();
    model.desktop.shutdown_deadline = Some(deadline);
    model.desktop.waiting_extensions = true;
    if !install { model.desktop.discard_update(); }
    model.desktop.previously_paused = tiez_core::global_state::CLIPBOARD_MONITOR_PAUSED.swap(true, Ordering::SeqCst);
    model.desktop.status = "正在等待扩展与后台写入收尾，共用最多 8 秒…".into();
    let attempt = model.desktop.shutdown_attempt;
    if install && !model.desktop.staged.as_ref().is_some_and(|staged| staged.prepare(attempt, deadline)) {
        cancel_shutdown(model, "安装包不可用，已取消安装。".into(), window, cx);
        return;
    }
    model.show_panel(window, cx);
    // A dedicated thread must wait: the ops thread may be running the very
    // cloud/OCR request being drained, and Tokio runs accepted transfers.
    let ui = model.desktop.ui.clone();
    if let Err(error) = std::thread::Builder::new().name("tiez-gpui-exit-drain".into()).spawn(move || {
        let outcome = crate::extensions::shutdown::wait_for_drain(deadline.saturating_duration_since(std::time::Instant::now()));
        let _ = ui.try_send(UiMsg::Desktop(UiEvent::ExtensionsDrained { attempt, outcome }));
    }) {
        cancel_shutdown(model, format!("无法等待扩展收尾，已取消退出/安装: {error}"), window, cx);
        return;
    }
    let ui = model.desktop.ui.clone();
    cx.spawn(async move |_, _| {
        smol::Timer::at(deadline).await;
        let _ = ui.try_send(UiMsg::Desktop(UiEvent::ShutdownTimeout { attempt }));
    }).detach();
}

/// Only enqueue this barrier once every extension has stopped accepting
/// work and confirmed its own writes are drained. Never wait on the UI thread.
fn begin_core_shutdown(model: &mut PanelModel, attempt: u64, window: &mut Window, cx: &mut Context<PanelModel>) {
    let Some(deadline) = model.desktop.shutdown_deadline else { return; };
    model.desktop.status = "扩展已收尾，正在等待 Core 写入屏障…".into();
    let install = model.desktop.install_after_drain.then(|| model.desktop.updater.clone());
    if model.ops_tx.send(OpRequest::Shutdown { attempt, deadline, install }).is_err() {
        cancel_shutdown(model, "工作线程已停止，无法确认写入完成，已取消退出/安装".into(), window, cx);
        return;
    }
}

fn cancel_shutdown(model: &mut PanelModel, status: String, window: &mut Window, cx: &mut Context<PanelModel>) {
    model.desktop.quitting = false;
    model.set_aux_quitting(false, cx);
    model.desktop.waiting_writes = false;
    model.desktop.waiting_extensions = false;
    model.desktop.shutdown_deadline = None;
    model.desktop.install_after_drain = false;
    model.desktop.discard_update();
    model.desktop.status = status;
    model.desktop.pending_preferences.clear();
    model.reset_interrupted_loads();
    let attempt = model.desktop.shutdown_attempt;
    model.desktop.recovering = Some(attempt);
    if model.ops_tx.send(OpRequest::CancelShutdown { attempt }).is_err() {
        model.desktop.recovering = None;
        model.desktop.status = "后台线程已停止，剪贴板采集仍暂停。".into();
    }
    model.show_panel(window, cx);
    cx.notify();
}

/// OS integration teardown must not indefinitely hold the application's exit.
pub(crate) fn join_bounded(thread: std::thread::JoinHandle<()>, label: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while !thread.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if thread.is_finished() { let _ = thread.join(); }
    else { eprintln!("[shutdown] {label} did not stop within 1 second; detaching until process exit"); }
}

pub fn render(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    if !model.desktop.open { return div().into_any_element(); }
    let theme = cx.theme().clone();
    if model.desktop.quitting {
        return v_flex().absolute().inset_0().occlude().p_3()
            .bg(theme.background).text_color(theme.foreground)
            .child(SharedString::from(model.desktop.status.clone())).into_any_element();
    }
    let desktop = &model.desktop;
    let prefs = desktop.prefs.clone();
    let autostart_label = match desktop.autostart {
        Some(true) => tr("开机启动：已开启"),
        Some(false) => tr("开机启动：已关闭"),
        None => tr("开机启动：不可用（见状态）"),
    };
    let autostart_enabled = desktop.autostart == Some(true);
    let autostart_available = desktop.native.is_some() && desktop.autostart.is_some() && !desktop.autostart_pending;
    let status = desktop.status.clone();
    let available = desktop.available.clone();
    let busy = desktop.checking || desktop.downloading;
    let pending = !desktop.pending_preferences.is_empty();
    let native_available = desktop.native.is_some();

    let mut body = v_flex().id("desktop-settings-body").flex_1().min_h_0().overflow_y_scroll()
        .p_3().gap_2().text_size(px(12.))
        .child(SharedString::from(format!("TieZ GPUI {} · {}", env!("CARGO_PKG_VERSION"), tr("Windows 桌面集成"))))
        .child(control("desktop-autostart", autostart_label, autostart_available,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SetAutostart(!autostart_enabled), window, cx))))
        .child(control("desktop-silent", if prefs.silent { tr("静默启动：已开启") } else { tr("静默启动：已关闭") }, !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.silent_start", enabled: !prefs.silent }, window, cx))))
        .child(control("desktop-notifications", if prefs.notifications { tr("系统通知：已开启") } else { tr("系统通知：已关闭") }, !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.desktop_notifications", enabled: !prefs.notifications }, window, cx))))
        .child(control("desktop-tray", if prefs.hide_tray { tr("托盘图标：已隐藏") } else { tr("托盘图标：显示") }, native_available && !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.hide_tray_icon", enabled: !prefs.hide_tray }, window, cx))))
        .child(control("desktop-notify", tr("发送示例通知"), native_available && prefs.notifications && !prefs.hide_tray,
            cx.listener(|model, _, _, cx| {
                model.desktop.notify("TieZ", tr("TieZ 已在后台驻留，可通过托盘或快捷键呼出。"));
                model.desktop.status = "已请求 Windows 显示通知；实际显示由系统通知策略决定".into();
                cx.notify();
            })))
        .child(div().text_color(theme.muted_foreground).child(SharedString::from(desktop.updater.description())))
        .child(control("desktop-update", if busy { tr("正在处理更新…") } else { tr("检查更新") }, !busy && desktop.staged.is_none(),
            cx.listener(|model, _, window, cx| dispatch(model, UiEvent::CheckUpdates, window, cx))))
        .when(desktop.checking, |body| body.child(control("desktop-cancel-check", "取消检查", true,
            cx.listener(|model, _, window, cx| dispatch(model, UiEvent::CancelDownload, window, cx)))))
        .child(div().text_color(theme.muted_foreground).child(tr(updater::policy_hint())))
        .child(div().text_color(theme.accent).child(SharedString::from(status)))
        .when_some(desktop.progress, |body, (received, total)| body.child(
            div().w_full().h(px(5.)).flex_none().rounded_full().bg(theme.secondary)
                .child(div().h_full().rounded_full().bg(theme.accent)
                    .w(gpui::relative((received as f32 / total.max(1) as f32).min(1.))))))
        .child(div().text_color(theme.muted_foreground).child(tr("关闭面板会继续后台驻留。静默启动和开机启动均不主动弹出面板。")))
        .child(div().text_color(theme.muted_foreground).child(tr("系统通知不包含剪贴板内容；隐藏托盘时暂停通知。")));
    if let Some(update) = available {
        let releases_url = update.releases_url.clone();
        let origin = updater::https_url(&releases_url).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
        body = body.child(div().id("desktop-version-notes").flex_none().max_h(px(140.)).overflow_y_scroll()
            .text_color(theme.muted_foreground).child(SharedString::from(format!(
            "{} {} · {}\n{}", tr("更新源报告版本"), update.version, tr("说明未经签名"), update.notes))))
            .child(div().child(SharedString::from(format!("{} {origin}", tr("发布页")))))
            .child(control("desktop-download", tr("在浏览器查看发布页"), native_available && !busy, cx.listener(move |model, _, _, cx| {
                model.desktop.send(Command::OpenUrl(releases_url.clone()));
                cx.notify();
            })));
        if let Some(reason) = update.install_blocked {
            body = body.child(div().text_color(theme.muted_foreground).child(SharedString::from(reason)));
        } else if model.desktop.downloading {
            body = body.child(control("desktop-cancel-download", tr("取消下载"), true,
                cx.listener(|model, _, window, cx| dispatch(model, UiEvent::CancelDownload, window, cx))));
        } else if model.desktop.staged.is_none() {
            body = body.child(control("desktop-fetch-update", tr("下载并校验 GPUI 更新"), true,
                cx.listener(|model, _, window, cx| dispatch(model, UiEvent::DownloadUpdate, window, cx))));
        } else if !model.desktop.confirm_install {
            body = body.child(control("desktop-install-update", tr("安装并重启…"), true,
                cx.listener(|model, _, window, cx| dispatch(model, UiEvent::RequestInstall, window, cx))))
                .child(control("desktop-discard-update", tr("放弃更新并清理暂存包"), true,
                    cx.listener(|model, _, window, cx| dispatch(model, UiEvent::DiscardUpdate, window, cx))));
        } else {
            body = body.child(tr("安装将关闭当前 TieZ GPUI，完成后由 GPUI 安装器重启。是否继续？"))
                .child(control("desktop-confirm-install", tr("确认安装并重启"), true,
                    cx.listener(|model, _, window, cx| dispatch(model, UiEvent::ConfirmInstall, window, cx))))
                .child(control("desktop-cancel-install", tr("暂不安装"), true,
                    cx.listener(|model, _, window, cx| dispatch(model, UiEvent::CancelInstall, window, cx))));
        }
    }
    body = body
        .child(control("desktop-quit", tr("退出 贴汁"), !model.desktop.quitting,
            cx.listener(|model, _, window, cx| dispatch(model, UiEvent::Quit, window, cx))));

    v_flex().absolute().inset_0().occlude().bg(theme.background).text_color(theme.foreground)
        .rounded(px(10.)).child(h_flex().w_full().h(px(38.)).px_3().gap_1().items_center()
            .child(crate::ui::icon_button("desktop-back", "back", tr("返回"), theme.muted_foreground, cx.listener(|model, _, _, cx| {
                model.desktop.dismiss_confirmation();
                model.desktop.open = false; cx.notify();
            })))
            .child(div().id("desktop-drag-title").flex_1().min_w_0()
                .window_control_area(gpui::WindowControlArea::Drag).text_size(px(14.)).child(tr("桌面与更新")))
            .child(crate::ui::icon_button("desktop-pin", "pin", tr("钉住窗口"), theme.muted_foreground, cx.listener(|m, _, w, cx| m.on_toggle_pin_mode(&crate::model::TogglePinModeAct, w, cx))))
            .child(crate::ui::icon_button("desktop-hide", "close", tr("隐藏面板"), theme.muted_foreground, cx.listener(|m, _, _, cx| m.hide_panel(cx)))))
        .child(body).into_any_element()
}

fn control(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div().id(id).flex_none().px_2().py_1().rounded(px(6.)).border_1().text_size(px(12.))
        .opacity(if enabled { 1.0 } else { 0.45 })
        .when(enabled, |element| element.cursor_pointer()
            .on_mouse_down(gpui::MouseButton::Left, listener))
        .child(SharedString::from(label)).into_any_element()
}
