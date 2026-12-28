//! Fixed switcher above independently scrolling Unicode and image grids.
use crate::i18n::tr;
use super::{shutdown, EmojiRequest, Lane, Request};
use crate::{model::PanelModel, thumbnails, ui::keyboard_button};
use gpui::{
    div, img, prelude::*, px, rgb, uniform_list, AnyElement, Context, Div, ExternalPaths,
    FontWeight, Hsla, MouseButton, RenderImage, SharedString, Window,
};
use gpui_component::{h_flex, scroll::Scrollbar, tooltip::Tooltip, v_flex, ActiveTheme};
use std::{ops::Range, path::Path, sync::Arc};

#[derive(Clone, Copy)]
struct Colors {
    element: Hsla,
    panel: Hsla,
    button: Hsla,
    soft: Hsla,
    strong: Hsla,
    text: Hsla,
    secondary: Hsla,
    muted: Hsla,
    accent: Hsla,
    body: Hsla,
}

fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

impl Colors {
    fn new(model: &PanelModel, cx: &Context<PanelModel>) -> Self {
        let theme = cx.theme();
        if crate::theme::normalize(&model.theme_id) != "mica" {
            return Self {
                element: theme.secondary,
                panel: theme.popover,
                button: theme.secondary,
                soft: theme.border.opacity(0.65),
                strong: theme.border,
                text: theme.foreground,
                secondary: theme.secondary_foreground,
                muted: theme.muted_foreground,
                accent: theme.accent,
                body: theme.background,
            };
        }
        let accent = color(model.customization.accent_hex.unwrap_or(0x4f7dff));
        if model.light {
            Self {
                element: gpui::white().opacity(0.62),
                panel: gpui::white().opacity(0.48),
                button: gpui::white().opacity(0.46),
                soft: color(0x283854).opacity(0.12),
                strong: color(0x283854).opacity(0.20),
                text: color(0x1a2435),
                secondary: color(0x607188),
                muted: color(0x8c97ab),
                accent,
                body: color(0xedf2f8),
            }
        } else {
            Self {
                element: color(0x2d2d2d).opacity(0.65),
                panel: color(0x242424).opacity(0.52),
                button: gpui::white().opacity(0.05),
                soft: gpui::white().opacity(0.10),
                strong: gpui::white().opacity(0.16),
                text: color(0xe8e8e8),
                secondary: color(0xa8a8a8),
                muted: color(0x8b8b8b),
                accent,
                body: color(0x131720),
            }
        }
    }
}

