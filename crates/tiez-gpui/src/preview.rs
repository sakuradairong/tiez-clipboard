//! Compact preview window: a borderless, click-through popup that shows the
//! full content of the hovered history entry next to the main panel.
//!
//! Mirrors the old frontend's `CompactPreviewWindow` (label `compact-preview`):
//! hover an entry for ~1s → popup near the panel; leave → hide immediately.
//! Differences (recorded in the stage-3B report): positioned relative to the
//! panel rectangle instead of the cursor, fixed 360×280 size (the old window
//! resizes by content). Rich text can use inert native blocks derived from
//! the public text. No browser or external resource loader is involved.
//!
//! Data flow: the panel forwards op replies here; full text arrives via
//! `OpRequest::Content`. The window is opened lazily
//! on the first hover and then reused (hidden/shown via Win32, never closed),
//! matching the settings-window lifecycle.

use std::sync::Arc;

use gpui::{Context, SharedString, Window, div, px, relative, prelude::*};
use gpui_component::{ActiveTheme, h_flex, v_flex};

use tiez_core::domain::models::ClipboardEntry;

use crate::ops::{OpReply, OpRequest};
use crate::ui;
use crate::win32;
mod content;
pub use content::Content;

const PREVIEW_W: i32 = 360;
const PREVIEW_H: i32 = 280;

pub struct PreviewModel {
    ops_tx: std::sync::mpsc::Sender<OpRequest>,
    panel_hwnd: usize,
    hwnd: usize,
    entry: Option<ClipboardEntry>,
    ticket: u64,
    content: Option<Result<Arc<Content>, String>>,
    loading: bool,
    image: Option<Arc<gpui::RenderImage>>,
    decoding: bool,
    visible: bool,
    /// Custom background shared from the panel (old parity: the compact
    /// preview paints the same background image).
    bg_image: Option<Arc<gpui::RenderImage>>,
    bg_opacity: f32,
}

impl PreviewModel {
    pub fn update_background(&mut self, image: Option<Arc<gpui::RenderImage>>, opacity: f32, cx: &mut Context<Self>) {
        self.bg_image = image;
        self.bg_opacity = opacity;
        cx.notify();
    }

    pub fn new(
        window: &mut Window,
        _cx: &mut Context<Self>,
        ops_tx: std::sync::mpsc::Sender<OpRequest>,
        panel_hwnd: usize,
    ) -> Self {
        let hwnd = crate::model::hwnd_of(window).unwrap_or(0) as usize;
        if hwnd != 0 {
            let h = win32::HWND(hwnd as *mut _);
            win32::set_click_through(h, true);
            win32::set_noactivate(h, true);
        }
        Self {
            ops_tx,
            panel_hwnd,
            hwnd,
            entry: None,
            ticket: 0,
            content: None,
            loading: false,
            image: None,
            decoding: false,
            visible: false,
            bg_image: None,
            bg_opacity: 1.0,
        }
    }

    /// Show the given entry. Same id → just (re)position; new id → reset
    /// content and fetch text / decode image. `bg` is the panel's decoded
    /// custom background (cloned Arc) when the current theme supports one.
    pub fn show_entry(
        &mut self,
        mut entry: ClipboardEntry,
        bg: Option<Arc<gpui::RenderImage>>,
        bg_opacity: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bg_image = bg;
        self.bg_opacity = bg_opacity;
        // Only the worker needs the markup, and it must read a fresh public
        // snapshot before preparing a preview. Keep the popup model small.
        entry.html_content = None;
        let same = self.entry.as_ref() == Some(&entry);
        if !same {
            let is_image = entry.content_type == "image";
            let rich = entry.content_type == "rich_text";
            let id = entry.id;
            self.entry = Some(entry);
            self.ticket = self.ticket.wrapping_add(1);
            self.content = None;
            if let Some(image) = self.image.take() { cx.drop_image(image, None); }
            self.loading = !is_image;
            if is_image {
                self.decode_image(cx);
            } else {
                if self.ops_tx.send(OpRequest::Content { id, ticket: self.ticket, rich }).is_err() {
                    self.loading = false;
                    self.content = Some(Err("预览服务不可用。".into()));
                }
            }
        }
        self.place_and_show(window, cx);
        cx.notify();
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if !self.visible && self.entry.is_none() {
            return;
        }
        self.visible = false;
        self.entry = None;
        self.content = None;
        self.ticket = self.ticket.wrapping_add(1);
        if let Some(image) = self.image.take() { cx.drop_image(image, None); }
        self.loading = false;
        if self.hwnd != 0 {
            win32::hide_panel_window(win32::HWND(self.hwnd as *mut _));
        }
        cx.notify();
    }

