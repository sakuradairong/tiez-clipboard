use super::*;
use crate::assistant::{ASSIGN, CATALOG, Change, Profile};

impl SettingsModel {
    pub(super) fn clear_profile(&mut self) {
        for key in ["ai-id", "ai-base", "ai-model", "ai-key"] { self.form.fields.remove(key); }
        self.form.ai_edit = None;
        self.form.ai_delete = None;
        self.form.ai_thinking = false;
        self.form.ai_saved = false;
    }

    pub(super) fn ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let catalog: Vec<Profile> = serde_json::from_str(&self.val(CATALOG)).unwrap_or_default();
        let mut root = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("AI 助手")))
            .child(self.render_toggle_row("ai_enabled", tr("在文本菜单启用 AI 助手"), self.val_bool("ai_enabled"), cx))
            .child(note(tr("仅手动选择任务后发送确认页的纯文本。请使用信任的服务。密钥由 Windows 当前账户保护，不在界面回显。"), cx))
            .child(section_title(tr("模型与任务分配")));
        let accent = cx.theme().accent;
        for profile in &catalog {
            let editing = profile.id.clone();
            let selected = profile.clone();
            let checking = self.form.ai_check.as_ref().is_some_and(|(id, _)| id == &profile.id);
            let thinking = profile.enable_thinking;
            let delete = editing.clone();
            let confirming = self.form.ai_delete.as_ref() == Some(&delete);
            let mut buttons = h_flex().w_full().flex_wrap().gap_1();
            for (key, label) in ASSIGN {
                let id = profile.id.clone();
                let active = self.val(key) == id || (!self.vals.contains_key(key) && catalog.len() == 1);
                buttons = buttons.child(ui::keyboard_button(div().id(key).p_2().rounded_md()
                    .cursor_pointer().bg(cx.theme().secondary).text_size(px(11.))
                    .text_color(if active { accent } else { cx.theme().secondary_foreground }),
                    accent, cx.listener(move |m, _, _, cx| {
                        m.submit(Command::Ai(Change::Assign { key, id: id.clone() }), cx);
                    })).child(SharedString::from(format!("{}{}", if active { "✓ " } else { "" }, tr(label)))));
            }
            root = root.child(div().id(SharedString::from(format!("provider-{}", profile.id)))
                .w_full().flex_none().flex().flex_col().gap_1().p_2().rounded_md().border_1().border_color(cx.theme().border)
                .child(note(format!("{} · {}{}\n{}", profile.id, profile.model,
                    if thinking { tr(" · 思考") } else { "" }, profile.base_url), cx))
                .child(buttons)
                .when_some(self.form.ai_status.get(&profile.id).cloned(), |row, status| row.child(note(status, cx)))
                .child(nav_card("check-provider", if checking { "取消检查" } else { tr("检查模型连接") },
                    tr("只发送固定问候 Hi，可能产生少量费用。"), cx.listener(move |m, _, _, cx| {
                        if let Some((id, stop)) = &m.form.ai_check {
                            if *id == selected.id { stop.store(true, Ordering::Release); }
                            return;
                        }
                        if m.form.busy || !m.writes_enabled.load(Ordering::Acquire) { return; }
                        let cancel = Arc::new(AtomicBool::new(false));
                        m.form.ai_status.remove(&selected.id);
                        m.form.ai_saved = false;
                        if m.ops_tx.send(OpRequest::CheckModel(selected.clone(), cancel.clone())).is_ok() {
                            m.form.ai_check = Some((selected.id.clone(), cancel));
                            m.form.busy = true;
                            m.hint = None;
                        } else { m.hint = Some("设置工作线程不可用。".into()); }
                        cx.notify();
                    }), cx))
                .child(nav_card("edit-provider", tr("编辑此模型"), "", cx.listener(move |m, _, _, cx| {
                    if m.form.busy { return; }
                    m.clear_profile();
                    m.form.ai_edit = Some(editing.clone());
                    m.form.ai_thinking = thinking;
                    cx.notify();
                }), cx))
                .child(nav_card("delete-provider", if confirming { tr("再次点击确认移除模型和密钥") } else { tr("移除模型…") }, "",
                    cx.listener(move |m, _, _, cx| {
                        if m.form.busy { return; }
                        if confirming { m.submit(Command::Ai(Change::Delete(delete.clone())), cx); }
                        else { m.form.ai_delete = Some(delete.clone()); cx.notify(); }
                    }), cx)));
        }
        let current = catalog.iter().find(|p| Some(&p.id) == self.form.ai_edit.as_ref());
        let existing = current.is_some();
        if let Some(p) = current {
            root = root.child(section_title(tr("编辑模型"))).child(note(format!("{} {}", tr("编号"), p.id), cx));
        } else {
            root = root.child(section_title(tr("新增模型")))
                .child(self.field("ai-id", tr("模型编号，例如 main"), String::new(), false, window, cx));
        }
        let base = current.map(|p| p.base_url.clone()).unwrap_or_default();
        let model = current.map(|p| p.model.clone()).unwrap_or_default();
        root.child(self.field("ai-base", tr("兼容 OpenAI 的接口根地址，通常以 /v1 结尾"), base, false, window, cx))
            .child(self.field("ai-model", tr("模型名称"), model, false, window, cx))
            .child(self.field("ai-key", tr("API 密钥（编辑时留空沿用原地址的密钥）"), String::new(), true, window, cx))
            .child(nav_card("thinking", if self.form.ai_thinking { tr("思考模式已开启 · 点击关闭") } else { tr("思考模式已关闭 · 点击开启") },
                tr("仅在模型支持 enable_thinking 时开启。"), cx.listener(|m, _, _, cx| {
                    if !m.form.busy { m.form.ai_thinking = !m.form.ai_thinking; cx.notify(); }
                }), cx))
            .child(nav_card("save-provider", tr("保存模型"), tr("首个模型会自动用于全部任务。"), cx.listener(move |m, _, _, cx| {
                let id = m.form.ai_edit.clone().unwrap_or_else(|| m.value("ai-id", cx).trim().to_owned());
                let profile = Profile { id, base_url: m.value("ai-base", cx).trim().to_owned(),
                    model: m.value("ai-model", cx).trim().to_owned(), enable_thinking: m.form.ai_thinking };
                m.submit(Command::Ai(Change::Save { profile, key: m.value("ai-key", cx), existing }), cx);
            }), cx))
            .child(nav_card("new-provider", tr("清空草稿并新建"), "", cx.listener(|m, _, _, cx| {
                if !m.form.busy { m.clear_profile(); cx.notify(); }
            }), cx))
            .child(self.field("ai-lang", tr("翻译目标  zh、en、ja、de、fr 或 auto_zh_en"), self.val("ai_target_lang"), false, window, cx))
            .child(self.field("ai-budget", tr("思考预算  1024 至 8192"), self.val("ai_thinking_budget"), false, window, cx))
            .child(nav_card("ai-options", tr("保存语言与思考预算"), "", cx.listener(|m, _, _, cx| {
                m.submit(Command::Ai(Change::Options { language: m.value("ai-lang", cx).trim().to_owned(),
                    budget: m.value("ai-budget", cx).trim().to_owned() }), cx);
            }), cx))
            .when_some(self.hint.clone(), |root, hint| root.child(note(hint, cx))).into_any_element()
    }
}