pub(super) fn render(model: &mut PanelModel, window: &Window, cx: &mut Context<PanelModel>) -> Div {
    let c = Colors::new(model, cx);
    let favorites = model.extensions.emoji_tab == "favorites";
    let mut tabs = h_flex()
        .w_full()
        .flex_none()
        .p(px(3.))
        .rounded(px(12.))
        .border_1()
        .border_color(c.soft)
        .bg(c.element);
    for (key, label, selected) in [
        ("emoji", "Emoji", !favorites),
        ("favorites", tr("收藏"), favorites),
    ] {
        tabs = tabs.child(
            keyboard_button(
                h_flex()
                    .id(key)
                    .flex_1()
                    .justify_center()
                    .cursor_pointer()
                    .h(px(32.))
                    .rounded(px(9.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .text_color(c.secondary)
                    .hover(|s| s.text_color(c.text))
                    .when(selected, |tab| {
                        tab.bg(c.panel)
                            .text_color(c.text)
                            .border_color(c.soft)
                            .shadow_xs()
                    }),
                c.accent,
                cx.listener(move |m, _, _, cx| m.set_emoji_tab(key, cx)),
            )
            .child(label),
        );
    }
    // The root reserves a border and the native resize rim. Reserve the 4px
    // scrollbar too, before computing auto-fill columns in logical pixels.
    let width = (f32::from(window.viewport_size().width)
        - 2. * (crate::win32::PANEL_RESIZE_BORDER + 1. + 14.)
        - 4.)
        .max(1.);
    let grid = if favorites {
        favorite_grid(model, width, c, cx)
    } else {
        unicode_grid(model, width, c, cx)
    };
    v_flex()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .pt(px(12.))
        .px(px(14.))
        .pb(px(14.))
        .gap(px(12.))
        .group("emoji-drop")
        .on_drop(cx.listener(|m, paths: &ExternalPaths, _, cx| {
            if !paths.0.is_empty() {
                m.set_emoji_tab("favorites", cx);
                m.post_ext(Request::EmojiAdd {
                    paths: paths.0.to_vec(),
                });
            }
        }))
        .child(tabs)
        .child(grid)
        .child(
            h_flex()
                .absolute()
                .inset(px(4.))
                .justify_center()
                .invisible()
                .group_drag_over::<ExternalPaths>("emoji-drop", |s| s.visible())
                .rounded(px(14.))
                .border_1()
                .border_dashed()
                .border_color(c.accent)
                .bg(c.accent.opacity(0.12))
                .child(
                    div()
                        .rounded(px(10.))
                        .px(px(16.))
                        .py(px(8.))
                        .bg(c.body)
                        .text_color(c.accent)
                        .text_size(px(14.))
                        .child(tr("拖拽添加表情")),
                ),
        )
}

fn scrollbar(bar: Scrollbar, c: Colors) -> Scrollbar {
    bar.styles(|s| {
        s.track(|t| t.width(px(4.)).bg(gpui::transparent_black()))
            .thumb(|t| t.width(px(4.)).inset(px(0.)).radius(px(10.)).bg(c.soft))
            .thumb_hover(|t| t.width(px(4.)).bg(c.strong))
    })
}

fn unicode_grid(
    model: &PanelModel,
    width: f32,
    c: Colors,
    cx: &mut Context<PanelModel>,
) -> AnyElement {
    let columns = ((width + 6.) / 42.).floor().max(1.) as u16;
    let mut body = v_flex()
        .id("emoji-scroll")
        .size_full()
        .min_h_0()
        .py(px(4.))
        .pr(px(4.))
        .gap(px(16.))
        .overflow_y_scroll()
        .track_scroll(&model.extensions.char_scroll);
    for (group_id, group) in model.extensions.groups.iter().enumerate() {
        let mut grid = div().grid().grid_cols(columns).w_full().gap(px(6.));
        for (index, value) in group.emojis.iter().enumerate() {
            let text = value.clone();
            let title = text.clone();
            grid = grid.child(
                keyboard_button(
                    h_flex()
                        .id(SharedString::from(format!("emoji-{group_id}-{index}")))
                        .min_w_0()
                        .h(px(36.))
                        .justify_center()
                        .cursor_pointer()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(c.soft)
                        .bg(c.button)
                        .text_size(px(18.))
                        .font_family("Segoe UI Emoji")
                        .text_color(c.text)
                        .hover(|s| s.border_color(c.accent).bg(c.panel).text_size(px(21.)))
                        .active(|s| s.text_size(px(16.)))
                        .tooltip(move |w, cx| Tooltip::new(title.clone()).build(w, cx)),
                    c.accent,
                    cx.listener(move |m, _, _, cx| {
                        m.paste_emoji(cx, |destination| EmojiRequest::EmojiPaste {
                            text: text.clone(),
                            destination,
                        });
                    }),
                )
                .child(SharedString::from(value.clone())),
            );
        }
        body = body.child(
            v_flex()
                .flex_none()
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .pl(px(4.))
                        .text_size(px(11.))
                        .font_weight(FontWeight::EXTRA_BOLD)
                        .text_color(c.muted)
                        .child(SharedString::from(group.name.clone())),
                )
                .child(grid),
        );
    }
    if model.extensions.groups.iter().all(|g| g.emojis.is_empty()) {
        body = body.child(div().text_center().text_color(c.muted).child(tr("暂无表情")));
    }
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(body)
        .child(scrollbar(
            Scrollbar::vertical(&model.extensions.char_scroll),
            c,
        ))
        .into_any_element()
}

fn favorite_grid(
    model: &PanelModel,
    width: f32,
    c: Colors,
    cx: &mut Context<PanelModel>,
) -> AnyElement {
    let width = (width - 8.).max(1.);
    let columns = ((width + 10.) / 88.).floor().max(1.) as usize;
    let side = ((width + 10.) / columns as f32 - 10.).floor().max(1.);
    let count = model.extensions.favorites.len();
    let rows = (count + 1).div_ceil(columns);
    let list = uniform_list(
        "favorite-grid",
        rows,
        cx.processor(move |m, range: Range<usize>, _, cx| {
            range
                .map(|row| {
                    let mut line = h_flex()
                        .id(("favorite-row", row))
                        .h(px(side + 10.))
                        .w_full()
                        .pl(px(4.))
                        .gap(px(10.));
                    for index in row * columns..((row + 1) * columns).min(count + 1) {
                        if index == count {
                            line = line.child(add_button(side, c, cx));
                        } else if let Some(path) = m.extensions.favorites.get(index).cloned() {
                            line = line.child(favorite_card(m, index, path, side, c, cx));
                        }
                    }
                    line
                })
                .collect()
        }),
    )
    .track_scroll(&model.extensions.favorite_scroll)
    .size_full();
    let clear = |m: &mut PanelModel,
                 _: &gpui::MouseDownEvent,
                 _: &mut Window,
                 cx: &mut Context<PanelModel>| {
        if m.extensions.remove_target.take().is_some() {
            cx.notify();
        }
    };
    v_flex()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .py(px(4.))
        .on_mouse_down(MouseButton::Left, cx.listener(clear))
        .on_mouse_down(MouseButton::Right, cx.listener(clear))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(list)
                .child(scrollbar(
                    Scrollbar::vertical(&model.extensions.favorite_scroll),
                    c,
                )),
        )
        .when(count == 0, |body| {
            body.child(
                div()
                    .absolute()
                    .left(px(20.))
                    .right(px(20.))
                    .top(px(side + 14.))
                    .bottom(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_center()
                    .text_size(px(13.))
                    .text_color(c.muted)
                    .opacity(0.65)
                    .child(tr("点击添加或直接拖拽图片到这里")),
            )
        })
        .when(count > 0, |body| {
            body.child(
                div()
                    .flex_none()
                    .pt(px(12.))
                    .text_center()
                    .text_color(c.muted)
                    .opacity(0.7)
                    .text_size(px(11.))
                    .child(tr("可直接拖拽表情添加")),
            )
        })
        .into_any_element()
}

fn add_button(side: f32, c: Colors, cx: &mut Context<PanelModel>) -> AnyElement {
    keyboard_button(
        h_flex()
            .id("add-favorite")
            .size(px(side))
            .flex_none()
            .rounded(px(12.))
            .border_1()
            .border_dashed()
            .border_color(c.strong)
            .justify_center()
            .cursor_pointer()
            .group("add-emoji")
            .hover(|s| s.border_color(c.accent).bg(c.panel))
            .tooltip(|w, cx| Tooltip::new(tr("添加表情")).build(w, cx)),
        c.accent,
        cx.listener(|m, _, _, cx| {
            if m.file_picker_active || m.desktop.quitting {
                return;
            }
            // Give the explicit modal action a GPUI owner, even after a passive summon.
            m.activate_for_input(cx);
            m.file_picker_active = true;
            let epoch = m.panel_epoch;
            m.extensions.remove_target = None;
            let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some(tr("添加表情").into()),
            });
            cx.spawn(async move |this, cx| {
                let result = rx.await;
                let _ = this.update(cx, |m, cx| {
                    m.file_picker_active = false;
                    if m.desktop.quitting || m.settings_open || m.desktop.open || !m.extensions.emoji_enabled
                        || epoch != m.panel_epoch
                        || !m.visible
                        || m.extensions.lane != Some(Lane::Emoji)
                    {
                        return;
                    }
                    match result {
                        Ok(Ok(Some(paths))) => m.post_ext(Request::EmojiAdd { paths }),
                        Ok(Ok(None)) => {}
                        _ => m.status_hint = Some("无法打开图片选择器。".into()),
                    }
                    cx.notify();
                });
            })
            .detach();
        }),
    )
    .child(
        gpui::svg()
            .path("ui/plus.svg")
            .size(px(22.))
            .text_color(c.muted)
            .group_hover("add-emoji", |s| s.text_color(c.accent)),
    )
    .into_any_element()
}

