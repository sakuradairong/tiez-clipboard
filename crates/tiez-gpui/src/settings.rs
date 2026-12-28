//! Settings center embedded in the main shell, listing the
//! settings the GPUI host owns (appearance + capture/general behavior) and
//! persisting every change through the ops worker (`OpRequest::SaveSetting`),
//! i.e. through `tiez-core` validation and the settings repository.
//!
//! Home mirrors the original order and explicitly explains missing features. Navigation never
//! moves or activates another HWND; writes retain the existing ops bridge.

mod forms;
mod advanced;
mod cleanup;
mod recording;
mod assistant;
mod mqtt;
pub(crate) use forms::Command;
use crate::i18n::tr;
use forms::note;
use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui::{
    AnyElement, Context, Entity, Focusable, SharedString, Window, div, px, relative, prelude::*,
};
use gpui_component::{ActiveTheme, Sizable as _, h_flex, input::Input, input::InputState, v_flex};


use crate::ops::{BackupAction, OpReply, OpRequest};
use crate::theme;
use crate::ui;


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
const TOGGLES_GENERAL: [(&str, &str); 8] = [
    ("app.persistent", "保存剪贴板历史"),
    ("app.deduplicate", "剪贴板去重"),
    ("app.delete_after_paste", "粘贴后提示确认并手动删除"),
    ("app.move_to_top_after_paste", "粘贴后移动到顶部"),
    ("app.capture_files", "捕获文件"),
    ("app.capture_rich_text", "捕获富文本"),
    ("app.rich_text_snapshot_preview", "悬停预览富文本表格与段落排版"),
    ("app.silent_start", "静默启动"),
];

/// Appearance steppers: (key, label, min, max, step).
const STEPPERS: [(&str, &str, i32, i32, i32); 3] = [
    ("app.clipboard_item_font_size", "条目字号", 11, 18, 1),
    ("app.clipboard_tag_font_size", "标签字号", 8, 14, 1),
    ("app.surface_opacity", "表面不透明度", 0, 100, 10),
];

pub struct SettingsConfig {
    pub material_status: &'static str,
    pub ops_tx: std::sync::mpsc::Sender<OpRequest>,
    pub data_dir: String,
    pub hotkey_label: String,
    pub desktop_ui: smol::channel::Sender<crate::UiMsg>,
    pub writes_enabled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq)]
enum Section { General, Clipboard, Appearance, Mqtt, Ai, DefaultApps, Data, Advanced, About }

/// Defaults are taken from database::seed_defaults. Only settings actively
/// owned by this host are reset; connection details and user assets survive.
pub const INITIAL_PREFERENCES: [(&str, &str); 11] = [
    (crate::i18n::KEY, "zh"),
    ("app.persistent", "false"), ("app.deduplicate", "true"),
    ("app.delete_after_paste", "false"), ("app.move_to_top_after_paste", "true"),
    ("app.capture_files", "false"), ("app.capture_rich_text", "false"),
    ("app.silent_start", "true"),
    ("app.edge_docking", "false"), ("app.gpui_parked_digits", "false"),
    ("app.rich_text_snapshot_preview", "true"),
];

pub fn initial_appearance() -> HashMap<String, String> {
    let mut values = profile_to_settings(&serde_json::Value::Null);
    values.insert(crate::win32::material::KEY.into(), "false".into());
    values
}

pub struct SettingsModel {
    pub(crate) material_status: &'static str,
    desktop_ui: smol::channel::Sender<crate::UiMsg>,
    writes_enabled: Arc<AtomicBool>,
    ops_tx: std::sync::mpsc::Sender<OpRequest>,
    data_dir: String,
    pub(crate) hotkey_label: String,
    form: forms::Draft,
    /// Mirror of the persisted settings (reconciled by `OpReply::Settings`).
    vals: HashMap<String, String>,
    focus_handle: gpui::FocusHandle,
    section: Option<Section>,
    /// Hex input for the accent color (`app.theme_customization`).
    accent_input: Entity<InputState>,
    /// Name input for saving the current look as an appearance preset.
    preset_input: Entity<InputState>,
    backup_input: Entity<InputState>,
    confirm_reset: bool,
    reset_pending: bool,
    backup_pending: bool,
    restore_candidate: Option<tiez_core::services::backup::BackupInfo>,
    /// Transient feedback line (save/apply results, validation problems).
    pub hint: Option<String>,
}

