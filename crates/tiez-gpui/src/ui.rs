//! Panel UI: search bar, category/tag filter bar, virtual list, cards with
//! quick actions, overlays (detail / tag editor / clear confirm), footer.
//! TieZ-like dark/light look built on gpui-component theme tokens.

use std::sync::Arc;

use gpui::{
    div, img, px, relative, rgb, AnyElement, Context, Div, Hsla, SharedString, Window, prelude::*,
};
use gpui_component::input::Input;
use gpui_component::{ActiveTheme, Sizable as _, h_flex, v_flex};

use crate::model::{Category, Overlay, PanelModel};
use tiez_core::domain::models::ClipboardEntry;

const CARD_H: f32 = 68.0;

/// Root layout + action routing (bindings live in model::install_keybindings).
pub fn render_panel(
    model: &mut PanelModel,
    window: &mut Window,
    cx: &mut Context<PanelModel>,
) -> impl IntoElement {
    let theme = cx.theme();
    let (background, foreground, border) = (theme.background, theme.foreground, theme.border);

    div()
        .id("panel-root")
        .on_action(cx.listener(PanelModel::on_dismiss))
        .when(!model.desktop.open && !model.desktop.quitting, |root| root
        .on_action(cx.listener(PanelModel::on_paste_selected))
        .on_action(cx.listener(PanelModel::on_open_settings))
        .on_action(cx.listener(PanelModel::on_toggle_theme))
        .when(model.extensions.lane.is_none(), |root| root
        .on_action(cx.listener(PanelModel::on_select_next))
        .on_action(cx.listener(PanelModel::on_select_prev))
        .on_action(cx.listener(PanelModel::on_page_prev))
        .on_action(cx.listener(PanelModel::on_page_next))
        .on_action(cx.listener(PanelModel::on_paste_selected_plain))
        .on_action(cx.listener(PanelModel::on_toggle_pin_mode))
        .on_action(cx.listener(PanelModel::on_toggle_tag_only))
        .on_action(cx.listener(PanelModel::on_pin_selected))
        .on_action(cx.listener(PanelModel::on_delete_selected))
        .on_action(cx.listener(PanelModel::on_tag_editor))
        .on_action(cx.listener(PanelModel::on_move_pinned_up))
        .on_action(cx.listener(PanelModel::on_move_pinned_down))
        .on_action(cx.listener(PanelModel::on_open_detail))
        .on_action(cx.listener(PanelModel::on_request_clear_history))
        )
        )
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .bg(background)
        .text_color(foreground)
        .border_1()
        .border_color(border)
        .rounded(px(10.))
        .overflow_hidden()
        // Custom background layer (old `has-custom-bg`): painted first so
        // the panel content stacks on top; opacity = setting/100.
        .when_some(model.background_image(), |root, image| {
            root.child(
                div()
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .child(
                        img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover)
                            .opacity(model.background_opacity()),
                    ),
            )
        })
        .child(h_flex().w_full().px_3().py_1()
            .child(div().id("panel-drag-title").flex_1().h(px(28.))
                .window_control_area(gpui::WindowControlArea::Drag)
                .child("TieZ")))
        .child(render_search_bar(model, cx))
        .child(extension_chips(model, cx))
        .child(render_category_bar(model, cx))
        .child(render_main_column(model, window, cx))
        .child(render_footer(model, cx))
        .child(render_overlay(model, cx))
        .child(crate::desktop::render(model, cx))
}

