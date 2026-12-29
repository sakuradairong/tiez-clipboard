//! Name suggestions for capture rules. Never run a command or resolve an
//! executable, icon, shortcut, association or network path from the registry.
use super::*;

#[derive(Default)]
pub(super) struct Picker {
    request: Arc<()>,
    names: Option<Vec<String>>,
    filter: String,
    page: usize,
}

fn registered_names() -> Vec<String> {
    #[cfg(not(windows))]
    {
        return Vec::new();
    }
    #[cfg(windows)]
    {
    use winreg::{RegKey, enums::*};
    const PATHS: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
    let mut names = std::collections::BTreeMap::new();
    for (root, key, view) in [
        (HKEY_CURRENT_USER, PATHS, 0),
        (HKEY_LOCAL_MACHINE, PATHS, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, PATHS, KEY_WOW64_32KEY),
        (HKEY_CLASSES_ROOT, "Applications", 0),
    ] {
        let Ok(key) = RegKey::predef(root).open_subkey_with_flags(key, KEY_ENUMERATE_SUB_KEYS | view)
            else { continue; };
        for name in key.enum_keys().take(2048).flatten() {
            if crate::extensions::shutdown::requested() { return Vec::new(); }
            if !(5..=256).contains(&name.len()) || name.trim() != name
                || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
                || name.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                || !name.to_ascii_lowercase().ends_with(".exe") { continue; }
            names.entry(name.to_lowercase()).or_insert(name);
            if names.len() >= 2048 { break; }
        }
        if names.len() >= 2048 { break; }
    }
    names.into_values().collect()
    }
}

impl SettingsModel {
    pub(super) fn show_apps(&mut self, cx: &mut Context<Self>) {
        if self.form.busy || !self.writes_enabled.load(Ordering::Acquire) { return; }
        let Some(edit) = self.form.cleanup.as_mut().filter(|e| e.target.is_some() && e.apps.is_none()) else { return; };
        let Some(guard) = crate::extensions::shutdown::try_enter(crate::extensions::shutdown::WriteKind::Other)
            else { return; };
        let picker = Picker::default();
        let request = picker.request.clone();
        edit.apps = Some(picker);
        self.hint = None;
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let _guard = guard;
            registered_names()
        });
        cx.spawn(async move |this, cx| {
            let names = work.await;
            let _ = this.update(cx, |m, cx| {
                let Some(picker) = m.form.cleanup.as_mut().and_then(|e| e.apps.as_mut()) else { return; };
                if Arc::ptr_eq(&request, &picker.request) {
                    picker.names = Some(names);
                    cx.notify();
                }
            });
        }).detach();
    }

    pub(super) fn app_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut root = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("选择来源应用")))
            .child(note(tr("选择后将替换草稿中的应用名并清空路径。这里仅列出已注册的程序名，找不到时可返回手动填写。"), cx))
            .child(nav_card("apps-back", tr("取消选择"), "", cx.listener(|m, _, _, cx| {
                m.back_cleanup();
                cx.notify();
            }), cx))
            .child(self.field("app-filter", tr("搜索程序名"), String::new(), false, window, cx))
            .child(nav_card("filter-apps", tr("筛选应用"), "", cx.listener(|m, _, _, cx| {
                let filter = m.value("app-filter", cx);
                if let Some(picker) = m.form.cleanup.as_mut().and_then(|e| e.apps.as_mut()) {
                    picker.filter = filter.trim().chars().take(256).collect::<String>().to_lowercase();
                    picker.page = 0;
                    cx.notify();
                }
            }), cx));
        let Some(picker) = self.form.cleanup.as_ref().and_then(|e| e.apps.as_ref()) else { return root.into_any_element(); };
        let Some(names) = &picker.names else { return root.child(note(tr("正在读取应用名…"), cx)).into_any_element(); };
        let filtered = names.iter().filter(|name| picker.filter.is_empty() || name.to_lowercase().contains(&picker.filter))
            .collect::<Vec<_>>();
        if filtered.is_empty() {
            return root.child(note(tr("未找到匹配的程序名，请调整筛选或手动填写。"), cx)).into_any_element();
        }
        let pages = filtered.len().div_ceil(PAGE);
        let page = picker.page.min(pages - 1);
        let mut bar = h_flex().w_full().flex_wrap().gap_2()
            .child(note(format!("{} / {pages}", page + 1), cx));
        for (id, title, dest) in [("prev-apps", tr("上一页"), page.saturating_sub(1)), ("next-apps", tr("下一页"), page + 1)] {
            if dest == page || dest >= pages { continue; }
            bar = bar.child(chip(id, title, false, cx.listener(move |m, _, _, cx| {
                if let Some(picker) = m.form.cleanup.as_mut().and_then(|e| e.apps.as_mut()) {
                    picker.page = dest;
                    cx.notify();
                }
            }), cx));
        }
        root = root.child(bar);
        for (index, name) in filtered.into_iter().enumerate().skip(page * PAGE).take(PAGE) {
            let name = name.clone();
            let label = SharedString::from(name.clone());
            let request = picker.request.clone();
            root = root.child(ui::keyboard_button(
                div().id(("app-name", index)).w_full().px_3().py_2().rounded_md()
                    .text_size(px(12.)).bg(cx.theme().secondary).cursor_pointer().truncate()
                    .hover(|s| s.bg(cx.theme().secondary_hover)),
                cx.theme().accent, cx.listener(move |m, _, _, cx| {
                    let Some(e) = m.form.cleanup.as_mut() else { return; };
                    if !e.apps.as_ref().is_some_and(|p| Arc::ptr_eq(&p.request, &request)) { return; }
                    let Some(target) = &mut e.target else { return; };
                    target.policy.app_name = name.clone();
                    target.policy.app_path.clear();
                    m.form.fields.remove("target-name");
                    m.form.fields.remove("target-path");
                    m.back_cleanup();
                    cx.notify();
                })
            ).child(label));
        }
        root.into_any_element()
    }
}
