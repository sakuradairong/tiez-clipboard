//! GPUI for the four extension lanes. The model binds paste targets and
//! posts work to the ops thread. This file does not touch `Core`.

use crate::i18n::tr;
use std::sync::Arc;

use gpui::{div, img, px, AnyElement, Context, SharedString, Window, prelude::*};
use gpui_component::input::Input;
use gpui_component::{ActiveTheme, Sizable as _, h_flex, v_flex};

use crate::extensions::{Field, Lane};
use crate::model::PanelModel;

pub fn render_lane(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> impl IntoElement {
    match model.extensions.lane {
        Some(Lane::Cloud) => render_cloud(model, window, cx).into_any_element(),
        Some(Lane::Transfer) => render_transfer(model, window, cx).into_any_element(),
        Some(Lane::Emoji) => super::emoji_view::render(model, window, cx).into_any_element(),
        Some(Lane::Ocr) => render_ocr(model, window, cx).into_any_element(),
        None => div().into_any_element(),
    }
}

fn render_cloud(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    let enabled = model.extensions.cloud_enabled;
    let auto = model.extensions.cloud_auto;
    let text = model.extensions.sync_text;
    let image = model.extensions.sync_image;
    let file = model.extensions.sync_file;
    let emoji = model.extensions.sync_emoji;
    let status = cloud_status_line(model);
    let theme_accent = cx.theme().accent;
    let mut body = v_flex().gap_1().child(
        h_flex()
            .gap_1()
            .flex_wrap()
            .child(toggle("cloud-on", tr("启用云同步"), enabled, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.cloud_enabled;
                this.extensions.cloud_enabled = next;
                this.save_flag("cloud_sync_enabled", next, cx);
            })))
            .child(toggle("cloud-auto", tr("自动同步"), auto, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.cloud_auto;
                this.extensions.cloud_auto = next;
                this.save_flag("cloud_sync_auto", next, cx);
            })))
            .child(toggle("sync-text", tr("文本类"), text, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("text", cx))))
            .child(toggle("sync-image", tr("图片"), image, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("image", cx))))
            .child(toggle("sync-file", tr("文件路径"), file, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("file", cx))))
            .child(toggle("sync-emoji", tr("表情收藏"), emoji, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("emoji", cx)))),
    );
    body = body.child(field_row(model, Field::WebdavUrl, cx));
    body = body.child(field_row(model, Field::WebdavUser, cx));
    body = body.child(field_row(model, Field::WebdavPassword, cx));
    if model.extensions.webdav_password_set
        && matches!(&model.extensions.editing, Some((Field::WebdavPassword, _)))
    {
        body = body.child(div().id("clear-webdav-password").cursor_pointer().text_size(px(11.))
            .text_color(theme_accent).p_1()
            .child(tr("清除已保存的 WebDAV 密码（保留旧版同步 API 密钥）"))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|m, _, w, cx| {
                m.cancel_extension_draft(w, cx);
                m.post_ext(crate::extensions::Request::WebdavPassword(String::new().into()));
            })));
    }
    body = body.child(field_row(model, Field::WebdavBase, cx));
    body = body.child(field_row(model, Field::Interval, cx));
    body = body.child(field_row(model, Field::Snapshot, cx));
    body = body.child(
        div()
            .id("cloud-now")
            .cursor_pointer()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(theme_accent.opacity(0.5))
            .text_size(px(12.))
            .text_color(theme_accent)
            .hover(|s| s.bg(theme_accent.opacity(0.12)))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::CloudNow);
                this.status_hint = Some(tr("正在同步…").into());
                cx.notify();
            }))
            .child(tr("立即同步")),
    );
    body = body.child(note(&status));
    body = body.child(note(tr("同一数据库只运行一个主机。远程文档如果解析失败或带有不认识的字段，这里不会覆盖它。")));
    lane_shell(
        tr("云同步"),
        tr("WebDAV 走操作日志、附件、完整快照和设置快照。只有 cloud_sync_provider=http 且没有 WebDAV 地址时才走 HTTP。"),
        model,
        window,
        cx,
        body,
    )
}