fn render_main_column(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> AnyElement {
    if model.extensions.lane.is_some() {
        crate::extensions::render_lane(model, window, cx)
    } else {
        render_list(model, cx).into_any_element()
    }
}

fn render_search_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let theme = cx.theme();
    let (input_bg, border, muted, accent) = (theme.input, theme.border, theme.muted_foreground, theme.accent);
    let input_state = model.input.clone();
    let has_query = !model.query.is_empty();
    let tag_only = model.tag_only;
    let pinned_mode = model.pinned_mode;
    let light = model.light;

    h_flex()
        .px_2()
        .pt_2()
        .pb_1()
        .gap_1()
        .child(
            div()
                .id("search-box")
                .flex_1()
                .rounded(px(8.))
                .border_1()
                .border_color(border)
                .bg(input_bg)
                .px_1()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        // Pinned mode: activate so IME/keyboard reach the input.
                        this.activate_for_input(cx);
                    }),
                )
                .child(Input::new(&input_state).small()),
        )
        .when(has_query, |row| {
            row.child(
                chip_button("search-clear", "×", muted, cx.listener(|this, _ev, window, cx| {
                    this.input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                })),
            )
        })
        .child(
            chip_button_toggle("tag-only", "仅标签", tag_only, accent, cx.listener(
                |this, _ev, _window, cx| {
                    this.tag_only = !this.tag_only;
                    this.selected = 0;
                    this.request_list();
                    cx.notify();
                },
            )),
        )
        .child(
            chip_button_toggle("pin-mode", "钉住", pinned_mode, accent, cx.listener(
                |this, _ev, window, cx| {
                    this.on_toggle_pin_mode(&crate::model::TogglePinModeAct, window, cx);
                },
            )),
        )
        .child(
            chip_button_toggle("theme", if light { "亮" } else { "暗" }, light, accent, cx.listener(
                |this, _ev, window, cx| {
                    this.on_toggle_theme(&crate::model::ToggleThemeAct, window, cx);
                },
            )),
        )
        .child(crate::desktop::button(cx))
        .child(
            chip_button("settings", "设置", muted, cx.listener(
                |this, _ev, window, cx| {
                    this.on_open_settings(&crate::model::OpenSettingsAct, window, cx);
                },
            )),
        )
}

fn extension_chips(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let accent = cx.theme().accent;
    let cloud_on = model.extensions.lane == Some(crate::extensions::Lane::Cloud);
    let transfer_on = model.extensions.lane == Some(crate::extensions::Lane::Transfer);
    let emoji_on = model.extensions.lane == Some(crate::extensions::Lane::Emoji);
    let emoji_enabled = model.extensions.emoji_enabled;
    h_flex()
        .px_2().pb_1()
        .gap_1()
        .child(chip_button_toggle("ext-cloud", "云", cloud_on, accent, cx.listener(|this, _e, _w, cx| {
            this.toggle_lane(crate::extensions::Lane::Cloud, cx);
        })))
        .child(chip_button_toggle("ext-transfer", "传", transfer_on, accent, cx.listener(|this, _e, _w, cx| {
            this.toggle_lane(crate::extensions::Lane::Transfer, cx);
        })))
        .when(emoji_enabled, |row| {
            row.child(chip_button_toggle("ext-emoji", "表情", emoji_on, accent, cx.listener(|this, _e, _w, cx| {
                this.toggle_lane(crate::extensions::Lane::Emoji, cx);
            })))
        })
        .child(chip_button("ext-ocr", "识别", accent, cx.listener(|this, _e, _w, cx| {
            this.recognize_selected(cx);
        })))
        .into_any_element()
}

fn chip_button(
    id: &'static str,
    label: &'static str,
    color: Hsla,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .text_size(px(11.))
        .text_color(color)
        .border_1()
        .border_color(color.opacity(0.5))
        .hover(|s| s.bg(color.opacity(0.15)))
        .on_mouse_down(gpui::MouseButton::Left, on_click)
        .child(SharedString::from(label))
        .into_any_element()
}

fn chip_button_toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    accent: Hsla,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .text_size(px(11.))
        .when(on, |d| {
            d.text_color(accent)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .border_1()
                .border_color(accent.opacity(0.6))
                .bg(accent.opacity(0.12))
        })
        .when(!on, |d| {
            d.text_color(accent.opacity(0.75))
                .border_1()
                .border_color(accent.opacity(0.25))
        })
        .hover(|s| s.bg(accent.opacity(0.15)))
        .on_mouse_down(gpui::MouseButton::Left, on_click)
        .child(SharedString::from(label))
        .into_any_element()
}

