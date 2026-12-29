//! Panel only. The default is the opaque r14 renderer. Never toggle layered
//! styles, extend the non-client frame or recreate the HWND to get a backdrop.
use super::HWND;
use gpui::{Window, WindowBackgroundAppearance};
use std::collections::HashMap;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Accessibility::{HIGHCONTRASTW, HCF_HIGHCONTRASTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SystemParametersInfoW, GWL_EXSTYLE, SPI_GETHIGHCONTRAST,
    WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP,
};

pub const KEY: &str = "app.gpui_native_material";
pub const SYSTEM_LIGHT: &str = "runtime.system_light";

#[derive(Clone, Copy, PartialEq)]
enum Kind { Solid, Mica, Acrylic }

pub struct Surface {
    enabled: bool,
    opacity: u8,
    frame_ready: bool,
    last: Option<(Kind, bool)>,
    active: bool,
    pub status: &'static str,
}

impl Surface {
    pub fn new(settings: &HashMap<String, String>) -> Self {
        let mut surface = Self {
            enabled: false, opacity: 50, frame_ready: false, last: None,
            active: false, status: "正在使用实色背景。",
        };
        surface.configure(settings);
        surface
    }

    pub fn configure(&mut self, settings: &HashMap<String, String>) {
        self.enabled = settings.get(KEY).is_some_and(|s| s == "true");
        self.opacity = settings.get("app.surface_opacity")
            .and_then(|s| s.parse::<u8>().ok()).filter(|&v| v <= 100).unwrap_or(50);
    }

    pub fn set_frame_ready(&mut self, ready: bool) { self.frame_ready = ready; }

    pub fn invalidate(&mut self) { self.last = None; }

    pub fn tint_alpha(&self) -> f32 {
        // Keep text readable even if the system disables transparency or
        // supplies only a plain background (e.g. battery saver or RDP).
        if self.active { 0.62 + 0.38 * f32::from(self.opacity) / 100. } else { 1. }
    }

    pub fn apply(&mut self, window: &Window, theme: &str, light: bool) {
        let kind = match (self.enabled, theme) {
            (true, "mica" | "sakura") => Kind::Mica,
            (true, "acrylic") => Kind::Acrylic,
            _ => Kind::Solid,
        };
        if self.last == Some((kind, light)) { return; }
        self.last = Some((kind, light));
        let Some(raw) = crate::model::hwnd_of(window).filter(|v| *v != 0) else {
            self.active = false;
            self.status = "无法确认窗口，正在使用实色背景。";
            return;
        };
        let hwnd = HWND(raw as *mut _);
        let mut touched = self.active;
        self.status = if kind == Kind::Solid {
            "正在使用实色背景。"
        } else if !self.frame_ready || !can_composite(hwnd) {
            "窗口合成不可用或已启用高对比度，已回退实色。"
        } else {
            let backdrop = if kind == Kind::Mica { DWMSBT_MAINWINDOW } else { DWMSBT_TRANSIENTWINDOW };
            touched = true;
            // GPUI 0.3 only offers Mica and MicaAlt without the legacy accent
            // policy. Select the alpha-capable render pass once, then choose
            // the final DWM material before the next paint.
            if !self.active {
                window.set_background_appearance(WindowBackgroundAppearance::MicaBackdrop);
            }
            if set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, i32::from(!light))
                && set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop.0)
                && set(hwnd, DWMWA_BORDER_COLOR, -2) // DWMWA_COLOR_NONE
                && !super::configure_panel_corners(hwnd) {
                self.active = true;
                self.status = if kind == Kind::Mica {
                    "系统已接受云母请求，实际效果取决于 Windows 透明效果和节电设置。"
                } else {
                    "系统已接受毛玻璃请求，实际效果取决于 Windows 透明效果和节电设置。"
                };
                return;
            }
            "系统不支持此材质或拒绝设置，已回退实色。"
        };
        if touched {
            let _ = set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE.0);
            window.set_background_appearance(WindowBackgroundAppearance::Opaque);
            super::configure_panel_corners(hwnd);
        }
        self.active = false;
    }
}

fn set(hwnd: HWND, key: DWMWINDOWATTRIBUTE, value: i32) -> bool {
    unsafe {
        DwmSetWindowAttribute(hwnd, key, (&value as *const i32).cast(), size_of::<i32>() as u32).is_ok()
    }
}

fn can_composite(hwnd: HWND) -> bool {
    // The HWND swap chain ignores alpha. In the locked Windows backend
    // NOREDIRECTIONBITMAP is set only for the premultiplied DComp chain.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if style & WS_EX_NOREDIRECTIONBITMAP.0 == 0 || style & WS_EX_LAYERED.0 != 0
            || !DwmIsCompositionEnabled().is_ok_and(|v| v.as_bool()) { return false; }
        let mut contrast = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()), Default::default()).is_ok()
            && !contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}