fn render_transfer(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    if let Some(page) = model.extensions.chat_page {
        return render_chat(model, page, window, cx);
    }
    let running = model.extensions.transfer.enabled;
    let auto_open = model.extensions.transfer_auto_open;
    let auto_close = model.extensions.transfer_auto_close;
    let auto_copy = model.extensions.transfer_auto_copy;
    let port = model.extensions.transfer.port;
    let ip = model.extensions.transfer.ip.clone();
    let ips = model.extensions.transfer.ips.clone();
    let path = model.extensions.transfer.path.clone();
    let error = model.extensions.transfer.error.clone();
    let messages: Vec<_> = model.extensions.transfer.messages.iter().rev().take(8).map(|msg| {
        let body = if msg.content.chars().count() > 80 {
            format!("{}…", msg.content.chars().take(80).collect::<String>())
        } else {
            msg.content.clone()
        };
        let sender = if msg.outgoing { tr("本机") } else { &msg.sender };
        (msg.file.then_some(msg.id), format!("{sender} · {body}"))
    }).collect();
    let page = if running && port > 0 {
        format!("http://{ip}:{port}/")
    } else {
        tr("接收服务未开启").into()
    };
    let qr = if running && port > 0 { qr_image(&page) } else { None };

    let mut body = v_flex().gap_1().child(
        h_flex().gap_1().flex_wrap()
            .child(toggle("xfer-on", tr("启用接收服务"), running, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer.enabled;
                this.toggle_transfer(next, cx);
            })))
            .child(toggle("xfer-open", tr("接收后自动打开文件夹"), auto_open, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_open;
                this.extensions.transfer_auto_open = next;
                this.save_flag("file_transfer_auto_open", next, cx);
            })))
            .child(toggle("xfer-copy", tr("接收文件后自动拷贝"), auto_copy, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_copy;
                this.extensions.transfer_auto_copy = next;
                this.save_flag("file_transfer_auto_copy", next, cx);
            })))
            .child(toggle("xfer-close", tr("5分钟无传输自动关闭"), auto_close, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_close;
                this.extensions.transfer_auto_close = next;
                this.save_flag("file_transfer_auto_close", next, cx);
            }))),
    );
    let accent = cx.theme().accent;
    body = body.child(h_flex().gap_1().flex_wrap()
        .child(relay_button("open-chat", tr("打开传输会话"), accent, cx.listener(|m, _, _, cx| {
            if m.extensions.editing.is_some() || m.file_picker_active { return; }
            m.extensions.chat_page = Some(0);
            m.post_ext(crate::extensions::Request::TransferRefresh);
            cx.notify();
        })))
        .when(!running && model.extensions.transfer_enabled, |row| row.child(
            relay_button("disable-retry", tr("取消自动重试"), accent, cx.listener(|m, _, _, cx| m.toggle_transfer(false, cx))))));
    body = body.child(field_row(model, Field::TransferPort, cx));
    body = body.child(field_row(model, Field::TransferPath, cx));
    body = body.child(note(&format!("{} · {path}", tr("保存目录"))));
    body = body.child(h_flex().gap_1().flex_wrap()
        .child(relay_button("pick-folder", tr("选择接收目录"), accent, cx.listener(|m, _, _, cx| m.choose_transfer_path(true, cx))))
        .child(relay_button("open-transfer", tr("打开保存文件夹"), accent, cx.listener(|m, _, _, _| {
            m.post_ext(crate::extensions::Request::TransferLocation { id: None });
        }))));
    body = body.child(note(&page));
    if auto_close {
        body = body.child(note(tr("开启后，5 分钟没有活动会自动关闭接收服务。")));
    }
    if !error.is_empty() {
        body = body.child(note(&format!("异常：{error}")));
    }
    if let Some(image) = qr {
        body = body.child(
            div().w(px(132.)).h(px(132.)).child(img(image).size(px(132.))),
        );
    }
    let theme = cx.theme().clone();
    let mut ip_row = h_flex().gap_1().flex_wrap();
    for addr in ips {
        let addr_for_click = addr.clone();
        ip_row = ip_row.child(
            div()
                .id(SharedString::from(format!("ip-{addr}")))
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .text_size(px(11.))
                .border_1()
                .border_color(theme.border)
                .hover(|s| s.bg(theme.accent.opacity(0.12)))
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                    this.post_ext(crate::extensions::Request::TransferIp { ip: addr_for_click.clone() });
                    cx.notify();
                }))
                .child(SharedString::from(addr)),
        );
    }
    body = body.child(ip_row);
    body = body.child(transfer_composer(model, cx));
    body = body.child(note(tr("剪贴板接力 · 在常规设置指定收发热键，在云同步填写 HTTPS WebDAV 地址和账户。两端应手动导入相同的共享密钥。")));
    body = body.child(note(&model.extensions.relay_status));
    let theme_accent = cx.theme().accent;
    body = body.child(
        h_flex().gap_1().flex_wrap()
            .child(relay_button("relay-status", tr("查询密钥"), theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayStatus);
                cx.notify();
            })))
            .child(relay_button("relay-generate", tr("生成密钥"), theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayGenerate);
                cx.notify();
            })))
            .child(relay_button("relay-clear", tr("清除密钥"), theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayClear);
                cx.notify();
            })))
            .child(relay_button("relay-migrate", tr("迁入旧密钥"), theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayMigrate);
                cx.notify();
            }))),
    );
    body = body.child(field_row(model, Field::RelayKey, cx));
    body = body.child(note(tr("密钥须为 64 位小写十六进制。按 Enter 写入系统密钥库，不写入数据库，界面不回显。便携数据目录会拒绝。")));
    for (index, (file, line)) in messages.iter().enumerate() {
        body = body.child(
            h_flex().w_full().gap_1()
                .id(SharedString::from(format!("xfer-msg-{index}")))
                .text_size(px(11.))
                .text_color(theme.muted_foreground)
                .child(div().flex_1().min_w_0().truncate().child(SharedString::from(line.clone())))
                .when_some(*file, |row, id| row.child(relay_button("locate-file", tr("定位"), theme.accent, cx.listener(move |m, _, _, _| {
                    m.post_ext(crate::extensions::Request::TransferLocation { id: Some(id) });
                })))),
        );
    }
    lane_shell(
        tr("局域网文件传输"),
        tr("在同一局域网用浏览器收发文件。请仅连接可信设备。"),
        model,
        window,
        cx,
        body,
    )
}