fn render_category_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme();
    let accent = theme.accent;
    let muted = theme.muted_foreground;

    let mut row = h_flex()
        .id("category-bar")
        .px_2()
        .pb_1()
        .gap_1()
        .overflow_x_scroll()
        .flex_none();

    let categories = [
        Category::All,
        Category::Text,
        Category::RichText,
        Category::Image,
        Category::Url,
        Category::Code,
        Category::File,
        Category::Video,
        Category::Pinned,
    ];
    for category in categories {
        let active = model.category == category;
        let c = category.clone();
        let label = category.label().to_string();
        row = row.child(
            div()
                .id(SharedString::from(format!("cat-{label}")))
                .cursor_pointer()
                .px_2()
                .py_0p5()
                .rounded(px(6.))
                .text_size(px(11.))
                .when(active, |d| {
                    d.text_color(accent)
                        .bg(accent.opacity(0.16))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!active, |d| d.text_color(muted))
                .hover(|s| s.bg(accent.opacity(0.12)))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.set_category(c.clone(), cx);
                    }),
                )
                .child(SharedString::from(label)),
        );
    }

    // Tag filter chips (top 10 by usage).
    let mut tags: Vec<(String, i32)> = model.tags_info.iter().map(|(k, v)| (k.clone(), *v)).collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (tag, _count) in tags.into_iter().take(10) {
        let active = matches!(&model.category, Category::Tag(t) if *t == tag);
        let color = tag_color(&model.tag_colors, &tag, accent);
        let tag_for_listener = tag.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("tag-{tag}")))
                .cursor_pointer()
                .px_2()
                .py_0p5()
                .rounded(px(6.))
                .text_size(px(11.))
                .text_color(color)
                .when(active, |d| {
                    d.font_weight(gpui::FontWeight::SEMIBOLD)
                        .bg(color.opacity(0.18))
                        .border_1()
                        .border_color(color.opacity(0.6))
                })
                .when(!active, |d| {
                    d.border_1().border_color(color.opacity(0.4))
                })
                .hover(|s| s.bg(color.opacity(0.14)))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        let t = tag_for_listener.clone();
                        if matches!(&this.category, Category::Tag(cur) if *cur == t) {
                            this.set_category(Category::All, cx);
                        } else {
                            this.set_category(Category::Tag(tag_for_listener.clone()), cx);
                        }
                    }),
                )
                .child(SharedString::from(format!("#{tag}"))),
        );
    }
    row.into_any_element()
}

