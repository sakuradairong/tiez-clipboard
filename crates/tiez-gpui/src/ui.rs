//! Panel UI: search bar, category/tag filter bar, virtual list, cards with
//! quick actions, overlays (tag editor / clear confirm), footer.
//! TieZ-like dark/light look built on gpui-component theme tokens.


use crate::i18n::tr;
use gpui::{
    div, img, px, relative, rgb, AnyElement, Context, Div, Focusable, Hsla, SharedString, Window, prelude::*,
};
use gpui_component::input::Input;
use gpui_component::{ActiveTheme, Sizable as _, h_flex, v_flex};

use crate::model::{Category, Overlay, PanelModel};


use crate::card_layout::{for_entry, HEADER_HEIGHT, IMAGE_HEIGHT};

/// Root layout + action routing (bindings live in model::install_keybindings).
pub fn render_panel(
    model: &mut PanelModel,
    window: &mut Window,
    cx: &mut Context<PanelModel>,
) -> impl IntoElement {
    model.check_thumbnail_visibility(window, cx);
    let theme = cx.theme();
    let (background, foreground, border) = (theme.background, theme.foreground, theme.border);

    // Opaque D3D11 surfaces clear to white. Paint every pixel beneath the
    // clipped root; the native window supplies the outer rounded silhouette.
    let alpha = model.surface.tint_alpha();
    div().size_full().bg(background.opacity(alpha)).child(div()
        .id("panel-root")
        .on_action(cx.listener(PanelModel::on_dismiss))
        .on_action(cx.listener(PanelModel::on_toggle_pin_mode))
        .when(!model.desktop.open && !model.desktop.quitting && !model.settings_open, |root| root
        .on_action(cx.listener(PanelModel::on_paste_selected))
        .on_action(cx.listener(PanelModel::on_open_settings))
        .on_action(cx.listener(PanelModel::on_toggle_theme))
        .when(model.extensions.lane.is_none(), |root| root
        .on_key_down(cx.listener(PanelModel::quick_paste))
        .on_action(cx.listener(PanelModel::on_select_next))
        .on_action(cx.listener(PanelModel::on_select_prev))
        .on_action(cx.listener(PanelModel::on_page_prev))
        .on_action(cx.listener(PanelModel::on_page_next))
        .on_action(cx.listener(PanelModel::on_paste_selected_plain))
        .on_action(cx.listener(PanelModel::on_toggle_tag_only))
        .on_action(cx.listener(PanelModel::on_pin_selected))
        .on_action(cx.listener(PanelModel::on_delete_selected))
        .on_action(cx.listener(PanelModel::on_tag_editor))
        .on_action(cx.listener(PanelModel::on_move_pinned_up))
        .on_action(cx.listener(PanelModel::on_move_pinned_down))
        .on_action(cx.listener(PanelModel::on_open_default))
        .on_action(cx.listener(PanelModel::on_request_clear_history))
        )
        )
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .when(alpha >= 1., |root| root.bg(background))
        .text_color(foreground)
        .font_family("Microsoft YaHei UI")
        .border_1()
        .border_color(if model.options.border { border } else { border.opacity(0.) })
        .rounded(px(10.))
        // Reserve the native resize rim outside every page, scrollbar and list.
        .p(px(crate::win32::PANEL_RESIZE_BORDER))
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
        .child(render_header(model, cx))
        .when(model.settings_open, |root| root.when_some(model.settings_page.clone(), |root, page| root.child(page)))
        .when(!model.settings_open && !model.desktop.open, |root| root
            .when(model.extensions.lane.is_none(), |root| root
                .when(model.text_draft.is_some() && matches!(model.overlay, Overlay::None), |root| {
                    let draft = model.text_draft.as_ref().unwrap();
                    let label = if draft.error.is_some() { tr("保存失败 · 恢复正文草稿") }
                        else if draft.request.is_some() { tr("正文保存中…") } else { tr("继续编辑正文草稿") };
                    root.child(menu_item("resume-body", label, cx.theme().accent,
                        cx.listener(|m, _, w, cx| m.resume_text_edit(w, cx))))
                })
                .when(model.options.search || model.options.temporary_search || !model.query.is_empty(),
                    |root| root.child(render_search_bar(model, cx)))
                .child(render_category_bar(model, cx))
                .child(render_pinned_toggle(model, cx)))
            .child(render_main_column(model, window, cx))
            .when(model.status_hint.as_ref().is_some_and(|s| ["已更新表情收藏", "已复制到剪贴板", "接力", "失败", "异常", "不可用", "未全部", "不能", "无法", "错误", "已保留", "已更改"].iter().any(|word| s.contains(word))), |root| root.child(render_footer(model, cx))))
        .when(model.search_incomplete, |root| {
            root.child(div().px_2().py_1().text_size(px(11.)).child(tr("部分记录的标签或正文无法核对，搜索结果可能不完整。")))
        })
        .when_some(model.capture_status.clone(), |root, message| {
            root.child(div().px_2().py_1().text_size(px(11.)).child(SharedString::from(message)))
        })
        .child(render_menu(model, cx))
        .child(render_overlay(model, cx))
        .child(crate::desktop::render(model, cx)))
}

