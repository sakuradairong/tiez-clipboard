//! macOS panel integration. Phase 1 provides the same facade as Win32 so the
//! GPUI host can compile. Unfinished desktop actions return explicit errors.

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

const MOD_CMD: u32 = 1;
const MOD_CTRL: u32 = 2;
const MOD_ALT: u32 = 4;
const MOD_SHIFT: u32 = 8;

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
    if name.len() == 1 {
        return Some(name.as_bytes()[0] as u32);
    }
    match name {
        "SPACE" => Some(0x31),
        "TAB" => Some(0x30),
        "ENTER" | "RETURN" => Some(0x24),
        "ESC" | "ESCAPE" => Some(0x35),
        _ if name.starts_with('F') => name[1..].parse().ok().filter(|n| (1..=12).contains(n)),
        _ => None,
    }
}

pub fn hotkey_label(combo: HotkeyCombo) -> String {
    let mut parts = Vec::new();
    if combo.modifiers & MOD_CTRL != 0 { parts.push("Ctrl"); }
    if combo.modifiers & MOD_ALT != 0 { parts.push("Option"); }
    if combo.modifiers & MOD_SHIFT != 0 { parts.push("Shift"); }
    if combo.modifiers & MOD_CMD != 0 { parts.push("Cmd"); }
    let key = match combo.key {
        0x31 => "Space".into(),
        0x30 => "Tab".into(),
        0x24 => "Enter".into(),
        0x35 => "Esc".into(),
        n if (1..=12).contains(&n) && n < 32 => format!("F{n}"),
        n if n < 128 => char::from_u32(n).unwrap_or('?').to_ascii_uppercase().to_string(),
        _ => "?".into(),
    };
    parts.push(&key);
    parts.join("+")
}

pub fn resolve_hotkey(cli: Option<&str>, setting: Option<&str>) -> HotkeyCombo {
    cli.and_then(parse_hotkey)
        .or_else(|| setting.and_then(parse_hotkey))
        .unwrap_or_else(|| parse_hotkey("Cmd+Shift+V").expect("macOS fallback hotkey"))
}

pub struct IntegrationRuntime;

pub fn spawn_integration(
    _bindings: hotkeys::Map,
    _fallback: HotkeyCombo,
    _explicit: bool,
    ui: smol::channel::Sender<crate::UiMsg>,
) -> Option<IntegrationRuntime> {
    let _ = ui.try_send(crate::UiMsg::Win(crate::WinEvent::HotkeyReady {
        label: "Cmd+Shift+V".into(),
        ok: false,
    }));
    Some(IntegrationRuntime)
}

pub fn show_panel_near_cursor(_hwnd: HWND, _width: i32, _height: i32, _activate: bool) -> bool {
    false
}
pub fn show_panel_at(_hwnd: HWND, _x: i32, _y: i32, _width: i32, _height: i32, _activate: bool) -> bool {
    false
}
pub fn anchored_window_size(_anchor: HWND, width: i32, height: i32) -> (i32, i32) {
    (width, height)
}
pub fn logical_client_size(_hwnd: HWND) -> Option<(f32, f32)> { None }
pub fn window_dpi_scale(_hwnd: HWND) -> f32 { 1.0 }
pub fn logical_size_on_monitor(_hwnd: HWND, _monitor: usize, width: i32, height: i32) -> (i32, i32) {
    (width, height)
}
pub fn hide_panel_window(_hwnd: HWND) {}
pub fn set_noactivate(_hwnd: HWND, _on: bool) {}
pub fn set_click_through(_hwnd: HWND, _on: bool) {}
pub fn ex_style_has_noactivate(_hwnd: HWND) -> bool { false }
pub fn drag_input_held() -> bool { false }
pub fn install_panel_frame(_hwnd: HWND, _ui: smol::channel::Sender<crate::UiMsg>) -> bool { true }
pub fn panel_is_foreground(_hwnd: HWND) -> bool { false }
pub fn activate_panel(_hwnd: HWND) -> bool { false }
pub fn window_monitor_work_area(_hwnd: HWND) -> (i32, i32, i32, i32) { (0, 0, 1440, 900) }
pub fn window_rect(_hwnd: HWND) -> Option<(i32, i32, i32, i32)> { None }
pub fn log_memory(_tag: &str) {}
pub fn system_prefers_light() -> bool { true }

pub fn open_default(target: &OsStr) -> AppResult<()> {
    run_open(target, false)
}
pub fn reveal(target: &OsStr) -> AppResult<()> {
    run_open(target, true)
}
pub fn choose_app(_target: &OsStr) -> AppResult<()> {
    Err(AppError::Validation("macOS 尚未提供“选择打开方式”对话框。".into()))
}

fn run_open(target: &OsStr, reveal: bool) -> AppResult<()> {
    let mut command = std::process::Command::new("/usr/bin/open");
    if reveal {
        command.arg("-R");
    }
    let status = command.arg(target).status().map_err(|e| AppError::IO(e.to_string()))?;
    if status.success() {
        Ok(())
    } else {
        Err(AppError::IO("无法用系统默认方式打开该项目。".into()))
    }
}
