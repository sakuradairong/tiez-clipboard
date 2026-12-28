//! Edit the inherited line format and policy JSON without compiling regexes
//! on the UI thread. The worker uses the same validator as manual input.
use super::{advanced::{POLICIES, RULES}, *};
use serde_json::{Value, json};
use tiez_core::services::clipboard::AppCleanupPolicy;
mod apps;

const IGNORE: &str = "__IGNORE_CAPTURE__";
const KINDS: [(&str, &str); 7] = [
    ("text", "文本"), ("code", "代码"), ("url", "链接"), ("rich_text", "富文本"),
    ("image", "图片"), ("file", "文件"), ("video", "视频"),
];
const PAGE: usize = 6;

#[derive(Default)]
struct Rules {
    rows: Vec<Rule>,
    tail: Vec<String>,
    page: usize,
    edit: Option<usize>,
    ignore: bool,
}

#[derive(Default)]
struct Rule {
    notes: Vec<String>,
    label: String,
    pattern: String,
    replacement: String,
}

impl Rules {
    fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 32768 || raw.contains('\0') || raw.lines().count() > 256 { return None; }
        let mut rules = Self::default();
        for line in raw.lines() {
            let text = line.trim();
            if text.is_empty() || text.starts_with('#') {
                rules.tail.push(line.to_owned());
                continue;
            }
            let (pattern, replacement) = text.split_once("=>")?;
            let mut notes = std::mem::take(&mut rules.tail);
            let label = |s: &str| s.trim().strip_prefix('#').map(str::trim_start)
                .is_some_and(|s| s.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("label:")));
            let label = if let Some(i) = notes.iter().rposition(|s| label(s)) {
                notes.remove(i).split_once(':')?.1.trim().to_owned()
            } else { String::new() };
            rules.rows.push(Rule { notes, label, pattern: pattern.trim().to_owned(),
                replacement: replacement.trim().to_owned() });
            if rules.rows.len() > 64 { return None; }
        }
        Some(rules)
    }

    fn text(&self) -> String {
        let mut lines = Vec::new();
        for rule in &self.rows {
            lines.extend(rule.notes.iter().cloned());
            if !rule.label.is_empty() { lines.push(format!("# label: {}", rule.label)); }
            lines.push(format!("{} =>{}", rule.pattern, rule.replacement));
        }
        lines.extend(self.tail.iter().cloned());
        lines.join("\n")
    }
}

struct Target {
    index: usize,
    policy: AppCleanupPolicy,
}

#[derive(Default)]
pub(super) struct Editor {
    policies: Option<Vec<Value>>,
    page: usize,
    target: Option<Target>,
    apps: Option<apps::Picker>,
    rules: Rules,
    discard: bool,
}

impl Editor {
    fn list(&self) -> bool { self.policies.is_some() && self.target.is_none() }

    fn serialized(&self) -> Option<(&'static str, String)> {
        if self.target.is_some() || self.rules.edit.is_some() { return None; }
        if let Some(list) = &self.policies {
            Some((POLICIES, serde_json::to_string(list).ok()?))
        } else { Some((RULES, self.rules.text())) }
    }

    fn adjust(&mut self, i: usize, action: RowAction) {
        fn change<T>(rows: &mut Vec<T>, page: &mut usize, i: usize, action: RowAction) {
            if i >= rows.len() { return; }
            let dest = match action {
                RowAction::Earlier => i.saturating_sub(1),
                RowAction::Later => (i + 1).min(rows.len() - 1),
                RowAction::Delete => {
                    rows.remove(i);
                    *page = (*page).min(rows.len().saturating_sub(1) / PAGE);
                    return;
                }
            };
            rows.swap(i, dest);
            *page = dest / PAGE;
        }
        if self.list() {
            if let Some(list) = self.policies.as_mut() { change(list, &mut self.page, i, action); }
        } else {
            change(&mut self.rules.rows, &mut self.rules.page, i, action);
        }
    }
}

#[derive(Clone, Copy)]
enum RowAction { Earlier, Later, Delete }

fn chip(
    id: &'static str, label: &'static str, selected: bool,
    listener: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    cx: &Context<SettingsModel>,
) -> AnyElement {
    let color = if selected { cx.theme().accent } else { cx.theme().foreground };
    ui::keyboard_button(div().id(id).px_2().py_1().rounded_md().text_size(px(12.))
        .text_color(color).cursor_pointer().bg(cx.theme().secondary)
        .hover(|s| s.bg(cx.theme().secondary_hover)), cx.theme().accent, listener)
        .child(label).into_any_element()
}