fn render_main_column(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> AnyElement {
    if model.extensions.lane.is_some() {
        crate::extensions::render_lane(model, window, cx)
    } else {
        render_list(model, cx).into_any_element()
    }
}

fn render_header(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let muted = cx.theme().secondary_foreground;
    let accent = cx.theme().accent;
    let settings_open = model.settings_open;
    let subpage = model.extensions.lane.is_some();
    let title = if settings_open { model.settings_page.as_ref().map(|p| p.read(cx).title()).unwrap_or(tr("设置")) }
        else { match model.extensions.lane {
            Some(crate::extensions::Lane::Cloud) => tr("云端同步"),
            Some(crate::extensions::Lane::Transfer) if model.extensions.chat_page.is_some() => tr("传输会话"),
            Some(crate::extensions::Lane::Transfer) => tr("局域网文件传输"),
            Some(crate::extensions::Lane::Emoji) => tr("表情包"),
            Some(crate::extensions::Lane::Ocr) => tr("图片识别"),
            None => "TieZ",
        }};
    h_flex().w_full().flex_none().h(px(38.)).px_3().gap(px(2.)).items_center()
        .when(settings_open || subpage, |row| row.child(icon_button("settings-back", "back", tr("返回"), muted, cx.listener(|m, _, w, cx| {
            if m.settings_open { m.settings_back(w, cx); } else { m.on_dismiss(&crate::model::DismissPanel, w, cx); }
        }))))
        .child(div().id("panel-drag-title").flex_1().h_full().flex().items_center()
            .window_control_area(gpui::WindowControlArea::Drag)
            .text_size(px(14.)).min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
        .child(icon_button("pin-mode", "pin", tr("钉住窗口 · Alt+Shift+N"), if model.pinned_mode { accent } else { muted }, cx.listener(|m, _, w, cx| m.on_toggle_pin_mode(&crate::model::TogglePinModeAct, w, cx))))
        .when(!settings_open && !subpage, |row| row
            .child(icon_button("clear-history", "trash", tr("清空历史（保留置顶与标签） · Ctrl+Shift+Del"), muted, cx.listener(|m, _, w, cx| m.on_request_clear_history(&crate::model::RequestClearHistoryAct, w, cx))))
            .when(!model.options.search, |row| row.child(icon_button("search-toggle", "search", tr("显示或收起搜索栏"), muted, cx.listener(|m, _, _, cx| {
                m.options.temporary_search = !m.options.temporary_search;
                cx.notify();
            }))))
            .when(model.options.tags, |row| row.child(icon_button("tags", "tag", tr("标签管理"), muted, cx.listener(|m, _, w, cx| m.open_tag_manager(w, cx)))))
            .when(model.extensions.emoji_enabled, |row| row.child(icon_button("emoji", "smile", tr("表情包"), muted, cx.listener(|m, _, _, cx| { m.extensions_from_settings = false; m.toggle_lane(crate::extensions::Lane::Emoji, cx); }))))
            .child(icon_button("panel-tools", "more", tr("更多工具"), if model.tools_open { accent } else { muted },
                cx.listener(|m, _, w, cx| m.open_tools(w, cx))))
            .child(icon_button("settings", "settings", tr("设置 · Alt+S"), muted, cx.listener(|m, _, w, cx| m.on_open_settings(&crate::model::OpenSettingsAct, w, cx)))))
        .when(!settings_open && model.extensions.transfer.enabled
            && model.extensions.lane == Some(crate::extensions::Lane::Emoji), |row| row
            .child(icon_button("emoji-chat", "chat", tr("局域网文件传输"), muted,
                cx.listener(|m, _, _, cx| m.toggle_lane(crate::extensions::Lane::Transfer, cx)))))
        .child(icon_button("panel-close", "close", tr("隐藏面板 · Esc"), muted, cx.listener(|m, _, _, cx| m.hide_panel(cx))))
}

fn render_search_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let input = model.input.clone();
    let theme = cx.theme().clone();
    h_flex().w_full().flex_none().px_3().pb_2().gap_1().items_center()
        .child(div().id("search-box").flex_1().min_w_0().rounded(px(model.customization.corner_radius.unwrap_or(8.)))
            .border_1().border_color(theme.border.opacity(0.65)).bg(theme.input).px_2()
            .capture_any_mouse_down(cx.listener(|m, event: &gpui::MouseDownEvent, _, cx| {
                if event.button == gpui::MouseButton::Left { m.activate_for_input(cx); }
            }))
            .child(h_flex().w_full().items_center().gap_1()
                .child(gpui::svg().path("ui/search.svg").size(px(14.)).text_color(theme.muted_foreground))
                .when(model.tag_only, |row| row.child(div().flex_none().text_size(px(10.)).text_color(theme.accent).child(tr("仅标签"))))
                .child(Input::new(&input).small().flex_1().min_w_0())))
        .when(!model.query.is_empty(), |row| row.child(icon_button("search-clear", "close", tr("清空搜索"), theme.muted_foreground, cx.listener(|m, _, w, cx| m.clear_search(w, cx)))))
}

fn render_pinned_toggle(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> impl IntoElement {
    let count = model.pinned_count;
    let color = cx.theme().muted_foreground;
    keyboard_button(h_flex().id("pinned-group").w_full().flex_none().px_3().h(px(26.)).gap_1().items_center()
        .cursor_pointer().text_size(px(11.)).text_color(cx.theme().muted_foreground)
        .border_1().border_color(color.opacity(0.0))
        .hover(|s| s.bg(cx.theme().secondary.opacity(0.5))), cx.theme().accent,
        cx.listener(|m, _, _, cx| {
            m.pinned_collapsed = !m.pinned_collapsed;
            m.save_flag("app.pinned_collapsed", m.pinned_collapsed, cx);
            m.recompute_filtered(cx);
            cx.notify();
        }))
        .child(gpui::svg().path(if model.pinned_collapsed { "ui/chevron-right.svg" } else { "ui/chevron-down.svg" }).size(px(12.)).text_color(color))
        .child(tr("置顶"))
        .child(div().px_1().rounded_full().bg(cx.theme().accent.opacity(0.16)).text_color(cx.theme().accent).text_size(px(9.)).child(SharedString::from(count.to_string())))
}

pub(crate) fn icon_button(id: &'static str, icon: &'static str, label: &'static str, color: Hsla,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
    keyboard_button(div().id(id).flex_none().size(px(26.)).flex().items_center().justify_center()
        .rounded(px(6.)).bg(color.opacity(0.06)).text_color(color).cursor_pointer()
        .border_1().border_color(color.opacity(0.0))
        .hover(|s| s.bg(color.opacity(0.13)))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(label).build(window, cx)), color, listener)
        .child(gpui::svg().path(SharedString::from(format!("ui/{icon}.svg"))).size(px(15.)).text_color(color))
        .into_any_element()
}

fn card_button(id: &'static str, icon: &'static str, label: &'static str, color: Hsla,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
    keyboard_button(div().id(id).size(px(18.)).flex_none().flex().items_center().justify_center()
        .rounded(px(4.)).border_1().border_color(color.opacity(0.0)).cursor_pointer()
        .hover(|s| s.bg(color.opacity(0.15)))
        .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(label).build(w, cx)), color, listener)
        .child(gpui::svg().path(SharedString::from(format!("ui/{icon}.svg"))).size(px(12.)).text_color(color)).into_any_element()
}

fn type_icon(kind: &str) -> &'static str {
    match kind { "image" => "ui/image.svg", "url" => "ui/link.svg", "file" => "ui/file.svg",
        "code" => "ui/code.svg", "video" => "ui/video.svg", _ => "ui/text.svg" }
}

