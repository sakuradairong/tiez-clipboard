use gpui::WindowBackgroundAppearance;
use std::collections::HashMap;

pub const KEY: &str = "app.gpui_native_material";
pub const SYSTEM_LIGHT: &str = "runtime.system_light";

pub struct Surface {
    pub status: &'static str,
}

impl Surface {
    pub fn new(_settings: &HashMap<String, String>) -> Self {
        Self { status: "macOS 使用实色背景。" }
    }
    pub fn configure(&mut self, _settings: &HashMap<String, String>) {}
    pub fn invalidate(&mut self) {}
    pub fn tint_alpha(&self) -> f32 { 1.0 }
    pub fn appearance(&self) -> WindowBackgroundAppearance { WindowBackgroundAppearance::Opaque }
    pub fn set_frame_ready(&mut self, _ready: bool) {}
    pub fn apply(&mut self, _window: &gpui::Window, _theme: &str, _light: bool) {}
}
