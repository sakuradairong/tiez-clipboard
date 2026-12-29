//! Win32 integration for the TieZ GPUI panel: global hotkey, multi-monitor
//! panel placement, `WS_EX_NOACTIVATE` pinned mode, focus restore, modifier
//! release, clipboard helpers used by the smoke suite, and the standalone
//! paste-target helper window.
//!
//! Clipboard writes for the real paste loop live in `tiez-core`
//! (`core.copy_entry`); this module only injects/inspects the system
//! clipboard for testing. Foreground tracking also lives in `tiez-core`
//! for the tray handoff. The UI binds paste targets before queueing.

#![cfg(windows)]

use std::sync::atomic::Ordering;
pub mod hotkeys;
pub mod material;
pub mod outside;

use windows::core::{w, PCWSTR};
pub use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    VK_MENU, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, GetWindowThreadProcessId, HMENU, IsIconic, IsWindowVisible,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    GWL_EXSTYLE, HWND_TOPMOST, MSG,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE,
    PeekMessageW, PM_NOREMOVE,
    SW_RESTORE, SWP_NOACTIVATE, SWP_SHOWWINDOW, WM_HOTKEY, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

// ---------------------------------------------------------------------------
// Global hotkey
// ---------------------------------------------------------------------------

/// A parsed hotkey combo: modifier flags plus a virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyCombo {
    pub modifiers: u32, // MOD_* bits (HOT_KEY_MODIFIERS-compatible)
    pub key: u32,       // virtual-key code
}

/// Parse TieZ-style hotkey strings ("Win+V", "Ctrl+Shift+Space", "Alt+F1").
pub fn parse_hotkey(spec: &str) -> Option<HotkeyCombo> {
    let mut modifiers = 0u32;
    let mut key: Option<u32> = None;
    for part in spec.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let upper = part.to_ascii_uppercase();
        match upper.as_str() {
            "WIN" | "SUPER" | "META" => modifiers |= MOD_WIN.0,
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL.0,
            "ALT" => modifiers |= MOD_ALT.0,
            "SHIFT" => modifiers |= MOD_SHIFT.0,
            _ => {
                if key.is_some() {
                    return None; // two non-modifier keys
                }
                key = Some(vk_from_name(&upper)?);
            }
        }
    }
    Some(HotkeyCombo { modifiers, key: key? })
}

fn vk_from_name(name: &str) -> Option<u32> {
    // Letters / digits (VK_A..VK_Z and VK_0..VK_9 are ASCII codes)
    let bytes = name.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        if c.is_ascii_alphabetic() {
            return Some(c as u32);
        }
        if c.is_ascii_digit() {
            return Some(c as u32);
        }
    }
    if let Some(rest) = name.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + n - 1); // VK_F1 = 0x70
            }
        }
    }
    match name {
        "SPACE" | "SPACEBAR" => Some(0x20),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "DELETE" | "DEL" => Some(0x2E),
        "INSERT" | "INS" => Some(0x2D),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "UP" => Some(0x26),
        "DOWN" => Some(0x28),
        "LEFT" => Some(0x25),
        "RIGHT" => Some(0x27),
        "`" | "OEM_3" => Some(0xC0),
        "-" | "OEM_MINUS" => Some(0xBD),
        "=" | "OEM_PLUS" => Some(0xBB),
        "[" | "OEM_4" => Some(0xDB),
        "]" | "OEM_6" => Some(0xDD),
        ";" | "OEM_1" => Some(0xBA),
        "'" | "OEM_7" => Some(0xDE),
        "," | "OEM_COMMA" => Some(0xBC),
        "." | "OEM_PERIOD" => Some(0xBE),
        "/" | "OEM_2" => Some(0xBF),
        "\\" | "OEM_5" => Some(0xDC),
        _ => None,
    }
}

/// Human-readable combo label for logs and the footer.
pub fn hotkey_label(combo: HotkeyCombo) -> String {
    let mut parts = Vec::new();
    if combo.modifiers & MOD_CONTROL.0 != 0 { parts.push("Ctrl"); }
    if combo.modifiers & MOD_ALT.0 != 0 { parts.push("Alt"); }
    if combo.modifiers & MOD_SHIFT.0 != 0 { parts.push("Shift"); }
    if combo.modifiers & MOD_WIN.0 != 0 { parts.push("Win"); }
    let key = match combo.key {
        0x20 => "Space".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x08 => "Backspace".to_string(),
        0x2E => "Del".to_string(),
        0x2D => "Ins".to_string(),
        0x1B => "Esc".to_string(),
        0x21..=0x28 => ["PageUp", "PageDown", "End", "Home", "Left", "Up", "Right", "Down"]
            [(combo.key - 0x21) as usize].to_string(),
        k if (0x70..=0x87).contains(&k) => format!("F{}", k - 0x70 + 1),
        k if (65..=90).contains(&k) || (97..=122).contains(&k) => (k as u8 as char).to_string(),
        k if (48..=57).contains(&k) => (k as u8 as char).to_string(),
        0xC0 => "`".to_string(),
        0xBD => "-".to_string(),
        0xBB => "=".to_string(),
        0xDB => "[".to_string(),
        0xDD => "]".to_string(),
        0xBA => ";".to_string(),
        0xDE => "'".to_string(),
        0xBC => ",".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xDC => "\\".to_string(),
        k => format!("VK_{k:#04X}"),
    };
    parts.push(&key);
    parts.join("+")
}

const FALLBACK_HOTKEY_STR: &str = "Alt+Shift+V";

/// Resolve the toggle hotkey: CLI `--hotkey` first, then the `app.hotkey`
/// setting, then the debug fallback. Registration is attempted in that
/// order on the integration thread so a combo held by the production TieZ
/// never leaves this panel without a working hotkey.
pub fn resolve_hotkey(cli: Option<&str>, setting: Option<&str>) -> HotkeyCombo {
    if let Some(spec) = cli {
        if let Some(combo) = parse_hotkey(spec) {
            return combo;
        }
        eprintln!("[hotkey] could not parse --hotkey {spec:?}; falling back");
    }
    if let Some(spec) = setting {
        if let Some(combo) = parse_hotkey(spec) {
            return combo;
        }
        eprintln!("[hotkey] could not parse setting app.hotkey={spec:?}; falling back");
    }
    parse_hotkey(FALLBACK_HOTKEY_STR).expect("fallback hotkey parses")
}


// ---------------------------------------------------------------------------
// Integration thread (hotkey message pump)
// ---------------------------------------------------------------------------