/// All custom buttons share Tab focus, a visible focus ring and Enter/Space.
/// Keyboard activation invokes the same UI callback; it sends no OS input.
pub(crate) fn keyboard_button(
    element: gpui::Stateful<Div>, color: Hsla,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let listener = std::rc::Rc::new(listener);
    let keyboard = listener.clone();
    let enter = listener.clone();
    element.focusable().focus_visible(|s| s.border_color(color))
        // GPUI dispatches matching key bindings before raw on_key_down.
        // Consume the panel's global Enter action at the focused button,
        // otherwise it pastes the selected row before this callback runs.
        .on_action(move |_: &crate::model::PasteSelected, window, cx| {
            cx.stop_propagation(); window.prevent_default();
            enter(&gpui::MouseDownEvent::default(), window, cx);
        })
        .on_action(|_: &crate::model::PasteSelectedPlain, _, cx| cx.stop_propagation())
        .on_key_down(move |ev, window, cx| {
            if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                cx.stop_propagation();
                window.prevent_default();
                if !ev.is_held { keyboard(&gpui::MouseDownEvent::default(), window, cx); }
            }
        })
        .on_mouse_down(gpui::MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation(); listener(ev, window, cx);
        })
}

fn render_category_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme();
    let accent = theme.accent;
    let muted = theme.muted_foreground;

    let mut row = h_flex()
        .id("category-bar")
        .w_full().min_w_0()
        .px_3()
        .pb_2()
        .gap_1()
        .overflow_x_scroll()
        .track_scroll(&model.category_scroll)
        .on_scroll(cx.listener(|m, event: &gpui::ScrollEvent, _, cx| {
            let delta = event.delta.pixel_delta(px(20.));
            if delta.x == px(0.) && delta.y != px(0.) {
                let handle = &m.category_scroll;
                let mut offset = handle.offset();
                offset.x = (offset.x + delta.y).clamp(-handle.max_offset().x.max(px(0.)), px(0.));
                handle.set_offset(offset); cx.stop_propagation(); cx.notify();
            }
        }))
        .flex_none();

    let categories = [
        Category::All,
        Category::Text,
        Category::Image,
        Category::File,
        Category::Url,
        Category::Code,
        Category::Video,
        Category::RichText,
        Category::Pinned,
    ];
    for category in categories {
        let active = model.category == category;
        let c = category.clone();
        let label = tr(category.label()).to_string();
        row = row.child(
            keyboard_button(div()
                .id(SharedString::from(format!("cat-{label}"))).flex_none()
                .cursor_pointer()
                .px_2()
                .py_0p5()
                .rounded_full().border_1().border_color(theme.border.opacity(0.65))
                .text_size(px(11.))
                .when(active, |d| {
                    d.text_color(rgb(0x08111e))
                        .bg(accent)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!active, |d| d.text_color(muted))
                .hover(|s| s.bg(accent.opacity(0.25))), accent,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.set_category(if this.category == c { Category::All } else { c.clone() }, cx);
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
            keyboard_button(div()
                .id(SharedString::from(format!("tag-{tag}"))).flex_none()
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
                .hover(|s| s.bg(color.opacity(0.14))), accent,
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

fn render_list(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let count = model.filtered.len();
    let content_height = model.list_content_height();

    div().id("entry-list-viewport")
        .on_scroll(cx.listener(|m, event: &gpui::ScrollEvent, w, cx| {
            if m.options.search || !m.query.is_empty() || m.input.read(cx).is_composing()
                || m.input.read(cx).focus_handle(cx).is_focused(w) && m.editing_panel { return; }
            let delta = event.delta.pixel_delta(px(20.)).y;
            if delta > px(0.) && m.scroll.logical_scroll_top().item_ix == 0 {
                m.options.temporary_search = true;
            } else if delta < px(0.) {
                m.options.temporary_search = false;
            }
            cx.notify();
        }))
        .capture_any_mouse_up(cx.listener(|m, event: &gpui::MouseUpEvent, _, cx| {
            if event.button == gpui::MouseButton::Left { m.load_more_for_viewport(cx); }
        }))
        .on_drag_move::<PinnedDrag>(cx.listener(|m, event: &gpui::DragMoveEvent<PinnedDrag>, _, cx| {
            m.pin_drag_edge(event.event.position, cx);
        }))
        .w_full().relative()
        .flex_1()
        .min_h_0()
        .px_1()
        .py_1()
        .overflow_hidden()
        .child(
            gpui::list(model.scroll.clone(),
                cx.processor(|this, row, window, cx| render_card(this, row, window, cx)))
            .size_full(),
        )
        .child(gpui_component::scroll::Scrollbar::vertical(&model.scroll))
        .when(model.options.to_top && model.scroll.logical_scroll_top().item_ix > 2, |d| {
            d.child(div().absolute().bottom(px(8.)).right(px(15.))
                .child(keyboard_button(div().id("list-top").bg(theme.secondary).rounded(px(8.))
                    .text_size(px(11.)).px_2().py_1().cursor_pointer().block_mouse_except_scroll(),
                    theme.accent, cx.listener(|m, _, _, cx| {
                        m.selected = 0;
                        m.scroll.scroll_to(gpui::ListOffset::default());
                        cx.notify();
                    })).child(tr("↑ 回到顶部"))))
        })
        // Only the unused tail is a caption hitbox. An occluding full-list
        // layer would suppress ListState wheel handling and row drop targets.
        // Row heights come from the existing geometry cache, never measuring
        // offscreen entries. A tail beyond the viewport is simply clipped.
        .when(count > 0, |d| d.child(div().id("list-tail-drag").absolute()
            .top(px(content_height + 4.)).bottom(px(4.)).left(px(4.)).right(px(8.))
            .window_control_area(gpui::WindowControlArea::Drag)))
        .when(count == 0, |d| {
            let empty = if model.loading { tr("加载中…") } else { if model.query.is_empty() { tr("还没有内容，复制文字或图片即可开始") } else { tr("没有找到内容，试试更短的关键词") } };
            d.child(
                v_flex().id("empty-list-drag").window_control_area(gpui::WindowControlArea::Drag)
                    .absolute().inset_0().px_4()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .text_color(muted)
                    .child(SharedString::from(empty)),
            )
        })
}

fn render_card(model: &mut PanelModel, row: usize, window: &Window, cx: &mut Context<PanelModel>) -> AnyElement {
    let Some(&index) = model.filtered.get(row) else { return div().into_any_element(); };
    let is_image = model.entries[index].content_type == "image";
    let hidden = tiez_core::database::has_sensitive_tag(&model.entries[index].tags);
    let icon = model.source_icon(index, cx);
    let thumbnail = if is_image && !hidden { model.thumbnail(index, window, cx) } else { None };
    let entry = &model.entries[index];
    let code = entry.is_code_placeholder();
    let theme = cx.theme().clone();
    let selected = row == model.selected && model.selection_ready();
    let layout = for_entry(entry, model.item_font_size, model.tag_font_size);
    let id = entry.id;
    let pinned = entry.is_pinned;
    let drop_target = model.pin_drop_target.filter(|(target, _)| *target == id);
    let mut body = v_flex().id(SharedString::from(format!("card-body-{id}")))
        .w_full().h(px(layout.body_height)).flex_none().min_w_0().overflow_hidden().cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |m, _, w, cx| {
            if m.select_entry(id) { m.paste_selected(true, w, cx); }
        }));
    if code {
        body = body.child(div().w_full().min_w_0().truncate()
            .text_size(px(model.item_font_size as f32)).text_color(theme.foreground)
            .child(tr("验证码 · 点击直接输入")));
    } else if hidden {
        body = body.child(div().w_full().min_w_0().truncate()
            .text_size(px(model.item_font_size as f32)).text_color(theme.muted_foreground)
            .child(SharedString::from(model.options.mask.preview(entry))));
    } else if is_image {
        body = body.child(div().w_full().h_full().max_h(px(IMAGE_HEIGHT)).overflow_hidden().flex().items_center()
            .when_some(thumbnail.clone().flatten(), |d, image| {
                let size = image.size(0);
                let width = IMAGE_HEIGHT * i32::from(size.width).max(1) as f32 / i32::from(size.height).max(1) as f32;
                d.child(img(image).h(px(IMAGE_HEIGHT)).w(px(width)).max_w_full().object_fit(gpui::ObjectFit::Contain))
            })
            .when(thumbnail.as_ref().is_none_or(Option::is_none), |d| d.text_size(px(12.)).text_color(theme.muted_foreground)
                .child(if thumbnail.is_some() { tr("图片 · 无法读取预览") } else { tr("图片 · 正在准备预览") })));
    } else {
        for line in entry.preview.lines().take(layout.text_lines) {
            body = body.child(div().w_full().min_w_0().truncate().text_size(px(model.item_font_size as f32))
                .h(px((model.item_font_size as f32 * 1.35).ceil())).flex_none()
                .line_height(relative(1.35)).child(SharedString::from(line.to_string())));
        }
    }
    let tags = entry.tags.iter().take(2).map(|t| format!("#{t}")).collect::<Vec<_>>().join("  ");
    div().id(SharedString::from(format!("card-row-{id}"))).group("card")
        .w_full().h(px(layout.height)).pb_1().relative()
        .track_focus(model.row_focus.get(&id).expect("virtual row focus"))
        .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |m, _, _, cx| {
            cx.stop_propagation();
            if !code { m.open_entry_menu(id, cx); }
        }))
        .when(pinned, |card| card
            .on_drop(cx.listener(move |m, drag: &PinnedDrag, window, cx| {
                let current_row = m.row_for_entry(id);
                let after = current_row.and_then(|r| m.scroll.bounds_for_item(r))
                    .is_some_and(|bounds| window.mouse_position().y >= bounds.center().y);
                m.drop_pinned(drag.id, id, after, cx);
            })))
        .on_hover(cx.listener(move |m, hovered: &bool, _, cx| {
            if *hovered {
                if let Some(current) = m.row_for_entry(id) { m.hover_preview_started(current, cx); }
            } else { m.hover_preview_ended(cx); }
        }))
        .child(v_flex().w_full().h_full().min_w_0().px_3().py_1().rounded(px(model.customization.corner_radius.unwrap_or(9.)))
            .border_1().border_color(if selected { theme.accent.opacity(0.5) } else { theme.border.opacity(0.45) })
            .bg(if selected { theme.secondary_hover } else { theme.secondary })
            .hover(|s| s.bg(theme.secondary_hover))
            .child(h_flex().w_full().h(px(HEADER_HEIGHT)).flex_none().gap_1().items_center()
                .when(pinned, |header| header.child(pin_grip(id, !model.pin_reorder_pending, cx)))
                .child(match icon {
                    Some(image) => img(image).size(px(14.)).flex_none().into_any_element(),
                    None => gpui::svg().path(type_icon(&entry.content_type)).size(px(14.))
                        .text_color(theme.muted_foreground).into_any_element(),
                })
                .child(div().flex_1().min_w_0())
                .when(code, |row| row.child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr("5 分钟内有效"))))
                .when(!code, |row| row
                .when(matches!(entry.content_type.as_str(), "text" | "rich_text"), |row| row.child(card_button("act-plain", "copy", tr("纯文本粘贴 · Shift+Enter"), theme.muted_foreground, cx.listener(move |m, _, w, cx| { if m.select_entry(id) { m.paste_selected(false, w, cx); } }))))
                .child(card_button("act-open", "external-link", if model.options.choose_app(entry) { tr("选择打开程序 · Alt+D") }
                    else { tr("使用默认程序打开 · Alt+D") }, theme.muted_foreground, cx.listener(move |m, _, w, cx| { if m.select_entry(id) { m.on_open_default(&crate::model::OpenDefaultAct, w, cx); } })))
                .child(card_button("act-pin", "pin", tr("置顶 / 取消置顶 · Alt+P"), if pinned { theme.accent } else { theme.muted_foreground }, cx.listener(move |m, _, w, cx| {
                    if m.select_entry(id) { m.on_pin_selected(&crate::model::PinSelectedAct, w, cx); }
                })))
                .child(card_button("act-tag", "tag", tr("管理条目标签 · Alt+G"), theme.muted_foreground, cx.listener(move |m, _, w, cx| { if m.select_entry(id) { m.on_tag_editor(&crate::model::TagEditorAct, w, cx); } })))
                .when(is_image, |row| row.child(card_button("act-ocr", "scan", tr("识别图片文字"), theme.muted_foreground, cx.listener(move |m, _, _, cx| { if m.select_entry(id) { m.recognize_selected(cx); } }))))
                )
                .child(card_button("act-delete", "close", tr("删除条目（需要确认） · Alt+X"), theme.muted_foreground, cx.listener(move |m, _, w, cx| { if m.select_entry(id) { m.on_delete_selected(&crate::model::DeleteSelectedAct, w, cx); } })))
                .when(!code, |row| row.child(card_button("act-more", "more", tr("更多操作"), theme.muted_foreground, cx.listener(move |m, _, _, cx| { m.open_entry_menu(id, cx) }))))
                .child(div().flex_none().w(px(46.)).text_right().text_size(px(10.)).text_color(theme.muted_foreground).child(SharedString::from(relative_time(entry.timestamp)))))
            .child(div().h(px(4.)).flex_none())
            .child(body)
            .when(!tags.is_empty(), |d| d.child(div().w_full().h(px(layout.tag_height)).flex_none().truncate().text_size(px(model.tag_font_size as f32))
                .text_color(theme.muted_foreground).child(SharedString::from(tags)))))
        .when_some(drop_target, |card, (_, after)| card.child(div().absolute().left(px(8.)).right(px(8.)).h(px(2.))
            .when(after, |line| line.bottom(px(3.)))
            .when(!after, |line| line.top_0()).bg(theme.accent)))
        .into_any_element()
}