impl SettingsModel {
    pub(super) fn open_cleanup(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if self.form.busy { return; }
        if !self.form.areas.contains_key(key) { return; }
        let raw = self.value(key, cx);
        let editor = if key == RULES {
            Rules::parse(&raw).map(|rules| Editor { rules, ..Default::default() })
        } else if raw.len() <= 256 * 1024 {
            // Parse typed and raw independently. This catches duplicate
            // known fields and retains additional legacy fields on a round trip.
            serde_json::from_str::<Vec<AppCleanupPolicy>>(&raw).ok()
                .filter(|list| list.len() <= 128)
                .and_then(|_| serde_json::from_str::<Vec<Value>>(&raw).ok())
                .filter(|list| list.iter().all(Value::is_object))
                .map(|list| Editor { policies: Some(list), ..Default::default() })
        } else { None };
        self.hint = editor.is_none().then(|| "请先在文本框中修正过大或格式异常的草稿。".to_owned());
        self.form.cleanup = editor;
        cx.notify();
    }

    fn reset_cleanup_fields(&mut self) {
        for key in ["rule-label", "rule-pattern", "rule-replace", "target-name", "target-path"] {
            self.form.fields.remove(key);
        }
    }

    pub(super) fn close_cleanup(&mut self) {
        self.form.cleanup = None;
        self.reset_cleanup_fields();
    }

    pub(super) fn back_cleanup(&mut self) {
        if self.form.busy { return; }
        self.hint = None;
        let Some(edit) = &mut self.form.cleanup else { return; };
        if edit.apps.take().is_some() {
            self.form.fields.remove("app-filter");
        } else if edit.rules.edit.take().is_some() {
            for key in ["rule-label", "rule-pattern", "rule-replace"] { self.form.fields.remove(key); }
        } else if edit.target.take().is_some() {
            edit.rules = Rules::default();
            self.reset_cleanup_fields();
        } else if edit.discard {
            self.close_cleanup();
        } else {
            edit.discard = true;
        }
    }

    fn edit_row(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.form.busy { return; }
        self.hint = None;
        let Some(edit) = &mut self.form.cleanup else { return; };
        if edit.list() {
            let Some(list) = edit.policies.as_ref() else { return; };
            if i > list.len() || i >= 128 { self.hint = Some("最多 128 条应用策略。".into()); }
            else {
                let raw = list.get(i).cloned().unwrap_or_else(|| json!({}));
                if let Ok(mut policy) = serde_json::from_value::<AppCleanupPolicy>(raw) {
                    if let Some(rules) = Rules::parse(&policy.cleanup_rules) {
                        if policy.content_types.is_empty() && policy.action == "ignore" {
                            policy.content_types = KINDS.iter().map(|(k, _)| k.to_string()).collect();
                        }
                        edit.rules = rules;
                        edit.target = Some(Target { index: i, policy });
                    } else { self.hint = Some("该应用的规则格式异常，请先在原始策略列表中修正。".into()); }
                }
            }
        } else if i > edit.rules.rows.len() || i >= 64 {
            self.hint = Some("每组最多 64 条规则。".into());
        } else {
            edit.rules.ignore = edit.rules.rows.get(i).is_some_and(|r| r.replacement == IGNORE);
            edit.rules.edit = Some(i);
        }
        cx.notify();
    }

    fn accept_rule(&mut self, cx: &mut Context<Self>) {
        if self.form.busy { return; }
        let label = self.value("rule-label", cx).trim().to_owned();
        let pattern = self.value("rule-pattern", cx).trim().to_owned();
        let value = self.value("rule-replace", cx).trim().to_owned();
        let Some(edit) = &mut self.form.cleanup else { return; };
        let Some(i) = edit.rules.edit else { return; };
        let replacement = if edit.rules.ignore { IGNORE.to_owned() } else { value };
        if label.len() > 256 || pattern.is_empty() || pattern.len() > 512 || replacement.len() > 1024
            || pattern.contains("=>") || pattern.starts_with('#')
            || (!edit.rules.ignore && replacement == IGNORE)
            || [&pattern, &replacement, &label].iter().any(|s| s.contains(['\r','\n','\0']))
        {
            self.hint = Some("请检查名称、单行正则和替换内容。正则不能以 # 开头或包含 =>。忽略整条请用开关。".into());
        } else {
            let rows = &mut edit.rules.rows;
            if i == rows.len() { rows.push(Rule::default()); }
            if let Some(row) = rows.get_mut(i) {
                row.label = label;
                row.pattern = pattern;
                row.replacement = replacement;
                edit.rules.page = i / PAGE;
                self.back_cleanup();
            }
        }
        cx.notify();
    }

