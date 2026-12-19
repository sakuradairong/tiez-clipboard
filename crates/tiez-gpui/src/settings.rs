//! Settings center: a standalone, movable normal window listing the
//! settings the GPUI host owns (appearance + capture/general behavior) and
//! persisting every change through the ops worker (`OpRequest::SaveSetting`),
//! i.e. through `tiez-core` validation and the settings repository.
//!
//! Mirrors the old frontend's settings groups (外观 / 通用) from
//! `src/features/settings/components/groups/`. Groups not owned by stage 3B
//! (tray/autostart/cloud sync/file transfer/AI/data import) are intentionally
//! absent here; see `docs/stage3b-gpui-aux-report.md`.
//!
//! Lifecycle: opened once, then shown/hidden (never closed) — `on_should_close`
//! intercepts the titlebar X and Esc dispatches the panel's `DismissPanel`
//! action, which is bound globally. The window applies the shared global
//! theme automatically (gpui-component refreshes all windows).

use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui::{
    AnyElement, Context, Entity, Focusable, SharedString, Window, div, px, relative, prelude::*,
};
use gpui_component::{ActiveTheme, Sizable as _, h_flex, input::Input, input::InputState, v_flex};

use crate::model::DismissPanel;
use crate::ops::{OpReply, OpRequest};
use crate::theme;
use crate::ui;
use crate::win32;

/// One saved appearance preset (`app.appearance_presets`): raw JSON kept for
/// lossless re-save, plus the profile used for applying.
struct Preset {
    id: String,
    name: String,
    raw: serde_json::Value,
    profile: serde_json::Value,
}

/// Mirror of the old frontend's `parseAppearancePresets`: dedupe by id,
/// 20 max, name trimmed to 60 chars, invalid entries dropped.
fn parse_presets(raw: &str) -> Vec<Preset> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut out: Vec<Preset> = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else { continue };
        let Some(id) = object.get("id").and_then(|v| v.as_str()) else { continue };
        let id_ok = !id.is_empty()
            && id.len() <= 80
            && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let name = object
            .get("name")
            .and_then(|v| v.as_str())
            .map(|n| n.trim().to_string())
            .unwrap_or_default();
        let profile = object.get("profile").cloned().unwrap_or(serde_json::Value::Null);
        if !id_ok
            || name.is_empty()
            || out.iter().any(|p| p.id == id)
            || profile.as_object().is_none()
        {
            continue;
        }
        out.push(Preset {
            id: id.to_string(),
            name: name.chars().take(60).collect(),
            raw: item.clone(),
            profile,
        });
        if out.len() == 20 {
            break;
        }
    }
    out
}

/// Mirror of `normalizeProfile` + `appearanceProfileToSettings`: normalize a
/// preset profile into the nine persisted appearance settings.
fn profile_to_settings(profile: &serde_json::Value) -> HashMap<String, String> {
    let object = profile.as_object();
    let get = |key: &str| object.and_then(|o| o.get(key));
    let number = |key: &str, default: i32, min: i32, max: i32| -> i32 {
        get(key)
            .and_then(|v| v.as_f64())
            .map(|v| (v.clamp(min as f64, max as f64).round() as i32).clamp(min, max))
            .unwrap_or(default)
    };
    let theme_raw = get("theme").and_then(|v| v.as_str()).unwrap_or("");
    let theme_ok = !theme_raw.is_empty()
        && theme_raw.len() <= 128
        && theme_raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && (!theme_raw.starts_with("store-") || theme_raw.len() > 6);
    let theme = if theme_ok && (theme::is_store_theme(theme_raw) || theme::find(theme_raw).is_some())
    {
        theme_raw.to_string()
    } else {
        theme::DEFAULT_THEME.to_string()
    };
    let color_mode = match get("colorMode").and_then(|v| v.as_str()) {
        Some("light") => "light".to_string(),
        Some("dark") => "dark".to_string(),
        _ => "system".to_string(),
    };
    let background = get("customBackground")
        .and_then(|v| v.as_str())
        .filter(|v| v.len() <= 4096 && !v.chars().any(|c| c <= '\u{1f}'))
        .unwrap_or_default()
        .to_string();
    let customization = get("customization")
        .map(theme::Customization::from_value)
        .unwrap_or_default();
    HashMap::from([
        ("app.theme".to_string(), theme),
        ("app.color_mode".to_string(), color_mode),
        ("app.compact_mode".to_string(), get("compactMode").and_then(|v| v.as_bool()).unwrap_or(false).to_string()),
        ("app.clipboard_item_font_size".to_string(), number("clipboardItemFontSize", 13, 11, 18).to_string()),
        ("app.clipboard_tag_font_size".to_string(), number("clipboardTagFontSize", 10, 8, 14).to_string()),
        ("app.surface_opacity".to_string(), number("surfaceOpacity", 50, 0, 100).to_string()),
        ("app.custom_background".to_string(), background),
        ("app.custom_background_opacity".to_string(), number("customBackgroundOpacity", 45, 0, 100).to_string()),
        ("app.theme_customization".to_string(), customization.to_json()),
    ])
}