static INTEGRATION_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub struct IntegrationRuntime {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for IntegrationRuntime {
    fn drop(&mut self) {
        outside::stop_pump(self.thread_id);
        if let Some(thread) = self.thread.take() { crate::desktop::join_bounded(thread, "hotkey thread"); }
    }
}

/// Spawn the integration thread that registers the global hotkey and pumps
/// its message loop, emitting `UiMsg::Win` events into the UI channel.
/// gpui's run callback can fire twice on Windows; start it only once.
pub fn spawn_integration(
    bindings: Vec<(HotkeyCombo, hotkeys::Action)>,
    fallback: HotkeyCombo,
    forced: bool,
    tx: smol::channel::Sender<crate::UiMsg>,
) -> Option<IntegrationRuntime> {
    if INTEGRATION_STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("tiez-gpui-win32".into())
        .spawn(move || unsafe {
            // Create the message queue before publishing the thread id.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let listener = outside::Listener::init();
            let _ = ready_tx.send(GetCurrentThreadId());
            integration_thread(bindings, fallback, forced, tx, listener);
        })
        .expect("spawn win32 integration thread");
    Some(IntegrationRuntime {
        thread_id: ready_rx.recv().expect("hotkey message queue ready"),
        thread: Some(thread),
    })
}

unsafe fn integration_thread(
    bindings: Vec<(HotkeyCombo, hotkeys::Action)>,
    fallback: HotkeyCombo,
    forced: bool,
    tx: smol::channel::Sender<crate::UiMsg>,
    mut listener: outside::Listener,
) {
    let mut keys = hotkeys::Pump::new(bindings, fallback, forced, tx.clone());
    let mut msg = MSG::default();
    let mut failures = 0;
    while !outside::stopping() {
        let status = GetMessageW(&mut msg, None, 0, 0).0;
        if status == 0 { break; }
        if status < 0 {
            failures += 1;
            if failures >= 3 { break; }
            continue;
        }
        failures = 0;
        if let Some(event) = listener.lost_event() {
            let _ = tx.try_send(crate::UiMsg::Win(event));
        }
        if let Some(event) = listener.dispatch(&msg) {
            let _ = tx.try_send(crate::UiMsg::Win(event));
        }
        if msg.message == WM_HOTKEY { keys.press(msg.wParam.0 as i32); }
        keys.reconcile();
    }
    drop(listener);
    if !outside::stopping() {
        let _ = tx.try_send(crate::UiMsg::Win(crate::WinEvent::MouseUnavailable { epoch: outside::epoch() }));
    }
    drop(keys);
}

// ---------------------------------------------------------------------------
// Panel window placement & focus (multi-monitor, HiDPI physical pixels)
// ---------------------------------------------------------------------------

/// Physical work-area rectangle of the monitor containing `pt`.
pub fn monitor_work_area(pt: POINT) -> (i32, i32, i32, i32) {
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        work_area_of(monitor)
    }
}

unsafe fn work_area_of(monitor: HMONITOR) -> (i32, i32, i32, i32) {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let rc = info.rcWork;
        (rc.left, rc.top, rc.right, rc.bottom)
    } else {
        // Fallback: virtual screen bounds (no taskbar exclusion).
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        (
            left,
            top,
            left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Compute the panel top-left for a summon near `pt`, clamped into the work
/// area of `pt`'s monitor. Returned as (x, y, work_rect) so tests can assert
/// the containment math without a live window.
pub fn place_near_point(pt: POINT, width: i32, height: i32) -> (i32, i32, (i32, i32, i32, i32)) {
    let (wl, wt, wr, wb) = monitor_work_area(pt);
    let mut x = pt.x - width / 2;
    let mut y = pt.y + 12;
    if x < wl + 4 {
        x = wl + 4;
    }
    if x + width > wr - 4 {
        x = wr - width - 4;
    }
    if x < wl {
        x = wl;
    }
    if y + height > wb - 4 {
        let above = pt.y - height - 12;
        y = if above >= wt { above } else { wb - height - 4 };
    }
    if y < wt {
        y = wt + 4;
    }
    (x, y, (wl, wt, wr, wb))
}

/// Reposition the panel near the cursor (TieZ-style: below the cursor,
/// clamped into the cursor monitor's work area) and show it.
/// `activate` = take OS focus (keyboard nav + IME); false shows it without
/// stealing focus (`WS_EX_NOACTIVATE` pinned mode).
pub fn logical_size_on_monitor(hwnd: HWND, monitor: HMONITOR, width: i32, height: i32) -> (i32, i32) {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    let (mut dpi_x, mut dpi_y) = (0, 0);
    unsafe {
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err() || dpi_x == 0 {
            dpi_x = GetDpiForWindow(hwnd).max(96);
        }
        let (wl, wt, wr, wb) = work_area_of(monitor);
        let scale = f64::from(dpi_x) / 96.;
        let width = ((f64::from(width.max(1)) * scale).round() as i32).min((wr - wl - 8).max(1));
        let height = ((f64::from(height.max(1)) * scale).round() as i32).min((wb - wt - 8).max(1));
        (width, height)
    }
}

pub fn show_panel_near_cursor(hwnd: HWND, width: i32, height: i32, activate: bool) -> bool {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() { return false; }
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (width, height) = logical_size_on_monitor(hwnd, monitor, width, height);
        let (x, y, _) = place_near_point(pt, width, height);
        show_panel_at(hwnd, x, y, width, height, activate)
    }
}

pub fn show_panel_at(hwnd: HWND, x: i32, y: i32, width: i32, height: i32, activate: bool) -> bool {
    unsafe {
        set_noactivate(hwnd, !activate);
        if SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_SHOWWINDOW | SWP_NOACTIVATE).is_err() {
            return false;
        }
        if activate { restore_hwnd_focus(hwnd, false); }
        true
    }
}

pub fn anchored_window_size(anchor: HWND, width: i32, height: i32) -> (i32, i32) {
    let monitor = unsafe { MonitorFromWindow(anchor, MONITOR_DEFAULTTONEAREST) };
    logical_size_on_monitor(anchor, monitor, width, height)
}

pub fn logical_client_size(hwnd: HWND) -> Option<(f32, f32)> {
    use windows::Win32::Foundation::RECT;
    unsafe {
        let mut rect = RECT::default();
        windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect).ok()?;
        let scale = window_dpi_scale(hwnd);
        Some(((rect.right - rect.left) as f32 / scale, (rect.bottom - rect.top) as f32 / scale))
    }
}

