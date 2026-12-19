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

use gpui::{
    AnyElement, Context, Focusable, SharedString, Window, div, px, relative, prelude::*,
};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use crate::model::DismissPanel;
use crate::ops::{OpReply, OpRequest};
use crate::theme;
use crate::win32;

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
}

pub struct SettingsModel {
    ops_tx: std::sync::mpsc::Sender<OpRequest>,
    data_dir: String,
    hotkey_label: String,
    /// Mirror of the persisted settings (reconciled by `OpReply::Settings`).
    vals: HashMap<String, String>,
    focus_handle: gpui::FocusHandle,
    hwnd: usize,
}

impl SettingsModel {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        config: SettingsConfig,
    ) -> Self {
        let hwnd = crate::model::hwnd_of(window).unwrap_or(0);
        let this = Self {
            ops_tx: config.ops_tx,
            data_dir: config.data_dir,
            hotkey_label: config.hotkey_label,
            vals: HashMap::new(),
            focus_handle: cx.focus_handle(),
            hwnd: hwnd as usize,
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
                    // Roll the optimistic write back into view on next sync.
                } else {
                    self.vals.insert(key.clone(), value.clone());
                }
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

        root = root.child(section_title("通用"));
        for (key, label) in TOGGLES_GENERAL {
            let on = self.val_bool(key);
            root = root.child(self.render_toggle_row(key, label, on, cx));
        }

        root = root
            .child(section_title("说明"))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(relative(1.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(format!(
                        "数据目录: {}\n主面板热键: {}（修改热键/托盘/自启属阶段 3A；云同步/文件传输/AI 属阶段 3C）\n设置立即生效并持久化到 SQLite（settings 表）",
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