fn transfer_composer(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> gpui::Div {
    v_flex().w_full().flex_none().gap_1()
        .child(field_row(model, Field::TransferChat, cx))
        .child(field_row(model, Field::TransferFile, cx))
        .child(h_flex().child(relay_button("pick-file", tr("选择共享文件"), cx.theme().accent,
            cx.listener(|m, _, _, cx| m.choose_transfer_path(false, cx)))))
        .child(note(tr("拖入或选择文件只填入路径，按 Enter 才会读取并共享。")))
}

fn render_chat(model: &mut PanelModel, page: usize, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    use crate::extensions::Request;
    const PAGE: usize = 12;
    let theme = cx.theme().clone();
    let server = &model.extensions.transfer;
    let address = if server.enabled {
        format!("http://{}:{}/ · {} {}", server.ip, server.port, tr("已连接的会话"), server.devices)
    } else { tr("接收服务未开启").into() };
    let count = server.messages.len();
    let pages = count.div_ceil(PAGE).max(1);
    let page = page.min(pages - 1);
    let records: Vec<_> = server.messages.iter().rev().skip(page * PAGE).take(PAGE).cloned().collect();
    let mut rows = v_flex().w_full().gap_2()
        .when(count == 0, |rows| rows.child(note(tr("还没有传输记录。"))));
    for row in records {
        let id = row.id;
        let sender = if row.outgoing { tr("本机") } else { &row.sender };
        let label = if row.file { tr("定位") } else { tr("复制全文") };
        let file = row.file;
        let action = relay_button("chat-action", label, theme.accent, cx.listener(move |m, _, _, _| {
            m.post_ext(if file { Request::TransferLocation { id: Some(id) } } else { Request::TransferCopy { id } });
        }));
        rows = rows.child(v_flex().id(SharedString::from(format!("chat-{id}"))).w_full().flex_none()
            .p_2().rounded_md().gap_1()
            .bg(if row.outgoing { theme.accent.opacity(0.10) } else { theme.secondary })
            .child(h_flex().w_full().gap_1()
                .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(theme.muted_foreground)
                    .child(SharedString::from(format!("#{id} · {sender}"))))
                .child(action))
            .child(div().w_full().min_w_0().overflow_hidden().text_size(px(12.)).child(SharedString::from(row.content))));
    }
    let nav = h_flex().gap_1().flex_wrap()
        .child(relay_button("chat-read", tr("刷新会话"), theme.accent, cx.listener(|m, _, _, cx| {
            m.extensions.chat_page = Some(0);
            m.post_ext(Request::TransferRefresh);
            cx.notify();
        })))
        .when(page > 0, |nav| nav.child(relay_button("chat-prev", tr("上一页"), theme.accent,
            cx.listener(move |m, _, _, cx| { m.extensions.chat_page = Some(page - 1); cx.notify(); }))))
        .child(note(&format!("{} / {pages}", page + 1)))
        .when(page + 1 < pages, |nav| nav.child(relay_button("chat-next", tr("下一页"), theme.accent,
            cx.listener(move |m, _, _, cx| { m.extensions.chat_page = Some(page + 1); cx.notify(); }))));
    let body = v_flex().w_full().gap_2()
        .child(note(&address))
        .child(transfer_composer(model, cx))
        .child(nav)
        .child(note(tr("最近 300 条，内容合计最多 32 MiB。每条预览最多 512 字。")))
        .child(rows);
    lane_shell(tr("传输会话"), tr("同一网络的设备可读取传输内容。仅在可信网络使用。"), model, window, cx, body)
}

