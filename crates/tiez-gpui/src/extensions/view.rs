//! GPUI for the four extension lanes. Clicks only post [`crate::extensions::Request`]
//! through the panel model. This file does not touch `Core`.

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
        Some(Lane::Emoji) => render_emoji(model, window, cx).into_any_element(),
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
            .child(toggle("cloud-on", "启用云同步", enabled, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.cloud_enabled;
                this.extensions.cloud_enabled = next;
                this.save_flag("cloud_sync_enabled", next, cx);
            })))
            .child(toggle("cloud-auto", "自动同步", auto, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.cloud_auto;
                this.extensions.cloud_auto = next;
                this.save_flag("cloud_sync_auto", next, cx);
            })))
            .child(toggle("sync-text", "文本类", text, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("text", cx))))
            .child(toggle("sync-image", "图片", image, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("image", cx))))
            .child(toggle("sync-file", "文件路径", file, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("file", cx))))
            .child(toggle("sync-emoji", "表情收藏", emoji, cx.listener(|this, _e, _w, cx| this.toggle_sync_pref("emoji", cx)))),
    );
    body = body.child(field_row(model, Field::WebdavUrl, cx));
    body = body.child(field_row(model, Field::WebdavUser, cx));
    body = body.child(field_row(model, Field::WebdavPassword, cx));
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
                this.status_hint = Some("正在同步…".into());
                cx.notify();
            }))
            .child("立即同步"),
    );
    body = body.child(note(&status));
    body = body.child(note("同一数据库只运行一个主机。远程文档如果解析失败或带有不认识的字段，这里不会覆盖它。"));
    lane_shell(
        "云同步",
        "WebDAV 走操作日志、附件、完整快照和设置快照。只有 cloud_sync_provider=http 且没有 WebDAV 地址时才走 HTTP。",
        model,
        window,
        cx,
        body,
    )
}

fn render_transfer(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    let running = model.extensions.transfer.enabled;
    let auto_open = model.extensions.transfer_auto_open;
    let auto_close = model.extensions.transfer_auto_close;
    let auto_copy = model.extensions.transfer_auto_copy;
    let port = model.extensions.transfer.port;
    let ip = model.extensions.transfer.ip.clone();
    let ips = model.extensions.transfer.ips.clone();
    let path = model.extensions.transfer.path.clone();
    let error = model.extensions.transfer.error.clone();
    let messages: Vec<String> = model.extensions.transfer.messages.iter().rev().take(8).map(|msg| {
        let body = if msg.content.chars().count() > 80 {
            format!("{}…", msg.content.chars().take(80).collect::<String>())
        } else {
            msg.content.clone()
        };
        format!("{} {} {}", msg.direction, msg.msg_type, body)
    }).collect();
    let page = if running && port > 0 {
        format!("http://{ip}:{port}/")
    } else {
        "接收服务未开启".into()
    };
    let qr = if running && port > 0 { qr_image(&page) } else { None };

    let mut body = v_flex().gap_1().child(
        h_flex().gap_1().flex_wrap()
            .child(toggle("xfer-on", "启用接收服务", running, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer.enabled;
                this.toggle_transfer(next, cx);
            })))
            .child(toggle("xfer-open", "接收后自动打开文件夹", auto_open, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_open;
                this.extensions.transfer_auto_open = next;
                this.save_flag("file_transfer_auto_open", next, cx);
            })))
            .child(toggle("xfer-copy", "接收文件后自动拷贝", auto_copy, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_copy;
                this.extensions.transfer_auto_copy = next;
                this.save_flag("file_transfer_auto_copy", next, cx);
            })))
            .child(toggle("xfer-close", "5分钟无传输自动关闭", auto_close, cx.listener(|this, _e, _w, cx| {
                let next = !this.extensions.transfer_auto_close;
                this.extensions.transfer_auto_close = next;
                this.save_flag("file_transfer_auto_close", next, cx);
            }))),
    );
    body = body.child(field_row(model, Field::TransferPort, cx));
    body = body.child(field_row(model, Field::TransferPath, cx));
    body = body.child(note(&format!("保存目录：{path}")));
    body = body.child(note(&page));
    if auto_close {
        body = body.child(note("勾选后，5 分钟没有轮询、上传、文字、下载、WebSocket 或分片就会关闭本机接收服务，并写回 file_server_enabled=false。原版只记录时间。"));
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
    body = body.child(field_row(model, Field::TransferChat, cx));
    body = body.child(field_row(model, Field::TransferFile, cx));
    body = body.child(note("把文件拖到路径行只填入路径，按 Enter 才会读取或发送。不打开系统文件框。"));
    body = body.child(note(&model.extensions.relay_status));
    let theme_accent = cx.theme().accent;
    body = body.child(
        h_flex().gap_1().flex_wrap()
            .child(relay_button("relay-status", "查询密钥", theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayStatus);
                cx.notify();
            })))
            .child(relay_button("relay-generate", "生成密钥", theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayGenerate);
                cx.notify();
            })))
            .child(relay_button("relay-clear", "清除密钥", theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayClear);
                cx.notify();
            })))
            .child(relay_button("relay-migrate", "迁入旧密钥", theme_accent, cx.listener(|this, _e, _w, cx| {
                this.post_ext(crate::extensions::Request::RelayMigrate);
                cx.notify();
            }))),
    );
    body = body.child(field_row(model, Field::RelayKey, cx));
    body = body.child(note("密钥须为 64 位小写十六进制。按 Enter 写入系统密钥库，不写入数据库，界面不回显。便携数据目录会拒绝。"));
    for (index, line) in messages.iter().enumerate() {
        body = body.child(
            div()
                .id(SharedString::from(format!("xfer-msg-{index}")))
                .text_size(px(11.))
                .text_color(theme.muted_foreground)
                .truncate()
                .child(SharedString::from(line.clone())),
        );
    }
    lane_shell(
        "局域网文件传输",
        "手机页走 HTTP。/ws 接收身份并广播在线设备。/upload_chunk 按到达顺序追加，单请求仍不超过 32MB，拼好不超过 256MB 和 1024 片。",
        model,
        window,
        cx,
        body,
    )
}