impl SettingsModel {
    pub(crate) fn input_is_composing(&self, window: &Window, cx: &gpui::App) -> bool {
        [&self.accent_input, &self.preset_input, &self.backup_input].into_iter()
            .chain(self.form.fields.values()).any(|input| {
            let input = input.read(cx);
            input.focus_handle(cx).is_focused(window) && input.is_composing()
        }) || self.form.areas.values().any(|area| {
            let area = area.read(cx);
            area.focus_handle(cx).is_focused(window) && area.is_composing()
        })
    }

    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        config: SettingsConfig,
    ) -> Self {

        let accent_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("强调色，例如 #7b9bd1"))
        });
        let preset_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("输入预设名称")));
        let backup_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("备份文件完整路径（.tiez-backup）")));
        let this = Self {
            material_status: config.material_status,
            desktop_ui: config.desktop_ui,
            writes_enabled: config.writes_enabled,
            ops_tx: config.ops_tx,
            data_dir: config.data_dir,
            hotkey_label: config.hotkey_label,
            vals: HashMap::new(),
            form: forms::Draft::default(),
            focus_handle: cx.focus_handle(),
            section: None,
            accent_input,
            preset_input,
            backup_input, confirm_reset: false, reset_pending: false,
            backup_pending: false, restore_candidate: None,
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

    pub(crate) fn refresh_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, hint) in [
            (&self.accent_input, "强调色，例如 #7b9bd1"),
            (&self.preset_input, "输入预设名称"),
            (&self.backup_input, "备份文件完整路径（.tiez-backup）"),
        ] {
            input.update(cx, |field, cx| field.set_placeholder(tr(hint), window, cx));
        }
        cx.notify();
    }

    fn val_bool(&self, key: &str) -> bool {
        if matches!(key, "app.emoji_panel_enabled" | "app.show_scroll_top_button" | "app.show_search_box"
            | "app.tag_manager_enabled" | "app.sound_paste_enabled" | "app.gpui_list_arrows"
            | "app.show_app_border" | "app.show_source_app_icon") {
            self.val(key) != "false"
        } else { self.val(key) == "true" }
    }

    fn val_i32(&self, key: &str, fallback: i32) -> i32 {
        self.val(key).parse::<i32>().unwrap_or(fallback)
    }

    pub fn theme_id(&self) -> String {
        let raw = self.val("app.theme");
        if theme::is_store_theme(&raw) { raw } else { theme::normalize(&raw).to_string() }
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
        if self.form.busy || self.reset_pending || !self.writes_enabled.load(Ordering::SeqCst) { return; }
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
        if self.reset_pending || !self.writes_enabled.load(Ordering::SeqCst) { return; }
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
                self.hint = Some(tr("强调色已保存").into());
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
        self.hint = Some(tr("强调色已恢复主题默认").into());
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
        self.hint = Some(tr("自定义强调色与圆角已清除").into());
        cx.notify();
    }

    /// Clear the custom background path (the image file is never deleted).
    pub fn clear_background(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        self.set_key("app.custom_background", String::new(), cx);
        self.hint = Some(tr("自定义背景已停用").into());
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
        self.hint = Some(tr("预设已删除").into());
        cx.notify();
    }

    /// Save the current appearance as a preset (name from the input;
    /// same name replaces the existing preset, 20 max).
    pub fn save_current_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.hint = Some(tr("请输入预设名称").into());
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
                    self.hint = Some(tr("最多保存 20 个预设").into());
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
            OpReply::Mqtt { generation, text, .. } if crate::mqtt::current(*generation) => {
                self.vals.insert(crate::mqtt::STATUS_KEY.into(), text.clone());
                cx.notify();
            }
            OpReply::Configured { result, settings } => {
                if let Some(values) = settings { self.vals = values.clone(); }
                if let Some((key, value)) = self.form.cleanup_save.take() {
                    if result.is_ok() {
                        self.vals.insert(key.into(), value);
                        self.form.areas.remove(key);
                        self.close_cleanup();
                    }
                }
                if self.form.mqtt_apply && result.is_ok() {
                    self.form = forms::Draft::default();
                }
                if self.form.ai_saved && result.is_ok() {
                    self.clear_profile();
                    self.form.ai_status.clear();
                }
                if let Some((id, _)) = self.form.ai_check.take() {
                    let message = match result { Ok(text) | Err(text) => text.clone() };
                    self.form.ai_status.insert(id, message);
                }
                self.form.busy = false;
                self.hint = Some(match result { Ok(message) | Err(message) => message.clone() });
                cx.notify();
            }
            OpReply::PreferencesReset { error } => {
                self.reset_pending = false;
                self.hint = Some(match error { Some(e) => format!("部分设置可能已恢复，未全部完成：{e}"), None => tr("已恢复本机常规、剪贴板与界面初始设置。历史、凭据、连接配置及外观预设均保留。").into() });
                let _ = self.ops_tx.send(OpRequest::GetSettings);
                cx.notify();
            }
            OpReply::BackupDone { action, result } => {
                self.backup_pending = false;
                match result {
                    Ok(info) => match action {
                        BackupAction::Inspect => { self.restore_candidate = Some(info.clone()); self.hint = None; }
                        BackupAction::Create => self.hint = Some(format!("备份已保存：{}（{} 条记录）", info.path, info.entry_count)),
                        BackupAction::Restore(_) => { self.restore_candidate = None; self.hint = Some(tr("已安排恢复。请从托盘正常退出，下次打开当前数据目录时会替换其中的数据并保留回滚副本。").into()); }
                    },
                    Err(e) => { self.restore_candidate = None; self.hint = Some(format!("备份操作失败：{e}")); }
                }
                cx.notify();
            }
            OpReply::Settings(map) => {
                self.vals = map.clone();
                cx.notify();
            }
            OpReply::SettingSaved { key, value, error } => {
                if let Some(e) = error {
                    let _ = self.ops_tx.send(OpRequest::GetSettings);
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

    pub fn title(&self) -> &'static str {
        match self.section { None => tr("设置"), Some(Section::Appearance) => tr("界面设置"), Some(Section::General) => tr("常规设置"), Some(Section::Clipboard) => tr("剪贴板设置"), Some(Section::About) => tr("关于与快捷键"), Some(Section::Mqtt) => tr("验证码同步（MQTT）"), Some(Section::Ai) => tr("AI 助手设置"), Some(Section::DefaultApps) => tr("默认打开程序"), Some(Section::Data) => tr("数据管理"), Some(Section::Advanced) => tr("高级设置") }
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) -> bool {
        if self.cancel_recording(cx) { return true; }
        if self.confirm_reset { self.confirm_reset = false; cx.notify(); return true; }
        if self.restore_candidate.take().is_some() { cx.notify(); return true; }
        if self.form.import.take().is_some() { cx.notify(); return true; }
        if self.form.location.take().is_some() { cx.notify(); return true; }
        if self.form.busy { return true; }
        if self.form.cleanup.is_some() {
            self.back_cleanup();
            cx.notify();
            return true;
        }
        if self.section.take().is_some() {
            self.form = forms::Draft::default();
            self.hint = None;
            cx.notify();
            true
        } else { false }
    }

}

