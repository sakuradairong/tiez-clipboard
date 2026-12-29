//! macOS panel integration. Window mutations stay on the AppKit objects GPUI
//! already created; this module never replaces NSWindowDelegate.

pub mod appkit;
pub mod hotkeys;
pub mod material;
pub mod outside;

use std::ffi::OsStr;
use tiez_core::error::{AppError, AppResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HWND(pub *mut std::ffi::c_void);

impl HWND {
    pub fn is_invalid(self) -> bool { self.0.is_null() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyCombo {
    pub modifiers: u32,
    pub key: u32,
}

pub const PANEL_RESIZE_BORDER: f32 = 4.;
pub const PANEL_MIN_WIDTH: f32 = 320.;
pub const PANEL_MIN_HEIGHT: f32 = 360.;
pub const PANEL_MAX_WIDTH: f32 = 900.;
pub const PANEL_MAX_HEIGHT: f32 = 1200.;

pub const MOD_CMD: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_SHIFT: u32 = 8;

pub fn parse_hotkey(spec: &str) -> Option<HotkeyCombo> {
    let mut modifiers = 0u32;
    let mut key: Option<u32> = None;
    for part in spec.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        match part.to_ascii_uppercase().as_str() {
            "CMD" | "COMMAND" | "WIN" | "SUPER" | "META" => modifiers |= MOD_CMD,
            "CTRL" | "CONTROL" => modifiers |= MOD_CTRL,
            "ALT" | "OPTION" => modifiers |= MOD_ALT,
            "SHIFT" => modifiers |= MOD_SHIFT,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(key_code(other)?);
            }
        }
    }
    Some(HotkeyCombo { modifiers, key: key? })
}

fn key_code(name: &str) -> Option<u32> {
    Some(match name {
        "A" => 0x00, "S" => 0x01, "D" => 0x02, "F" => 0x03, "H" => 0x04, "G" => 0x05,
        "Z" => 0x06, "X" => 0x07, "C" => 0x08, "V" => 0x09, "B" => 0x0B, "Q" => 0x0C,
        "W" => 0x0D, "E" => 0x0E, "R" => 0x0F, "Y" => 0x10, "T" => 0x11, "1" => 0x12,
        "2" => 0x13, "3" => 0x14, "4" => 0x15, "6" => 0x16, "5" => 0x17, "9" => 0x19,
        "7" => 0x1A, "8" => 0x1C, "0" => 0x1D, "O" => 0x1F, "U" => 0x20, "I" => 0x22,
        "P" => 0x23, "L" => 0x25, "J" => 0x26, "K" => 0x28, "N" => 0x2D, "M" => 0x2E,
        "SPACE" => 0x31, "TAB" => 0x30, "ENTER" | "RETURN" => 0x24, "ESC" | "ESCAPE" => 0x35,
        "F1" => 0x7A, "F2" => 0x78, "F3" => 0x63, "F4" => 0x76, "F5" => 0x60, "F6" => 0x61,
        "F7" => 0x62, "F8" => 0x64, "F9" => 0x65, "F10" => 0x6D, "F11" => 0x67, "F12" => 0x6F,
        _ => return None,
    })
}

pub fn hotkey_label(combo: HotkeyCombo) -> String {
    let mut parts = Vec::new();
    if combo.modifiers & MOD_CTRL != 0 { parts.push("Ctrl".to_string()); }
    if combo.modifiers & MOD_ALT != 0 { parts.push("Option".to_string()); }
    if combo.modifiers & MOD_SHIFT != 0 { parts.push("Shift".to_string()); }
    if combo.modifiers & MOD_CMD != 0 { parts.push("Cmd".to_string()); }
    parts.push(key_name(combo.key));
    parts.join("+")
}

fn key_name(code: u32) -> String {
    match code {
        0x31 => "Space".into(),
        0x30 => "Tab".into(),
        0x24 => "Enter".into(),
        0x35 => "Esc".into(),
        0x7A => "F1".into(), 0x78 => "F2".into(), 0x63 => "F3".into(), 0x76 => "F4".into(),
        0x60 => "F5".into(), 0x61 => "F6".into(), 0x62 => "F7".into(), 0x64 => "F8".into(),
        0x65 => "F9".into(), 0x6D => "F10".into(), 0x67 => "F11".into(), 0x6F => "F12".into(),
        other => {
            for name in ["A","S","D","F","H","G","Z","X","C","V","B","Q","W","E","R","Y","T","O","U","I","P","L","J","K","N","M"] {
                if key_code(name) == Some(other) { return name.into(); }
            }
            for digit in ["0","1","2","3","4","5","6","7","8","9"] {
                if key_code(digit) == Some(other) { return digit.into(); }
            }
            "?".into()
        }
    }
}

pub fn resolve_hotkey(cli: Option<&str>, setting: Option<&str>) -> HotkeyCombo {
    cli.and_then(parse_hotkey)
        .or_else(|| setting.and_then(parse_hotkey))
        .unwrap_or_else(|| parse_hotkey("Cmd+Shift+V").expect("macOS fallback hotkey"))
}

pub struct IntegrationRuntime {
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for IntegrationRuntime {
    fn drop(&mut self) {
        hotkeys::stop();
        if let Some(thread) = self.thread.take() {
            crate::desktop::join_bounded(thread, "hotkey thread");
        }
    }
}

pub fn spawn_integration(
    bindings: hotkeys::Map,
    fallback: HotkeyCombo,
    _explicit: bool,
    ui: smol::channel::Sender<crate::UiMsg>,
) -> Option<IntegrationRuntime> {
    Some(IntegrationRuntime { thread: Some(hotkeys::spawn(bindings, fallback, ui)) })
}

pub fn cursor_point() -> Option<(i32, i32)> { appkit::cursor_top_left() }
pub fn monitor_at(x: i32, y: i32) -> Option<(usize, (i32, i32, i32, i32))> { appkit::monitor_at(x, y) }

pub fn show_panel_near_cursor(hwnd: HWND, width: i32, height: i32, activate: bool) -> bool {
    let Some((cx, cy)) = cursor_point() else { return false; };
    let Some((_, (left, top, right, bottom))) = monitor_at(cx, cy) else { return false; };
    let width = width.clamp(PANEL_MIN_WIDTH as i32, (right - left - 8).max(1));
    let height = height.clamp(PANEL_MIN_HEIGHT as i32, (bottom - top - 8).max(1));
    let x = (cx + 12).clamp(left, (right - width).max(left));
    let y = (cy + 12).clamp(top, (bottom - height).max(top));
    show_panel_at(hwnd, x, y, width, height, activate)
}

pub fn show_panel_at(hwnd: HWND, x: i32, y: i32, width: i32, height: i32, activate: bool) -> bool {
    let Some(window) = appkit::window(hwnd) else { return false; };
    appkit::configure_panel(&window);
    let origin = appkit::to_appkit_origin(x, y, height);
    window.setFrame_display(
        objc2_foundation::NSRect {
            origin,
            size: objc2_foundation::NSSize { width: f64::from(width), height: f64::from(height) },
        },
        true,
    );
    if activate {
        window.makeKeyAndOrderFront(None);
    } else {
        window.orderFrontRegardless();
    }
    true
}

pub fn anchored_window_size(anchor: HWND, width: i32, height: i32) -> (i32, i32) {
    logical_size_on_monitor(anchor, 0, width, height)
}

pub fn logical_client_size(hwnd: HWND) -> Option<(f32, f32)> {
    let window = appkit::window(hwnd)?;
    let (_, _, w, h) = appkit::frame_top_left(&window);
    Some((w as f32, h as f32))
}

pub fn window_dpi_scale(_hwnd: HWND) -> f32 { 1.0 }

pub fn logical_size_on_monitor(_hwnd: HWND, monitor: usize, width: i32, height: i32) -> (i32, i32) {
    let area = appkit::screen_work_areas()
        .into_iter()
        .find(|(id, _)| *id == monitor)
        .or_else(|| appkit::screen_work_areas().into_iter().next())
        .map(|(_, area)| area)
        .unwrap_or((0, 0, 1440, 900));
    let width = width.clamp(PANEL_MIN_WIDTH as i32, (area.2 - area.0 - 8).max(1));
    let height = height.clamp(PANEL_MIN_HEIGHT as i32, (area.3 - area.1 - 8).max(1));
    (width, height)
}

pub fn hide_panel_window(hwnd: HWND) {
    if let Some(window) = appkit::window(hwnd) {
        window.orderOut(None);
    }
}

pub fn set_noactivate(hwnd: HWND, on: bool) {
    if let Some(window) = appkit::window(hwnd) {
        if let Some(panel) = window.downcast_ref::<objc2_app_kit::NSPanel>() {
            panel.setBecomesKeyOnlyIfNeeded(on);
        }
    }
}

pub fn set_click_through(_hwnd: HWND, _on: bool) {}
pub fn ex_style_has_noactivate(hwnd: HWND) -> bool {
    appkit::window(hwnd)
        .and_then(|window| window.downcast_ref::<objc2_app_kit::NSPanel>().map(|panel| panel.becomesKeyOnlyIfNeeded()))
        .unwrap_or(false)
}
pub fn drag_input_held() -> bool { false }

pub fn install_panel_frame(hwnd: HWND, _ui: smol::channel::Sender<crate::UiMsg>) -> bool {
    let Some(window) = appkit::window(hwnd) else { return false; };
    appkit::configure_panel(&window);
    true
}

pub fn panel_is_foreground(hwnd: HWND) -> bool {
    appkit::window(hwnd).is_some_and(|window| window.isKeyWindow())
}

pub fn activate_panel(hwnd: HWND) -> bool {
    let Some(window) = appkit::window(hwnd) else { return false; };
    window.makeKeyAndOrderFront(None);
    true
}

pub fn window_monitor_work_area(hwnd: HWND) -> (i32, i32, i32, i32) {
    if let Some(window) = appkit::window(hwnd) {
        let (x, y, w, h) = appkit::frame_top_left(&window);
        if let Some((_, area)) = monitor_at(x + w / 2, y + h / 2) {
            return area;
        }
    }
    appkit::screen_work_areas().into_iter().next().map(|(_, area)| area).unwrap_or((0, 0, 1440, 900))
}

pub fn window_rect(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    appkit::window(hwnd).map(|window| appkit::frame_top_left(&window))
}

pub fn log_memory(_tag: &str) {}
pub fn system_prefers_light() -> bool { appkit::prefers_light() }

pub fn open_default(target: &OsStr) -> AppResult<()> { run_open(target, false) }
pub fn reveal(target: &OsStr) -> AppResult<()> { run_open(target, true) }
pub fn choose_app(target: &OsStr) -> AppResult<()> {
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", "POSIX path of (choose application as alias)"])
        .output()
        .map_err(|e| AppError::IO(e.to_string()))?;
    if !output.status.success() {
        return Err(AppError::Validation("已取消选择打开方式。".into()));
    }
    let app = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if app.is_empty() {
        return Err(AppError::Validation("未选择应用程序。".into()));
    }
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-a", &app])
        .arg(target)
        .status()
        .map_err(|e| AppError::IO(e.to_string()))?;
    if status.success() { Ok(()) } else { Err(AppError::IO("无法用所选应用打开该项目。".into())) }
}

fn run_open(target: &OsStr, reveal: bool) -> AppResult<()> {
    let mut command = std::process::Command::new("/usr/bin/open");
    if reveal { command.arg("-R"); }
    let status = command.arg(target).status().map_err(|e| AppError::IO(e.to_string()))?;
    if status.success() { Ok(()) } else { Err(AppError::IO("无法用系统默认方式打开该项目。".into())) }
}