pub fn window_dpi_scale(hwnd: HWND) -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    (unsafe { GetDpiForWindow(hwnd) }).max(96) as f32 / 96.
}

/// Open Explorer on a validated file. With zero children the absolute
/// PIDL denotes the item to select. No command parser or file association.
pub fn reveal(target: &std::ffi::OsStr) -> tiez_core::error::AppResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use tiez_core::error::AppError;
    use windows::Win32::{
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE},
        UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems},
    };
    let mut wide: Vec<_> = target.encode_wide().collect();
    if wide.is_empty() || wide.len() >= 32767 || wide.contains(&0) {
        return Err(AppError::Validation("文件路径无效或过长。".into()));
    }
    wide.push(0);
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok().map_err(|_| AppError::Internal("无法初始化文件定位服务。".into()))?;
        let item = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
        let success = if item.is_null() { false } else {
            let opened = SHOpenFolderAndSelectItems(item, None, 0).is_ok();
            ILFree(Some(item));
            opened
        };
        CoUninitialize();
        if !success { return Err(AppError::IO("无法在资源管理器中定位文件。".into())); }
    }
    Ok(())
}

/// Only run on the separate STA worker after Core's regular allowlist
/// and a fresh public snapshot. No command lines, stored executables,
/// registration flags, URL schemes or folder targets.
pub fn choose_app(target: &std::ffi::OsStr) -> tiez_core::error::AppResult<()> {
    use std::os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}};
    use tiez_core::error::AppError;
    use windows::Win32::{
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE},
        UI::Shell::{SHOpenWithDialog, OPENASINFO, OAIF_EXEC, OAIF_HIDE_REGISTRATION},
    };
    let path = std::path::Path::new(target);
    let mut wide: Vec<_> = target.encode_wide().collect();
    if !path.is_absolute() || wide.len() >= 32767 || wide.contains(&0) {
        return Err(AppError::Validation("只能为允许打开的本地文件选择程序。链接和文件夹请用系统默认程序。".into()));
    }
    if path.symlink_metadata().is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0) {
        // Older file drops can label a folder as a file.
        return open_default(target);
    }
    // Do not let a trim or rename substitute a different path while the
    // modal chooser waits. The handle is released as soon as it returns.
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let file = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path)
        .map_err(|_| AppError::IO("文件已改变、被占用或无法读取。".into()))?;
    if !file.metadata().is_ok_and(|m| m.is_file() && m.file_attributes() & 0x400 == 0) {
        return Err(AppError::Validation("无法确认打开目标为普通文件。".into()));
    }
    wide.push(0);
    let info = OPENASINFO {
        pcszFile: PCWSTR(wide.as_ptr()), pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC | OAIF_HIDE_REGISTRATION,
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok().map_err(|_| AppError::Internal("无法初始化打开方式选择器。".into()))?;
        let result = SHOpenWithDialog(None, &info);
        CoUninitialize();
        result.map_err(|_| AppError::IO("已取消选择，或系统无法使用所选程序打开文件。".into()))
    }
}

/// Shell associations are invoked exclusively by the ops worker.
pub fn open_default(target: &std::ffi::OsStr) -> tiez_core::error::AppResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use tiez_core::error::AppError;
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let mut wide: Vec<_> = target.encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(AppError::Validation("打开目标为空或含空字符。".into()));
    }
    wide.push(0);
    // Some shell associations delegate opening to STA COM extensions. Balance
    // both S_OK and S_FALSE on the same ops thread.
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    let result = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok().map_err(|_| AppError::Internal("无法初始化系统默认程序服务。".into()))?;
        let result = ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
        CoUninitialize();
        result
    };
    if result.0 as isize <= 32 {
        return Err(AppError::IO("系统无法打开，请检查文件权限及默认程序关联。".into()));
    }
    Ok(())
}

pub fn hide_panel_window(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        // Re-arm NOACTIVATE so the next summon never steals focus.
        set_noactivate(hwnd, true);
    }
}

pub fn set_noactivate(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next = if on {
            ex | WS_EX_NOACTIVATE.0 as isize
        } else {
            ex & !(WS_EX_NOACTIVATE.0 as isize)
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
    }
}

/// Does the window carry WS_EX_NOACTIVATE right now?
pub fn ex_style_has_noactivate(hwnd: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        (ex & WS_EX_NOACTIVATE.0 as isize) != 0
    }
}

/// Read only while our content drag is active, to recover a mouse-up that a
/// passive background window may miss outside its client area. No hook/input.
pub fn drag_input_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
    unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 && GetAsyncKeyState(VK_ESCAPE.0 as i32) >= 0 }
}

/// Logical sizing values shared by the native frame and GPUI layout/options.
pub const PANEL_RESIZE_BORDER: f32 = 4.;
pub const PANEL_MIN_WIDTH: f32 = 320.;
pub const PANEL_MIN_HEIGHT: f32 = 360.;
pub const PANEL_MAX_WIDTH: f32 = 900.;
pub const PANEL_MAX_HEIGHT: f32 = 1200.;

#[derive(Clone, Copy)]
enum PanelDrag {
    Caption(POINT),
    Resize { hit: u32, cursor: POINT, rect: windows::Win32::Foundation::RECT },
}

struct PanelFrame {
    drag: Option<PanelDrag>,
    region_corners: bool,
    native_sizing: bool,
    native_size_changed: bool,
    size_messages: u32,
    sizing_origin: Option<(f32, f32)>,
    ui: smol::channel::Sender<crate::UiMsg>,
    layout_pending: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl PanelFrame {
    fn reconcile_layout(&self) {
        use std::sync::atomic::Ordering;
        if !self.layout_pending.swap(true, Ordering::AcqRel)
            && self.ui.try_send(crate::UiMsg::Win(crate::WinEvent::ReconcileFrame(self.layout_pending.clone()))).is_err()
        {
            self.layout_pending.store(false, Ordering::Release);
        }
    }

    fn end_resize(&mut self, hwnd: HWND) {
        if let (Some(before), Some(after)) = (self.sizing_origin.take(), logical_client_size(hwnd)) {
            let _ = self.ui.try_send(crate::UiMsg::Win(crate::WinEvent::UserResize { before, after }));
        }
    }
}

fn panel_dpi_pixels(hwnd: HWND, logical: f32) -> i32 {
    (logical * window_dpi_scale(hwnd)).round() as i32
}

fn resize_cursor(hit: u32) -> Option<PCWSTR> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    match hit {
        HTLEFT | HTRIGHT => Some(IDC_SIZEWE),
        HTTOP | HTBOTTOM => Some(IDC_SIZENS),
        HTTOPLEFT | HTBOTTOMRIGHT => Some(IDC_SIZENWSE),
        HTTOPRIGHT | HTBOTTOMLEFT => Some(IDC_SIZENESW),
        _ => None,
    }
}

