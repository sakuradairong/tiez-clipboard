use crate::desktop::{autostart::Autostart, join_bounded, Preferences, TrayHit, UiEvent};
use crate::i18n::tr;
use crate::UiMsg;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{define_class, sel, AnyThread, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSData, NSString};
use std::os::unix::io::FromRawFd;
use std::os::unix::net::UnixListener;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, Ordering}};
use std::thread::JoinHandle;
use tiez_core::infrastructure::windows_api::window_tracker::TrayFocus;

pub enum Command {
    Preferences(Preferences),
    SetAutostart(bool),
    Notify { title: String, body: String },
    OpenUrl(String),
    Shutdown,
}

#[derive(Clone)]
pub struct Handle {
    tx: Sender<Command>,
    tray_available: Arc<AtomicBool>,
}

impl Handle {
    pub fn hit_icon(&self, _x: i32, _y: i32) -> TrayHit {
        if self.tray_available() { TrayHit::Hit } else { TrayHit::Unavailable }
    }
    pub fn tray_available(&self) -> bool { self.tray_available.load(Ordering::Acquire) }
    pub fn send(&self, command: Command) -> Result<(), String> {
        self.tx.send(command).map_err(|_| "桌面集成线程已停止".to_string())
    }
}

pub struct Runtime {
    pub handle: Handle,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.handle.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            join_bounded(thread, "desktop native thread");
        }
    }
}

static UI: OnceLock<smol::channel::Sender<UiMsg>> = OnceLock::new();
static PREFS: Mutex<Preferences> = Mutex::new(Preferences { silent: true, notifications: true, hide_tray: false });
static AUTOSTART: Mutex<Option<bool>> = Mutex::new(None);