fn render_list(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let count = model.filtered.len();

    div()
        .flex_1()
        .min_h_0()
        .px_2()
        .py_1()
        .overflow_hidden()
        .child(
            gpui::uniform_list(
                "entries",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    range.map(|row| render_card(this, row, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&model.scroll)
            .size_full(),
        )
        .when(count == 0, |d| {
            let empty = if model.loading { "加载中…" } else { "无匹配条目 / no matches" };
            d.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .text_color(muted)
                    .child(SharedString::from(empty)),
            )
        })
}

fn render_card(model: &mut PanelModel, row: usize, cx: &mut Context<PanelModel>) -> AnyElement {
    let Some(entry_index) = model.filtered.get(row).copied() else {
        return div().into_any_element();
    };
    let entry = model.entries[entry_index].clone();
    let theme = cx.theme().clone();
    let selected = row == model.selected;

    let is_image = entry.content_type == "image";
    let thumbnail = model.thumbnail(entry.id).cloned();

    // Kick off the lazy thumbnail decode for visible image entries.
    if is_image && thumbnail.is_none() {
        model.ensure_thumbnail(entry_index, cx);
    }

    let badge = type_badge(&entry.content_type, theme.background);
    let time = concise_time(entry.timestamp);

    // Card container: selection visuals + hover tracking for the compact
    // preview popup (old frontend: 1s hover → show, leave → hide).
    let item_font = model.item_font_size as f32;
    let mut card = h_flex()
        .id(SharedString::from(format!("card-row-{row}")))
        .group("card")
        .h(px(CARD_H))
        .mb_1()
        .rounded(px(8.))
        .border_1()
        .overflow_hidden()
        .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
            if *hovered {
                this.hover_preview_started(row, cx);
            } else {
                this.hover_preview_ended(cx);
            }
        }))
        .when(selected, |d| {
            d.bg(theme.accent.opacity(0.16))
                .border_color(theme.accent)
        })
        .when(!selected, |d| {
            d.bg(theme.secondary.opacity(0.45))
                .border_color(theme.border)
        });

    // Thumbnail column (image entries), otherwise the type badge.
    if is_image {
        match thumbnail {
            Some(render_image) => {
                card = card.child(
                    div()
                        .w(px(56.))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(
                            img(render_image)
                                .size(px(56.))
                                .object_fit(gpui::ObjectFit::Cover)
                                .rounded(px(4.)),
                        ),
                );
            }
            None => {
                card = card.child(badge);
            }
        }
    } else {
        card = card.child(badge);
    }

    // Preview + meta + tags column (click = paste).
    let mut lines = entry.preview.lines();
    let l1 = lines.next().unwrap_or_default();
    let l2 = lines.next();

    let mut content_col = v_flex()
        .id(SharedString::from(format!("card-body-{row}")))
        .flex_1()
        .min_w_0()
        .px_2()
        .py_1()
        .gap_y(px(2.))
        .cursor_pointer()
        .hover(|s| s.bg(theme.accent.opacity(0.05)))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _ev, window, cx| {
                this.selected = row;
                this.paste_selected(true, window, cx);
            }),
        )
        .child(
            div()
                .text_size(px(item_font))
                .line_height(relative(1.25))
                .truncate()
                .child(SharedString::from(l1.to_string())),
        )
        .when_some(l2, |d, l2| {
            d.child(
                div()
                    .text_size(px((item_font - 2.).max(10.)))
                    .line_height(relative(1.2))
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(SharedString::from(l2.to_string())),
            )
        });

    // Meta line: source · time · pin flag · use count · tag chips.
    let tag_font = model.tag_font_size as f32 - 1.5;
    let mut meta = h_flex().gap_1().text_size(px(10.)).text_color(theme.muted_foreground);
    meta = meta
        .child(SharedString::from(short_source(&entry.source_app)))
        .child(SharedString::from(time))
        .when(entry.is_pinned, |m| {
            m.child(
                div()
                    .text_color(theme.accent)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("PIN"),
            )
        })
        .when(entry.use_count > 0, |m| {
            m.child(SharedString::from(format!("×{}", entry.use_count)))
        });
    if is_image {
        let entry_id = entry.id;
        meta = meta.child(
            div()
                .id(SharedString::from(format!("ocr-meta-{entry_id}")))
                .cursor_pointer()
                .text_color(theme.accent)
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _ev, _window, cx| {
                    cx.stop_propagation();
                    this.selected = row;
                    this.recognize_image(entry_id, false, cx);
                }))
                .child("识别文字"),
        );
    }
    for tag in entry.tags.iter().take(3) {
        let color = tag_color(&model.tag_colors, tag, theme.accent);
        meta = meta.child(
            div()
                .px_1()
                .rounded(px(4.))
                .text_size(px(tag_font))
                .text_color(color)
                .border_1()
                .border_color(color.opacity(0.5))
                .bg(color.opacity(0.1))
                .child(SharedString::from(tag.clone())),
        );
    }
    content_col = content_col
        .child(meta)
        .when(
            entry.content_type == "rich_text" && entry.html_content.is_some(),
            |d| {
                d.child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme.accent)
                        .child("HTML 将在粘贴时保留"),
                )
            },
        );

    card = card.child(content_col);

    // Quick actions column: visible on hover/selection.
    card.child(render_actions(&entry, row, selected, &theme, cx))
        .into_any_element()
}

fn render_actions(
    entry: &ClipboardEntry,
    row: usize,
    selected: bool,
    theme: &gpui_component::Theme,
    cx: &mut Context<PanelModel>,
) -> Div {
    let muted = theme.muted_foreground;
    let accent = theme.accent;
    let pin_label = if entry.is_pinned { "取消" } else { "钉" };
    let entry_id = entry.id; // Copy values: listeners must not borrow `entry`.
    let entry_pinned = entry.is_pinned;

    h_flex()
        .flex_none()
        .w(px(26.))
        .h_full()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_0p5()
        .opacity(if selected { 1.0 } else { 0.0 })
        .group_hover("card", |s| s.opacity(1.0))
        .child(action_btn("act-pin", pin_label, accent, cx.listener(
            move |this, _ev, _window, cx| {
                let pinned = !entry_pinned;
                let _ = this.ops_tx.send(crate::ops::OpRequest::Pin { id: entry_id, pinned });
                cx.notify();
            },
        )))
        .child(action_btn("act-tag", "签", muted, cx.listener(
            move |this, _ev, window, cx| {
                this.selected = row;
                this.on_tag_editor(&crate::model::TagEditorAct, window, cx);
            },
        )))
        .child(action_btn("act-plain", "纯", muted, cx.listener(
            move |this, _ev, window, cx| {
                this.selected = row;
                this.paste_selected(false, window, cx);
            },
        )))
        .child(action_btn("act-del", "删", muted, cx.listener(
            move |this, _ev, _window, cx| {
                let _ = this.ops_tx.send(crate::ops::OpRequest::Delete { id: entry_id });
                cx.notify();
            },
        )))
}