fn render_ocr(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    let snap = model.extensions.ocr.clone();
    let theme = cx.theme().clone();
    let mut body = v_flex().gap_1();
    if snap.loading {
        body = body.child(note(tr("正在本地识别…")));
    }
    if let Some(err) = &snap.error {
        body = body.child(note(&format!("识别失败：{err}")));
    }
    if let Some(err) = &snap.ocr_error {
        body = body.child(note(err));
    }
    if let Some(lang) = &snap.language {
        body = body.child(note(&format!("{} · {lang}", tr("语言"))));
    }
    if snap.text.is_empty() && snap.qr_codes.is_empty() && !snap.loading && snap.error.is_none() {
        body = body.child(note(tr("未识别到文字或二维码")));
    }
    if !snap.persisted && snap.entry_id != 0 && !snap.loading {
        body = body.child(note(tr("敏感图片的识别结果不会保存或加入搜索索引")));
    }
    if !snap.text.is_empty() {
        let copy_text = snap.text.clone();
        body = body.child(note(tr("识别文字")));
        body = body.child(
            div()
                .text_size(px(12.))
                .child(SharedString::from(snap.text.clone())),
        );
        body = body.child(copy_button("ocr-copy-text", tr("复制文字"), copy_text, cx));
    }
    for (index, code) in snap.qr_codes.iter().enumerate() {
        let copy_text = code.clone();
        body = body.child(note(&format!("{} · {code}", tr("二维码"))));
        body = body.child(copy_button(
            SharedString::from(format!("ocr-qr-{index}")),
            tr("复制二维码"),
            copy_text,
            cx,
        ));
    }
    let entry_id = snap.entry_id;
    body = body.child(
        div()
            .id("ocr-again")
            .cursor_pointer()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .text_size(px(12.))
            .text_color(theme.accent)
            .border_1()
            .border_color(theme.accent.opacity(0.45))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                if entry_id == 0 {
                    this.status_hint = Some(tr("请选择图片").into());
                    cx.notify();
                    return;
                }
                this.recognize_image(entry_id, true, cx);
            }))
            .child(tr("重新识别")),
    );
    lane_shell(tr("图片识别"), tr("识别在本机完成。复制写入剪贴板，不直接粘贴。"), model, window, cx, body)
}

fn lane_shell(
    _title: &'static str,
    intro: &'static str,
    model: &mut PanelModel,
    window: &mut Window,
    cx: &mut Context<PanelModel>,
    body: impl IntoElement,
) -> gpui::Div {
    let _ = window;
    v_flex()
        .flex_1()
        .min_h_0()
        .px_2()
        .py_1()
        .gap_1()
        .child(note(intro))
        .child(
            div()
                .id(SharedString::from(match model.extensions.chat_page {
                    Some(page) if model.extensions.lane == Some(Lane::Transfer) => format!("chat-scroll-{page}"),
                    _ => "ext-scroll".to_owned(),
                }))
                .w_full().flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
        .child(draft_bar(model, cx))
}

fn draft_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let Some((field, draft)) = model.extensions.editing.clone() else {
        return div().into_any_element();
    };
    let label = tr(crate::extensions::field_label(field));
    let theme = cx.theme().clone();
    h_flex()
        .gap_1()
        .pt_1()
        .items_center()
        .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(label))
        .child(
            div()
                .flex_1()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .px_1()
                .capture_any_mouse_down(cx.listener(|m, event: &gpui::MouseDownEvent, _, cx| {
                    if event.button == gpui::MouseButton::Left { m.activate_for_input(cx); }
                }))
                .child(Input::new(&draft).small()),
        )
        .child(
            div()
                .id("ext-save")
                .cursor_pointer()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .text_size(px(11.))
                .text_color(theme.accent)
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _e, window, cx| {
                    this.commit_extension_draft(window, cx);
                }))
                .child(match field { Field::TransferChat => tr("发送"), Field::TransferFile => tr("确认共享"), _ => tr("保存") }),
        )
        .child(
            div()
                .id("ext-cancel")
                .cursor_pointer()
                .px_2()
                .py_1()
                .text_size(px(11.))
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _e, window, cx| {
                    this.cancel_extension_draft(window, cx);
                }))
                .child(tr("取消")),
        )
        .into_any_element()
}