fn render_emoji(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    let tab = model.extensions.emoji_tab.clone();
    let favorites = model.extensions.favorites.clone();
    let groups = model.extensions.groups.clone();
    let theme = cx.theme().clone();
    let mut body = v_flex().gap_1().child(
        h_flex().gap_1()
            .child(toggle("emoji-tab-char", "表情", tab != "favorites", cx.listener(|this, _e, _w, cx| {
                this.set_emoji_tab("emoji", cx);
            })))
            .child(toggle("emoji-tab-fav", "收藏", tab == "favorites", cx.listener(|this, _e, _w, cx| {
                this.set_emoji_tab("favorites", cx);
            }))),
    );
    if tab == "favorites" {
        body = body.child(field_row(model, Field::EmojiPath, cx));
        body = body.child(note("填写路径，或把图片拖到这一行。按 Enter 才会读取。不打开系统文件框。"));
        if favorites.is_empty() {
            body = body.child(note("还没有收藏表情"));
        }
        for (index, path) in favorites.iter().enumerate() {
            let path_paste = path.clone();
            let path_remove = path.clone();
            let name = std::path::Path::new(path)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| path.clone());
            body = body.child(
                h_flex().gap_1()
                    .child(
                        div()
                            .id(SharedString::from(format!("fav-{index}")))
                            .flex_1()
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .truncate()
                            .hover(|s| s.bg(theme.accent.opacity(0.12)))
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                this.post_ext(crate::extensions::Request::EmojiPasteImage { path: path_paste.clone() });
                                cx.notify();
                            }))
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("fav-x-{index}")))
                            .cursor_pointer()
                            .px_2()
                            .text_size(px(12.))
                            .child("移除")
                            .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                this.post_ext(crate::extensions::Request::EmojiRemove { path: path_remove.clone() });
                                cx.notify();
                            })),
                    ),
            );
        }
    } else if groups.is_empty() {
        body = body.child(note("未读到表情数据"));
    } else {
        for (gi, group) in groups.iter().enumerate() {
            body = body.child(note(&group.name));
            let mut row = h_flex()
                .id(SharedString::from(format!("emoji-row-{gi}")))
                .gap_1()
                .overflow_x_scroll()
                .py_1();
            for (ei, emoji) in group.emojis.iter().enumerate() {
                let text = emoji.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("em-{gi}-{ei}")))
                        .cursor_pointer()
                        .px_1()
                        .text_size(px(16.))
                        .hover(|s| s.bg(theme.accent.opacity(0.15)))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                            this.post_ext(crate::extensions::Request::EmojiPaste { text: text.clone() });
                            cx.notify();
                        }))
                        .child(SharedString::from(emoji.clone())),
                );
            }
            body = body.child(row);
        }
    }
    lane_shell("表情", "点击字符会直接粘贴到上一个窗口，与原来的表情面板相同。", model, window, cx, body)
}

