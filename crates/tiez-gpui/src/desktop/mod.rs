//! Stage 3A integration boundary. `native` owns OS resources, this module
//! owns presentation/controller state, and settings writes use the ops queue.
//! Never call Core or Windows APIs from the GPUI render path.

mod autostart;
mod instance;
mod native;
mod updater;

pub use instance::InstanceGuard;
pub use native::Runtime;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use gpui::{div, px, AnyElement, Context, SharedString, Window, prelude::*};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use crate::{model::PanelModel, ops::OpRequest, UiMsg};
use native::Command;
use updater::{AvailableUpdate, UpdateConfig};

#[derive(Clone)]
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

pub enum UiEvent {
    Show,
    OpenSettings,
    Quit,
    SetAutostart(bool),
    Autostart(Result<bool, String>),
    SavePreference { key: &'static str, enabled: bool },
    CheckUpdates,
    UpdateChecked { epoch: u64, result: Result<Option<AvailableUpdate>, String> },
    Status(String),
}

pub struct State {
    pub open: bool,
    pub quitting: bool,
    prefs: Preferences,
    native: Option<native::Handle>,
    ui: smol::channel::Sender<UiMsg>,
    updater: UpdateConfig,
    autostart: Option<bool>,
    autostart_pending: bool,
    pending_preferences: HashSet<String>,
    checking: bool,
    update_epoch: u64,
    available: Option<AvailableUpdate>,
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
) -> (Option<Runtime>, State) {
    let prefs = Preferences::from_settings(settings);
    let native = autostart::Autostart::new(explicit_data_dir).and_then(|autostart| {
        native::start(ui.clone(), instance.activation_event(), prefs.clone(), autostart)
    });
    let (runtime, status) = match native {
        Ok(runtime) => (Some(runtime), "左键托盘显示，右键打开菜单".into()),
        Err(e) => (None, format!("桌面集成启动失败: {e}")),
    };
    let state = State {
        open: false, quitting: false, prefs,
        native: runtime.as_ref().map(|r| r.handle.clone()),
        ui, updater: UpdateConfig::from_settings(settings),
        autostart: None, autostart_pending: false,
        pending_preferences: HashSet::new(), checking: false, update_epoch: 0,
        available: None, status, hotkey_available: false,
    };
    (runtime, state)
}

impl State {
    pub fn can_start_hidden(&self) -> bool {
        self.native.is_some()
    }