fn action_btn(
    id: &'static str,
    label: &'static str,
    color: Hsla,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .size(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .text_size(px(10.))
        .text_color(color)
        .hover(|s| s.bg(color.opacity(0.2)))
        .on_mouse_down(gpui::MouseButton::Left, on_click)
        .child(SharedString::from(label))
        .into_any_element()
}

fn render_footer(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let theme = cx.theme();
    let (border, secondary, muted) = (theme.border, theme.secondary, theme.muted_foreground);
    let status = model.status_line();
    let default_hint = if model.extensions.lane.is_some() {
        "Enter 保存当前输入 · Esc 返回列表"
    } else {
        "↑↓ 选择 · Enter 粘贴 · Shift+Enter 纯文本 · Alt+P 置顶 · Alt+X 删除 · Alt+G 标签 · Alt+D 详情 · Alt+↑↓ 排序 · Esc 清词/隐藏 · Ctrl+Shift+Del 清空 · Alt+S 设置"
    };
    let hint = model.status_hint.clone().unwrap_or_else(|| default_hint.to_string());
    let data_dir = model.data_dir.clone();
    let counters = format!(
        "upd={} rem={} chg={} appearance={}",
        model.counters.clipboard_updated,
        model.counters.clipboard_removed,
        model.counters.clipboard_changed,
        model.counters.settings_appearance,
    );

    h_flex()
        .px_2()
        .py_1()
        .gap_2()
        .justify_between()
        .border_t_1()
        .border_color(border)
        .bg(secondary.opacity(0.35))
        .text_size(px(10.))
        .text_color(muted)
        .child(div().flex_1().truncate().child(SharedString::from(status)))
        .child(div().max_w(px(420.)).truncate().child(SharedString::from(hint)))
        .when(model.smoke_mode, |d| {
            d.child(div().truncate().child(SharedString::from(counters)))
        })
        .child(div().truncate().child(SharedString::from(data_dir)))
}

// ---------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------

fn render_overlay(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    match &model.overlay {
        Overlay::None => div().into_any_element(),
        Overlay::Detail { .. } => render_detail_overlay(model, cx).into_any_element(),
        Overlay::TagEditor { .. } => render_tag_editor_overlay(model, cx).into_any_element(),
        Overlay::ConfirmClear => render_confirm_clear_overlay(model, cx).into_any_element(),
    }
}

fn overlay_backdrop(cx: &Context<PanelModel>) -> Div {
    let theme = cx.theme();
    div()
        .absolute()
        .inset_0()
        .bg(theme.background.opacity(0.96))
        .flex()
        .flex_col()
        .rounded(px(10.))
}

fn render_detail_overlay(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    let Overlay::Detail { entry_id, loading, text } = &model.overlay else {
        return div().into_any_element();
    };
    let entry_id = *entry_id;
    let entry = model.entries.iter().find(|e| e.id == entry_id).cloned();
    let is_image = entry.as_ref().is_some_and(|e| e.content_type == "image");
    let image_thumb = if is_image {
        // Full-resolution decode (decode_thumbnail does no downscale), lazy
        // via the card's ensure_thumbnail since the entry is on screen.
        model.thumbnail(entry_id).cloned()
    } else {
        None
    };
    let loading = *loading;

    let header = h_flex()
        .px_3()
        .py_2()
        .gap_2()
        .justify_between()
        .border_b_1()
        .border_color(theme.border)
        .child(div().id("detail-drag-title").flex_1().min_w_0()
            .window_control_area(gpui::WindowControlArea::Drag).truncate().child(SharedString::from(match &entry {
            Some(e) => format!("详情 · {} · {} · 使用 {} 次", type_name(&e.content_type), e.source_app, e.use_count),
            None => "详情".to_string(),
        })))
        .child(
            div()
                .id("detail-close")
                .cursor_pointer()
                .px_2()
                .rounded(px(6.))
                .text_size(px(11.))
                .hover(|s| s.bg(theme.accent.opacity(0.15)))
                .child("关闭 (Esc)"),
        );

    let mut body = v_flex().flex_1().min_h_0().px_3().py_2().gap_2();
    if is_image {
        match image_thumb {
            Some(thumb) => {
                body = body.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(img(thumb).max_size_full()),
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
                        .text_color(theme.muted_foreground)
                        .child("解码图片中…"),
                );
            }
        }
    } else if loading {
        body = body.child(div().text_color(theme.muted_foreground).child("读取全文中…"));
    } else {
        body = body.child(
            div()
                .id("detail-text")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .text_size(px(12.))
                .line_height(relative(1.5))
                .text_color(theme.foreground)
                .child(SharedString::from(text.clone())),
        );
    }
    if let Some(e) = &entry {
        if e.content_type == "rich_text" {
            body = body.child(
                div()
                    .text_size(px(10.))
                    .text_color(theme.accent)
                    .child("富文本条目：粘贴时保留 HTML 格式"),
            );
        }
    }

    overlay_backdrop(cx)
        .id("overlay-detail")
        .child(header)
        .child(body)
        .into_any_element()
}