#[derive(Clone)]
struct PinnedDrag { id: i64 }

struct PinDragPreview;
impl gpui::Render for PinDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().px_3().py_2().rounded(px(8.)).bg(cx.theme().popover).text_color(cx.theme().foreground)
            .text_size(px(12.)).child(tr("调整置顶顺序"))
    }
}

fn pin_grip(id: i64, enabled: bool, cx: &Context<PanelModel>) -> AnyElement {
    let weak = cx.entity().downgrade();
    let color = cx.theme().muted_foreground;
    div().id("pin-grip").size(px(18.)).flex_none().flex().items_center().justify_center()
        .occlude().rounded(px(4.)).opacity(if enabled { 1.0 } else { 0.4 })
        .when(enabled, |grip| grip.cursor_pointer().hover(|s| s.bg(color.opacity(0.12))))
        .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new(tr("拖动调整置顶顺序 · Alt+↑/↓")).build(window, cx))
        .when(enabled, |grip| grip.on_drag(PinnedDrag { id }, move |drag, _, window, cx| {
            let _ = weak.update(cx, |m, cx| {
                m.start_pin_drag(drag.id, cx); m.pin_drag_edge(window.mouse_position(), cx);
            });
            cx.new(|_| PinDragPreview)
        }))
        .child(gpui::svg().path("ui/grip.svg").size(px(13.)).text_color(color))
        .into_any_element()
}