fn favorite_card(
    model: &mut PanelModel,
    index: usize,
    path: String,
    side: f32,
    c: Colors,
    cx: &mut Context<PanelModel>,
) -> AnyElement {
    let name = Path::new(&path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let forced = model.extensions.remove_target.as_ref() == Some(&path);
    let paste = path.clone();
    let remove = path.clone();
    let image = thumbnail(model, index as i64, &path, cx);
    let preview = keyboard_button(
        h_flex()
            .id(("favorite", index))
            .size_full()
            .min_w_0()
            .rounded(px(8.))
            .overflow_hidden()
            .cursor_pointer()
            .justify_center()
            .tooltip(move |w, cx| Tooltip::new(name.clone()).build(w, cx)),
        c.accent,
        cx.listener(move |m, _, _, cx| {
            m.extensions.remove_target = None;
            m.paste_emoji(cx, |destination| EmojiRequest::EmojiPasteImage {
                path: paste.clone(),
                destination,
            });
        }),
    );
    let preview = match image {
        Some(Some(image)) => {
            preview.child(img(image).size_full().object_fit(gpui::ObjectFit::Contain))
        }
        Some(None) => preview.child(
            div()
                .text_size(px(11.))
                .text_color(c.muted)
                .child(tr("图片不可用")),
        ),
        None => preview.child(div().text_color(c.muted).child("…")),
    };
    let delete = keyboard_button(
        h_flex()
            .id(("remove-favorite", index))
            .absolute()
            .top(px(-4.))
            .right(px(-4.))
            .size(px(20.))
            .rounded_full()
            .bg(c.body)
            .border_1()
            .border_color(c.strong)
            .justify_center()
            .cursor_pointer()
            .group("delete-emoji")
            .when(!forced, |button| {
                button
                    .invisible()
                    .group_hover("favorite-card", |s| s.visible())
            })
            .hover(|s| {
                s.visible()
                    .bg(color(0xff4757))
                    .border_color(color(0xff4757))
            })
            .tooltip(|w, cx| Tooltip::new(tr("删除")).build(w, cx)),
        c.accent,
        cx.listener(move |m, _, _, cx| {
            m.extensions.remove_target = None;
            m.post_ext(Request::EmojiRemove {
                path: remove.clone(),
            });
            cx.notify();
        }),
    )
    .child(
        gpui::svg()
            .path("ui/close.svg")
            .size(px(14.))
            .text_color(c.text)
            .group_hover("delete-emoji", |s| s.text_color(gpui::white())),
    );
    div()
        .id(("favorite-card", index))
        .group("favorite-card")
        .relative()
        .size(px(side))
        .flex_none()
        .p(px(6.))
        .rounded(px(12.))
        .bg(c.button)
        .border_1()
        .border_color(c.soft)
        .hover(|s| s.border_color(c.accent).bg(c.panel))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |m, _, _, cx| {
                cx.stop_propagation();
                m.extensions.remove_target = Some(path.clone());
                cx.notify();
            }),
        )
        .child(preview)
        .child(delete)
        .into_any_element()
}