fn render_tag_editor_overlay(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    let Overlay::TagEditor { entry_id, tags, input } = &model.overlay else {
        return div().into_any_element();
    };
    let entry_id = *entry_id;
    let input = input.clone();
    let selected: std::collections::HashSet<String> = tags.iter().cloned().collect();

    let mut all_tags: Vec<(String, i32)> = model.tags_info.iter().map(|(k, v)| (k.clone(), *v)).collect();
    all_tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut chips = h_flex()
        .id("tag-editor-chips")
        .flex_wrap()
        .gap_1()
        .max_h(px(180.))
        .overflow_y_scroll();
    for (tag, _count) in &all_tags {
        let on = selected.contains(tag);
        let color = tag_color(&model.tag_colors, tag, theme.accent);
        let tag_for_click = tag.clone();
        chips = chips.child(
            div()
                .id(SharedString::from(format!("editor-tag-{tag}")))
                .cursor_pointer()
                .px_2()
                .py_0p5()
                .rounded(px(6.))
                .text_size(px(11.))
                .text_color(color)
                .when(on, |d| {
                    d.bg(color.opacity(0.18))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .border_1()
                        .border_color(color.opacity(0.6))
                })
                .when(!on, |d| {
                    d.border_1().border_color(color.opacity(0.35))
                })
                .hover(|s| s.bg(color.opacity(0.14)))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        let t = tag_for_click.clone();
                        this.toggle_entry_tag(&t, cx);
                    }),
                )
                .child(SharedString::from(format!("#{tag}"))),
        );
    }

    let selected_summary = if selected.is_empty() {
        "未选标签".to_string()
    } else {
        format!("已选: {}", tags.join("、"))
    };

    overlay_backdrop(cx)
        .id("overlay-tags")
        .child(
            h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .justify_between()
                .border_b_1()
                .border_color(theme.border)
                .child(div().truncate().child(SharedString::from(format!("编辑标签 · 条目 #{entry_id} · {selected_summary}"))))
                .child(
                    div()
                        .id("tags-close")
                        .cursor_pointer()
                        .px_2()
                        .rounded(px(6.))
                        .text_size(px(11.))
                        .hover(|s| s.bg(theme.accent.opacity(0.15)))
                        .child("关闭 (Esc)"),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_h_0()
                .px_3()
                .py_2()
                .gap_2()
                .child(
                    div()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.input)
                        .px_1()
                        .child(Input::new(&input).small()),
                )
                .child(chips)
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme.muted_foreground)
                        .child("Enter 应用 · Esc 取消 · 点击标签切换"),
                ),
        )
        .into_any_element()
}