fn set_resize_cursor(hit: u32) {
    use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, SetCursor};
    if let Some(name) = resize_cursor(hit) {
        unsafe { if let Ok(cursor) = LoadCursorW(None, name) { SetCursor(Some(cursor)); } }
    }
}

/// Only the reserved outer rim belongs to resizing. Extend the corner's arms
/// along that rim, rather than stealing a square from a scrollbar or control.
fn panel_resize_hit(hwnd: HWND, lparam: windows::Win32::Foundation::LPARAM) -> Option<u32> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool()
            || !IsWindowEnabled(hwnd).as_bool()
            || GetWindowLongPtrW(hwnd, GWL_STYLE) & WS_THICKFRAME.0 as isize == 0 {
            return None;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() { return None; }
        // GET_X/Y_LPARAM semantics: sign extend each word for negative monitors.
        let x = lparam.0 as u16 as i16 as i32 - rect.left;
        let y = (lparam.0 >> 16) as u16 as i16 as i32 - rect.top;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if x < 0 || y < 0 || x >= width || y >= height { return None; }
        let rim = panel_dpi_pixels(hwnd, PANEL_RESIZE_BORDER).max(1);
        let corner = panel_dpi_pixels(hwnd, 10.).max(rim);
        let left = x < rim;
        let right = x >= width - rim;
        let top = y < rim;
        let bottom = y >= height - rim;
        // Corners take priority over straight edges, on all four sides.
        Some(if (left && y < corner) || (top && x < corner) { HTTOPLEFT }
            else if (right && y < corner) || (top && x >= width - corner) { HTTOPRIGHT }
            else if (left && y >= height - corner) || (bottom && x < corner) { HTBOTTOMLEFT }
            else if (right && y >= height - corner) || (bottom && x >= width - corner) { HTBOTTOMRIGHT }
            else if left { HTLEFT } else if right { HTRIGHT }
            else if top { HTTOP } else if bottom { HTBOTTOM }
            else { return None; })
    }
}

fn passive_resize_rect(hwnd: HWND, hit: u32, start: POINT,
    mut rect: windows::Win32::Foundation::RECT, cursor: POINT,
) -> windows::Win32::Foundation::RECT {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let min_width = panel_dpi_pixels(hwnd, PANEL_MIN_WIDTH);
    let min_height = panel_dpi_pixels(hwnd, PANEL_MIN_HEIGHT);
    let max_width = panel_dpi_pixels(hwnd, PANEL_MAX_WIDTH);
    let max_height = panel_dpi_pixels(hwnd, PANEL_MAX_HEIGHT);
    let dx = cursor.x - start.x;
    let dy = cursor.y - start.y;
    if matches!(hit, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
        rect.left = (rect.left + dx).clamp(rect.right - max_width, rect.right - min_width);
    }
    if matches!(hit, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT) {
        rect.right = (rect.right + dx).clamp(rect.left + min_width, rect.left + max_width);
    }
    if matches!(hit, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
        rect.top = (rect.top + dy).clamp(rect.bottom - max_height, rect.bottom - min_height);
    }
    if matches!(hit, HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT) {
        rect.bottom = (rect.bottom + dy).clamp(rect.top + min_height, rect.top + max_height);
    }
    rect
}

/// Keep DWM's light/dark-independent outline out of our themed GPUI border.
/// Windows 11 supplies the silhouette; older DWM versions use a sized region.
fn configure_panel_corners(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_ROUND,
    };
    unsafe {
        let no_border = 0xfffffffe_u32; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR,
            &no_border as *const _ as _, std::mem::size_of_val(&no_border) as u32);
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE,
            &DWMWCP_ROUND as *const _ as _, std::mem::size_of_val(&DWMWCP_ROUND) as u32).is_err()
    }
}

fn update_panel_region(hwnd: HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn};
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsZoomed};
    unsafe {
        if IsZoomed(hwnd).as_bool() {
            SetWindowRgn(hwnd, None, true);
            return;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() { return; }
        let diameter = ((20 * GetDpiForWindow(hwnd).max(96) + 48) / 96) as i32;
        let region = CreateRoundRectRgn(0, 0, rect.right - rect.left + 1,
            rect.bottom - rect.top + 1, diameter, diameter);
        if !region.is_invalid() && SetWindowRgn(hwnd, Some(region), true) == 0 {
            // On success USER owns the region; only dispose a failed transfer.
            let _ = DeleteObject(region.into());
        }
    }
}

/// Install the panel-only frame before adding THICKFRAME. GPUI 0.3 PopUp
/// omits that style, only patches top resizing, and dispatches NC clicks to
/// content before Windows. Keep passive caption/resize out of activation loops.
pub fn install_panel_frame(hwnd: HWND, ui: smol::channel::Sender<crate::UiMsg>) -> bool {
    use windows::Win32::UI::Shell::{GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass};
    unsafe {
        set_noactivate(hwnd, true);
        if GetWindowSubclass(hwnd, Some(panel_frame_proc), 0x54495a, None).as_bool() {
            return true;
        }
        let region_corners = configure_panel_corners(hwnd);
        if region_corners { update_panel_region(hwnd); }
        let state = Box::into_raw(Box::new(PanelFrame {
            drag: None, region_corners, native_sizing: false, native_size_changed: false, size_messages: 0,
            sizing_origin: None, ui, layout_pending: Default::default(),
        }));
        if !SetWindowSubclass(hwnd, Some(panel_frame_proc), 0x54495a, state as usize).as_bool() {
            drop(Box::from_raw(state));
            return false;
        }
        use windows::Win32::UI::WindowsAndMessaging::*;
        // GPUI's PopUp branch ignores is_resizable when choosing WS_* styles.
        // Keep TOOLWINDOW/TOPMOST/NOACTIVATE, adding only native sizing support.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_THICKFRAME.0 as isize);
        if SetWindowPos(hwnd, None, 0, 0, 0, 0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE).is_ok()
        {
            true
        } else {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            if RemoveWindowSubclass(hwnd, Some(panel_frame_proc), 0x54495a).as_bool() {
                drop(Box::from_raw(state));
            }
            false
        }
    }
}