    /// Anchor next to the panel: right side if the work area has room, else
    /// left side; vertically aligned to the panel top, clamped.
    fn place_and_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hwnd == 0 || self.panel_hwnd == 0 {
            return;
        }
        let panel = win32::HWND(self.panel_hwnd as *mut _);
        let Some((pl, pt, pr, _pb)) = win32::window_rect(panel) else {
            return;
        };
        let (wl, wt, wr, wb) = win32::window_monitor_work_area(panel);
        let (width, height) = win32::anchored_window_size(panel, PREVIEW_W, PREVIEW_H);
        let gap = 8i32;
        let mut x = pr + gap;
        if x + width > wr - 4 {
            x = pl - width - gap;
        }
        if x < wl + 4 {
            x = wl + 4;
        }
        let mut y = pt;
        if y + height > wb - 4 {
            y = wb - height - 4;
        }
        if y < wt + 4 {
            y = wt + 4;
        }
        if win32::show_panel_at(win32::HWND(self.hwnd as *mut _), x, y, width, height, false) {
            self.visible = true;
            window.bounds_changed(cx);
        }
    }

    fn decode_image(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.entry.as_ref().filter(|entry|
            entry.content_type == "image" && !entry.has_legacy_sync_image_path()
        ) else { return; };
        if self.decoding { return; }
        self.decoding = true;
        let id = entry.id;
        let path = entry.content.clone();
        let decode_path = path.clone();
        let source = entry.source_app.clone();
        let job = cx.background_spawn(async move { crate::thumbnails::decode(&decode_path, None) });
        cx.spawn(async move |this, cx| {
            let decoded = job.await;
            let _ = this.update(cx, |this, cx| {
                this.decoding = false;
                let still_current = this
                    .entry
                    .as_ref()
                    .is_some_and(|e| e.id == id && e.content == path && e.source_app == source);
                if still_current {
                    this.image = decoded;
                    cx.notify();
                } else {
                    this.decode_image(cx);
                }
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // Messages from the main panel (single bridge loop)
    // ------------------------------------------------------------------

    pub fn on_op_reply(&mut self, reply: &OpReply, cx: &mut Context<Self>) {
        match reply {
            OpReply::ContentDone { id, ticket, result } => {
                let current = self.entry.as_ref().map(|e| e.id);
                if current == Some(*id) && self.ticket == *ticket {
                    self.content = Some(result.clone());
                    self.loading = false;
                    cx.notify();
                }
            }
            _ => {}
        }
    }
}

impl Render for PreviewModel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, muted, border, accent) = (
            theme.background,
            theme.foreground,
            theme.muted_foreground,
            theme.border,
            theme.accent,
        );

        let Some(entry) = self.entry.clone() else {
            // Hidden state: keep an empty surface so the window paints cheaply.
            return div().size_full().bg(bg);
        };
        let bg_layer = self.bg_image.clone().map(|image| {
            div()
                .absolute()
                .inset_0()
                .overflow_hidden()
                .child(
                    gpui::img(image)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Cover)
                        .opacity(self.bg_opacity),
                )
                .into_any_element()
        });

        let header = h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .bg(theme.secondary.opacity(0.35))
            .text_size(px(10.))
            .text_color(muted)
            .child(ui::type_badge(&entry.content_type, bg))
            .child(SharedString::from(ui::short_source(&entry.source_app)))
            .child(SharedString::from(ui::concise_time(entry.timestamp)))
            .when(!entry.tags.is_empty(), |h| {
                h.child(SharedString::from(format!("#{}", entry.tags.join(" #"))))
            });

        let mut body = v_flex().flex_1().min_h_0().px_2().py_1().gap_1();
        if entry.content_type == "image" {
            match self.image.clone() {
                Some(img) => {
                    body = body.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(gpui::img(img).max_size_full().object_fit(gpui::ObjectFit::Contain)),
                    );
                }
                None => {
                    body = body.child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(muted)
                            .child("解码图片中…"),
                    );
                }
            }
        } else if self.loading {
            body = body.child(div().text_color(muted).child("读取全文中…"));
        } else {
            body = body.child(
                div()
                    .id("preview-text")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .text_size(px(12.))
                    .line_height(relative(1.4))
                    .text_color(fg)
                    .child(match &self.content {
                        Some(Ok(content)) => content.view(cx),
                        Some(Err(error)) => div().child(SharedString::from(error.clone())).into_any_element(),
                        None => div().into_any_element(),
                    }),
            );
        }
        if let (true, Some(Ok(content))) = (entry.content_type == "rich_text", &self.content) {
            body = body.child(
                div()
                    .text_size(px(10.))
                    .text_color(accent)
                    .child(if content.formatted() { "富文本排版预览 · 仅显示开头的内容" }
                        else { "纯文本预览 · 粘贴时保留原格式" }),
            );
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .font_family("Microsoft YaHei UI")
            .overflow_hidden()
            .when_some(bg_layer, |root, layer| root.child(layer))
            .child(header)
            .child(body)
    }
}