fn render_ocr(model: &mut PanelModel, window: &mut Window, cx: &mut Context<PanelModel>) -> gpui::Div {
    let snap = model.extensions.ocr.clone();
    let theme = cx.theme().clone();
    let mut body = v_flex().gap_1();
    if snap.loading {
        body = body.child(note("正在本地识别…"));
    }
    if let Some(err) = &snap.error {
        body = body.child(note(&format!("识别失败：{err}")));
    }
    if let Some(err) = &snap.ocr_error {
        body = body.child(note(err));
    }
    if let Some(lang) = &snap.language {
        body = body.child(note(&format!("语言：{lang}")));
    }
    if snap.text.is_empty() && snap.qr_codes.is_empty() && !snap.loading && snap.error.is_none() {
        body = body.child(note("未识别到文字或二维码"));
    }
    if !snap.persisted && snap.entry_id != 0 && !snap.loading {
        body = body.child(note("敏感图片的识别结果不会保存或加入搜索索引"));
    }
    if !snap.text.is_empty() {
        let copy_text = snap.text.clone();
        body = body.child(note("识别文字"));
        body = body.child(
            div()
                .text_size(px(12.))
                .child(SharedString::from(snap.text.clone())),
        );
        body = body.child(copy_button("ocr-copy-text", "复制文字", copy_text, cx));
    }
    for (index, code) in snap.qr_codes.iter().enumerate() {
        let copy_text = code.clone();
        body = body.child(note(&format!("二维码：{code}")));
        body = body.child(copy_button(
            SharedString::from(format!("ocr-qr-{index}")),
            "复制二维码",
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
                    this.status_hint = Some("请选择图片".into());
                    cx.notify();
                    return;
                }
                this.recognize_image(entry_id, true, cx);
            }))
            .child("重新识别"),
    );
    lane_shell("图片识别", "识别在本机完成。复制写入剪贴板，不直接粘贴。", model, window, cx, body)
}

fn lane_shell(
    title: &'static str,
    intro: &'static str,
    model: &mut PanelModel,
    window: &mut Window,
    cx: &mut Context<PanelModel>,
    body: impl IntoElement,
) -> gpui::Div {
    let theme = cx.theme().clone();
    let _ = window;
    v_flex()
        .flex_1()
        .min_h_0()
        .px_2()
        .py_1()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(div().id("extension-drag-title").flex_1().min_w_0()
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .text_size(px(13.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(
                    div()
                        .id("ext-back")
                        .cursor_pointer()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .text_size(px(11.))
                        .text_color(theme.muted_foreground)
                        .hover(|s| s.bg(theme.accent.opacity(0.12)))
                        .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _e, _w, cx| {
                            this.extensions.close();
                            cx.notify();
                        }))
                        .child("返回 (Esc)"),
                ),
        )
        .child(note(intro))
        .child(
            div()
                .id("ext-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
        .child(draft_bar(model, cx))
}

fn draft_bar(model: &mut PanelModel, cx: &mut Context<PanelModel>) -> AnyElement {
    let Some(field) = model.extensions.editing else {
        return div().into_any_element();
    };
    let label = crate::extensions::field_label(field);
    let draft = model.extensions.draft.clone();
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
                .child("保存"),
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
                .child("取消"),
        )
        .into_any_element()
}

fn field_row(model: &mut PanelModel, field: Field, cx: &mut Context<PanelModel>) -> AnyElement {
    let theme = cx.theme().clone();
    let label = crate::extensions::field_label(field);
    let value = model.extensions.field_value(field);
    let shown = if field == Field::RelayKey {
        "不回显".to_string()
    } else if field == Field::WebdavPassword && !value.is_empty() {
        "••••••".to_string()
    } else if value.is_empty() {
        "未设置".to_string()
    } else {
        value
    };
    let droppable = matches!(field, Field::TransferFile | Field::EmojiPath);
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
        .child(div().w(px(120.)).text_size(px(11.)).child(label))
        .child(div().flex_1().truncate().text_size(px(12.)).child(SharedString::from(shown)));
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
        Field::EmojiPath => "field-emoji",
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
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .border_1()
        .border_color(accent.opacity(0.5))
        .text_size(px(12.))
        .text_color(accent)
        .hover(|style| style.bg(accent.opacity(0.12)))
        .on_mouse_down(gpui::MouseButton::Left, on_click)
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
        .text_color(gpui::rgb(0x64748b))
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
        "disabled" => "未启用",
        "idle" => "空闲",
        "error" => "异常",
        "syncing" => "同步中",
        other => other,
    };
    let when = status.last_sync_at.map(|ms| ms.to_string()).unwrap_or_else(|| "-".into());
    if status.error.is_empty() {
        format!("状态 {state} · 上传 {} · 拉取 {} · 上次 {when}", status.uploaded, status.received)
    } else {
        format!("状态 {state} · {}", status.error)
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