/// Mirror of `appearanceProfileFromSettings`: the current appearance as a
/// preset profile (defaults match `normalizeProfile`).
fn current_profile_value(model: &SettingsModel) -> serde_json::Value {
    let item_font = model.val_i32("app.clipboard_item_font_size", 13).clamp(11, 18);
    let tag_font = model.val_i32("app.clipboard_tag_font_size", 10).clamp(8, 14);
    let surface = model.val_i32("app.surface_opacity", 50).clamp(0, 100);
    let bg_opacity = model.val_i32("app.custom_background_opacity", 45).clamp(0, 100);
    let background = model
        .val("app.custom_background")
        .chars()
        .filter(|c| *c > '\u{1f}')
        .take(4096)
        .collect::<String>();
    serde_json::json!({
        "theme": model.val("app.theme"),
        "colorMode": model.color_mode(),
        "compactMode": model.val_bool("app.compact_mode"),
        "clipboardItemFontSize": item_font,
        "clipboardTagFontSize": tag_font,
        "surfaceOpacity": surface,
        "customBackground": background,
        "customBackgroundOpacity": bg_opacity,
        "customization": {
            "accentColor": model.customization().accent_hex.map(|hex| format!("#{hex:06x}")),
            "cornerRadius": model.customization().corner_radius,
        }
    })
}

/// `#rrggbb` or `rrggbb` → hex value (old custom-hex input contract).
fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

/// Settings the GPUI host exposes. Tuples: (setting key, human label).
const TOGGLES_GENERAL: [(&str, &str); 7] = [
    ("app.persistent", "持久化存储（关闭仅保留会话）"),
    ("app.deduplicate", "剪贴板去重"),
    ("app.delete_after_paste", "粘贴后删除条目"),
    ("app.move_to_top_after_paste", "粘贴后移动到顶部"),
    ("app.capture_files", "捕获文件"),
    ("app.capture_rich_text", "捕获富文本"),
    ("app.silent_start", "静默启动"),
];

/// Appearance steppers: (key, label, min, max, step).
const STEPPERS: [(&str, &str, i32, i32, i32); 3] = [
    ("app.clipboard_item_font_size", "条目字号", 11, 18, 1),
    ("app.clipboard_tag_font_size", "标签字号", 8, 14, 1),
    ("app.surface_opacity", "表面不透明度", 0, 100, 10),
];

pub struct SettingsConfig {
    pub ops_tx: std::sync::mpsc::Sender<OpRequest>,
    pub data_dir: String,
    pub hotkey_label: String,
    pub desktop_ui: smol::channel::Sender<crate::UiMsg>,
    pub writes_enabled: Arc<AtomicBool>,
}

pub struct SettingsModel {
    desktop_ui: smol::channel::Sender<crate::UiMsg>,
    writes_enabled: Arc<AtomicBool>,
    ops_tx: std::sync::mpsc::Sender<OpRequest>,
    data_dir: String,
    hotkey_label: String,
    /// Mirror of the persisted settings (reconciled by `OpReply::Settings`).
    vals: HashMap<String, String>,
    focus_handle: gpui::FocusHandle,
    hwnd: usize,
    /// Hex input for the accent color (`app.theme_customization`).
    accent_input: Entity<InputState>,
    /// Name input for saving the current look as an appearance preset.
    preset_input: Entity<InputState>,
    /// Transient feedback line (save/apply results, validation problems).
    pub hint: Option<String>,
}