fn render_confirm_clear_overlay(_model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    overlay_backdrop(cx)
        .id("overlay-clear")
        .items_center()
        .justify_center()
        .child(
            v_flex()
                .w(px(320.))
                .gap_3()
                .p_4()
                .rounded(px(12.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("清空记录"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .line_height(relative(1.5))
                        .child("确定要清空历史记录吗？已置顶和带标签的内容将会被保留。"),
                )
                .child(
                    h_flex().gap_2().justify_end().child(
                        div()
                            .id("clear-cancel")
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .border_1()
                            .border_color(theme.border)
                            .hover(|s| s.bg(theme.secondary.opacity(0.5)))
                            .child("取消 (Esc)"),
                    ),
                )
                .child(
                    h_flex().justify_end().child(
                        div()
                            .id("clear-confirm")
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .text_color(theme.accent)
                            .border_1()
                            .border_color(theme.accent.opacity(0.6))
                            .hover(|s| s.bg(theme.accent.opacity(0.15)))
                            .child("确认清空 (Enter)"),
                    ),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn type_name(content_type: &str) -> &'static str {
    match content_type {
        "text" => "文本",
        "rich_text" => "富文本",
        "image" => "图片",
        "url" => "链接",
        "code" => "代码",
        "file" => "文件",
        "video" => "视频",
        _ => "未知",
    }
}

pub(crate) fn type_badge(content_type: &str, panel_bg: Hsla) -> Div {
    let (label, color): (_, Hsla) = match content_type {
        "text" | "code" => ("TXT", rgb(0x60a5fa).into()),
        "rich_text" => ("HTML", rgb(0xf472b6).into()),
        "image" => ("IMG", rgb(0x34d399).into()),
        "url" => ("URL", rgb(0xa78bfa).into()),
        "file" => ("FILE", rgb(0xfbbf24).into()),
        "video" => ("VID", rgb(0xfb923c).into()),
        _ => ("?", rgb(0x94a3b8).into()),
    };
    div()
        .flex_none()
        .w(px(38.))
        .text_center()
        .py_1()
        .rounded(px(4.))
        .text_size(px(9.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(color)
        .border_1()
        .border_color(color.opacity(0.55))
        .bg(panel_bg.blend(color.opacity(0.12)))
        .child(SharedString::from(label))
}

pub(crate) fn short_source(app: &str) -> String {
    let stem = app.strip_suffix(".exe").unwrap_or(app);
    let mut s: String = stem.chars().take(18).collect();
    if stem.chars().count() > 18 {
        s.push('…');
    }
    s
}

/// Parse "#RRGGBB" / "RRGGBB" tag colors; fall back to `fallback`.
pub(crate) fn tag_color(colors: &std::collections::HashMap<String, String>, tag: &str, fallback: Hsla) -> Hsla {
    let Some(hex) = colors.get(tag) else {
        return fallback;
    };
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return fallback;
    }
    let r = u32::from_str_radix(&hex[0..2], 16).unwrap_or(0);
    let g = u32::from_str_radix(&hex[2..4], 16).unwrap_or(0);
    let b = u32::from_str_radix(&hex[4..6], 16).unwrap_or(0);
    rgb((r << 16) | (g << 8) | b).into()
}

/// TieZ-like concise timestamp: today → HH:MM, this year → MM-DD, else
/// YYYY-MM-DD.
pub fn concise_time(timestamp_ms: i64) -> String {
    let secs = timestamp_ms / 1000;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, hh, mm) = civil_parts(secs);
    let (ny, nm, nd, _, _) = civil_parts(now);
    if y == ny && m == nm && d == nd {
        return format!("{hh:02}:{mm:02}");
    }
    if y == ny {
        return format!("{m:02}-{d:02}");
    }
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's civil_from_days algorithm, no chrono dependency.
fn civil_parts(secs: i64) -> (i64, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (secs_of_day / 3600) as u32,
        ((secs_of_day % 3600) / 60) as u32,
    )
}

/// Decode a file image into a GPUI `RenderImage` (BGRA frames).
pub fn decode_thumbnail(path: &str) -> Option<Arc<gpui::RenderImage>> {
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let mut rgba = img.to_rgba8();
    for px in rgba.pixels_mut() {
        let [r, g, b, a] = px.0;
        *px = image::Rgba([b, g, r, a]); // RGBA → BGRA (GPUI expects BGRA)
    }
    Some(Arc::new(gpui::RenderImage::new(
        smallvec::smallvec![image::Frame::new(rgba)],
    )))
}