fn relative_time(ms: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(ms);
    let minutes = now.saturating_sub(ms).max(0) / 60_000;
    if minutes < 1 { tr("<1分钟").into() } else if minutes < 60 { format!("{minutes}{}", tr("分钟前")) }
    else if minutes < 1440 { format!("{}{}", minutes / 60, tr("小时前")) } else { format!("{}{}", minutes / 1440, tr("天前")) }
}

fn render_menu(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    if !model.tools_open && model.action_menu.is_none() { return div().into_any_element(); }
    let theme = cx.theme().clone();
    let mut menu = v_flex().w_full().gap_1();
    if model.tools_open {
        let search = if model.tag_only { tr("取消仅搜索标签") } else { tr("仅搜索标签") };
        menu = menu.child(menu_item("tool-tag", search, theme.accent, cx.listener(|m, _, w, cx| {
                m.tools_open = false;
                m.on_toggle_tag_only(&crate::model::ToggleTagOnlyAct, w, cx);
            })))
            .child(menu_item("tool-theme", tr("切换明暗主题"), theme.accent, cx.listener(|m, _, w, cx| { m.tools_open = false; m.on_toggle_theme(&crate::model::ToggleThemeAct, w, cx); })))
            .child(menu_item("tool-desktop", tr("桌面、托盘与更新"), theme.accent, cx.listener(|m, _, w, cx| { m.tools_open = false; crate::desktop::dispatch(m, crate::desktop::UiEvent::OpenDesktopSettings, w, cx); })))
            .child(menu_item("tool-clear", tr("清空历史…"), theme.accent, cx.listener(|m, _, w, cx| { m.tools_open = false; m.on_request_clear_history(&crate::model::RequestClearHistoryAct, w, cx); })));
        for (id, title, lane) in [("tool-cloud", tr("云端同步"), crate::extensions::Lane::Cloud), ("tool-transfer", tr("局域网传输"), crate::extensions::Lane::Transfer), ("tool-emoji", tr("表情包"), crate::extensions::Lane::Emoji)] {
            if lane == crate::extensions::Lane::Emoji && !model.extensions.emoji_enabled { continue; }
            menu = menu.child(menu_item(id, title, theme.accent, cx.listener(move |m, _, _, cx| { m.tools_open = false; m.extensions_from_settings = false; m.toggle_lane(lane, cx); })));
        }
        if let Some(target) = model.selected_image_target() {
            menu = menu.child(menu_item("tool-ocr", tr("识别所选图片"), theme.accent,
                cx.listener(move |m, _, _, cx| {
                    if !m.tools_open { return; }
                    m.tools_open = false;
                    if m.selected_image_target() == Some(target) { m.recognize_entry(target.id, cx); }
                    cx.notify();
                })));
        }
    } else if let Some(target) = model.action_menu.filter(|target| model.target_is_current(*target)) {
        let entry = model.entries.iter().find(|e| e.id == target.id);
        let ask = entry.is_some_and(|e| model.options.choose_app(e));
        menu = menu.child(menu_item("menu-open", if ask { tr("使用系统默认程序打开") } else { tr("使用默认程序打开    Alt+D") }, theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.open_file_for(target, crate::ops::OpenMode::System, cx); } cx.notify();
            })))
            .when(entry.is_some_and(crate::panel_options::can_choose), |menu| menu.child(menu_item("menu-choose",
                if ask { tr("选择打开程序…    Alt+D") } else { tr("选择其他程序打开…") }, theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.open_file_for(target, crate::ops::OpenMode::Choose, cx); }
                cx.notify();
            }))))
            .when(model.entries.iter().any(|e| e.id == target.id && e.is_external && matches!(
                e.content_type.as_str(), "file" | "folder" | "directory" | "video" | "image"
            )), |menu| menu.child(menu_item("menu-reveal", tr("在文件夹中定位首个文件"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.open_file_for(target, crate::ops::OpenMode::Reveal, cx); }
                cx.notify();
            }))))
            .child(menu_item("menu-copy", tr("复制到剪贴板"), theme.accent, cx.listener(move |m, _, _, cx| m.copy_or_edit(target, false, cx))))
            .when(model.ai_enabled && model.entries.iter().any(|e| e.id == target.id
                && tiez_core::database::is_text_type(&e.content_type)
                && !tiez_core::database::has_sensitive_tag(&e.tags)), |menu| {
                menu.child(menu_item("menu-ai", tr("AI 助手 · 确认发送内容…"), theme.accent,
                    cx.listener(move |m, _, _, cx| m.open_assistant(target, cx))))
            })
            .when(model.entries.iter().any(|e| e.id == target.id && matches!(e.content_type.as_str(), "text" | "code")), |menu| {
                menu.child(menu_item("menu-edit", tr("编辑正文"), theme.accent, cx.listener(move |m, _, _, cx| m.copy_or_edit(target, true, cx))))
            })
            .child(menu_item("menu-plain", tr("纯文本粘贴    Shift+Enter"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.paste_target_entry(target, false, cx); } cx.notify();
            })))
            .child(menu_item("menu-tag", tr("管理标签             Alt+G"), theme.accent, cx.listener(move |m, _, w, cx| {
                if m.take_menu_target(target) { m.open_tag_editor_for(target, w, cx); } cx.notify();
            })))
            .child(menu_item("menu-up", tr("置顶条目上移      Alt+↑"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.move_pinned_entry(target.id, true, cx); } cx.notify();
            })))
            .child(menu_item("menu-down", tr("置顶条目下移      Alt+↓"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.move_pinned_entry(target.id, false, cx); } cx.notify();
            })))
            .when(model.extensions.emoji_enabled && model.entries.iter().any(|e| e.id == target.id && e.content_type == "image"), |menu| {
                menu.child(menu_item("menu-collect", tr("收藏为表情"), theme.accent, cx.listener(move |m, _, _, cx| {
                    if m.take_menu_target(target) {
                        m.post_ext(crate::extensions::Request::EmojiCollect { id: target.id });
                    }
                    cx.notify();
                })))
            })
            .child(menu_item("menu-ocr", tr("图片文字识别"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.recognize_entry(target.id, cx); } cx.notify();
            })))
            .child(menu_item("menu-delete", tr("删除条目             Alt+X"), theme.accent, cx.listener(move |m, _, _, cx| {
                if m.take_menu_target(target) { m.open_delete_for(target, cx); } cx.notify();
            })));
    }
    div().absolute().inset_0().occlude().bg(theme.background.opacity(0.35))
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, _, cx| { m.tools_open = false; m.action_menu = None; cx.notify(); }))
        .child(div().absolute().top(px(38.)).bottom(px(8.)).right(px(10.)).w(px(236.))
            .child(div().w_full().max_h_full().id("menu-scroll").overflow_y_scroll().p_2().rounded(px(10.)).border_1().border_color(theme.border)
            .bg(theme.popover).text_color(theme.foreground)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(menu)))
        .into_any_element()
}