fn emit(event: UiEvent) {
    if let Some(ui) = UI.get() {
        let _ = ui.try_send(UiMsg::Desktop(event));
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TieZDesktopTarget"]
    struct DesktopTarget;

    unsafe impl NSObjectProtocol for DesktopTarget {}

    impl DesktopTarget {
        #[unsafe(method(trayClick:))]
        fn tray_click(&self, sender: Option<&AnyObject>) {
            let right = MainThreadMarker::new()
                .map(|mtm| NSApplication::sharedApplication(mtm).currentEvent())
                .flatten()
                .is_some_and(|event| event.r#type() == objc2_app_kit::NSEventType::RightMouseUp
                    || event.r#type() == objc2_app_kit::NSEventType::RightMouseDown);
            if right {
                if let (Some(mtm), Some(sender)) = (MainThreadMarker::new(), sender) {
                    if let Some(button) = sender.downcast_ref::<objc2_app_kit::NSStatusBarButton>() {
                        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("TieZ"));
                        add_item(&menu, tr("显示主界面"), sel!(menuShow:), self);
                        add_item(&menu, tr("桌面设置"), sel!(menuSettings:), self);
                        add_item(&menu, tr("开机启动"), sel!(menuAutostart:), self);
                        add_item(&menu, tr("静默启动"), sel!(menuSilent:), self);
                        add_item(&menu, tr("系统通知"), sel!(menuNotify:), self);
                        add_item(&menu, tr("检查更新"), sel!(menuUpdate:), self);
                        add_item(&menu, tr("退出 贴汁"), sel!(menuQuit:), self);
                        unsafe {
                            button.setMenu(Some(&menu));
                            button.performClick(None);
                            button.setMenu(None);
                        }
                    }
                }
                return;
            }
            let press = crate::win32::outside::Press {
                time: 0,
                button: crate::win32::outside::Button::Left,
                x: 0,
                y: 0,
            };
            emit(UiEvent::TrayToggle(TrayFocus::capture(), Some(press), press));
        }

        #[unsafe(method(menuShow:))]
        fn menu_show(&self, _sender: Option<&AnyObject>) { emit(UiEvent::Show); }
        #[unsafe(method(menuSettings:))]
        fn menu_settings(&self, _sender: Option<&AnyObject>) { emit(UiEvent::OpenSettings); }
        #[unsafe(method(menuAutostart:))]
        fn menu_autostart(&self, _sender: Option<&AnyObject>) {
            let enabled = AUTOSTART.lock().ok().and_then(|v| *v) == Some(true);
            emit(UiEvent::SetAutostart(!enabled));
        }
        #[unsafe(method(menuSilent:))]
        fn menu_silent(&self, _sender: Option<&AnyObject>) {
            let enabled = PREFS.lock().ok().map(|p| p.silent).unwrap_or(true);
            emit(UiEvent::SavePreference { key: "app.silent_start", enabled: !enabled });
        }
        #[unsafe(method(menuNotify:))]
        fn menu_notify(&self, _sender: Option<&AnyObject>) {
            let enabled = PREFS.lock().ok().map(|p| p.notifications).unwrap_or(true);
            emit(UiEvent::SavePreference { key: "app.desktop_notifications", enabled: !enabled });
        }
        #[unsafe(method(menuUpdate:))]
        fn menu_update(&self, _sender: Option<&AnyObject>) { emit(UiEvent::CheckUpdates); }
        #[unsafe(method(menuQuit:))]
        fn menu_quit(&self, _sender: Option<&AnyObject>) { emit(UiEvent::Quit); }
    }
);

pub fn start(
    ui: smol::channel::Sender<UiMsg>,
    activation_event: usize,
    prefs: Preferences,
    autostart: Autostart,
) -> Result<Runtime, String> {
    let _ = UI.set(ui.clone());
    if let Ok(mut slot) = PREFS.lock() { *slot = prefs.clone(); }
    let autostart_enabled = autostart.enabled().ok();
    if let Ok(mut slot) = AUTOSTART.lock() { *slot = autostart_enabled; }

    let tray_available = Arc::new(AtomicBool::new(false));
    let available = tray_available.clone();
    if let Some(mtm) = MainThreadMarker::new() {
        let _ = NSApplication::sharedApplication(mtm);
        if !prefs.hide_tray {
            if install_tray(mtm).is_ok() {
                available.store(true, Ordering::Release);
            } else {
                let _ = ui.try_send(UiMsg::Desktop(UiEvent::Status("无法显示系统托盘图标".into())));
                let _ = ui.try_send(UiMsg::Desktop(UiEvent::Show));
            }
        }
    }

    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new().name("tiez-gpui-desktop".into())
        .spawn(move || {
            let listener = unsafe { UnixListener::from_raw_fd(activation_event as i32) };
            let _ = listener.set_nonblocking(true);
            let mut autostart = autostart;
            loop {
                if let Ok((mut stream, _)) = listener.accept() {
                    use std::io::Read;
                    let mut buf = [0u8; 16];
                    let _ = stream.read(&mut buf);
                    emit(UiEvent::Show);
                }
                match rx.recv_timeout(std::time::Duration::from_millis(150)) {
                    Ok(Command::Shutdown) => break,
                    Ok(Command::Preferences(next)) => {
                        if let Ok(mut slot) = PREFS.lock() { *slot = next.clone(); }
                        available.store(!next.hide_tray, Ordering::Release);
                        emit(UiEvent::TrayAvailabilityChanged);
                    }
                    Ok(Command::SetAutostart(enabled)) => {
                        let result = autostart.set_enabled(enabled);
                        if let Ok(mut slot) = AUTOSTART.lock() { *slot = result.as_ref().ok().copied(); }
                        emit(UiEvent::Autostart(result));
                    }
                    Ok(Command::Notify { title, body }) => notify(&title, &body),
                    Ok(Command::OpenUrl(url)) => {
                        let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            std::mem::forget(listener);
        })
        .map_err(|e| e.to_string())?;
    let _ = ui.try_send(UiMsg::Desktop(UiEvent::Autostart(Ok(autostart_enabled.unwrap_or(false)))));
    Ok(Runtime {
        handle: Handle { tx, tray_available },
        thread: Some(thread),
    })
}

fn install_tray(mtm: MainThreadMarker) -> Result<(), String> {
    let target: Retained<DesktopTarget> = unsafe { objc2::msg_send![DesktopTarget::class(), new] };
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let button = item.button(mtm).ok_or_else(|| "状态栏按钮不可用".to_string())?;
    let bytes = include_bytes!("../../../../../assets/icons/tray-icon-template.png");
    let data = NSData::with_bytes(bytes);
    if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
        image.setTemplate(true);
        button.setImage(Some(&image));
    }
    unsafe {
        button.setTarget(Some(&*target));
        button.setAction(Some(sel!(trayClick:)));
        button.sendActionOn(
            objc2_app_kit::NSEventMask::LeftMouseUp | objc2_app_kit::NSEventMask::RightMouseUp,
        );
    }
    std::mem::forget(target);
    std::mem::forget(item);
    Ok(())
}

fn add_item(menu: &NSMenu, title: &str, action: objc2::runtime::Sel, target: &DesktopTarget) {
    unsafe {
        let item = menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(""),
        );
        item.setTarget(Some(target));
    }
}

fn notify(title: &str, body: &str) {
    if PREFS.lock().ok().is_some_and(|p| !p.notifications) { return; }
    let script = format!(
        "display notification {} with title {}",
        applescript(body),
        applescript(title),
    );
    let _ = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).status();
}

fn applescript(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