impl Focusable for SettingsModel {
    fn focus_handle(&self, _cx: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsModel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_id = self.theme_id();
        let compact = self.val_bool("app.compact_mode");
        let surface_supported = theme::supports_surface_opacity(&theme_id);

        let mut root = v_flex()
            .id(if self.form.cleanup.is_some() { "settings-cleanup" } else { "settings-root" })
            .track_focus(&self.focus_handle)
            .w_full().flex_1().min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .overflow_y_scroll()
            .px_2()
            .py_5()
            .gap(px(10.));

        if self.section.is_none() {
            if self.confirm_reset {
                return root.child(section_title(tr("恢复初始设置？")))
                    .child(div().text_size(px(12.)).child(tr("恢复本机常规、剪贴板采集与界面偏好。不会删除历史、标签、收藏、外观预设、连接配置或任何凭据；不会修改开机启动等系统设置。")))
                    .child(nav_card("reset-cancel", tr("取消"), "", cx.listener(|m, _, _, cx| { m.confirm_reset = false; cx.notify(); }), cx))
                    .child(nav_card("reset-confirm", tr("确认恢复"), "", cx.listener(|m, _, _, cx| {
                        if m.reset_pending || !m.writes_enabled.load(Ordering::SeqCst) { return; }
                        m.confirm_reset = false;
                        m.reset_pending = m.ops_tx.send(OpRequest::ResetPreferences).is_ok();
                        m.hint = Some(if m.reset_pending { tr("正在恢复设置…").into() } else { "恢复失败：设置工作线程已停止".into() });
                        cx.notify();
                    }), cx));
            }
            for (id, title, detail, section) in [
                ("nav-general", tr("常规设置"), tr("快捷键、桌面与更新"), Section::General),
                ("nav-clipboard", tr("剪贴板设置"), "", Section::Clipboard),
                ("nav-appearance", tr("界面设置"), "", Section::Appearance),
                ("nav-mqtt", tr("验证码同步（MQTT）"), "", Section::Mqtt),
            ] {
                root = root.child(nav_card(id, title, detail, cx.listener(move |m, _, _, cx| { m.section = Some(section); cx.notify(); }), cx));
            }
            root = root.child(self.lane_card("nav-cloud", tr("云端同步  Beta"), crate::extensions::Lane::Cloud, cx))
                .child(nav_card("nav-ai", tr("AI 助手设置"), "", cx.listener(|m, _, _, cx| { m.section = Some(Section::Ai); m.hint = None; cx.notify(); }), cx))
                .child(self.lane_card("nav-transfer", tr("局域网文件传输"), crate::extensions::Lane::Transfer, cx));
            for (id, title, detail, section) in [
                ("nav-apps", tr("默认打开程序"), "", Section::DefaultApps),
                ("nav-data", tr("数据管理"), "", Section::Data),
                ("nav-advanced", tr("高级设置"), tr("应用策略、隐私规则、正则清洗与预览"), Section::Advanced),
            ] {
                root = root.child(nav_card(id, title, detail, cx.listener(move |m, _, _, cx| { m.section = Some(section); m.hint = None; cx.notify(); }), cx));
            }
            root = root.child(h_flex().justify_center().gap_3().pt_3()
                .child(footer_button("nav-feedback", "feedback", tr("问题反馈"), cx.listener(|m, _, _, _| { let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenFeedback)); }), cx))
                .child(footer_button("nav-reset", "reset", tr("恢复初始设置"), cx.listener(|m, _, _, cx| { if !m.reset_pending { m.confirm_reset = true; cx.notify(); } }), cx)))
                .child(div().pt_3().text_center().text_size(px(11.)).text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!("TieZ v{}", env!("CARGO_PKG_VERSION")))))
                .child(nav_card("nav-about", tr("关于与快捷键"), "", cx.listener(|m, _, _, cx| { m.section = Some(Section::About); cx.notify(); }), cx));
            if let Some(hint) = &self.hint { root = root.child(div().text_size(px(11.)).child(SharedString::from(hint.clone()))); }
            return root;
        }
        if self.vals.is_empty() { return root.child(note(tr("正在读取设置…"), cx)); }
        if self.form.cleanup.is_some() { return root.child(self.render_cleanup(window, cx)); }
        if self.section == Some(Section::Appearance) {
        root = root
            .child(section_title(tr("外观")))
            .child(self.render_theme_picker(cx))
            .child(note(tr("在「数据管理 → 本地 JSON 交换」可导入或导出主题配置。"), cx))
            .child(self.render_color_mode_picker(cx))
            .child(self.language_picker(cx))
            .child(self.render_toggle_row("app.show_source_app_icon", tr("在卡片显示来源应用图标"), self.val_bool("app.show_source_app_icon"), cx))
            .child(self.render_toggle_row("app.show_app_border", tr("显示面板边框"), self.val_bool("app.show_app_border"), cx))
            .child(self.render_toggle_row("app.compact_mode", tr("悬停显示内容预览"), compact, cx));

        let material = crate::win32::material::KEY;
        if surface_supported || self.val_bool(material) {
            root = root.child(self.render_toggle_row(material, tr("使用 Windows 11 原生材质"), self.val_bool(material), cx))
                .child(note(self.material_status, cx));
        }
        // The opacity setting controls tint strength above the DWM layer.
        for (key, label, _min, _max, step) in STEPPERS {
            if key == "app.surface_opacity" && !surface_supported {
                continue;
            }
            root = root.child(self.render_stepper(key, if key == "app.surface_opacity" { tr("材质遮罩强度") } else { label }, step, cx));
            if key == "app.surface_opacity" {
                root = root.child(note(tr("仅在原生材质生效时使用。数值越高，底色越实。最低仍保留文字对比度。"), cx));
            }
        }
        if !surface_supported {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("当前主题使用实色背景。")),
            );
        }

        if theme::is_store_theme(&theme_id) {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "{} {theme_id} · {}", tr("旧版主题"), tr("暂以默认配色显示，已保留原选择。")
                    ))),
            );
        }

        let background_supported = theme::supports_custom_background(&theme_id);
        if background_supported {
            root = root
                .child(section_title(tr("自定义背景")))
                .child(self.render_background_row(cx))
                .child(self.render_counter_row(
                    "bg-opacity",
                    tr("背景不透明度"),
                    self.val_i32("app.custom_background_opacity", 45),
                    "%",
                    cx.listener(|this, _ev, _w, cx| this.step_background_opacity(-10, cx)),
                    cx.listener(|this, _ev, _w, cx| this.step_background_opacity(10, cx)),
                    cx,
                ));
        }

        root = root
            .child(section_title(tr("自定义强调色与圆角")))
            .child(self.render_accent_row(cx))
            .child(self.render_counter_row(
                "radius",
                    tr("自定义圆角"),
                    self.customization().corner_radius.unwrap_or(10.0) as i32,
                    "px",
                    cx.listener(|this, _ev, _w, cx| this.step_radius(-2, cx)),
                cx.listener(|this, _ev, _w, cx| this.step_radius(2, cx)),
                cx,
            ));

        root = root
            .child(section_title(tr("外观预设")))
            .child(self.render_presets(cx));

        }
        if matches!(self.section, Some(Section::General | Section::Clipboard)) {
        root = root.child(section_title(self.title()));

        for (key, label) in TOGGLES_GENERAL {
            let general = matches!(key, "app.persistent" | "app.silent_start");
            if general != (self.section == Some(Section::General)) { continue; }
            let on = self.val_bool(key);
            root = root.child(self.render_toggle_row(key, label, on, cx));
        }

        }
        if let Some(hint) = self.hint.clone() {
            root = root.child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().accent)
                    .child(SharedString::from(hint)),
            );
        }
        if self.section == Some(Section::General) {
            root = root.child(self.panel_options(cx)).child(self.hotkeys(window, cx)).child(nav_card("settings-desktop", tr("桌面与更新"), "", cx.listener(|m, _, _, _| {
                let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenDesktopSettings));
            }), cx));
        }
        if self.section == Some(Section::Clipboard) {
            root = root.child(note(tr("在界面设置开启悬停预览后，富文本可显示原生表格、标题和列表。不会加载网页或链接图片。"), cx))
                .child(self.clipboard_options(window, cx));
        }
        if self.section == Some(Section::Mqtt) {
            root = root.child(self.mqtt_settings(window, cx));
        }
        if self.section == Some(Section::Ai) {
            root = root.child(self.ai_settings(window, cx))
                .child(self.lane_card("ai-ocr", tr("图片文字识别"), crate::extensions::Lane::Ocr, cx));
        }
        if self.section == Some(Section::DefaultApps) {
            root = root.child(section_title(tr("打开时询问使用哪个程序")))
                .child(note(tr("关闭时跟随系统默认程序。开启后由 Windows 在每次打开时让你选择。右键也可为本次打开单独选择。"), cx));
            for (_, key, label) in crate::panel_options::ASK_APPS {
                root = root.child(self.render_toggle_row(key, label, self.val_bool(key), cx));
            }
            root = root.child(note(tr("链接、文件夹使用系统默认程序。旧版自定义程序路径保留，暂不调用。文件可右键定位。临时副本的编辑不会写回历史，请用“编辑正文”保存修改。"), cx));
        }
        if self.section == Some(Section::Data) {
            root = root.child(section_title(tr("数据位置")))
                .child(div().text_size(px(11.)).child(SharedString::from(self.data_dir.replace('\\', "\\\u{200b}"))))
                .child(nav_card("search-cache-status", tr("查看本地全文索引状态"), tr("仅查看本次运行的进度和计数。短词和大量匹配会直接查询数据库。"),
                    cx.listener(|m, _, _, cx| m.submit(Command::SearchStatus, cx)), cx))
                .child(nav_card("open-data", tr("打开数据文件夹"), "", cx.listener(|m, _, _, cx| {
                    m.submit(Command::OpenFolder { exchange: false }, cx);
                }), cx))
                .child(nav_card("open-exchange", tr("打开 JSON 交换文件夹"), "", cx.listener(|m, _, _, cx| {
                    m.submit(Command::OpenFolder { exchange: true }, cx);
                }), cx))
                .child(self.choose_location(window, cx))
                .child(section_title(tr("备份与恢复")))
                .child(div().text_size(px(12.)).child(tr("填写完整备份文件路径。创建备份使用新文件名；恢复会在下次启动替换当前数据，先保留自己的备份。备份可能包含私人记录，请妥善保存。")))
                .child(div().block_mouse_except_scroll().capture_any_mouse_down(cx.listener(|_, e: &gpui::MouseDownEvent, window, _| {
                    #[cfg(windows)]
                    if e.button == gpui::MouseButton::Left {
                        if let Some(hwnd) = crate::model::hwnd_of(window) { crate::win32::activate_panel(crate::win32::HWND(hwnd as *mut _)); }
                    }
                })).child(Input::new(&self.backup_input).small()));
            if self.backup_pending {
                root = root.child(div().text_size(px(12.)).child(tr("正在处理备份，请稍候…")));
            } else if let Some(info) = self.restore_candidate.clone() {
                root = root.child(div().text_size(px(12.)).child(SharedString::from(format!("{} · {}\n{} {} · {} {} · {} {}\n{}", tr("待恢复"), info.path, info.entry_count, tr("条记录"), info.file_count, tr("个文件"), info.total_bytes, tr("字节"), tr("此操作将在下次启动替换当前数据。")))))
                    .child(nav_card("restore-cancel", tr("取消恢复"), "", cx.listener(|m, _, _, cx| { m.restore_candidate = None; cx.notify(); }), cx))
                    .child(nav_card("restore-confirm", tr("确认安排恢复"), "", cx.listener(|m, _, _, cx| {
                        if let Some(info) = m.restore_candidate.take() { m.post_backup(info.path.clone(), BackupAction::Restore(info), cx); }
                    }), cx));
            } else {
                root = root.child(nav_card("backup-create", tr("创建备份"), "", cx.listener(|m, _, _, cx| {
                    let path = m.backup_input.read(cx).value().trim().to_string(); m.post_backup(path, BackupAction::Create, cx);
                }), cx))
                .child(nav_card("backup-inspect", tr("读取备份信息并准备恢复"), "", cx.listener(|m, _, _, cx| {
                    let path = m.backup_input.read(cx).value().trim().to_string(); m.post_backup(path, BackupAction::Inspect, cx);
                }), cx));
            }
            root = root.child(self.exchange(window, cx));
        }
        if self.section == Some(Section::Advanced) {
            root = root.child(section_title(tr("高级设置")))
                .child(self.render_toggle_row("app.privacy_protection", tr("采集时保护敏感内容，超出检查范围的文本仅保留在本次会话"), self.val_bool("app.privacy_protection"), cx))
                .child(self.advanced(window, cx))
                .child(self.render_toggle_row("app.emoji_panel_enabled", tr("启用表情与收藏"), self.val_bool("app.emoji_panel_enabled"), cx))
                .when(self.val_bool("app.emoji_panel_enabled"), |root| root.child(self.lane_card("advanced-emoji", tr("表情与收藏"), crate::extensions::Lane::Emoji, cx)))
                .child(nav_card("advanced-desktop", tr("桌面与更新"), "", cx.listener(|m, _, _, _| { let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenDesktopSettings)); }), cx))
                .child(nav_card("advanced-about", tr("关于与快捷键"), "", cx.listener(|m, _, _, cx| { m.section = Some(Section::About); cx.notify(); }), cx));
        }
        if self.section == Some(Section::About) {
            root = root.child(section_title(tr("关于 TieZ")))
                .child(self.update_settings(window, cx))
                .child(div().text_size(px(13.)).child(SharedString::from(format!("TieZ GPUI v{}", env!("CARGO_PKG_VERSION")))))
                .child(div().text_size(px(12.)).line_height(relative(1.7)).child(SharedString::from(format!(
                    "{}  {}\n↑ ↓ {} · Enter {}\nShift+Enter {}\nAlt+P {} · Alt+G {}\nAlt+D {} · Alt+X {}\nAlt+↑ ↓ {}\nAlt+S {} · Esc {}\nCtrl+Shift+Del {}", tr("呼出面板"), self.hotkey_label, tr("选择"), tr("粘贴"), tr("纯文本粘贴"), tr("置顶"), tr("标签"), tr("使用默认程序打开"), tr("删除"), tr("调整置顶顺序"), tr("设置"), tr("返回"), tr("清空历史")))))
                .child(section_title(tr("数据位置")))
                .child(div().w_full().text_size(px(11.)).overflow_hidden().child(SharedString::from(self.data_dir.replace('\\', "\\\u{200b}"))))
                .child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground).child(tr("设置自动保存。关闭面板后，TieZ 会继续在托盘运行。")));
        }

        root
    }
}