fn menu_item(id: &'static str, label: &'static str, color: Hsla,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static) -> AnyElement {
    keyboard_button(div().id(id).w_full().px_3().py_2().rounded(px(6.)).text_size(px(12.)).cursor_pointer()
        .border_1().border_color(gpui::white().opacity(0.0))
        .hover(|s| s.bg(color.opacity(0.12))), color, listener)
        .child(label).into_any_element()
}

fn render_footer(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> Div {
    let theme = cx.theme();
    let (border, secondary, muted) = (theme.border, theme.secondary, theme.muted_foreground);
    let hint = model.status_hint.clone().unwrap_or_default();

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
        .child(div().flex_1().min_w_0().child(SharedString::from(hint)))
        .child(icon_button("dismiss-error", "close", "关闭提示", muted, cx.listener(|m, _, _, cx| { m.status_hint = None; cx.notify(); })))

}

// ---------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------

fn render_overlay(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    match &model.overlay {
        Overlay::None => div().into_any_element(),
        Overlay::Assistant(view) => render_assistant(view, cx),
        Overlay::TextLoading { .. } => overlay_backdrop(cx).p_3().child(tr("正在读取正文…")).into_any_element(),
        Overlay::TextEditor => {
            let Some(draft) = &model.text_draft else { return div().into_any_element(); };
            let saving = draft.request.is_some();
            let input = &draft.input;
            let error = &draft.error;
            let accent = cx.theme().accent;
            overlay_backdrop(cx).p_3().gap_2()
                .child(div().text_size(px(14.)).child(tr("编辑正文")))
                .when(draft.expected.entry.id > 0,
                    |root| root.child(div().text_size(px(11.)).child(tr("同步按内容合并。其他设备可能保留旧版，等价内容可能不更新。"))))
                .child(div().text_size(px(11.)).child(tr("Esc 暂收，草稿仅保留到本次退出。")))
                .child(div().flex_1().min_h_0().child(gpui_component::input::Textarea::new(input)
                    .h(relative(1.)).disabled(saving)))
                .when_some(error.clone(), |root, e| root.child(div().text_size(px(12.)).child(SharedString::from(e))))
                .child(menu_item("save-body", if saving { tr("正在保存…") } else { tr("保存正文") }, accent,
                    cx.listener(|m, _, _, cx| m.save_text_edit(cx))))
                .when(!saving, |root| root.child(menu_item("cancel-body", tr("放弃草稿"), accent,
                    cx.listener(|m, _, _, cx| {
                        if m.text_draft.as_ref().is_some_and(|draft| draft.request.is_none()) {
                            m.text_draft = None;
                            m.overlay = Overlay::None;
                            cx.notify();
                        }
                    }))))
                .into_any_element()
        }
        Overlay::TagEditorLoading { .. } => overlay_backdrop(cx).p_3().child(tr("正在读取标签…")).into_any_element(),
        Overlay::TagEditor { .. } => render_tag_editor_overlay(model, cx).into_any_element(),
        Overlay::ConfirmClear => render_confirm_clear_overlay(model, cx).into_any_element(),
        Overlay::ConfirmDelete { .. } => render_confirm_delete(model, cx),
        Overlay::TagManager { .. } => render_tag_manager(model, cx),
    }
}

fn render_assistant(view: &crate::assistant::View, cx: &mut Context<PanelModel>) -> AnyElement {
    use crate::assistant::Stage;
    let token = view.token;
    let accent = cx.theme().accent;
    let mut body = v_flex().id("assistant-body").overflow_y_scroll().flex_1().min_h_0().gap_2().text_size(px(12.));
    match &view.stage {
        None => body = body.child(tr("正在处理…关闭可取消等待，已发出的内容无法撤回。")),
        Some(Err(message)) => body = body.child(SharedString::from(message.clone())),
        Some(Ok(Stage::Prepared { origin, choices })) => {
            body = body.child(tr("点选任务即向对应服务发送下方正文。请先核对内容和地址。"));
            for (index, choice) in choices.iter().enumerate() {
                let lang = if matches!(choice.task, crate::assistant::Task::Translate) {
                    format!(" · {}", choice.language)
                } else { String::new() };
                body = body.child(v_flex().flex_none().w_full().gap_1()
                    .child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(format!("{}{}\n{}", choice.profile.model, lang, choice.profile.base_url))))
                    .child(menu_item(choice.task.key(), tr(choice.task.title()), accent, cx.listener(move |m, _, _, cx| {
                        m.send_assistant(token, index, cx);
                    }))));
            }
            body = body.child(div().flex_none().p_2().rounded_md().bg(cx.theme().secondary)
                .child(SharedString::from(origin.text().to_owned())));
        }
        Some(Ok(Stage::Finished(output))) => {
            body = body.child(menu_item("copy-answer", tr("复制结果"), accent, cx.listener(move |m, _, _, cx| m.use_answer(token, false, cx))))
                .child(menu_item("paste-answer", tr("粘贴到目标窗口"), accent, cx.listener(move |m, _, _, cx| m.use_answer(token, true, cx))))
                .child(div().flex_none().p_2().rounded_md().bg(cx.theme().secondary)
                    .child(SharedString::from(output.text.clone())));
        }
    }
    overlay_backdrop(cx).p_3().gap_2()
        .child(div().text_size(px(14.)).child(SharedString::from(format!("{} · #{}", tr("AI 助手"), view.id))))
        .child(body)
        .child(menu_item("ai-close", if view.stage.is_none() { tr("取消 · Esc") } else { tr("关闭 · Esc") }, accent,
            cx.listener(move |m, _, _, cx| {
                if matches!(&m.overlay, Overlay::Assistant(v) if v.token == token) {
                    m.overlay = Overlay::None;
                    cx.notify();
                }
            }))).into_any_element()
}