impl SettingsModel {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        config: SettingsConfig,
    ) -> Self {
        let hwnd = crate::model::hwnd_of(window).unwrap_or(0);
        if hwnd != 0 { win32::install_passive_caption(win32::HWND(hwnd as *mut _)); }
        let accent_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("强调色 #4f7dff / accent hex…")
        });
        let preset_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("预设名称 / preset name…"));
        let this = Self {
            desktop_ui: config.desktop_ui,
            writes_enabled: config.writes_enabled,
            ops_tx: config.ops_tx,
            data_dir: config.data_dir,
            hotkey_label: config.hotkey_label,
            vals: HashMap::new(),
            focus_handle: cx.focus_handle(),
            hwnd: hwnd as usize,
            accent_input,
            preset_input,
            hint: None,
        };
        this.focus_handle.focus(window, cx);
        let _ = this.ops_tx.send(OpRequest::GetSettings);
        this
    }

    /// Current raw value of a settings key ("" when absent).
    pub fn val(&self, key: &str) -> String {
        self.vals.get(key).cloned().unwrap_or_default()
    }

    fn val_bool(&self, key: &str) -> bool {
        self.val(key) == "true"
    }

    fn val_i32(&self, key: &str, fallback: i32) -> i32 {
        self.val(key).parse::<i32>().unwrap_or(fallback)
    }

    pub fn theme_id(&self) -> String {
        theme::normalize(&self.val("app.theme")).to_string()
    }

    pub fn color_mode(&self) -> String {
        match self.val("app.color_mode").as_str() {
            "light" | "dark" | "system" => self.val("app.color_mode"),
            _ => "system".into(),
        }
    }

    /// Persist one value. Optimistic: `vals` updates now, the core confirms
    /// via `SettingsChanged` → panel `GetSettings` → forwarded snapshot.
    pub fn set_key(&mut self, key: &str, value: String, cx: &mut Context<Self>) {
        if !self.writes_enabled.load(Ordering::SeqCst) { return; }
        if self.vals.get(key).is_some_and(|v| v == &value) {
            return;
        }
        self.vals.insert(key.to_string(), value.clone());
        let _ = self.ops_tx.send(OpRequest::SaveSetting {
            key: key.to_string(),
            value,
        });
        cx.notify();
    }

    /// Toggle a boolean setting.
    pub fn toggle_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let next = if self.val_bool(key) { "false" } else { "true" };
        self.set_key(key, next.into(), cx);
    }

    /// Batch appearance save (validated by the core, one observer pass).
    fn save_appearance(
        &mut self,
        settings: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let _ = self.ops_tx.send(OpRequest::SaveAppearance { settings });
        cx.notify();
    }

    /// Current customization parsed from the mirror.
    fn customization(&self) -> theme::Customization {
        theme::Customization::parse(self.val("app.theme_customization").as_str())
    }

    /// Merge one field into `app.theme_customization` and persist.
    fn save_customization(&mut self, next: theme::Customization, cx: &mut Context<Self>) {
        self.set_key("app.theme_customization", next.to_json(), cx);
    }

    // ------------------------------------------------------------------
    // Custom background / customization / presets (stage 3B round 2)
    // ------------------------------------------------------------------

    /// Apply the hex typed into the accent input (`#rrggbb` or `rrggbb`).
    pub fn apply_accent_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.accent_input.read(cx).value().trim().to_string();
        let hex = parse_hex_color(&text);
        match hex {
            Some(hex) => {
                let mut cust = self.customization();
                cust.accent_hex = Some(hex);
                self.save_customization(cust, cx);
                self.accent_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
                self.hint = Some("强调色已保存".into());
            }
            None => self.hint = Some("强调色格式无效，应为 #rrggbb".into()),
        }
        cx.notify();
    }

    /// Remove the accent override (keeps the radius).
    pub fn clear_accent(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        let mut cust = self.customization();
        cust.accent_hex = None;
        self.save_customization(cust, cx);
        self.hint = Some("强调色已恢复主题默认".into());
        cx.notify();
    }

    /// Corner-radius stepper (0..=24, step 2).
    pub fn step_radius(&mut self, delta: i32, cx: &mut Context<Self>) {
        let mut cust = self.customization();
        let current = cust.corner_radius.unwrap_or(10.0) as i32;
        let next = (current + delta).clamp(0, 24);
        cust.corner_radius = Some(next as f32);
        self.save_customization(cust, cx);
    }

    /// Remove the whole customization override.
    pub fn clear_customization(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        self.save_customization(theme::Customization::default(), cx);
        self.hint = Some("自定义强调色与圆角已清除".into());
        cx.notify();
    }

    /// Clear the custom background path (the image file is never deleted).
    pub fn clear_background(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_key("app.custom_background", String::new(), cx);
        self.hint = Some("自定义背景已停用".into());
        cx.notify();
    }

    /// Custom background opacity stepper (0..=100).
    pub fn step_background_opacity(&mut self, delta: i32, cx: &mut Context<Self>) {
        let current = self.val_i32("app.custom_background_opacity", 45);
        let next = (current + delta).clamp(0, 100);
        self.set_key("app.custom_background_opacity", next.to_string(), cx);
    }

    /// Apply a saved appearance preset: persists its normalized profile keys
    /// (theme/color/fonts/opacity/background/customization) in one batch.
    pub fn apply_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(preset) = self.presets().into_iter().find(|p| p.id == id) else {
            return;
        };
        let settings = profile_to_settings(&preset.profile);
        self.save_appearance(settings, cx);
        self.hint = Some(format!("已应用预设「{}」", preset.name));
        cx.notify();
    }

    /// Delete a preset from the saved list.
    pub fn delete_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let rest: Vec<serde_json::Value> = self
            .presets()
            .into_iter()
            .filter(|p| p.id != id)
            .map(|p| p.raw)
            .collect();
        let mut settings = HashMap::new();
        settings.insert(
            "app.appearance_presets".to_string(),
            serde_json::Value::Array(rest).to_string(),
        );
        self.save_appearance(settings, cx);
        self.hint = Some("预设已删除".into());
        cx.notify();
    }

    /// Save the current appearance as a preset (name from the input;
    /// same name replaces the existing preset, 20 max).
    pub fn save_current_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.hint = Some("请输入预设名称".into());
            cx.notify();
            return;
        }
        let name: String = name.chars().take(60).collect();
        let mut presets = self.presets();
        let existing = presets.iter().find(|p| p.name == name).map(|p| p.id.clone());
        let id = match existing {
            Some(id) => id,
            None => {
                if presets.len() >= 20 {
                    self.hint = Some("最多保存 20 个预设".into());
                    cx.notify();
                    return;
                }
                let millis = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                format!("p-{millis}")
            }
        };
        let profile = current_profile_value(self);
        presets.retain(|p| p.id != id);
        presets.push(Preset {
            id: id.clone(),
            name: name.clone(),
            raw: serde_json::json!({ "id": id, "name": name, "profile": profile }),
            profile,
        });
        // Old parity: saving a preset also persists the profile keys so the
        // stored preset always matches what was applied.
        let mut settings = profile_to_settings(&presets.last().unwrap().profile);
        settings.insert(
            "app.appearance_presets".to_string(),
            serde_json::Value::Array(presets.iter().map(|p| p.raw.clone()).collect()).to_string(),
        );
        self.save_appearance(settings, cx);
        self.preset_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.hint = Some(format!("预设「{name}」已保存"));
        cx.notify();
    }

    /// Parsed `app.appearance_presets` (deduped by id, 20 max).
    fn presets(&self) -> Vec<Preset> {
        parse_presets(self.val("app.appearance_presets").as_str())
    }

    /// Stepper adjust with core-side range enforcement mirrored locally.
    pub fn step_key(&mut self, key: &str, delta: i32, cx: &mut Context<Self>) {
        let Some((_, _, min, max, _)) = STEPPERS.iter().find(|(k, ..)| *k == key) else {
            return;
        };
        let current = self.val_i32(key, key.strip_suffix("_size").map(|_| 13).unwrap_or(50));
        let next = (current + delta).clamp(*min, *max);
        self.set_key(key, next.to_string(), cx);
    }

    // ------------------------------------------------------------------
    // Messages from the main panel (single bridge loop)
    // ------------------------------------------------------------------

    pub fn on_op_reply(&mut self, reply: &OpReply, cx: &mut Context<Self>) {
        match reply {
            OpReply::Settings(map) => {
                self.vals = map.clone();
                cx.notify();
            }
            OpReply::SettingSaved { key, value, error } => {
                if let Some(e) = error {
                    log::warn!("save setting {key} failed: {e}");
                    // Optimistic write stays visible but flagged; the next
                    // Settings snapshot restores the persisted truth.
                    self.hint = Some(format!("保存设置失败（保留原值待刷新）: {e}"));
                } else {
                    self.vals.insert(key.clone(), value.clone());
                }
                cx.notify();
            }
            OpReply::AppearanceSaved { error } => {
                if let Some(e) = error {
                    self.hint = Some(format!("保存失败: {e}"));
                }
                // Success reconciles via SettingsChanged → Settings snapshot.
                cx.notify();
            }
            _ => {}
        }
    }

    /// Esc in the settings window: hide (the panel keeps its own Esc habit).
    pub fn on_dismiss_panel(&mut self, _: &DismissPanel, _w: &mut Window, cx: &mut Context<Self>) {
        self.hide(cx);
    }

    pub fn hide(&mut self, _cx: &mut Context<Self>) {
        if self.hwnd != 0 {
            win32::hide_panel_window(win32::HWND(self.hwnd as *mut _));
        }
    }

    /// Show + focus (X button and Esc only hide, so the entity stays valid).
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let _ = self.ops_tx.send(OpRequest::GetSettings);
        if self.hwnd != 0 {
            let (left, _, right, _) = win32::window_monitor_work_area(win32::HWND(self.hwnd as *mut _));
            let (w, h) = (680i32, 560i32);
            let x = left + ((right - left - w) / 2).max(0);
            let y = 120;
            win32::show_panel_at(win32::HWND(self.hwnd as *mut _), x, y, w, h, false);
        }
        window.activate_window();
        self.focus_handle.focus(window, cx);
        cx.notify();
    }
}