impl SettingsModel {
    fn language_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = match self.vals.get(crate::i18n::KEY).map(String::as_str) {
            Some("tw") => "tw",
            Some("en") => "en",
            _ => "zh",
        };
        let mut choices = h_flex().w_full().flex_wrap().gap_1();
        for (code, label) in [("zh", "简体中文"), ("tw", "繁體中文"), ("en", "English")] {
            let selected = current == code;
            let color = if selected { cx.theme().accent } else { cx.theme().secondary_foreground };
            choices = choices.child(ui::keyboard_button(div().id(code).px_2().py_1().rounded_md()
                .text_size(px(12.)).text_color(color).bg(cx.theme().secondary)
                .border_1().border_color(color.opacity(if selected { 0.8 } else { 0.0 })).cursor_pointer(),
                cx.theme().accent, cx.listener(move |m, _, _, cx| {
                    m.set_key(crate::i18n::KEY, code.into(), cx);
                })).child(label));
        }
        v_flex().w_full().flex_none().gap_1()
            .child(section_title(tr("显示语言"))).child(choices)
            .child(note(tr("更改主要界面和托盘菜单的语言。错误提示及部分运行状态仍为简体中文。"), cx))
            .into_any_element()
    }

    fn lane_card(&self, id: &'static str, title: &'static str, lane: crate::extensions::Lane, cx: &Context<Self>) -> AnyElement {
        nav_card(id, title, "", cx.listener(move |m, _, _, _| { let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenExtension(lane))); }), cx)
    }

    fn post_backup(&mut self, path: String, action: BackupAction, cx: &mut Context<Self>) {
        if self.backup_pending || self.form.busy || !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let file = std::path::Path::new(&path);
        if !file.is_absolute() || file.extension().is_none_or(|ext| ext != "tiez-backup") {
            self.hint = Some("请填写以 .tiez-backup 结尾的完整绝对路径".into()); cx.notify(); return;
        }
        self.hint = None;
        self.backup_pending = self.ops_tx.send(OpRequest::Backup { path, action }).is_ok();
        if !self.backup_pending { self.hint = Some("备份失败：设置工作线程已停止".into()); }
        cx.notify();
    }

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
                    .block_mouse_except_scroll().cursor_pointer()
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
                    .child(SharedString::from(tr(meta.label))),
            );
        }
        row
    }

    fn render_color_mode_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let accent = cx.theme().accent;
        let current = self.color_mode();
        let mut row = h_flex().gap_1();
        for (mode, label) in [("system", tr("跟随系统")), ("light", tr("浅色")), ("dark", tr("深色"))] {
            let active = current == mode;
            row = row.child(
                div()
                    .id(SharedString::from(format!("mode-{mode}")))
                    .block_mouse_except_scroll().cursor_pointer()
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
            .block_mouse_except_scroll().cursor_pointer()
            .w_full().items_center().gap_2()
            .justify_between()
            .py_1()
            .px_1()
            .rounded(px(6.))
            .hover(|s| s.bg(cx.theme().secondary.opacity(0.4)))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _ev, _w, cx| {
                this.toggle_key(key, cx);
            }))
            .child(div().flex_1().min_w_0().text_size(px(12.)).child(SharedString::from(tr(label).to_string())))
            .child(
                // Simple TieZ-like switch: track + knob.
                div()
                    .flex_none().w(px(34.))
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
        let (_, _, min, max, _) = STEPPERS.iter().find(|(k, ..)| *k == key).copied().unwrap_or((key, "", 0, 100, 1));
        let suffix = if key == "app.surface_opacity" { "%" } else { "" };
        h_flex()
            .w_full().items_center().gap_2()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(div().flex_1().min_w_0().text_size(px(12.)).child(SharedString::from(tr(label).to_string()))),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        stepper_btn(format!("step-down-{key}"), "−", border, value > min, cx.listener(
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
                        stepper_btn(format!("step-up-{key}"), "+", border, value < max, cx.listener(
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
            .w_full().items_center().gap_2()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(div().flex_1().min_w_0().text_size(px(12.)).child(SharedString::from(tr(label).to_string())))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(stepper_btn(format!("down-{id}"), "−", border, value > 0, on_down))
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_size(px(12.))
                            .child(SharedString::from(format!("{value}{suffix}"))),
                    )
                    .child(stepper_btn(format!("up-{id}"), "+", border, value < match id {
                        "radius" => 24, "mask-prefix" | "mask-suffix" => 20, _ => 100,
                    }, on_up)),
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
            (tr("未设置").to_string(), false)
        } else {
            // The decoder reports failures from the background executor.
            (format!("{} {file_name} · {}", tr("已选择"), tr("加载失败时使用默认背景")), true)
        };
        h_flex()
            .w_full().items_center().gap_2()
            .justify_between()
            .py_1()
            .px_1()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.))
                    .flex_1().min_w_0()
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
                            .block_mouse_except_scroll().cursor_pointer()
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
                            .child(if has { tr("更换图片…") } else { tr("选择图片…") }),
                    )
                    .when(has, |row| {
                        row.child(
                            div()
                                .id("bg-clear")
                                .block_mouse_except_scroll().cursor_pointer()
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
                                .child(tr("清除")),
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
            prompt: Some(tr("选择背景图").into()),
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
            let _ = this.update(cx, |this, cx| {
                this.hint = Some(tr("正在校验所选图片…").into());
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
                .spawn(async move {
                    if std::path::Path::new(&decode_path).is_file() {
                        crate::thumbnails::decode(&decode_path, None)
                    } else { None }
                })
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
            .unwrap_or_else(|| tr("未设置").to_string());
        h_flex()
            .w_full().flex_wrap()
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
                    .flex_1().min_w(px(140.))
                    .block_mouse_except_scroll().capture_any_mouse_down(|event, window, _| {
                        if event.button == gpui::MouseButton::Left {
                            if let Some(hwnd) = crate::model::hwnd_of(window) { crate::win32::activate_panel(crate::win32::HWND(hwnd as *mut _)); }
                        }
                    }).child(Input::new(&self.accent_input).small()),
            )
            .child(
                div()
                    .id("accent-apply")
                    .block_mouse_except_scroll().cursor_pointer()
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
                    .child(tr("应用")),
            )
            .child(
                div()
                    .id("accent-clear")
                    .block_mouse_except_scroll().cursor_pointer()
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
                    .child(tr("清除")),
            )
            .child(
                // Old "恢复主题默认": drop the whole customization override.
                div()
                    .id("customization-reset")
                    .block_mouse_except_scroll().cursor_pointer()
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
                    .child(tr("恢复默认")),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!("{} · {current_accent}", tr("当前")))),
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
                .w_full().flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(border)
                        .bg(cx.theme().input)
                        .px_1()
                        .flex_1().min_w(px(140.))
                        .block_mouse_except_scroll().capture_any_mouse_down(|event, window, _| {
                            if event.button == gpui::MouseButton::Left {
                                if let Some(hwnd) = crate::model::hwnd_of(window) { crate::win32::activate_panel(crate::win32::HWND(hwnd as *mut _)); }
                            }
                        }).child(Input::new(&self.preset_input).small()),
                )
                .child(
                    div()
                        .id("preset-save")
                        .block_mouse_except_scroll().cursor_pointer()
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
                        .child(tr("保存当前")),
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
                    .child(tr("暂无保存的预设，可将当前配置保存为快捷预设")),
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
                                    .block_mouse_except_scroll().cursor_pointer()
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
                                    .child(tr("应用")),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("preset-del-{id_for_delete}")))
                                    .block_mouse_except_scroll().cursor_pointer()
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
                                    .child(tr("删除")),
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
    enabled: bool,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .block_mouse_except_scroll().cursor_pointer()
        .w(px(22.))
        .h(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .text_size(px(12.))
        .border_1()
        .border_color(border)
        .opacity(if enabled { 1.0 } else { 0.4 })
        .when(enabled, |d| d.hover(|s| s.bg(border.opacity(0.15)))
            .on_mouse_down(gpui::MouseButton::Left, on_click))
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

fn nav_card(id: &'static str, title: &'static str, detail: &'static str,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    cx: &Context<SettingsModel>) -> AnyElement {
    ui::keyboard_button(h_flex().id(id).relative().w_full().flex_none().min_h(px(if detail.is_empty() { 44. } else { 78. })).px_3().py_2().gap_2()
        .items_center().rounded(px(10.)).bg(cx.theme().secondary)
        .border_1().border_color(cx.theme().border.opacity(0.5)).block_mouse_except_scroll().cursor_pointer()
        .hover(|s| s.bg(cx.theme().secondary_hover)), cx.theme().accent, listener)
        .child(v_flex().flex_1().min_w_0().gap_1()
            .child(div().text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
            .when(!detail.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground).child(detail))))
        .child(div().flex_none().child("›"))
        // The gap is its own caption region. The scroll container itself
        // stays a client region so controls can pass wheel events through.
        .child(div().id("settings-gap-drag").absolute().left_0().right_0().bottom(px(-10.)).h(px(10.))
            .window_control_area(gpui::WindowControlArea::Drag)).into_any_element()
}

fn footer_button(id: &'static str, icon: &'static str, title: &'static str,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    cx: &Context<SettingsModel>) -> AnyElement {
    ui::keyboard_button(h_flex().id(id).flex_none().h(px(40.)).px_3().gap_2().items_center().block_mouse_except_scroll()
        .rounded(px(10.)).bg(cx.theme().secondary).border_1().border_color(cx.theme().border.opacity(0.5)).cursor_pointer()
        .hover(|s| s.bg(cx.theme().secondary_hover)), cx.theme().accent, listener)
        .child(gpui::svg().path(SharedString::from(format!("ui/{icon}.svg"))).size(px(16.)).text_color(cx.theme().foreground))
        .child(div().text_size(px(12.)).child(title)).into_any_element()
}