fn overlay_backdrop(cx: &Context<PanelModel>) -> Div {
    let theme = cx.theme();
    div()
        .absolute()
        .inset_0().occlude()
        .bg(theme.background.opacity(0.96))
        .flex()
        .flex_col()
        .rounded(px(10.))
}

fn render_confirm_delete(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let Overlay::ConfirmDelete { target, token, snapshot } = &model.overlay else { return div().into_any_element(); };
    let (target, token) = (*target, *token);
    let root = overlay_backdrop(cx).justify_center().p_4().gap_3()
        .child(div().text_size(px(14.)).child(SharedString::from(format!("{} #{}", tr("确认删除这一条记录？"), target.id))))
        .child(menu_item("delete-cancel", tr("取消 · Esc"), cx.theme().accent, cx.listener(|m, _, _, cx| { m.overlay = Overlay::None; cx.notify(); })));
    let Some(snapshot) = snapshot else {
        return root.child(div().text_size(px(12.)).child(tr("正在核对待删除条目…"))).into_any_element();
    };
    let entry = &snapshot.entry;
    let preview: String = if snapshot.protected() { model.options.mask.preview(entry) }
        else { entry.preview.chars().take(100).collect() };
    let summary = if preview.trim().is_empty() { type_name(&entry.content_type).to_string() } else { preview };
    let protected = entry.is_pinned || !entry.tags.is_empty();
    root.child(div().text_size(px(12.)).truncate().child(SharedString::from(summary)))
        .child(div().text_size(px(12.)).child(if protected { tr("这条记录已置顶或带标签。确认后将删除记录及其托管附件，无法撤销。") } else { tr("确认后将删除记录及其托管附件，无法撤销。") }))
        .child(menu_item("delete-confirm", tr("确认删除 · Enter"), cx.theme().accent, cx.listener(move |m, _, _, cx| m.confirm_delete(target, token, cx))))
        .into_any_element()
}

fn render_tag_manager(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let Overlay::TagManager { input, editing, deleting } = &model.overlay else { return div().into_any_element(); };
    let input = input.clone();
    let editing = editing.clone();
    let deleting = deleting.clone();
    let accent = cx.theme().accent;
    let mut root = overlay_backdrop(cx).p_3().gap_2()
        .child(h_flex().items_center()
            .child(div().id("tag-manager-title").flex_1().window_control_area(gpui::WindowControlArea::Drag).child(tr("标签管理")))
            .child(icon_button("tag-manager-close", "close", tr("返回 · Esc"), accent, cx.listener(|m, _, _, cx| { m.overlay = Overlay::None; cx.notify(); }))));
    if let Some(hint) = model.status_hint.as_ref().filter(|s| s.contains("失败")) { root = root.child(div().text_size(px(12.)).child(SharedString::from(hint.clone()))); }
    if model.tag_loading() { return root.child(div().text_size(px(12.)).child(tr("正在读取标签版本…"))).into_any_element(); }
    if model.tag_saving() { return root.child(div().text_size(px(12.)).child(tr("正在保存标签…"))).into_any_element(); }
    if let Some(name) = deleting {
        return root.child(div().text_size(px(12.)).child(SharedString::from(format!("“{name}”\n{}", tr("删除此标签也会永久删除全部关联记录（含置顶）及受管附件。")))))
            .child(menu_item("tag-delete-cancel", tr("取消删除"), accent, cx.listener(|m, _, _, cx| { if let Overlay::TagManager { deleting, .. } = &mut m.overlay { *deleting = None; } cx.notify(); })))
            .child(menu_item("tag-delete-confirm", tr("确认删除标签及记录 · Enter"), accent, cx.listener(|m, _, w, cx| m.on_paste_selected(&crate::model::PasteSelected, w, cx))))
            .into_any_element();
    }
    root = root.child(div().occlude().capture_any_mouse_down(cx.listener(|m, e: &gpui::MouseDownEvent, _, cx| { if e.button == gpui::MouseButton::Left { m.activate_for_input(cx); } }))
            .child(Input::new(&input).small()))
        .child(menu_item("tag-save", if editing.is_some() { tr("保存重命名 · Enter") } else { tr("新建标签 · Enter") }, accent, cx.listener(|m, _, w, cx| m.on_paste_selected(&crate::model::PasteSelected, w, cx))));
    let mut items = v_flex().id("all-tags-scroll").flex_1().min_h_0().overflow_y_scroll().gap_1();
    let mut tags: Vec<_> = model.tags_info.iter().collect();
    tags.sort_by(|a, b| a.0.cmp(b.0));
    if tags.is_empty() { items = items.child(div().text_size(px(12.)).child(tr("还没有标签，可先新建一个。"))); }
    for (index, (name, count)) in tags.into_iter().enumerate() {
        let filter = name.clone(); let rename = name.clone(); let delete = name.clone();
        let mut row = h_flex().id(SharedString::from(format!("manage-tag-{index}"))).items_center().gap_1()
            .child(keyboard_button(div().id("tag-filter").flex_1().min_w_0().truncate().cursor_pointer().border_1().border_color(accent.opacity(0.0)), accent,
                cx.listener(move |m, _, _, cx| { m.overlay = Overlay::None; m.set_category(Category::Tag(filter.clone()), cx); }))
                .text_color(tag_color(&model.tag_colors, name, accent)).child(SharedString::from(format!("{name}  {count}"))))
            .child(card_button("tag-rename", "edit", tr("重命名标签"), accent, cx.listener(move |m, _, _, cx| m.begin_global_tag_edit(rename.clone(), false, cx))))
            .child(card_button("tag-delete", "trash", tr("删除标签及全部关联记录（需要确认）"), accent, cx.listener(move |m, _, _, cx| m.begin_global_tag_edit(delete.clone(), true, cx))));
        for (hex, value) in [(0x60a5fa, "#60a5fa"), (0xf472b6, "#f472b6"), (0x34d399, "#34d399")] {
            let tag = name.clone();
            row = row.child(keyboard_button(div().id(SharedString::from(format!("color-{hex}"))).size(px(14.)).rounded_full().bg(rgb(hex)).border_1().border_color(accent.opacity(0.0)).cursor_pointer(), accent,
                cx.listener(move |m, _, _, _| { let _ = m.ops_tx.send(crate::ops::OpRequest::SetTagColor { tag: tag.clone(), color: value.into() }); })));
        }
        items = items.child(row);
    }
    root.child(items).into_any_element()
}

