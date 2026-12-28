use super::*;
use gpui_component::input::{Textarea, TextareaState};
use tiez_core::error::AppResult;

#[derive(Clone)]
pub(crate) enum Command {
    Hotkeys(HashMap<String, String>),
    SearchStatus,
    Preview(String, String),
    PreviewPrivacy { kinds: String, rules: String, sample: String },
    PreviewSource { global: String, policies: String, app: String, path: String, sample: String },
    Preference(&'static str, String),
    Exchange(tiez_core::services::exchange::Action, String, String),
    OpenFolder { exchange: bool },
    Location(tiez_core::startup::location::Action),
    Ai(crate::assistant::Change),
    Mqtt(crate::mqtt::Command),
    Updates(crate::desktop::updater::Change),
}

// Configuration drafts may contain credentials. Don't derive Debug here.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SettingsCommand")
    }
}

impl Command {
    pub(crate) fn execute(self, core: &tiez_core::Core) -> AppResult<String> {
        match self {
            Self::Hotkeys(draft) => crate::win32::hotkeys::save(core, draft),
            Self::SearchStatus => Ok(core.search_cache_status()),
            Self::Ai(change) => crate::assistant::save(core, change),
            Self::Mqtt(action) => crate::mqtt::configure(core, action),
            Self::Updates(change) => crate::desktop::updater::configure(core, change),
            Self::Exchange(action, name, cursor) => tiez_core::services::exchange::execute(core, action, name, cursor),
            Self::Location(action) => tiez_core::startup::location::configure(
                core, action, crate::desktop::instance_data_lock,
            ),
            Self::OpenFolder { exchange } => {
                tiez_core::services::exchange::open_folder(core, exchange, crate::win32::open_default)?;
                Ok(tr("已打开目录。").into())
            }
            Self::Preview(rules, sample) => {
                tiez_core::services::clipboard::validate_rules(&rules, Some(&sample))
            }
            Self::PreviewPrivacy { kinds, rules, sample } => {
                tiez_core::services::clipboard::preview_privacy(&kinds, &rules, &sample)
            }
            Self::PreviewSource { global, policies, app, path, sample } => {
                tiez_core::services::clipboard::preview_for_source(&global, &policies, &app, &path, &sample)
            }
            Self::Preference("app.quick_paste_modifier", value) => crate::win32::hotkeys::save_quick(core, value),
            Self::Preference(key, value) => {
                core.save_setting(key.to_owned(), value)?;
                Ok(tr("设置已保存。").into())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Draft {
    pub fields: HashMap<&'static str, Entity<InputState>>,
    pub areas: HashMap<&'static str, Entity<TextareaState>>,
    pub cleanup: Option<cleanup::Editor>,
    pub cleanup_save: Option<(&'static str, String)>,
    pub import: Option<(tiez_core::services::exchange::Action, String)>,
    pub location: Option<tiez_core::startup::location::Action>,
    pub ai_edit: Option<String>,
    pub ai_delete: Option<String>,
    pub ai_thinking: bool,
    pub ai_saved: bool,
    pub ai_check: Option<(String, Arc<AtomicBool>)>,
    pub ai_status: HashMap<String, String>,
    pub mqtt_clear: bool,
    pub mqtt_apply: bool,
    pub mqtt_notify: Option<bool>,
    pub automatic_check: Option<bool>,
    pub recording: Option<recording::Recording>,
    pub busy: bool,
}

impl SettingsModel {
    pub(super) fn submit(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.form.busy || self.reset_pending || !self.writes_enabled.load(Ordering::SeqCst) { return; }
        self.cancel_recording(cx);
        self.form.ai_saved = matches!(&command, Command::Ai(crate::assistant::Change::Save { .. } | crate::assistant::Change::Delete(_)));
        if self.form.ai_saved { self.form.fields.remove("ai-key"); }
        self.form.mqtt_apply = matches!(&command, Command::Mqtt(crate::mqtt::Command::Connect(_)));
        if self.form.mqtt_apply {
            self.form.fields.remove("mqtt-password");
            self.form.fields.remove("mqtt-user");
        }
        self.form.busy = self.ops_tx.send(OpRequest::Configure(command)).is_ok();
        self.hint = Some(if self.form.busy { tr("正在处理…").into() } else { "设置工作线程不可用。".into() });
        cx.notify();
    }

    pub(super) fn field(
        &mut self, key: &'static str, label: &'static str, default: String,
        secret: bool, window: &mut Window, cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = self.form.fields.entry(key).or_insert_with(|| {
            cx.new(|cx| InputState::new(window, cx).masked(secret).default_value(default))
        });
        v_flex().flex_none().w_full().gap_1()
            .child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground).child(tr(label)))
            .child(input_frame(cx).child(Input::new(input).small().disabled(self.form.busy)))
            .into_any_element()
    }

    pub(super) fn area(
        &mut self, key: &'static str, label: &'static str, default: String,
        height: f32, window: &mut Window, cx: &mut Context<Self>,
    ) -> AnyElement {
        let area = self.form.areas.entry(key).or_insert_with(|| {
            cx.new(|cx| TextareaState::new(window, cx).default_value(default))
        });
        v_flex().flex_none().w_full().gap_1()
            .child(note(label, cx))
            .child(input_frame(cx).child(Textarea::new(area).h(px(height)).small().disabled(self.form.busy)))
            .into_any_element()
    }

    pub(super) fn save_field(&self, key: &'static str, label: &'static str, cx: &Context<Self>) -> AnyElement {
        nav_card(key, label, "", cx.listener(move |m, _, _, cx| {
            m.submit(Command::Preference(key, m.value(key, cx)), cx);
        }), cx)
    }

    pub(super) fn value(&self, key: &str, cx: &gpui::App) -> String {
        self.form.fields.get(key).map(|f| f.read(cx).value().to_string())
            .or_else(|| self.form.areas.get(key).map(|f| f.read(cx).value().to_string()))
            .unwrap_or_default()
    }

    pub(super) fn update_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::desktop::updater::{Change, AUTO, ENABLED, ENDPOINT, RELEASES};
        let automatic = self.form.automatic_check.unwrap_or_else(|| self.val_bool(AUTO));
        let enabled = self.val_bool(ENABLED);
        v_flex().w_full().flex_none().gap_2()
            .child(section_title(tr("GPUI 版本更新")))
            .child(note(tr(crate::desktop::updater::policy_hint()), cx))
            .child(note(tr("仅填写维护者提供的 GPUI 专用 HTTPS 地址，不含凭据、查询参数或片段。不要使用旧版 Tauri 更新源。"), cx))
            .child(self.field(ENDPOINT, tr("版本清单地址"), self.val(ENDPOINT), false, window, cx))
            .child(self.field(RELEASES, tr("发布页地址"), self.val(RELEASES), false, window, cx))
            .child(nav_card("updates-startup", if automatic { tr("启动检查 ✓") } else { tr("启动检查已关闭") },
                tr("点击切换，保存后生效。仅检查一次，不自动下载或打开面板。"), cx.listener(move |m, _, _, cx| {
                    if !m.form.busy { m.form.automatic_check = Some(!automatic); cx.notify(); }
                }), cx))
            .child(nav_card("updates-save", tr("保存地址并启用检查"), "", cx.listener(move |m, _, _, cx| {
                let change = Change::Save { endpoint: m.value(ENDPOINT, cx), releases: m.value(RELEASES, cx), automatic };
                m.submit(Command::Updates(change), cx);
            }), cx))
            .when(enabled, |group| group.child(nav_card("updates-disable", tr("关闭更新检查"), tr("保留地址，放弃未安装的更新。"),
                cx.listener(|m, _, _, cx| {
                    m.form.automatic_check = Some(false);
                    m.submit(Command::Updates(Change::Disable), cx);
                }), cx)))
            .when_some(self.hint.clone(), |group, hint| group.child(note(hint, cx)))
            .child(nav_card("updates-open", tr("桌面与更新"), tr("查看检查结果和下载进度。"), cx.listener(|m, _, _, _| {
                let _ = m.desktop_ui.try_send(crate::UiMsg::Desktop(crate::desktop::UiEvent::OpenDesktopSettings));
            }), cx)).into_any_element()
    }

    pub(super) fn hotkeys(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::win32::hotkeys::FIELDS;
        let mut root = v_flex().flex_none().w_full().gap_2()
            .child(section_title(tr("全局快捷键")))
            .child(note(tr("输入组合，如 Ctrl+Shift+Space。除呼出键外可留空停用。填写顺序键会开启队列，清空会关闭队列。保存后立即生效。"), cx));
        root = root.child(note(tr("Win+V 仅尝试普通注册。系统占用时请换用其他组合，不更改系统剪贴板设置。"), cx));
        for (key, label) in FIELDS {
            if key == "app.relay_send_hotkey" {
                root = root.child(note(tr("接力热键默认留空。设置后按键会直接向所配 HTTPS WebDAV 发送当前公开文本（32 KiB 以内），或将最新接力复制到剪贴板。请先在「文件传输」配置共享密钥。便携模式不支持。"), cx));
            }
            let default = if (key == "app.sequential_hotkey" && !self.val_bool("app.sequential_mode"))
                || (key.starts_with("app.relay_") && !self.val_bool(crate::win32::hotkeys::RELAY)) {
                String::new()
            } else { self.val(key) };
            root = root.child(self.shortcut_field(key, label, default, window, cx));
        }
        root.child(nav_card("apply-hotkeys", tr("注册并保存"), tr("有冲突时保留之前的组合。"),
            cx.listener(|m, _, _, cx| {
                let values = FIELDS.into_iter().map(|(k, _)| (k.to_string(), m.value(k, cx))).collect();
                m.submit(Command::Hotkeys(values), cx);
            }), cx)).into_any_element()
    }
}

pub(super) fn input_frame(cx: &mut Context<SettingsModel>) -> gpui::Div {
    div().w_full().min_w_0().block_mouse_except_scroll()
        .capture_any_mouse_down(cx.listener(|_, e: &gpui::MouseDownEvent, window, _| {
            if e.button == gpui::MouseButton::Left {
                if let Some(hwnd) = crate::model::hwnd_of(window) {
                    crate::win32::activate_panel(crate::win32::HWND(hwnd as *mut _));
                }
            }
        }))
}

pub(super) fn note(text: impl Into<SharedString>, cx: &Context<SettingsModel>) -> AnyElement {
    div().w_full().flex_none().text_size(px(11.)).line_height(relative(1.55))
        .text_color(cx.theme().muted_foreground).child(text.into()).into_any_element()
}
