//! A dedicated Win32 message loop owns the tray, popup menu and balloons.
//! No database access or GPUI calls happen on this thread.

use crate::i18n::tr;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{autostart::Autostart, Preferences, UiEvent};
use crate::UiMsg;
use crate::win32::outside::{Button, Press};
use super::TrayHit;
use tiez_core::infrastructure::windows_api::window_tracker::TrayFocus;

const CALLBACK: u32 = WM_APP + 40;
const COMMANDS: u32 = WM_APP + 41;
const TRAY_RETRY: usize = 1;
const SHOW: usize = 1;
const SETTINGS: usize = 2;
const AUTOSTART: usize = 3;
const SILENT: usize = 4;
const NOTIFICATIONS: usize = 5;
const UPDATE: usize = 6;
const QUIT: usize = 7;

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
    hwnd: usize,
    tray_available: Arc<AtomicBool>,
}

impl Handle {
    pub fn hit_icon(&self, x: i32, y: i32) -> TrayHit {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: HWND(self.hwnd as *mut _), uID: 1, ..Default::default()
        };
        match unsafe { Shell_NotifyIconGetRect(&id) } {
            Ok(rect) if rect.left < rect.right && rect.top < rect.bottom => {
                if (rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y) {
                    TrayHit::Hit
                } else { TrayHit::Miss }
            }
            _ => TrayHit::Unavailable,
        }
    }

    pub fn tray_available(&self) -> bool {
        self.tray_available.load(Ordering::Acquire)
    }

    pub fn send(&self, command: Command) -> Result<(), String> {
        let shutdown = matches!(command, Command::Shutdown);
        self.tx.send(command).map_err(|_| "桌面集成线程已停止".to_string())?;
        unsafe {
            if shutdown {
                // Cancel a nested tray popup before joining the native loop.
                let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
            PostMessageW(Some(HWND(self.hwnd as *mut _)), COMMANDS, WPARAM(0), LPARAM(0))
                .map_err(|e| e.to_string())
        }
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
            super::join_bounded(thread, "desktop native thread");
        }
    }
}