fn field_row(model: &mut PanelModel, field: Field, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    let label = tr(crate::extensions::field_label(field));
    let value = model.extensions.field_value(field);
    let shown = if field == Field::RelayKey {
        tr("不回显").to_string()
    } else if field == Field::WebdavPassword && model.extensions.webdav_password_set {
        tr("已设置 · 点击重填").to_string()
    } else if value.is_empty() {
        tr("未设置").to_string()
    } else {
        value
    };
    let droppable = matches!(field, Field::TransferFile);
    let row = h_flex()
        .id(field_dom_id(field))
        .cursor_pointer()
        .gap_2()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .hover(|s| s.bg(theme.accent.opacity(0.08)))
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, window, cx| {
            this.begin_field(field, window, cx);
        }))
        .child(div().flex_none().w(px(104.)).text_size(px(11.)).child(label))
        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).child(SharedString::from(shown)));
    let row = if droppable {
        row.on_drop(cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| {
            this.prefill_dropped_path(field, paths, window, cx);
        }))
    } else {
        row
    };
    row.into_any_element()
}

fn field_dom_id(field: Field) -> &'static str {
    match field {
        Field::WebdavUrl => "field-url",
        Field::WebdavUser => "field-user",
        Field::WebdavPassword => "field-pass",
        Field::WebdavBase => "field-base",
        Field::Interval => "field-interval",
        Field::Snapshot => "field-snapshot",
        Field::TransferPort => "field-port",
        Field::TransferPath => "field-path",
        Field::TransferChat => "field-chat",
        Field::TransferFile => "field-file",
        Field::RelayKey => "field-relay",
    }
}

fn relay_button(
    id: &'static str,
    label: &'static str,
    accent: impl Into<gpui::Hsla> + Copy,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let accent = accent.into();
    crate::ui::keyboard_button(div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(accent.opacity(0.5))
        .text_size(px(12.))
        .text_color(accent)
        .hover(|style| style.bg(accent.opacity(0.12))), accent, on_click)
        .child(label)
        .into_any_element()
}

fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    on_click: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .text_size(px(11.))
        .border_1()
        .on_mouse_down(gpui::MouseButton::Left, on_click)
        .when(on, |d| d.font_weight(gpui::FontWeight::SEMIBOLD).border_color(gpui::rgb(0x3b82f6).opacity(0.7)))
        .when(!on, |d| d.border_color(gpui::rgb(0x94a3b8).opacity(0.45)))
        .child(label)
        .into_any_element()
}

fn note(text: &str) -> AnyElement {
    div()
        .text_size(px(11.))
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

fn copy_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    text: String,
    cx: &mut Context<PanelModel>,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .text_size(px(11.))
        .child(label)
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
            this.post_ext(crate::extensions::Request::Copy { text: text.clone() });
            cx.notify();
        }))
        .into_any_element()
}

fn cloud_status_line(model: &PanelModel) -> String {
    let status = &model.extensions.cloud;
    let state = match status.state.as_str() {
        "disabled" => tr("未启用"),
        "idle" => tr("空闲"),
        "error" => tr("异常"),
        "syncing" => tr("同步中"),
        other => other,
    };
    let when = status.last_sync_at.map(|ms| ms.to_string()).unwrap_or_else(|| "-".into());
    if status.error.is_empty() {
        format!("{} {state} · {} {} · {} {} · {} {when}", tr("状态"), tr("上传"), status.uploaded, tr("拉取"), status.received, tr("上次"))
    } else {
        format!("{} {state} · {} {} · {} {} · {}", tr("状态"), tr("上传"), status.uploaded, tr("拉取"), status.received, status.error)
    }
}

fn qr_image(url: &str) -> Option<Arc<gpui::RenderImage>> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let luma = code.render::<image::Luma<u8>>().quiet_zone(true).module_dimensions(3, 3).build();
    let (width, height) = luma.dimensions();
    let mut rgba = image::RgbaImage::new(width, height);
    for (x, y, pixel) in luma.enumerate_pixels() {
        let value = pixel.0[0];
        rgba.put_pixel(x, y, image::Rgba([value, value, value, 255]));
    }
    for pixel in rgba.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        *pixel = image::Rgba([b, g, r, a]);
    }
    Some(Arc::new(gpui::RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)])))
}