fn render_tag_editor_overlay(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    let Overlay::TagEditor { entry_id, tags, input, .. } = &model.overlay else {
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
        tr("未选标签").to_string()
    } else {
        format!("{} · {}", tr("已选"), tags.join(", "))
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
                .child(div().truncate().child(SharedString::from(format!("{} · #{entry_id} · {selected_summary}", tr("编辑标签")))))
                .child(
                    div()
                        .id("tags-close")
                        .cursor_pointer()
                        .px_2()
                        .rounded(px(6.))
                        .text_size(px(11.))
                        .hover(|s| s.bg(theme.accent.opacity(0.15)))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, _, cx| { m.overlay = Overlay::None; cx.notify(); }))
                .child(tr("返回 (Esc)")),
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
                        .capture_any_mouse_down(cx.listener(|m, event: &gpui::MouseDownEvent, _, cx| {
                            if event.button == gpui::MouseButton::Left { m.activate_for_input(cx); }
                        }))
                        .child(Input::new(&input).small()),
                )
                .child(chips)
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(theme.muted_foreground)
                        .child(tr("Enter 应用 · Esc 取消 · 点击标签切换")),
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
                .w_full().max_w(px(320.))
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
                        .child(tr("清空记录")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .line_height(relative(1.5))
                        .child(tr("确定要清空历史记录吗？已置顶和带标签的内容将会被保留。")),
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
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, _, cx| { m.overlay = Overlay::None; cx.notify(); }))
                            .child(tr("取消 (Esc)")),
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
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, w, cx| m.on_paste_selected(&crate::model::PasteSelected, w, cx)))
                            .child(tr("确认清空 (Enter)")),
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
        "text" => tr("文本"),
        "rich_text" => tr("富文本"),
        "image" => tr("图片"),
        "url" => tr("链接"),
        "code" => tr("代码"),
        "file" => tr("文件"),
        "video" => tr("视频"),
        _ => tr("未知"),
    }
}

pub(crate) fn type_badge(content_type: &str, panel_bg: Hsla) -> Div {
    let (label, color): (_, Hsla) = match content_type {
        "text" | "code" => (tr("文本"), rgb(0x60a5fa).into()),
        "rich_text" => (tr("富文"), rgb(0xf472b6).into()),
        "image" => (tr("图片"), rgb(0x34d399).into()),
        "url" => (tr("链接"), rgb(0xa78bfa).into()),
        "file" => (tr("文件"), rgb(0xfbbf24).into()),
        "video" => (tr("视频"), rgb(0xfb923c).into()),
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



/// Small original line icons, embedded at compile time; no external font or file lookup.
pub struct UiAssets;
impl gpui::AssetSource for UiAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let bytes: &[u8] = match path {
            "ui/chat.svg" => include_bytes!("../../../assets/ui/chat.svg"),
            "ui/plus.svg" => include_bytes!("../../../assets/ui/plus.svg"),
            "ui/external-link.svg" => include_bytes!("../../../assets/ui/external-link.svg"),
            "ui/trash.svg" => include_bytes!("../../../assets/ui/trash.svg"),
            "ui/tag.svg" => include_bytes!("../../../assets/ui/tag.svg"),
            "ui/smile.svg" => include_bytes!("../../../assets/ui/smile.svg"),
            "ui/search.svg" => include_bytes!("../../../assets/ui/search.svg"),
            "ui/copy.svg" => include_bytes!("../../../assets/ui/copy.svg"),
            "ui/scan.svg" => include_bytes!("../../../assets/ui/scan.svg"),
            "ui/text.svg" => include_bytes!("../../../assets/ui/text.svg"),
            "ui/image.svg" => include_bytes!("../../../assets/ui/image.svg"),
            "ui/link.svg" => include_bytes!("../../../assets/ui/link.svg"),
            "ui/file.svg" => include_bytes!("../../../assets/ui/file.svg"),
            "ui/code.svg" => include_bytes!("../../../assets/ui/code.svg"),
            "ui/video.svg" => include_bytes!("../../../assets/ui/video.svg"),
            "ui/edit.svg" => include_bytes!("../../../assets/ui/edit.svg"),
            "ui/chevron-right.svg" => include_bytes!("../../../assets/ui/chevron-right.svg"),
            "ui/chevron-down.svg" => include_bytes!("../../../assets/ui/chevron-down.svg"),
            "ui/reset.svg" => include_bytes!("../../../assets/ui/reset.svg"),
            "ui/feedback.svg" => include_bytes!("../../../assets/ui/feedback.svg"),
            "ui/grip.svg" => include_bytes!("../../../assets/ui/grip.svg"),
            "ui/pin.svg" => include_bytes!("../../../assets/ui/pin.svg"),
            "ui/more.svg" => include_bytes!("../../../assets/ui/more.svg"),
            "ui/settings.svg" => include_bytes!("../../../assets/ui/settings.svg"),
            "ui/close.svg" => include_bytes!("../../../assets/ui/close.svg"),
            "ui/back.svg" => include_bytes!("../../../assets/ui/back.svg"),
            "ui/open.svg" => include_bytes!("../../../assets/ui/open.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(bytes)))
    }
    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> { Ok(Vec::new()) }
}
