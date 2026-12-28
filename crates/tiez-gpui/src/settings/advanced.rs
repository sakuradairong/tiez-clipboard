use super::*;

pub(super) const RULES: &str = "app.cleanup_rules";
pub(super) const POLICIES: &str = "app.app_cleanup_policies";
const CUSTOM: &str = "app.privacy_protection_custom_rules";
const KINDS: &str = "app.privacy_protection_kinds";
const LIMIT: &str = "app.persistent_limit";

impl SettingsModel {
    pub(super) fn choose_location(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use tiez_core::startup::location::Action;
        let mut group = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("下次普通启动的数据位置")))
            .child(note(tr("切换只改变 GPUI 的目录选择。不会移动或合并数据。要迁移，请先创建备份，切换到空目录后再从备份恢复。--data-dir 和便携目录始终优先。"), cx));
        if tiez_core::PORTABLE_BUILD {
            return group.child(note(tr("便携版不更改普通安装的目录选择。"), cx)).into_any_element();
        }
        if let Some(action) = self.form.location.clone() {
            let message = match &action {
                Action::Select(path) => format!("{} · {path}\n{}", tr("下次打开"), tr("已有库中的设置和自动同步也会生效，请只选可信的本机目录。")),
                _ => tr("下次启动将按原有的重定向或默认目录规则选择，保留当前数据。").into(),
            };
            group = group.child(note(message, cx))
                .child(nav_card("cancel-location", tr("取消切换"), "", cx.listener(|m, _, _, cx| {
                    m.form.location = None;
                    cx.notify();
                }), cx))
                .child(nav_card("confirm-location", tr("确认更改下次启动位置"), "", cx.listener(move |m, _, _, cx| {
                    if m.form.busy || m.backup_pending { return; }
                    m.form.location = None;
                    m.submit(Command::Location(action.clone()), cx);
                }), cx));
        } else {
            group = group
                .child(nav_card("show-location", tr("查看下次启动位置"), "", cx.listener(|m, _, _, cx| {
                    m.submit(Command::Location(Action::Show), cx);
                }), cx))
                .child(self.field("next-location", tr("已存在的空目录或 TieZ 数据目录（完整路径）"), String::new(), false, window, cx))
                .child(nav_card("change-location", tr("选择此目录"), tr("从托盘正常退出后生效。"), cx.listener(|m, _, _, cx| {
                    let raw = m.value("next-location", cx).trim().to_string();
                    if raw.is_empty() || raw.len() > 1024 {
                        m.hint = Some("请填写完整的本机目录路径。".into());
                    } else {
                        m.form.location = Some(Action::Select(raw));
                        m.hint = None;
                    }
                    cx.notify();
                }), cx))
                .child(nav_card("reset-location", tr("恢复原有目录规则"), tr("仅清除 GPUI 的目录选择。"), cx.listener(|m, _, _, cx| {
                    m.form.location = Some(Action::Reset);
                    cx.notify();
                }), cx));
        }
        group.into_any_element()
    }

    pub(super) fn panel_options(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut group = v_flex().w_full().flex_none().gap_2();
        for (key, label) in [
            ("app.show_search_box", tr("常驻显示搜索栏（关闭后可点放大镜）")),
            ("app.show_scroll_top_button", tr("滚动后显示回到顶部")),
            ("app.tag_manager_enabled", tr("显示标签管理入口")),
            ("app.gpui_list_arrows", tr("面板内用上下键选择条目")),
            ("app.sound_enabled", tr("复制时播放提示音")),
            ("app.sound_paste_enabled", tr("同时播放粘贴提示音")),
        ] {
            group = group.child(self.render_toggle_row(key, label, self.val_bool(key), cx));
        }
        let volume = self.val("app.sound_volume").parse::<f32>().ok()
            .filter(|v| v.is_finite()).unwrap_or(1.).clamp(0., 1.);
        let mut levels = h_flex().w_full().gap_1().flex_wrap();
        for n in [0, 25, 50, 75, 100] {
            let value = n as f32 / 100.;
            levels = levels.child(ui::keyboard_button(div().id(("volume", n as usize))
                .cursor_pointer().rounded_md().p_2().text_size(px(11.)).bg(cx.theme().secondary),
                cx.theme().accent, cx.listener(move |m, _, _, cx| {
                    m.set_key("app.sound_volume", value.to_string(), cx);
                    crate::panel_options::tick(false, value);
                })).child(SharedString::from(format!("{n}%"))));
        }
        group = group.child(note(format!("{} {:.0}% · {}", tr("提示音量"), volume * 100., tr("点击调节并试听")), cx))
            .child(levels).child(section_title(tr("面板内数字快贴")))
            .child(note(tr("面板获得键盘焦点后，按修饰键和 1–9 粘贴当前列表的第 1–9 条。系统快捷键可能优先。"), cx));
        let selected = self.val("app.quick_paste_modifier");
        let mut choices = h_flex().w_full().gap_1().flex_wrap();
        for (key, label) in [("disabled", tr("关闭")), ("ctrl", "Ctrl"), ("alt", "Alt"), ("shift", "Shift"), ("win", "Win")] {
            let color = if key == selected { cx.theme().accent } else { cx.theme().secondary_foreground };
            choices = choices.child(ui::keyboard_button(div().id(key).cursor_pointer().rounded_md().p_2()
                .text_size(px(11.)).bg(cx.theme().secondary).text_color(color), color, cx.listener(move |m, _, _, cx| {
                    m.submit(Command::Preference("app.quick_paste_modifier", key.into()), cx);
                })).child(label));
        }
        group = group.child(choices)
            .child(section_title(tr("贴边收起")))
            .child(self.render_toggle_row("app.edge_docking", tr("钉住后移到屏幕顶部、左侧或右侧自动收起"), self.val_bool("app.edge_docking"), cx))
            .child(note(tr("从面板内移出鼠标会收起，移回原边缘停留即可展开。编辑、拖动、设置及普通未钉住状态保持原样。"), cx));
        if self.val_bool("app.edge_docking") {
            group = group.child(self.render_toggle_row("app.gpui_parked_digits", tr("贴边收起时临时注册数字快贴（仅 Ctrl 或 Alt）"),
                self.val_bool("app.gpui_parked_digits"), cx))
                .child(note(tr("仅为列表前 9 条中的完整公开文本占用全局组合键。5 分钟后、历史或设置变化、展开面板后自动释放。"), cx));
        }
        group.into_any_element()
    }

    pub(super) fn exchange(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use tiez_core::services::exchange::Action;
        let mut group = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("本地 JSON 交换")))
            .child(note(tr("仅使用上方数据目录的 exchange 子目录。文件是明文，请妥善保管。每页至多 512 条公开文本、代码或链接（4 MiB）。偏好仅含界面和常用操作（32 KiB），不含凭据、背景文件、同步或隐私配置。"), cx));
        if let Some((action, name)) = self.form.import.clone() {
            let warning = match action {
                Action::ImportTheme => tr("将应用原版外观配置（AppearanceProfile），保留本机背景文件与原生材质开关。不得包含背景路径、CSS 或脚本。"),
                Action::ImportHistory => tr("将添加到本机历史，跳过同类重复条目。标记为 JSON 导入的正文不会上传到云端或发送给 AI。"),
                _ => tr("将更新文件中指定的界面、声音和粘贴偏好。保留热键、遮罩、账户、网络、隐私和原生材质开关。"),
            };
            group = group.child(note(format!("{} · exchange/{name}\n{warning}", tr("准备导入")), cx))
                .child(nav_card("cancel-import", tr("取消"), "", cx.listener(|m, _, _, cx| {
                    m.form.import = None;
                    cx.notify();
                }), cx))
                .child(nav_card("confirm-import", tr("确认导入"), "", cx.listener(move |m, _, _, cx| {
                    m.form.import = None;
                    m.submit(Command::Exchange(action, name.clone(), String::new()), cx);
                }), cx));
        } else {
            group = group.child(self.field("json", tr("文件名，如 history-1.json（导出不会覆盖）"), String::new(), false, window, cx))
                .child(self.field("before", tr("历史导出起点（首页留空）"), String::new(), false, window, cx));
            for (id, label, action) in [
                ("export-history", tr("导出公开历史"), Action::ExportHistory),
                ("import-history", tr("导入公开历史"), Action::ImportHistory),
                ("export-settings", tr("导出偏好"), Action::ExportSettings),
                ("import-settings", tr("导入偏好"), Action::ImportSettings),
                ("export-theme", tr("导出当前主题"), Action::ExportTheme),
                ("import-theme", tr("导入主题配置（上限 32 KiB）"), Action::ImportTheme),
            ] {
                group = group.child(nav_card(id, label, "", cx.listener(move |m, _, _, cx| {
                    if m.form.busy { return; }
                    let name = m.value("json", cx).trim().to_owned();
                    if name.is_empty() || name.len() > 69 {
                        m.hint = Some("请填写有效文件名。".into());
                    } else if matches!(action, Action::ImportHistory | Action::ImportSettings | Action::ImportTheme) {
                        m.form.import = Some((action, name));
                        m.hint = None;
                    } else {
                        m.submit(Command::Exchange(action, name, m.value("before", cx)), cx);
                    }
                    cx.notify();
                }), cx));
            }
        }
        group.when_some(self.hint.clone(), |group, hint| group.child(note(hint, cx))).into_any_element()
    }

    pub(super) fn clipboard_options(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut group = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("容量与粘贴")))
            .child(self.field(LIMIT, tr("保留的普通历史条数"), self.val(LIMIT), false, window, cx))
            .child(note(tr("降低上限或启用限制后，下次保存时可能永久删除最旧的普通条目。请先备份。"), cx))
            .child(self.save_field(LIMIT, tr("保存留存上限"), cx))
            .child(self.render_toggle_row("app.persistent_limit_enabled", tr("限制普通历史数量"), self.val_bool("app.persistent_limit_enabled"), cx));
        let method = self.val("app.paste_method");
        for (key, title) in [("shift_insert", "Shift + Insert"), ("ctrl_v", "Ctrl + V"), ("game_mode", tr("游戏模式"))] {
            let selected = method == key || (method.is_empty() && key == "shift_insert");
            group = group.child(nav_card(key, title, if selected { tr("当前粘贴方式") } else { "" },
                cx.listener(move |m, _, _, cx| m.set_key("app.paste_method", key.into(), cx)), cx));
        }
        group.into_any_element()
    }

    pub(super) fn advanced(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut root = v_flex().flex_none().w_full().gap_2()
            .child(note(tr("隐私检查在清洗前后各执行一次。规则影响后续采集和公开搜索资格，不会改写旧条目标签。"), cx))
            .child(section_title(tr("敏感信息识别")));
        for (key, name) in [("phone", tr("电话")), ("idcard", tr("身份证")), ("email", tr("电子邮箱")),
            ("secret", tr("令牌与密钥")), ("password", tr("密码")), ("url", tr("链接"))] {
            let on = self.val(KINDS).split(',').any(|v| v.trim() == key);
            root = root.child(h_flex().id(key).w_full().flex_none().p_2().rounded_md()
                .bg(cx.theme().secondary).justify_between().cursor_pointer().block_mouse_except_scroll()
                .child(name).child(if on { tr("已选 ✓") } else { tr("未选") })
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |m, _, _, cx| {
                    if m.form.busy { return; }
                    let raw = m.val(KINDS);
                    let mut list = raw.split(',').map(str::trim).filter(|s| !s.is_empty() && *s != key).collect::<Vec<_>>();
                    if !on { list.push(key); }
                    m.submit(Command::Preference(KINDS, list.join(",")), cx);
                })));
        }
        use crate::panel_options::{PREFIX, SUFFIX, DOMAIN};
        root = root.child(section_title(tr("敏感条目遮罩")))
            .child(note(tr("仅影响卡片和删除确认，敏感内容不显示悬停全文。前后各可保留 0 至 20 个字符，至少遮住两个字符。"), cx));
        for (id, label, key) in [("mask-prefix", tr("显示开头字符数"), PREFIX), ("mask-suffix", tr("显示末尾字符数"), SUFFIX)] {
            let count = self.val_i32(key, 3).clamp(0, 20);
            root = root.child(self.render_counter_row(id, label, count, "",
                cx.listener(move |m, _, _, cx| m.set_key(key, (count - 1).max(0).to_string(), cx)),
                cx.listener(move |m, _, _, cx| m.set_key(key, (count + 1).min(20).to_string(), cx)), cx));
        }
        root = root.child(self.render_toggle_row(DOMAIN, tr("同时遮住邮箱域名"), self.val_bool(DOMAIN), cx));
        let policies = self.val(POLICIES);
        root.child(self.area(CUSTOM, tr("额外隐私正则，每行一条"), self.val(CUSTOM), 84., window, cx))
            .child(self.save_field(CUSTOM, tr("保存隐私正则"), cx))
            .child(self.area("privacy-sample", tr("隐私识别样本，请用虚构内容（不保存）"), String::new(), 68., window, cx))
            .child(nav_card("try-privacy", tr("预览敏感识别"), tr("使用上方勾选的类型和正则草稿，仅显示是否命中。"), cx.listener(|m, _, _, cx| {
                m.submit(Command::PreviewPrivacy {
                    kinds: m.val(KINDS), rules: m.value(CUSTOM, cx), sample: m.value("privacy-sample", cx),
                }, cx);
            }), cx))
            .when_some(self.hint.clone(), |root, hint| root.child(note(hint, cx)))
            .child(section_title(tr("正则清洗")))
            .child(nav_card("cleanup-editor", tr("逐条编辑全局规则"), tr("可命名、调整顺序、忽略或替换。清洗改写正文时只保留纯文本。"),
                cx.listener(|m, _, _, cx| m.open_cleanup(RULES, cx)), cx))
            .child(note(tr("每行一条，格式为 正则 => 替换内容。支持 $1 捕获组，# 开头为注释。替换为 __IGNORE_CAPTURE__ 会忽略整条。删除对应行即可移除规则。"), cx))
            .child(self.area(RULES, tr("全局规则"), self.val(RULES), 120., window, cx))
            .child(self.area("sample", tr("预览样本，仅在本机处理，不会保存"), String::new(), 80., window, cx))
            .child(nav_card("preview-rules", tr("预览全局清洗结果"), "", cx.listener(|m, _, _, cx| {
                m.submit(Command::Preview(m.value(RULES, cx), m.value("sample", cx)), cx);
            }), cx))
            .child(self.save_field(RULES, tr("保存全局规则"), cx))
            .child(section_title(tr("按来源应用处理")))
            .child(nav_card("policy-editor", tr("管理应用策略和独立规则"), tr("按应用名、路径和内容类型处理，可停用、编辑或移除。"),
                cx.listener(|m, _, _, cx| m.open_cleanup(POLICIES, cx)), cx))
            .child(note(tr("输入程序名，例如 editor.exe。可追加忽略策略，或复制上方全局规则草稿作为该程序的独立规则。可直接编辑下方列表，删除对应对象即移除。"), cx))
            .child(self.field("process", tr("应用名或 /正则/"), String::new(), false, window, cx))
            .child(nav_card("ignore-process", tr("添加忽略策略"), "", cx.listener(|m, _, w, cx| m.add_policy(true, w, cx)), cx))
            .child(nav_card("clean-process", tr("添加独立清洗策略"), "", cx.listener(|m, _, w, cx| m.add_policy(false, w, cx)), cx))
            .child(self.area(POLICIES, tr("应用策略列表（JSON）"), if policies.trim().is_empty() { "[]".into() } else { policies }, 162., window, cx))
            .child(self.save_field(POLICIES, tr("保存应用策略"), cx))
            .child(section_title(tr("按来源预览")))
            .child(note(tr("使用上方样本，按应用策略顺序清洗，再应用全局规则。名称和路径仅用于本机匹配，不会打开文件。"), cx))
            .child(self.field("preview-app", tr("模拟的来源应用，如 editor.exe"), String::new(), false, window, cx))
            .child(self.field("preview-path", tr("模拟的应用路径（可空）"), String::new(), false, window, cx))
            .child(nav_card("preview-source", tr("预览此来源的清洗结果"), tr("不会修改已保存的规则。"), cx.listener(|m, _, _, cx| {
                m.submit(Command::PreviewSource {
                    global: m.value(RULES, cx), policies: m.value(POLICIES, cx),
                    app: m.value("preview-app", cx), path: m.value("preview-path", cx),
                    sample: m.value("sample", cx),
                }, cx);
            }), cx))
            .when_some(self.hint.clone(), |root, hint| root.child(note(hint, cx)))
            .into_any_element()
    }

    fn add_policy(&mut self, ignore: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.busy { return; }
        let app = self.value("process", cx);
        let rules = if ignore { String::new() } else { self.value(RULES, cx) };
        let raw = self.value(POLICIES, cx);
        self.hint = Some(if raw.len() > 262144 || rules.len() > 32768 || app.len() > 1024 {
            "应用名称、规则或应用列表过大，已停止追加。".into()
        } else if app.trim().is_empty() || (!ignore && rules.trim().is_empty()) {
            "请先填写应用名，清洗策略还需填写规则。".into()
        } else if let Ok(mut list) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) {
            list.push(serde_json::json!({
                "id": format!("local-{}", std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos()),
                "enabled": true, "appName": app.trim(), "appPath": "",
                "action": if ignore { "ignore" } else { "clean" },
                "contentTypes": ["text", "code", "url", "rich_text", "image", "file", "video"],
                "cleanupRules": rules,
            }));
            let value = serde_json::to_string_pretty(&list).unwrap_or(raw);
            if list.len() <= 128 && value.len() <= 262144 {
                self.form.areas[POLICIES].update(cx, |a, cx| a.set_value(value, window, cx));
                "已加入草稿，请确认并保存应用策略。".into()
            } else { "策略超过 128 条或 256 KiB。".into() }
        } else { "请先修正策略列表格式。".into() });
        cx.notify();
    }
}