    fn accept_target(&mut self, cx: &mut Context<Self>) {
        if self.form.busy { return; }
        let name = self.value("target-name", cx).trim().to_owned();
        let path = self.value("target-path", cx).trim().to_owned();
        let Some(edit) = &mut self.form.cleanup else { return; };
        let (Some(list), Some(target)) = (&mut edit.policies, &edit.target) else { return; };
        let p = &target.policy;
        let rules = edit.rules.text();
        if (name.is_empty() && path.is_empty()) || p.content_types.is_empty()
            || [&name, &path].iter().any(|s| s.len() > 1024 || s.chars().any(char::is_control))
            || rules.len() > 32768 || rules.lines().count() > 256
        {
            self.hint = Some("请填写有效的应用名或路径，至少选一种内容。规则限 32 KiB 和 256 行。".into());
        } else {
            let i = target.index;
            let mut row = if i == list.len() {
                let id = format!("local-{}", std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos());
                json!({ "id": id })
            } else if let Some(old) = list.get(i) { old.clone() } else { return; };
            row["appName"] = json!(name);
            row["appPath"] = json!(path);
            row["action"] = json!(p.action);
            row["enabled"] = json!(p.enabled);
            row["contentTypes"] = json!(p.content_types);
            row["cleanupRules"] = json!(rules);
            let mut draft = list.clone();
            if i < draft.len() { draft[i] = row; } else { draft.push(row); }
            if serde_json::to_vec(&draft).is_ok_and(|data| data.len() <= 256 * 1024) {
                *list = draft;
                edit.page = i / PAGE;
                self.back_cleanup();
            } else {
                self.hint = Some("应用策略总量已超过 256 KiB，未加入草稿。".into());
            }
        }
        cx.notify();
    }

    fn save_cleanup(&mut self, cx: &mut Context<Self>) {
        if self.form.busy || self.reset_pending || !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let Some((key, value)) = self.form.cleanup.as_ref().and_then(Editor::serialized) else { return; };
        self.submit(Command::Preference(key, value.clone()), cx);
        if self.form.busy { self.form.cleanup_save = Some((key, value)); }
    }

    fn rule_inputs(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(edit) = &self.form.cleanup else { return div().into_any_element(); };
        let ignore = edit.rules.ignore;
        let row = edit.rules.rows.get(i);
        let name = row.map(|r| r.label.clone()).unwrap_or_default();
        let pattern = row.map(|r| r.pattern.clone()).unwrap_or_default();
        let replacement = row.filter(|r| r.replacement != IGNORE).map(|r| r.replacement.clone()).unwrap_or_default();
        let mut root = v_flex().w_full().flex_none().gap_2()
            .child(note(format!("{} {} · {}", tr("规则"), i + 1, tr("先加入草稿，最后统一保存。")), cx))
            .child(self.field("rule-label", tr("规则名（可选，最多 256 字节）"), name, false, window, cx))
            .child(self.field("rule-pattern", tr("匹配正则（最多 512 字节）"), pattern, false, window, cx))
            .child(nav_card("rule-ignore", if ignore { tr("命中时忽略整条 ✓") } else { tr("命中时替换 ✓") },
                tr("点击切换动作。"), cx.listener(|m, _, _, cx| {
                    if m.form.busy { return; }
                    if let Some(edit) = &mut m.form.cleanup { edit.rules.ignore = !edit.rules.ignore; }
                    cx.notify();
                }), cx));
        if !ignore {
            root = root.child(self.field("rule-replace", tr("替换内容，留空删除匹配部分，支持 $1、\\n、\\t"), replacement, false, window, cx));
        }
        root.child(nav_card("rule-ok", tr("加入规则草稿"), "", cx.listener(|m, _, _, cx| m.accept_rule(cx)), cx))
            .child(nav_card("rule-back", tr("取消本条修改"), "", cx.listener(|m, _, _, cx| { m.back_cleanup(); cx.notify(); }), cx))
            .into_any_element()
    }