impl Focusable for SettingsModel {
    fn focus_handle(&self, _cx: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsModel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_id = self.theme_id();
        let compact = self.val_bool("app.compact_mode");
        let surface_supported = theme::supports_surface_opacity(&theme_id);

        let mut root = v_flex()
            .id("settings-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_dismiss_panel))
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .overflow_y_scroll()
            .px_4()
            .py_3()
            .gap_2();

        root = root
            .child(section_title("外观"))
            .child(self.render_theme_picker(cx))
            .child(self.render_color_mode_picker(cx))
            .child(self.render_toggle_row("app.compact_mode", "紧凑预览（悬停条目显示浮窗）", compact, cx));

        // Steppers; surface opacity only applies to material-capable themes.
        for (key, label, _min, _max, step) in STEPPERS {
            if key == "app.surface_opacity" && !surface_supported {
                continue;
            }
            root = root.child(self.render_stepper(key, label, step, cx));
        }
        if !surface_supported {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child("当前主题不使用表面不透明度（云母/毛玻璃/樱花支持；GPUI 暂以不透明呈现，等待原生材质接入）"),
            );
        }

        if theme::is_store_theme(&theme_id) {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "商店主题 {theme_id}：样式缓存在旧版网页界面（localStorage），GPUI 无法读取，按默认配色回退渲染；主题选择与持久化保持不变"
                    ))),
            );
        }

        let background_supported = theme::supports_custom_background(&theme_id);
        if background_supported {
            root = root
                .child(section_title("自定义背景"))
                .child(self.render_background_row(cx))
                .child(self.render_counter_row(
                    "bg-opacity",
                    "背景不透明度",
                    self.val_i32("app.custom_background_opacity", 45),
                    "%",
                    cx.listener(|this, _ev, _w, cx| this.step_background_opacity(-10, cx)),
                    cx.listener(|this, _ev, _w, cx| this.step_background_opacity(10, cx)),
                    cx,
                ));
        }

        root = root
            .child(section_title("自定义强调色与圆角"))
            .child(self.render_accent_row(cx))
            .child(self.render_counter_row(
                "radius",
                    "自定义圆角",
                    self.customization().corner_radius.unwrap_or(10.0) as i32,
                    "px",
                    cx.listener(|this, _ev, _w, cx| this.step_radius(-2, cx)),
                cx.listener(|this, _ev, _w, cx| this.step_radius(2, cx)),
                cx,
            ));

        root = root
            .child(section_title("外观预设"))
            .child(self.render_presets(cx));

        root = root.child(section_title("通用"));
        for (key, label) in TOGGLES_GENERAL {
            let on = self.val_bool(key);
            root = root.child(self.render_toggle_row(key, label, on, cx));
        }

        if let Some(hint) = self.hint.clone() {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().accent)
                    .child(SharedString::from(hint)),
            );
        }
        root = root
            .child(section_title("桌面与退出"))
            .child(div().id("settings-desktop").cursor_pointer().p_2()
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, _, cx| {
                    if !m.writes_enabled.load(Ordering::SeqCst) { return; }
                    m.hide(cx);
                    let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenDesktopSettings));
                })).child("托盘、开机启动、通知与更新…"))
            .child(div().id("settings-quit").cursor_pointer().p_2()
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, _, _| {
                    if !m.writes_enabled.load(Ordering::SeqCst) { return; }
                    let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::Quit));
                })).child("退出 贴汁"))
            .child(section_title("说明"))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "数据目录: {}\n主面板热键: {}\n桌面功能见上方入口；云同步、文件传输、表情与识别从主面板进入\n设置立即生效并持久化到 SQLite（settings 表）",
                        self.data_dir, self.hotkey_label
                    ))),
            );

        root
    }
}