pub fn start(
    ui: smol::channel::Sender<UiMsg>,
    activation_event: usize,
    prefs: Preferences,
    autostart: Autostart,
) -> Result<Runtime, String> {
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let tray_available = Arc::new(AtomicBool::new(false));
    let native_availability = tray_available.clone();
    let thread = std::thread::Builder::new().name("tiez-gpui-desktop".into())
        .spawn(move || unsafe {
            // WndProc only enqueues. In particular TrackPopupMenu runs a
            // nested message loop: it must never reborrow mutable State.
            let (window_tx, window_rx) = mpsc::channel::<WindowMessage>();
            let mut state = Box::new(State {
                ui, rx, prefs, autostart, autostart_enabled: None,
                icon: HICON::default(), added: false, tray_available: native_availability,
                tray_down: None, taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
            let result = state.create_window(&window_tx);
            match result {
                Ok(hwnd) => {
                    let _ = ready_tx.send(Ok(hwnd.0 as usize));
                    let activation = [HANDLE(activation_event as *mut _)];
                    let mut msg = MSG::default();
                    'messages: loop {
                        match MsgWaitForMultipleObjectsEx(Some(&activation), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE) {
                            WAIT_OBJECT_0 => state.emit(UiEvent::Show),
                            WAIT_FAILED => {
                                state.emit(UiEvent::Status("桌面集成消息等待失败".into()));
                                state.emit(UiEvent::Show);
                                break;
                            }
                            _ => {}
                        }
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            if msg.message == WM_QUIT { break 'messages; }
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        // PeekMessage also dispatches sent messages, even
                        // when there is no posted message to return.
                        while let Ok(message) = window_rx.try_recv() {
                            if !state.window_message(hwnd, message) {
                                break 'messages;
                            }
                        }
                    }
                    let _ = state.set_visible(hwnd, false);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                Err(e) => { let _ = ready_tx.send(Err(e)); }
            }
        }).map_err(|e| e.to_string())?;
    match ready_rx.recv().map_err(|e| e.to_string())? {
        Ok(hwnd) => Ok(Runtime { handle: Handle { tx, hwnd, tray_available }, thread: Some(thread) }),
        Err(e) => { let _ = thread.join(); Err(e) }
    }
}

struct State {
    ui: smol::channel::Sender<UiMsg>,
    rx: Receiver<Command>,
    prefs: Preferences,
    autostart: Autostart,
    autostart_enabled: Option<bool>,
    icon: HICON,
    added: bool,
    tray_available: Arc<AtomicBool>,
    tray_down: Option<Press>,
    taskbar_created: u32,
}

impl State {
    fn emit(&self, event: UiEvent) {
        let _ = self.ui.try_send(UiMsg::Desktop(event));
    }

    unsafe fn create_window(&mut self, window_tx: &Sender<WindowMessage>) -> Result<HWND, String> {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            hInstance: module.into(),
            lpfnWndProc: Some(window_proc),
            lpszClassName: w!("TieZ.GPUI.DesktopHost"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread().to_string());
        }
        // An invisible top-level window receives TaskbarCreated broadcasts;
        // a message-only window would miss Explorer restarts.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, class.lpszClassName, w!("TieZ GPUI Desktop"),
            WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None,
        ).map_err(|e| e.to_string())?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, window_tx as *const Sender<WindowMessage> as isize);
        self.refresh_autostart();
        if let Err(e) = self.refresh_icon(hwnd) {
            self.emit(UiEvent::Status(e));
            if SetTimer(Some(hwnd), TRAY_RETRY, 5_000, None) == 0 {
                self.emit(UiEvent::Status("无法安排托盘重试，面板将保持可达。".into()));
                self.emit(UiEvent::Show);
            }
        }
        Ok(hwnd)
    }

    fn refresh_autostart(&mut self) {
        let result = self.autostart.enabled();
        self.autostart_enabled = result.as_ref().ok().copied();
        self.emit(UiEvent::Autostart(result));
    }

    unsafe fn data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        }
    }

    unsafe fn refresh_icon(&mut self, hwnd: HWND) -> Result<(), String> {
        let light = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
            .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme"))
            .unwrap_or(1) != 0;
        let bytes = if light {
            include_bytes!("../../../../assets/icons/tray-icon@2x.png").as_slice()
        } else {
            include_bytes!("../../../../assets/icons/tray-icon-light.png").as_slice()
        };
        let icon = CreateIconFromResourceEx(bytes, true, 0x30000, 32, 32, LR_DEFAULTCOLOR)
            .map_err(|e| e.to_string())?;
        let previous = self.icon;
        self.icon = icon;
        let result = self.set_visible(hwnd, !self.prefs.hide_tray);
        if !previous.is_invalid() { let _ = DestroyIcon(previous); }
        result
    }

    fn tray_changed(&self) {
        if self.tray_available.swap(self.added, Ordering::AcqRel) != self.added {
            self.emit(UiEvent::TrayAvailabilityChanged);
        }
    }

    unsafe fn set_visible(&mut self, hwnd: HWND, visible: bool) -> Result<(), String> {
        let mut data = self.data(hwnd);
        if !visible {
            if self.added { let _ = Shell_NotifyIconW(NIM_DELETE, &data); }
            self.added = false;
            self.tray_changed();
            let _ = KillTimer(Some(hwnd), TRAY_RETRY);
            return Ok(());
        }
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.hIcon = self.icon;
        data.uCallbackMessage = CALLBACK;
        copy_wide(&mut data.szTip, tr("TieZ · 左键切换显隐，右键菜单"));
        if !Shell_NotifyIconW(if self.added { NIM_MODIFY } else { NIM_ADD }, &data).as_bool() {
            if self.added { let _ = Shell_NotifyIconW(NIM_DELETE, &data); }
            self.added = false;
            self.tray_changed();
            if SetTimer(Some(hwnd), TRAY_RETRY, 5_000, None) == 0 {
                self.emit(UiEvent::Status("无法安排托盘重试，面板将保持可达。".into()));
                self.emit(UiEvent::Show);
            }
            return Err("无法显示系统托盘图标".into());
        }
        self.added = true;
        self.tray_changed();
        let _ = KillTimer(Some(hwnd), TRAY_RETRY);
        Ok(())
    }

    unsafe fn notify(&mut self, hwnd: HWND, title: &str, body: &str) {
        if !self.prefs.notifications || !self.added { return; }
        let mut data = self.data(hwnd);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        copy_wide(&mut data.szInfoTitle, title);
        copy_wide(&mut data.szInfo, body);
        if !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
            self.emit(UiEvent::Status("系统通知发送失败".into()));
        }
    }

    unsafe fn commands(&mut self, hwnd: HWND) -> bool {
        while let Ok(command) = self.rx.try_recv() {
            match command {
                Command::Shutdown => return false,
                Command::Preferences(prefs) => {
                    self.prefs = prefs;
                    if let Err(e) = self.set_visible(hwnd, !self.prefs.hide_tray) {
                        self.emit(UiEvent::Status(e));
                        self.emit(UiEvent::Show);
                    }
                }
                Command::SetAutostart(enabled) => {
                    let result = self.autostart.set_enabled(enabled);
                    self.autostart_enabled = result.as_ref().ok().copied();
                    self.emit(UiEvent::Autostart(result));
                }
                Command::Notify { title, body } => self.notify(hwnd, &title, &body),
                Command::OpenUrl(url) => {
                    match super::updater::https_url(&url) {
                        Ok(url) => {
                            let wide: Vec<u16> = url.as_str().encode_utf16().chain(Some(0)).collect();
                            let result = ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
                            if result.0 as isize <= 32 {
                                self.emit(UiEvent::Status("无法打开更新下载页".into()));
                            }
                        }
                        Err(e) => self.emit(UiEvent::Status(e)),
                    }
                }
            }
        }
        true
    }

    unsafe fn menu(&self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return; };
        let items = [
            (SHOW, tr("显示主界面"), false, true),
            (SETTINGS, tr("桌面设置"), false, true),
            (AUTOSTART, tr("开机启动"), self.autostart_enabled == Some(true), self.autostart_enabled.is_some()),
            (SILENT, tr("静默启动"), self.prefs.silent, true),
            (NOTIFICATIONS, tr("系统通知"), self.prefs.notifications, true),
            (UPDATE, tr("检查更新"), false, true),
            (QUIT, tr("退出 贴汁"), false, true),
        ];
        for (id, label, checked, enabled) in items {
            let text: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED }
                | if enabled { MF_ENABLED } else { MF_GRAYED };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(text.as_ptr()));
        }
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let target = TrayFocus::capture().filter(TrayFocus::origin_is_foreground);
        let _ = SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, cursor.x, cursor.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let event = match selected {
            SHOW => {
                if let Some(target) = target { target.restore(Some(hwnd.0 as usize)); }
                UiEvent::Show
            }
            SETTINGS => UiEvent::OpenSettings,
            AUTOSTART => UiEvent::SetAutostart(self.autostart_enabled != Some(true)),
            SILENT => UiEvent::SavePreference { key: "app.silent_start", enabled: !self.prefs.silent },
            NOTIFICATIONS => UiEvent::SavePreference { key: "app.desktop_notifications", enabled: !self.prefs.notifications },
            UPDATE => UiEvent::CheckUpdates,
            QUIT => UiEvent::Quit,
            _ => return,
        };
        self.emit(event);
    }

    unsafe fn window_message(&mut self, hwnd: HWND, message: WindowMessage) -> bool {
        let WindowMessage(msg, wp, lp, point) = message;
        if self.taskbar_created != 0 && msg == self.taskbar_created {
            self.tray_down = None;
            self.added = false;
            self.tray_changed();
            if let Err(e) = self.set_visible(hwnd, !self.prefs.hide_tray) {
                self.emit(UiEvent::Status(e));
                self.emit(UiEvent::Show);
            }
            return true;
        }
        match msg {
            CALLBACK => match lp as u32 {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => self.tray_down = point.claim_tray_down(),
                WM_RBUTTONDOWN | WM_MBUTTONDOWN => self.tray_down = None,
                WM_LBUTTONUP => {
                    let down = self.tray_down.take();
                    self.emit(UiEvent::TrayToggle(TrayFocus::capture(), down, point));
                }
                NIN_BALLOONUSERCLICK => self.emit(UiEvent::Show),
                WM_RBUTTONUP | WM_CONTEXTMENU => self.menu(hwnd),
                _ => {}
            },
            COMMANDS => return self.commands(hwnd),
            WM_TIMER if wp == TRAY_RETRY => {
                if !self.prefs.hide_tray {
                    let _ = self.refresh_icon(hwnd);
                } else {
                    let _ = KillTimer(Some(hwnd), TRAY_RETRY);
                }
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED => {
                if let Err(e) = self.refresh_icon(hwnd) { self.emit(UiEvent::Status(e)); }
                self.emit(UiEvent::SystemThemeChanged);
            }
            WM_ENDSESSION if wp != 0 => self.emit(UiEvent::Quit),
            WM_CLOSE => self.emit(UiEvent::Quit),
            _ => {}
        }
        true
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.icon.is_invalid() {
            unsafe { let _ = DestroyIcon(self.icon); }
        }
    }
}

struct WindowMessage(u32, usize, isize, Press);

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let tx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Sender<WindowMessage>;
    if !tx.is_null() {
        let pos = GetMessagePos();
        let point = Press { time: GetMessageTime() as u32, button: Button::Left,
            x: pos as i16 as i32, y: (pos >> 16) as i16 as i32 };
        let _ = (*tx).send(WindowMessage(msg, wp.0, lp.0, point));
    }
    match msg {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_CLOSE => LRESULT(0),
        WM_DESTROY => { PostQuitMessage(0); LRESULT(0) }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn copy_wide<const N: usize>(output: &mut [u16; N], value: &str) {
    // Do not split a UTF-16 surrogate pair at the fixed Windows buffer edge.
    let mut position = 0;
    for ch in value.chars() {
        let mut buffer = [0; 2];
        let encoded = ch.encode_utf16(&mut buffer);
        if position + encoded.len() >= N { break; }
        output[position..position + encoded.len()].copy_from_slice(encoded);
        position += encoded.len();
    }
    output[position] = 0;
}