    fn target_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = self.form.cleanup.as_ref().and_then(|edit| edit.target.as_ref()) else {
            return div().into_any_element();
        };
        let p = &target.policy;
        let name = p.app_name.clone();
        let path = p.app_path.clone();
        let enabled = p.enabled;
        let ignore = p.action == "ignore";
        let mut kinds = h_flex().flex_wrap().w_full().gap_1();
        for (kind, title) in KINDS {
            let selected = p.content_types.iter().any(|key| key == kind);
            kinds = kinds.child(chip(kind, if selected { tr(title) } else { match kind {
                "text" => tr("+ 文本"), "code" => tr("+ 代码"), "url" => tr("+ 链接"), "rich_text" => tr("+ 富文本"),
                "image" => tr("+ 图片"), "file" => tr("+ 文件"), _ => tr("+ 视频"),
            } }, selected, cx.listener(move |m, _, _, cx| {
                if m.form.busy { return; }
                if let Some(target) = m.form.cleanup.as_mut().and_then(|e| e.target.as_mut()) {
                    let list = &mut target.policy.content_types;
                    if selected { list.retain(|k| k != kind); } else { list.push(kind.into()); }
                }
                cx.notify();
            }), cx));
        }
        v_flex().flex_none().w_full().gap_2()
            .child(self.field("target-name", tr("来源应用名或 /正则/"), name, false, window, cx))
            .child(self.field("target-path", tr("应用路径或 /正则/（可选）"), path, false, window, cx))
            .child(nav_card("choose-registered-app", tr("从本机注册的应用中选择"), tr("按需读取程序名，不读取启动命令。也可以直接填写上面的输入框。"),
                cx.listener(|m, _, _, cx| m.show_apps(cx)), cx))
            .child(note(tr("仅用于匹配，名称、程序文件名或路径任一命中即可。只对文字内容执行替换，忽略可用于全部类型。"), cx))
            .child(h_flex().w_full().flex_wrap().gap_1()
                .child(chip("policy-enabled", if enabled { tr("已启用 ✓") } else { tr("已停用") }, enabled,
                    cx.listener(|m, _, _, cx| {
                        if m.form.busy { return; }
                        if let Some(target) = m.form.cleanup.as_mut().and_then(|e| e.target.as_mut()) {
                            target.policy.enabled = !target.policy.enabled;
                        }
                        cx.notify();
                    }), cx))
                .child(chip("policy-ignore", if ignore { tr("忽略此来源") } else { tr("使用规则清洗") }, true,
                    cx.listener(move |m, _, _, cx| {
                        if m.form.busy { return; }
                        if let Some(target) = m.form.cleanup.as_mut().and_then(|e| e.target.as_mut()) {
                            target.policy.action = if ignore { "clean" } else { "ignore" }.into();
                        }
                        cx.notify();
                    }), cx)))
            .child(note(tr("适用类型 · 带 + 的类型尚未选中"), cx))
            .child(kinds)
            .into_any_element()
    }

    fn cleanup_rows(&self, cx: &Context<Self>) -> AnyElement {
        let Some(edit) = &self.form.cleanup else { return div().into_any_element(); };
        let list = edit.list();
        let (page, count) = if list {
            (edit.page, edit.policies.as_ref().map_or(0, Vec::len))
        } else { (edit.rules.page, edit.rules.rows.len()) };
        let mut root = v_flex().w_full().flex_none().gap_2()
            .child(nav_card("new-rule", if list { tr("新增应用策略") } else { tr("新增规则") },
                "", cx.listener(move |m, _, _, cx| m.edit_row(count, cx)), cx));
        if count > PAGE {
            let mut bar = h_flex().gap_2().w_full().flex_wrap().justify_between().child(
                div().text_size(px(12.)).child(SharedString::from(format!("{}/{}", page + 1, count.div_ceil(PAGE)))));
            for (key, title, dest) in [("prev", tr("上一页"), page.saturating_sub(1)), ("next", tr("下一页"), page + 1)] {
                if dest == page || dest >= count.div_ceil(PAGE) { continue; }
                bar = bar.child(chip(key, title, false, cx.listener(move |m, _, _, cx| {
                    if let Some(e) = &mut m.form.cleanup {
                        if list { e.page = dest; } else { e.rules.page = dest; }
                    }
                    cx.notify();
                }), cx));
            }
            root = root.child(bar);
        }
        for i in page * PAGE..((page + 1) * PAGE).min(count) {
            let (title, detail) = if list {
                let Some(row) = edit.policies.as_ref().and_then(|v| v.get(i)) else { continue; };
                let title = row["appName"].as_str().filter(|s| !s.is_empty())
                    .or_else(|| row["appPath"].as_str()).unwrap_or(tr("未命名应用"));
                let mode = if row["enabled"] == false { tr("已停用") }
                    else if row["action"] == "ignore" { tr("忽略") } else { tr("清洗") };
                (title, mode.to_owned())
            } else {
                let row = &edit.rules.rows[i];
                let title = if row.label.is_empty() { &row.pattern } else { &row.label };
                let detail = if row.replacement == IGNORE { tr("忽略整条").into() }
                    else { format!("{} → {}", row.pattern, row.replacement) };
                (title.as_str(), detail)
            };
            let mut buttons = h_flex().w_full().gap_1().flex_wrap().child(chip("edit", tr("编辑"), true,
                cx.listener(move |m, _, _, cx| m.edit_row(i, cx)), cx));
            for (id, title, action) in [
                ("up", tr("上移"), RowAction::Earlier), ("down", tr("下移"), RowAction::Later), ("remove", tr("移除"), RowAction::Delete)
            ] {
                if (id == "up" && i == 0) || (id == "down" && i + 1 == count) { continue; }
                buttons = buttons.child(chip(id, title, false, cx.listener(move |m, _, _, cx| {
                    if m.form.busy { return; }
                    if let Some(edit) = &mut m.form.cleanup { edit.adjust(i, action); }
                    m.hint = None;
                    cx.notify();
                }), cx));
            }
            root = root.child(v_flex().id(("cleanup-row", i)).flex_none().w_full().p_2().gap_1()
                .rounded_md().border_1().border_color(cx.theme().border)
                .child(div().text_size(px(12.)).truncate().child(SharedString::from(format!("{}. {title}", i + 1))))
                .child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground).truncate().child(SharedString::from(detail)))
                .child(buttons));
        }
        root.into_any_element()
    }

    pub(super) fn render_cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(edit) = &self.form.cleanup else { return div().into_any_element(); };
        if edit.apps.is_some() { return self.app_picker(window, cx); }
        let list = edit.list();
        let target = edit.target.is_some();
        let ignored = edit.target.as_ref().is_some_and(|t| t.policy.action == "ignore");
        let mut root = v_flex().w_full().flex_none().gap_2()
            .child(section_title(if list { tr("应用策略") } else if target { tr("此应用的策略") } else { tr("全局清洗") }))
            .when_some(self.hint.clone(), |group, hint| group.child(note(hint, cx)));
        if edit.discard {
            return root.child(note(tr("放弃逐条编辑的内容？返回后仍保留进入前的原始草稿。"), cx))
                .child(nav_card("continue-cleanup", tr("继续编辑"), "", cx.listener(|m, _, _, cx| {
                    if let Some(edit) = &mut m.form.cleanup { edit.discard = false; }
                    cx.notify();
                }), cx))
                .child(nav_card("discard-cleanup", tr("放弃并返回"), "", cx.listener(|m, _, _, cx| {
                    m.close_cleanup();
                    cx.notify();
                }), cx)).into_any_element();
        }
        if let Some(i) = edit.rules.edit {
            return root.child(self.rule_inputs(i, window, cx)).into_any_element();
        }
        if target {
            root = root.child(self.target_inputs(window, cx))
                .child(nav_card("apply-target", tr("加入应用策略草稿"), tr("请在应用列表确认顺序并保存。"),
                    cx.listener(|m, _, _, cx| m.accept_target(cx)), cx))
                .child(nav_card("back-to-list", tr("取消本应用修改"), "", cx.listener(|m, _, _, cx| {
                    m.back_cleanup(); cx.notify();
                }), cx));
        } else {
            root = root.child(nav_card("save-cleanup", if list { tr("保存全部应用策略") } else { tr("保存全局规则") },
                tr("按从上到下的顺序生效，校验失败时保留原设置。"), cx.listener(|m, _, _, cx| m.save_cleanup(cx)), cx))
                .child(nav_card("leave-cleanup", tr("不保存并返回…"), "", cx.listener(|m, _, _, cx| {
                    m.back_cleanup(); cx.notify();
                }), cx));
        }
        if ignored {
            return root.child(note(tr("忽略模式暂不执行本应用的清洗规则，切回清洗可继续编辑。"), cx)).into_any_element();
        }
        if !list {
            root = root.child(self.area("sample", tr("本地预览样本，仅试用这组规则，不保存样本"), String::new(), 76., window, cx))
                .child(nav_card("try-cleanup", tr("预览此组清洗结果"), "", cx.listener(|m, _, _, cx| {
                    if let Some(edit) = &m.form.cleanup {
                        m.submit(Command::Preview(edit.rules.text(), m.value("sample", cx)), cx);
                    }
                }), cx));
        }
        root.child(self.cleanup_rows(cx)).into_any_element()
    }
}