impl SettingsModel {
    fn render_theme_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let accent = cx.theme().accent;
        let current = self.theme_id();
        let mut row = h_flex().flex_wrap().gap_1();
        for meta in theme::THEMES.iter() {
            let active = meta.id == current;
            let id = meta.id;
            row = row.child(
                div()
                    .id(SharedString::from(format!("theme-{}", meta.id)))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .when(active, |d| {
                        d.text_color(accent)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .border_1()
                            .border_color(accent.opacity(0.6))
                            .bg(accent.opacity(0.12))
                    })
                    .when(!active, |d| {
                        d.text_color(cx.theme().muted_foreground)
                            .border_1()
                            .border_color(cx.theme().border)
                    })
                    .hover(|s| s.bg(accent.opacity(0.12)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _ev, _w, cx| {
                        this.set_key("app.theme", id.to_string(), cx);
                    }))
                    .child(SharedString::from(meta.label)),
            );
        }
        row
    }

    fn render_color_mode_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let accent = cx.theme().accent;
        let current = self.color_mode();
        let mut row = h_flex().gap_1();
        for (mode, label) in [("system", "跟随系统"), ("light", "浅色"), ("dark", "深色")] {
            let active = current == mode;
            row = row.child(
                div()
                    .id(SharedString::from(format!("mode-{mode}")))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .when(active, |d| {
                        d.text_color(accent)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .border_1()
                            .border_color(accent.opacity(0.6))
                            .bg(accent.opacity(0.12))
                    })
                    .when(!active, |d| {
                        d.text_color(cx.theme().muted_foreground)
                            .border_1()
                            .border_color(cx.theme().border)
                    })
                    .hover(|s| s.bg(accent.opacity(0.12)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _ev, _w, cx| {
                        this.set_key("app.color_mode", mode.to_string(), cx);
                    }))
                    .child(label),
            );
        }
        row
    }

    fn render_toggle_row(
        &self,
        key: &'static str,
        label: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = cx.theme().accent;
        let border = cx.theme().border;
        h_flex()
            .id(SharedString::from(format!("toggle-{key}")))
            .cursor_pointer()
            .justify_between()
            .py_1()
            .px_1()
            .rounded(px(6.))
            .hover(|s| s.bg(cx.theme().secondary.opacity(0.4)))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _ev, _w, cx| {
                this.toggle_key(key, cx);
            }))
            .child(div().text_size(px(12.)).child(SharedString::from(label.to_string())))
            .child(
                // Simple TieZ-like switch: track + knob.
                div()
                    .w(px(34.))
                    .h(px(18.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(if on { accent.opacity(0.6) } else { border })
                    .bg(if on { accent.opacity(0.25) } else { cx.theme().secondary.opacity(0.5) })
                    .relative()
                    .child(
                        div()
                            .absolute()
                            .top(px(1.))
                            .left(if on { px(15.) } else { px(1.) })
                            .size(px(14.))
                            .rounded_full()
                            .bg(if on { accent } else { cx.theme().muted_foreground }),
                    ),
            )
            .into_any_element()
    }

    fn render_stepper(
        &self,
        key: &'static str,
        label: &str,
        step: i32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = cx.theme().border;
        let fallback = if key == "app.surface_opacity" { 50 } else { 13 };
        let value = self.val_i32(key, fallback);
        let suffix = if key == "app.surface_opacity" { "%" } else { "" };
        h_flex()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(div().text_size(px(12.)).child(SharedString::from(label.to_string()))),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        stepper_btn(format!("step-down-{key}"), "−", border, cx.listener(
                            move |this, _ev, _w, cx| this.step_key(key, -step, cx),
                        )),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_size(px(12.))
                            .child(SharedString::from(format!("{value}{suffix}"))),
                    )
                    .child(
                        stepper_btn(format!("step-up-{key}"), "+", border, cx.listener(
                            move |this, _ev, _w, cx| this.step_key(key, step, cx),
                        )),
                    ),
            )
            .into_any_element()
    }

    /// Generic labeled −/value/+ row for JSON-backed counters (radius,
    /// background opacity).
    fn render_counter_row(
        &self,
        id: &'static str,
        label: &str,
        value: i32,
        suffix: &str,
        on_down: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
        on_up: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = cx.theme().border;
        h_flex()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(div().text_size(px(12.)).child(SharedString::from(label.to_string())))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(stepper_btn(format!("down-{id}"), "−", border, on_down))
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_size(px(12.))
                            .child(SharedString::from(format!("{value}{suffix}"))),
                    )
                    .child(stepper_btn(format!("up-{id}"), "+", border, on_up)),
            )
            .into_any_element()
    }

    /// Custom background status + pick/replace + clear. Clearing empties
    /// the setting only — the image file itself is never touched.
    fn render_background_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let accent = cx.theme().accent;
        let path = self.val("app.custom_background");
        let file_name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let (status, has) = if path.is_empty() {
            ("未设置".to_string(), false)
        } else if std::path::Path::new(&path).is_file() {
            (format!("已设置: {file_name}"), true)
        } else {
            // Missing resource: keep the config, show the fallback notice.
            (format!("文件缺失（回退默认）: {path}"), true)
        };
        h_flex()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.))
                    .max_w(px(420.))
                    .truncate()
                    .text_color(if has { cx.theme().foreground } else { cx.theme().muted_foreground })
                    .child(SharedString::from(status)),
            )
            .child(
                h_flex()
                    .gap_1()
                    // Native file picker (gpui → IFileOpenDialog): selecting a
                    // file replaces the setting; cancel/failure keeps it.
                    .child(
                        div()
                            .id("bg-pick")
                            .cursor_pointer()
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .text_size(px(11.))
                            .text_color(accent)
                            .border_1()
                            .border_color(accent.opacity(0.5))
                            .hover(|s| s.bg(accent.opacity(0.12)))
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                                |this, _ev, _window, cx| this.pick_background(cx),
                            ))
                            .child(if has { "更换图片…" } else { "选择图片…" }),
                    )
                    .when(has, |row| {
                        row.child(
                            div()
                                .id("bg-clear")
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded(px(6.))
                                .text_size(px(11.))
                                .border_1()
                                .border_color(border)
                                .hover(|s| s.bg(border.opacity(0.15)))
                                .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                                    |this, _ev, window, cx| this.clear_background(window, cx),
                                ))
                                .child("清除"),
                        )
                    }),
            )
            .into_any_element()
    }

    /// Open the platform file picker (gpui's `prompt_for_paths`, native
    /// `IFileOpenDialog` owned by the active window) and persist the chosen
    /// path as `app.custom_background`. The file is verified to be a
    /// decodable image (renderer-supported formats) on the background
    /// executor before saving; cancel, dialog errors and invalid or
    /// non-image files all leave the previous config untouched; clearing
    /// never deletes the image file.
    pub fn pick_background(&mut self, cx: &mut Context<Self>) {
        if !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let options = gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择背景图".into()),
        };
        let rx = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            // Outer Err = channel cancelled (app shutting down); inner Err =
            // dialog failure; None = user cancelled. All keep the old value.
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let path = path.display().to_string();
            // Mirror the core's `app.custom_background` validation
            // (≤4096 chars, no control characters) plus existence.
            let structural_ok =
                path.chars().count() <= 4096 && !path.chars().any(|c| c <= '\u{1f}');
            if !structural_ok {
                let _ = this.update(cx, |this, cx| {
                    this.hint = Some("路径无效（过长或含非法字符），已保留原配置".into());
                    cx.notify();
                });
                return;
            }
            if !std::path::Path::new(&path).is_file() {
                let _ = this.update(cx, |this, cx| {
                    this.hint = Some("所选路径不是文件，已保留原配置".into());
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.hint = Some("正在校验所选图片…".into());
                cx.notify();
            });
            // Usable-image check before saving: reuse the renderer's own
            // decoder (`ui::decode_thumbnail` → `image` crate with the
            // png/jpeg/bmp/gif/webp features). Runs on the background
            // executor so a big file never blocks the UI thread; the
            // non-Send decode future would not fit the local executor.
            let decode_path = path.clone();
            let decoded = cx
                .background_executor()
                .spawn(async move { ui::decode_thumbnail(&decode_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.writes_enabled.load(Ordering::SeqCst) { return; }
                match decoded {
                    None => {
                        // Non-image / unreadable file: hint only, the
                        // existing background config stays untouched.
                        this.hint = Some(
                            "所选文件不是可用图片（支持 PNG/JPEG/BMP/GIF/WebP），已保留原背景".into(),
                        );
                    }
                    Some(_) => {
                        this.set_key("app.custom_background", path.clone(), cx);
                        let name = std::path::Path::new(&path)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.clone());
                        this.hint = Some(format!("背景图已更换: {name}（保存失败会自动回滚）"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Accent hex input + apply/clear, and the radius row sits next to it.
    fn render_accent_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let accent = cx.theme().accent;
        let current_accent = self
            .customization()
            .accent_hex
            .map(|hex| format!("#{hex:06x}"))
            .unwrap_or_else(|| "未设置".to_string());
        h_flex()
            .gap_2()
            .py_1()
            .items_center()
            .child(
                div()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().input)
                    .px_1()
                    .w(px(150.))
                    .child(Input::new(&self.accent_input).small()),
            )
            .child(
                div()
                    .id("accent-apply")
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .text_color(accent)
                    .border_1()
                    .border_color(accent.opacity(0.5))
                    .hover(|s| s.bg(accent.opacity(0.12)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                        |this, _ev, window, cx| this.apply_accent_input(window, cx),
                    ))
                    .child("应用"),
            )
            .child(
                div()
                    .id("accent-clear")
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .border_1()
                    .border_color(border)
                    .hover(|s| s.bg(border.opacity(0.15)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                        |this, _ev, window, cx| this.clear_accent(window, cx),
                    ))
                    .child("清除"),
            )
            .child(
                // Old "恢复主题默认": drop the whole customization override.
                div()
                    .id("customization-reset")
                    .cursor_pointer()
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .border_1()
                    .border_color(border)
                    .hover(|s| s.bg(border.opacity(0.15)))
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                        |this, _ev, window, cx| this.clear_customization(window, cx),
                    ))
                    .child("恢复默认"),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!("当前: {current_accent}"))),
            )
            .into_any_element()
    }

    /// Preset save row + saved preset list (apply / delete).
    fn render_presets(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let accent = cx.theme().accent;
        let presets = self.presets();
        let mut column = v_flex().gap_1().py_1();
        column = column.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(border)
                        .bg(cx.theme().input)
                        .px_1()
                        .w(px(180.))
                        .child(Input::new(&self.preset_input).small()),
                )
                .child(
                    div()
                        .id("preset-save")
                        .cursor_pointer()
                        .px_2()
                        .py_0p5()
                        .rounded(px(6.))
                        .text_size(px(11.))
                        .text_color(accent)
                        .border_1()
                        .border_color(accent.opacity(0.5))
                        .hover(|s| s.bg(accent.opacity(0.12)))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                            |this, _ev, window, cx| this.save_current_preset(window, cx),
                        ))
                        .child("保存当前"),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(format!("{}/20", presets.len()))),
                ),
        );
        if presets.is_empty() {
            column = column.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child("暂无保存的预设，可将当前配置保存为快捷预设"),
            );
        }
        for preset in &presets {
            let id = preset.id.clone();
            let id_for_delete = preset.id.clone();
            column = column.child(
                h_flex()
                    .justify_between()
                    .py_0p5()
                    .px_1()
                    .rounded(px(6.))
                    .hover(|s| s.bg(cx.theme().secondary.opacity(0.4)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .truncate()
                            .child(SharedString::from(preset.name.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                div()
                                    .id(SharedString::from(format!("preset-apply-{id}")))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .text_size(px(11.))
                                    .text_color(accent)
                                    .border_1()
                                    .border_color(accent.opacity(0.5))
                                    .hover(|s| s.bg(accent.opacity(0.12)))
                                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                                        move |this, _ev, _w, cx| this.apply_preset(&id, cx),
                                    ))
                                    .child("应用"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("preset-del-{id_for_delete}")))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .text_size(px(11.))
                                    .border_1()
                                    .border_color(border)
                                    .hover(|s| s.bg(border.opacity(0.15)))
                                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(
                                        move |this, _ev, _w, cx| this.delete_preset(&id_for_delete, cx),
                                    ))
                                    .child("删除"),
                            ),
                    ),
            );
        }
        column.into_any_element()
    }
}

fn stepper_btn(
    id: String,
    label: &'static str,
    border: gpui::Hsla,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .cursor_pointer()
        .w(px(22.))
        .h(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .text_size(px(12.))
        .border_1()
        .border_color(border)
        .hover(|s| s.bg(border.opacity(0.15)))
        .on_mouse_down(gpui::MouseButton::Left, on_click)
        .child(label)
        .into_any_element()
}

fn section_title(title: &'static str) -> AnyElement {
    div()
        .pt_2()
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(title)
        .into_any_element()
}