    pub fn can_hide_panel(&self) -> bool {
        self.native.is_some() || self.hotkey_available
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

    pub fn apply_settings(&mut self, settings: &HashMap<String, String>) {
        self.prefs = Preferences::from_settings(settings);
        let updater = UpdateConfig::from_settings(settings);
        if updater != self.updater {
            self.updater = updater;
            self.update_epoch += 1;
            self.checking = false;
            self.available = None;
        }
        self.send(Command::Preferences(self.prefs.clone()));
    }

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
    if model.desktop.quitting { return; }
    match event {
        UiEvent::Show => model.show_panel(window, cx),
        UiEvent::OpenSettings => {
            model.show_panel(window, cx);
            model.desktop.open = true;
            model.activate_for_input(cx);
        }
        UiEvent::Quit => {
            model.desktop.quitting = true;
            model.desktop.open = true;
            model.desktop.status = "正在完成已排队的操作并退出…".into();
            // FIFO barrier: finish pending saves/pastes before GPUI exits.
            if model.ops_tx.send(OpRequest::Shutdown).is_err() { cx.quit(); }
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
        UiEvent::CheckUpdates => {
            if !model.desktop.checking {
                model.desktop.available = None;
                if !model.desktop.updater.enabled {
                    model.desktop.status = "更新服务未启用；需由维护者配置本 GPUI 发行版的更新源".into();
                    model.show_panel(window, cx);
                    model.desktop.open = true;
                } else {
                    model.desktop.checking = true;
                    model.desktop.update_epoch += 1;
                    let epoch = model.desktop.update_epoch;
                    model.desktop.status = "正在检查更新…".into();
                    let config = model.desktop.updater.clone();
                    let ui = model.desktop.ui.clone();
                    if let Err(e) = std::thread::Builder::new().name("tiez-gpui-update".into()).spawn(move || {
                        let _ = ui.try_send(UiMsg::Desktop(UiEvent::UpdateChecked { epoch, result: config.check() }));
                    }) {
                        model.desktop.checking = false;
                        model.desktop.status = format!("无法启动更新检查: {e}");
                    }
                }
            }
        }
        UiEvent::UpdateChecked { epoch, result } => {
            if epoch != model.desktop.update_epoch { return; }
            model.desktop.checking = false;
            model.desktop.status = match result {
                Ok(Some(update)) => {
                    let status = format!("发现新版本 {}，可打开下载页手动更新", update.version);
                    model.desktop.notify("TieZ 更新", &status);
                    model.desktop.available = Some(update);
                    status
                }
                Ok(None) => "当前已是此更新源的最新稳定版本".into(),
                Err(e) => format!("检查更新失败: {e}"),
            };
            model.show_panel(window, cx);
            model.desktop.open = true;
        }
        UiEvent::Status(text) => {
            model.status_hint = Some(text.clone());
            model.desktop.status = text;
        }
    }
    cx.notify();
}

pub fn button(cx: &mut Context<PanelModel>) -> AnyElement {
    let color = cx.theme().accent;
    div().id("desktop-settings-toggle").cursor_pointer().px_2().py_1()
        .rounded(px(6.)).text_size(px(11.)).text_color(color)
        .border_1().border_color(color.opacity(0.3))
        .hover(|s| s.bg(color.opacity(0.15)))
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(|model, _, window, cx| {
            dispatch(model, UiEvent::OpenSettings, window, cx);
        }))
        .child("桌面").into_any_element()
}

pub fn render(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    if !model.desktop.open { return div().into_any_element(); }
    let theme = cx.theme().clone();
    if model.desktop.quitting {
        return v_flex().absolute().inset_0().occlude().p_3()
            .bg(theme.background).text_color(theme.foreground)
            .child("正在完成已排队的操作并退出…").into_any_element();
    }
    let desktop = &model.desktop;
    let prefs = desktop.prefs.clone();
    let autostart_label = match desktop.autostart {
        Some(true) => "开机启动：已开启",
        Some(false) => "开机启动：已关闭",
        None => "开机启动：不可用（见状态）",
    };
    let autostart_enabled = desktop.autostart == Some(true);
    let autostart_available = desktop.native.is_some() && desktop.autostart.is_some() && !desktop.autostart_pending;
    let status = desktop.status.clone();
    let available = desktop.available.clone();
    let busy = desktop.checking;
    let pending = !desktop.pending_preferences.is_empty();
    let native_available = desktop.native.is_some();

    let mut body = v_flex().id("desktop-settings-body").flex_1().min_h_0().overflow_y_scroll()
        .p_3().gap_2().text_size(px(12.))
        .child(SharedString::from(format!("TieZ GPUI {} · Windows 桌面集成", env!("CARGO_PKG_VERSION"))))
        .child(control("desktop-autostart", autostart_label, autostart_available,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SetAutostart(!autostart_enabled), window, cx))))
        .child(control("desktop-silent", if prefs.silent { "静默启动：已开启" } else { "静默启动：已关闭" }, !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.silent_start", enabled: !prefs.silent }, window, cx))))
        .child(control("desktop-notifications", if prefs.notifications { "系统通知：已开启" } else { "系统通知：已关闭" }, !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.desktop_notifications", enabled: !prefs.notifications }, window, cx))))
        .child(control("desktop-tray", if prefs.hide_tray { "托盘图标：已隐藏" } else { "托盘图标：显示" }, native_available && !pending,
            cx.listener(move |model, _, window, cx| dispatch(model, UiEvent::SavePreference { key: "app.hide_tray_icon", enabled: !prefs.hide_tray }, window, cx))))
        .child(control("desktop-notify", "发送示例通知", native_available && prefs.notifications && !prefs.hide_tray,
            cx.listener(|model, _, _, cx| {
                model.desktop.notify("TieZ", "TieZ 已在后台驻留，可通过托盘或快捷键呼出。");
                model.desktop.status = "已请求 Windows 显示通知；实际显示由系统通知策略决定".into();
                cx.notify();
            })))
        .child(control("desktop-update", if busy { "正在检查更新…" } else { "检查更新" }, !busy,
            cx.listener(|model, _, window, cx| dispatch(model, UiEvent::CheckUpdates, window, cx))))
        .child(div().text_color(theme.muted_foreground).child("更新默认关闭。启用后仅检查版本并打开下载页，安装由用户完成。"))
        .child(div().text_color(theme.muted_foreground).child("关闭面板会继续后台驻留。静默启动和开机启动均不主动弹出面板。"))
        .child(div().text_color(theme.muted_foreground).child("系统通知不包含剪贴板内容；隐藏托盘时暂停通知。"));
    if let Some(update) = available {
        body = body.child(div().child(SharedString::from(format!("新版本 {}\n{}", update.version, update.notes))))
            .child(control("desktop-download", "打开更新下载页", native_available, cx.listener(move |model, _, _, cx| {
                model.desktop.send(Command::OpenUrl(update.releases_url.clone()));
                cx.notify();
            })));
    }
    body = body.child(div().child(SharedString::from(status)))
        .child(control("desktop-quit", "退出 贴汁", !model.desktop.quitting,
            cx.listener(|model, _, window, cx| dispatch(model, UiEvent::Quit, window, cx))));

    v_flex().absolute().inset_0().occlude().bg(theme.background).text_color(theme.foreground)
        .rounded(px(10.)).child(h_flex().p_3().justify_between().border_b_1().border_color(theme.border)
            .child("桌面设置")
            .child(control("desktop-close", "关闭 (Esc)", true, cx.listener(|model, _, window, cx| {
                model.desktop.open = false;
                model.input.update(cx, |input, cx| { input.focus(window, cx); });
                cx.notify();
            }))))
        .child(body).into_any_element()
}

fn control(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div().id(id).px_2().py_1().rounded(px(6.)).border_1().text_size(px(12.))
        .opacity(if enabled { 1.0 } else { 0.45 })
        .when(enabled, |element| element.cursor_pointer()
            .on_mouse_down(gpui::MouseButton::Left, listener))
        .child(SharedString::from(label)).into_any_element()
}