unsafe extern "system" fn panel_frame_proc(
    hwnd: HWND, msg: u32, wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM, id: usize, data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::{LRESULT, RECT};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON};
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::*;
    let state = data as *mut PanelFrame;
    const DRAG_TIMER: usize = 0x54495a;
    unsafe {
        match msg {
            // Full client decorations: adding THICKFRAME must not reintroduce
            // native left/right/bottom insets or a separate white frame.
            WM_NCCALCSIZE => return LRESULT(0),
            WM_GETMINMAXINFO => {
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = panel_dpi_pixels(hwnd, PANEL_MIN_WIDTH);
                info.ptMinTrackSize.y = panel_dpi_pixels(hwnd, PANEL_MIN_HEIGHT);
                info.ptMaxTrackSize.x = panel_dpi_pixels(hwnd, PANEL_MAX_WIDTH);
                info.ptMaxTrackSize.y = panel_dpi_pixels(hwnd, PANEL_MAX_HEIGHT);
                return result;
            }
            WM_NCHITTEST => {
                // Captured client gestures (pin reorder, scrollbar, title)
                // stay client gestures even when they cross our outer rim.
                if !GetCapture().is_invalid() && !(*state).native_sizing {
                    return LRESULT(HTCLIENT as isize);
                }
                if let Some(hit) = panel_resize_hit(hwnd, lparam) {
                    return LRESULT(hit as isize);
                }
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                // Suppress GPUI's extra top-only strip inside our client area.
                return if resize_cursor(result.0 as u32).is_some() {
                    LRESULT(HTCLIENT as isize)
                } else { result };
            }
            WM_SETCURSOR if resize_cursor(lparam.0 as u16 as u32).is_some() => {
                set_resize_cursor(lparam.0 as u16 as u32);
                return LRESULT(1);
            }
            WM_NCMOUSEMOVE if resize_cursor(wparam.0 as u32).is_some() => {
                set_resize_cursor(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_NCLBUTTONUP if resize_cursor(wparam.0 as u32).is_some() => return LRESULT(0),
            WM_ENTERSIZEMOVE => {
                (*state).native_sizing = true;
                (*state).native_size_changed = false;
                (*state).sizing_origin = logical_client_size(hwnd);
            }
            WM_SIZING => { (*state).native_size_changed = true; }
            WM_EXITSIZEMOVE => {
                (*state).native_sizing = false;
                if (*state).native_size_changed {
                    (*state).end_resize(hwnd);
                } else {
                    (*state).sizing_origin = None;
                }
                (*state).reconcile_layout();
            }
            WM_SIZE => {
                (*state).size_messages = (*state).size_messages.wrapping_add(1);
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                if (*state).region_corners { update_panel_region(hwnd); }
                (*state).reconcile_layout();
                return result;
            }
            WM_DPICHANGED => {
                let size_messages = (*state).size_messages;
                let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                // GPUI updates its DPI before applying the suggested bounds,
                // then reads the client dimensions in WM_SIZE. If Windows kept
                // the physical client size, it may omit that notification.
                if (*state).size_messages == size_messages && !IsIconic(hwnd).as_bool() {
                    let mut client = RECT::default();
                    if GetClientRect(hwnd, &mut client).is_ok() {
                        let (width, height) = (
                            u16::try_from(client.right - client.left),
                            u16::try_from(client.bottom - client.top),
                        );
                        if let (Ok(width), Ok(height)) = (width, height) {
                            let reason = if IsZoomed(hwnd).as_bool() {
                                SIZE_MAXIMIZED
                            } else {
                                SIZE_RESTORED
                            };
                            let dimensions = (u32::from(height) << 16) | u32::from(width);
                            DefSubclassProc(
                                hwnd, WM_SIZE, windows::Win32::Foundation::WPARAM(reason as usize),
                                windows::Win32::Foundation::LPARAM(dimensions as isize),
                            );
                        }
                    }
                }
                if (*state).region_corners { update_panel_region(hwnd); }
                (*state).reconcile_layout();
                // Rebase passive resizing so the next timer keeps GPUI's
                // suggested-DPI placement.
                if let Some(PanelDrag::Resize { hit, .. }) = (*state).drag {
                    let mut cursor = POINT::default();
                    let mut rect = RECT::default();
                    if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok() {
                        (*state).drag = Some(PanelDrag::Resize { hit, cursor, rect });
                    }
                }
                return result;
            }
            // Only explicit input actions activate the panel. GPUI otherwise
            // returns MA_ACTIVATE, even for an inactive popup.
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if resize_cursor(wparam.0 as u32).is_some() => {
                if !ex_style_has_noactivate(hwnd) {
                    // Bypass GPUI: it dispatches NC clicks to the list first,
                    // which can consume even a correctly hit-tested bottom edge.
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok() {
                    (*state).drag = Some(PanelDrag::Resize { hit: wparam.0 as u32, cursor, rect });
                    SetCapture(hwnd);
                    if SetTimer(Some(hwnd), DRAG_TIMER, 16, None) == 0 {
                        (*state).drag = None;
                        if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                    } else {
                        (*state).sizing_origin = logical_client_size(hwnd);
                    }
                    set_resize_cursor(wparam.0 as u32);
                }
                return LRESULT(0);
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK
                if wparam.0 == HTCAPTION as usize && ex_style_has_noactivate(hwnd) => {
                let mut cursor = POINT::default();
                if GetCursorPos(&mut cursor).is_ok() {
                    (*state).drag = Some(PanelDrag::Caption(cursor));
                    SetCapture(hwnd);
                    // A background NOACTIVATE window cannot capture outside its
                    // visible area reliably. Sample on this window's UI thread
                    // too, without activating it or installing a global hook.
                    if SetTimer(Some(hwnd), DRAG_TIMER, 16, None) == 0 {
                        (*state).drag = None;
                        if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                    }
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE | WM_TIMER if (*state).drag.is_some()
                && (msg != WM_TIMER || wparam.0 == DRAG_TIMER) => {
                if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0
                    || GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 {
                    (*state).end_resize(hwnd);
                    (*state).drag = None;
                    let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                    if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                    return LRESULT(0);
                }
                let drag = (*state).drag.unwrap();
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                if GetCursorPos(&mut cursor).is_ok() && GetWindowRect(hwnd, &mut rect).is_ok() {
                    match drag {
                        PanelDrag::Caption(previous) => {
                            (*state).drag = Some(PanelDrag::Caption(cursor));
                            if SetWindowPos(hwnd, None,
                                rect.left + cursor.x - previous.x,
                                rect.top + cursor.y - previous.y, 0, 0,
                                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).is_err()
                            {
                                (*state).drag = None;
                                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                            }
                        }
                        PanelDrag::Resize { hit, cursor: start, rect: initial } => {
                            let next = passive_resize_rect(hwnd, hit, start, initial, cursor);
                            set_resize_cursor(hit);
                            if next != rect && SetWindowPos(hwnd, None, next.left, next.top,
                                next.right - next.left, next.bottom - next.top,
                                SWP_NOACTIVATE | SWP_NOZORDER).is_err()
                            {
                                (*state).end_resize(hwnd);
                                (*state).drag = None;
                                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                            }
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_CANCELMODE if (*state).drag.is_some() => {
                (*state).end_resize(hwnd);
                (*state).drag = None;
                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED if (*state).drag.is_some() => {
                (*state).end_resize(hwnd);
                (*state).drag = None;
                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
            }
            WM_SHOWWINDOW if wparam.0 == 0 => {
                (*state).end_resize(hwnd);
                (*state).drag = None;
                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                if GetCapture() == hwnd { let _ = ReleaseCapture(); }
            }
            WM_NCDESTROY => {
                let _ = KillTimer(Some(hwnd), DRAG_TIMER);
                let _ = RemoveWindowSubclass(hwnd, Some(panel_frame_proc), id);
                drop(Box::from_raw(state));
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Click-through display window (compact preview): WS_EX_TRANSPARENT passes
/// mouse events to whatever is underneath, WS_EX_LAYERED keeps the
/// hit-test exemption reliable, WS_EX_NOACTIVATE stops focus stealing.
/// Mirrors the old frontend's `setIgnoreCursorEvents(true)`.
pub fn set_click_through(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let mask = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0) as isize;
        let next = if on { ex | mask } else { ex & !mask };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
    }
}

/// Force-activate the panel window (keyboard/IME can then reach it). Used by
/// pinned mode when the user clicks the search box.
pub fn panel_is_foreground(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd }
}

pub fn activate_panel(hwnd: HWND) -> bool {
    if !panel_is_foreground(hwnd) {
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
    panel_is_foreground(hwnd)
}

/// Restore OS focus to `target` (AttachThreadInput dance, TieZ-style).
/// When `validate` is set, returns whether the foreground ended up on `target`.
pub fn restore_hwnd_focus(target: HWND, validate: bool) -> bool {
    if target.0.is_null() {
        return false;
    }
    unsafe {
        if !IsWindowVisible(target).as_bool() {
            return false;
        }
        let fg = GetForegroundWindow();
        if fg.0 == target.0 {
            return true;
        }
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let target_thread = GetWindowThreadProcessId(target, None);
        if fg_thread != 0 && target_thread != 0 && fg_thread != target_thread {
            let _ = AttachThreadInput(fg_thread, target_thread, true);
            let _ = SetForegroundWindow(target);
            if IsIconic(target).as_bool() {
                let _ = ShowWindow(target, SW_RESTORE);
            }
            let _ = BringWindowToTop(target);
            let _ = AttachThreadInput(fg_thread, target_thread, false);
        } else {
            let _ = SetForegroundWindow(target);
            if IsIconic(target).as_bool() {
                let _ = ShowWindow(target, SW_RESTORE);
            }
            let _ = BringWindowToTop(target);
        }
        if validate {
            std::thread::sleep(std::time::Duration::from_millis(60));
            GetForegroundWindow().0 == target.0
        } else {
            true
        }
    }
}

/// Physical bounds of the monitor the panel window is on (for smoke checks).
pub fn window_monitor_work_area(hwnd: HWND) -> (i32, i32, i32, i32) {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        work_area_of(monitor)
    }
}

/// HWND of the current foreground window (0 when none), for diagnostics.
pub fn foreground_hwnd() -> usize {
    unsafe { GetForegroundWindow().0 as usize }
}

/// Bring the panel to the foreground with retries — a single
/// SetForegroundWindow can be denied when the summoning process does not
/// currently own the foreground. Returns once `hwnd` is foreground (or the
/// attempts are exhausted).
pub fn ensure_panel_foreground(hwnd: HWND, attempts: u32) -> bool {
    for _ in 0..attempts {
        if unsafe { GetForegroundWindow().0 == hwnd.0 } {
            return true;
        }
        restore_hwnd_focus(hwnd, false);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    unsafe { GetForegroundWindow().0 == hwnd.0 }
}

/// Current physical window rect: (left, top, right, bottom).
pub fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut rect = std::mem::zeroed();
        if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).is_ok() {
            Some((rect.left, rect.top, rect.right, rect.bottom))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Clipboard helpers (smoke injection + verification only)
// ---------------------------------------------------------------------------


unsafe fn register_format(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    RegisterClipboardFormatW(PCWSTR(wide.as_ptr()))
}

/// Does the clipboard currently carry an "HTML Format" (CF_HTML) payload?
pub fn clipboard_has_html() -> bool {
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let id = register_format("HTML Format");
        let has = id != 0 && GetClipboardData(id).is_ok();
        let _ = CloseClipboard();
        has
    }
}

/// (has CF_DIB, has "PNG") — image paste coverage check.
pub fn clipboard_has_image() -> (bool, bool) {
    unsafe {
        if OpenClipboard(None).is_err() {
            return (false, false);
        }
        let png_id = register_format("PNG");
        let dib = GetClipboardData(8 /* CF_DIB */).is_ok();
        let png = png_id != 0 && GetClipboardData(png_id).is_ok();
        let _ = CloseClipboard();
        (dib, png)
    }
}

/// Send Unicode text into whatever window has keyboard focus, using
/// `KEYEVENTF_UNICODE` (VK_PACKET) packets — the same text-entry path IME
/// commits take, so it exercises the real input pipeline.
pub fn send_unicode_text(text: &str) {
    unsafe {
        let mut inputs = Vec::new();
        for ch in text.encode_utf16() {
            inputs.push(make_key_input(0, ch, KEYEVENTF_UNICODE.0));
            inputs.push(make_key_input(
                0,
                ch,
                KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0,
            ));
        }
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Inject the registered global hotkey chord through the OS. Only works for
/// the Alt+Shift+V fallback (registered via RegisterHotKey, so it reaches the
/// integration thread regardless of focus). Used by smoke.
pub fn send_toggle_hotkey() {
    unsafe {
        let v_scan = MapVirtualKeyW(VK_V.0 as u32, MAPVK_VK_TO_VSC) as u16;
        let mk = |vk: u16, scan: u16, flags: u32| make_key_input(vk, scan, flags);
        let seq = [
            mk(VK_SHIFT.0 as u16, 0, 0),
            mk(VK_MENU.0 as u16, 0, 0),
            mk(VK_V.0 as u16, v_scan, 0),
            mk(VK_V.0 as u16, v_scan, KEYEVENTF_KEYUP.0),
            mk(VK_MENU.0 as u16, 0, KEYEVENTF_KEYUP.0),
            mk(VK_SHIFT.0 as u16, 0, KEYEVENTF_KEYUP.0),
        ];
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn make_key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

// ---------------------------------------------------------------------------
// Paste-target helper (standalone verification window)
// ---------------------------------------------------------------------------
/// Note: the production paste keystroke (Ctrl+V / Shift+Insert per the
/// `app.paste_method` setting) is sent by `tiez-core`'s paste flow.

/// Result file the `--paste-target` helper writes after the simulated paste.
pub fn paste_result_path() -> std::path::PathBuf {
    std::env::temp_dir().join("tiez-gpui-paste-result.txt")
}

/// Read the paste-target's Edit control content directly (by class name),
/// bypassing the result-file dump — decisive for "did the simulated
/// keystroke land in the target window?".
pub fn paste_target_edit_text() -> Option<String> {
    unsafe {
        let hwnd = find_paste_target_window()?;
        let edit = windows::Win32::UI::WindowsAndMessaging::GetDlgItem(Some(hwnd), 100)
            .unwrap_or_default();
        let mut buf = [0u16; 512];
        let len = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(edit, &mut buf);
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Find the paste-target top-level window by enumerating windows (the
/// sandbox passes EnumWindows through while FindWindowW is blocked).
fn find_paste_target_window() -> Option<HWND> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && pid as isize == lparam.0 {
            let mut buf = [0u16; 64];
            let len = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut buf);
            let class = String::from_utf16_lossy(&buf[..len as usize]);
            if class == "TieZGpuiPasteTarget" {
                FOUND_TARGET.with(|slot| *slot.borrow_mut() = Some(hwnd));
                return windows::core::BOOL(0); // stop enumeration
            }
        }
        windows::core::BOOL(1)
    }

    thread_local! {
        static FOUND_TARGET: std::cell::RefCell<Option<HWND>> = const { std::cell::RefCell::new(None) };
    }

    // The paste target is a SEPARATE process: match the pid recorded at
    // spawn time, not the caller's own pid.
    let target_pid = PASTE_TARGET_PID.load(Ordering::SeqCst) as isize;
    if target_pid == 0 {
        return None;
    }
    FOUND_TARGET.with(|slot| *slot.borrow_mut() = None);
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(target_pid));
    }
    FOUND_TARGET.with(|slot| *slot.borrow())
}

/// (target_hwnd, hwnd_currently_focused_inside_target_thread) for the
/// paste-target process — shows whether the Edit control actually owns
/// keyboard focus when the simulated keystrokes arrive.
pub fn paste_target_focus_info() -> (usize, usize) {
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GUITHREADINFO};
    unsafe {
        let Some(hwnd) = find_paste_target_window() else {
            return (0, 0);
        };
        let thread = GetWindowThreadProcessId(hwnd, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(thread, &mut info).is_ok() {
            (hwnd.0 as usize, info.hwndFocus.0 as usize)
        } else {
            (hwnd.0 as usize, 0)
        }
    }
}

/// Pid of the spawned `--paste-target` child (matched via EnumWindows).
static PASTE_TARGET_PID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Launch `self --paste-target`: a tiny native window with an Edit control
/// that becomes the foreground window, receives the simulated Ctrl+V, and
/// writes its content to `paste_result_path()` before exiting.
pub fn spawn_paste_target() -> bool {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return false,
    };
    match std::process::Command::new(exe).arg("--paste-target").spawn() {
        Ok(child) => {
            PASTE_TARGET_PID.store(child.id() as usize, Ordering::SeqCst);
            true
        }
        Err(e) => {
            eprintln!("[smoke] failed to spawn paste target: {e}");
            false
        }
    }
}

/// Run the paste-target helper (blocking; own process).
pub fn run_paste_target() -> i32 {
    unsafe { paste_target_impl() }
}

unsafe fn paste_target_impl() -> i32 {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DispatchMessageW, GetDlgItem, RegisterClassW, SetTimer, TranslateMessage,
        WINDOW_STYLE, WINDOW_EX_STYLE, WNDCLASSW, WS_BORDER, WS_CHILD, WS_EX_TOPMOST,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE, CW_USEDEFAULT, ES_AUTOHSCROLL,
    };

    let class_name = w!("TieZGpuiPasteTarget");
    let hinstance = GetModuleHandleW(None).unwrap_or_default();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(paste_target_wndproc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&wc);

    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST,
        class_name,
        w!("TieZ GPUI Paste Target"),
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        420,
        140,
        None,
        None,
        Some(hinstance.into()),
        None,
    )
    .expect("CreateWindowExW (paste target)");

    // The Edit control the simulated Ctrl+V will land in.
    CreateWindowExW(
        WINDOW_EX_STYLE::default(),
        w!("EDIT"),
        w!(""),
        WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        10,
        40,
        390,
        36,
        Some(hwnd),
        Some(HMENU(100 as *mut _)),
        Some(hinstance.into()),
        None,
    )
    .expect("CreateWindowExW (edit)");

    let _ = ShowWindow(hwnd, SW_RESTORE);
    // The helper may be spawned from a parent that no longer owns the
    // foreground (panel auto-hid), so Windows can deny a plain
    // SetForegroundWindow. Use the AttachThreadInput dance with retries.
    let _ = SetForegroundWindow(hwnd);
    for _ in 0..40 {
        unsafe {
            if GetForegroundWindow().0 == hwnd.0 {
                break;
            }
            let fg = GetForegroundWindow();
            let fg_thread = GetWindowThreadProcessId(fg, None);
            let this_thread = GetWindowThreadProcessId(hwnd, None);
            if fg_thread != 0 && this_thread != 0 && fg_thread != this_thread {
                let _ = AttachThreadInput(fg_thread, this_thread, true);
                let _ = SetForegroundWindow(hwnd);
                let _ = BringWindowToTop(hwnd);
                let _ = AttachThreadInput(fg_thread, this_thread, false);
            } else {
                let _ = SetForegroundWindow(hwnd);
                let _ = BringWindowToTop(hwnd);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let edit = GetDlgItem(Some(hwnd), 100).unwrap_or_default();
    let _ = SetFocus(Some(edit));
    // Stay alive for the whole smoke paste phase (past(es) land 5-15s after
    // spawn); EN_CHANGE dumps land the result file immediately, the timer
    // only covers the nothing-pasted case.
    SetTimer(Some(hwnd), 1, 15000, None);

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    0
}

unsafe extern "system" fn paste_target_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, GetDlgItem, GetWindowTextW, PostQuitMessage, WM_ACTIVATE, WM_COMMAND,
        WM_DESTROY, WM_KEYDOWN, WM_TIMER,
    };

    const EDIT_ID: i32 = 100;
    // Handle the simulated Shift+Insert at the TOP-LEVEL window too: focus
    // within the target may sit on the main window after the panel's
    // activate/restore cycles, and the paste must still be observable.
    if msg == WM_KEYDOWN && wparam.0 as u32 == 0x2D /* VK_INSERT */ {
        let shift_down = unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(
                windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32,
            ) < 0
        };
        if shift_down {
            if let Some(text) = clipboard_text_now() {
                let _ = std::fs::write(paste_result_path(), &text);
                let edit = GetDlgItem(Some(hwnd), EDIT_ID).unwrap_or_default();
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                wide.push(0);
                let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(
                    edit,
                    windows::core::PCWSTR(wide.as_ptr()),
                );
            }
        }
    }
    // Re-focus the Edit on every activation: the panel steals and restores
    // foreground repeatedly, and child focus is not reliably restored
    // through the AttachThreadInput dance.
    if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) != 0 {
        let edit = GetDlgItem(Some(hwnd), EDIT_ID).unwrap_or_default();
        let _ = SetFocus(Some(edit));
    }
    // WM_COMMAND dump: the Edit content as soon as the simulated paste lands
    // (the process itself stays alive for later paste steps).
    let ctrl = (wparam.0 & 0xFFFF) as i32; // LOWORD: control id
    // Dump on ANY Edit notification (EN_UPDATE 0x0300 / EN_CHANGE 0x0301 /
    // EN_MAXTEXT …): GetWindowTextW always returns the current content.
    if msg == WM_COMMAND && ctrl == EDIT_ID {
        let edit = GetDlgItem(Some(hwnd), EDIT_ID).unwrap_or_default();
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(edit, &mut buf);
        let _ = std::fs::write(
            paste_result_path(),
            String::from_utf16_lossy(&buf[..len as usize]),
        );
        // fall through to DefWindowProc
    }
    if msg == WM_TIMER {
        let edit = GetDlgItem(Some(hwnd), EDIT_ID).unwrap_or_default();
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(edit, &mut buf);
        let text = String::from_utf16_lossy(&buf[..len as usize]);
        let _ = std::fs::write(paste_result_path(), &text);
        PostQuitMessage(0);
        return windows::Win32::Foundation::LRESULT(0);
    }
    if msg == WM_DESTROY {
        let edit = GetDlgItem(Some(hwnd), EDIT_ID).unwrap_or_default();
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(edit, &mut buf);
        let _ = std::fs::write(
            paste_result_path(),
            String::from_utf16_lossy(&buf[..len as usize]),
        );
        PostQuitMessage(0);
        return windows::Win32::Foundation::LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Clipboard read helper used by the smoke test.
pub fn clipboard_text_now() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let mut out = None;
        if let Ok(h) = GetClipboardData(13 /* CF_UNICODETEXT */) {
            let h = HGLOBAL(h.0);
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(p, len);
                out = Some(String::from_utf16_lossy(slice));
                let _ = GlobalUnlock(h);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

// ---------------------------------------------------------------------------
// Process memory reporting (working set / private bytes)
// ---------------------------------------------------------------------------

/// (working set bytes, private bytes). Private bytes come from
/// PROCESS_MEMORY_COUNTERS_EX.PrivateUsage.
pub fn memory_usage() -> (u64, u64) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut _,
            pmc.cb,
        )
        .is_ok();
        if ok {
            (pmc.WorkingSetSize as u64, pmc.PrivateUsage as u64)
        } else {
            (0, 0)
        }
    }
}

/// Print current memory usage with a tag (used by smoke and startup).
pub fn log_memory(tag: &str) {
    let (ws, priv_bytes) = memory_usage();
    println!(
        "[memory] {tag}: working_set={ws} bytes ({:.1} MiB), private={priv_bytes} bytes ({:.1} MiB)",
        ws as f64 / (1024.0 * 1024.0),
        priv_bytes as f64 / (1024.0 * 1024.0)
    );
}

/// Does the OS report light app theme? Reads the Windows personalization
/// registry value; defaults to dark when unavailable.
pub fn system_prefers_light() -> bool {
    unsafe {
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let value_name = w!("AppsUseLightTheme");
        let ok = RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            value_name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
        .is_ok();
        ok && value == 1
    }
}

use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_parse_roundtrip() {
        let combo = parse_hotkey("Ctrl+Shift+Space").unwrap();
        assert_eq!(combo.key, 0x20);
        assert_eq!(combo.modifiers & MOD_CONTROL.0, MOD_CONTROL.0);
        assert_eq!(hotkey_label(combo), "Ctrl+Shift+Space");

        let win_v = parse_hotkey("Win+V").unwrap();
        assert_eq!(win_v.key, 'V' as u32);
        assert_eq!(hotkey_label(win_v), "Win+V");

        assert!(parse_hotkey("F12").is_some());
        assert!(parse_hotkey("Bogus+X").is_none());
        assert!(parse_hotkey("Ctrl++").is_none(), "'+' is not a mapped key name");
    }

    #[test]
    fn place_clamps_into_work_area() {
        let pt = POINT { x: -50_000, y: -50_000 }; // far off-screen → nearest monitor
        let (x, y, work) = place_near_point(pt, 400, 600);
        let (wl, wt, wr, wb) = work;
        assert!(x >= wl && x + 400 <= wr, "x={x} work={work:?}");
        assert!(y >= wt && y + 600 <= wb, "y={y} work={work:?}");
    }
}