fn thumbnail(
    model: &mut PanelModel,
    id: i64,
    path: &str,
    cx: &mut Context<PanelModel>,
) -> Option<Option<Arc<RenderImage>>> {
    const SIZE: u32 = 160;
    if let Some(image) = model.extensions.previews.get(id, path, SIZE, SIZE) {
        return Some(image);
    }
    if !model.visible || model.desktop.quitting || model.settings_open || model.desktop.open {
        return None;
    }
    let key = thumbnails::Key {
        path: path.to_owned(),
        width: SIZE,
        height: SIZE,
        external: true,
    };
    let guard = shutdown::try_enter(shutdown::WriteKind::Other)?;
    let cancelled = model.extensions.previews.begin(id, &key)?;
    let root = Path::new(&model.data_dir).join("emoji_favorites");
    let executor = cx.background_executor().clone();
    cx.spawn(async move |this, cx| {
        let decoded = executor
            .spawn(async move {
                let _guard = guard;
                if cancelled.load(std::sync::atomic::Ordering::Acquire)
                    || Path::new(&key.path).parent() != Some(root.as_path())
                {
                    return None;
                }
                let file = tiez_core::services::local_image_resource::FavoriteSource::open(
                    &root,
                    Path::new(&key.path),
                )?
                .preview()?;
                thumbnails::decode_file_with_cancel(file, Some((SIZE, SIZE)), &cancelled)
            })
            .await;
        let _ = this.update(cx, |m, cx| {
            m.extensions.previews.finish(id, decoded, cx);
            if m.visible && m.extensions.lane == Some(Lane::Emoji) {
                cx.notify();
            }
        });
    })
    .detach();
    None
}
