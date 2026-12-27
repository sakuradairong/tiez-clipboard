use super::*;
use gpui_component::input::{Textarea, TextareaState};
use tiez_core::error::AppResult;

#[derive(Clone)]
pub(crate) enum Command {
    Hotkeys(HashMap<String, String>),
    Preview(String, String),
    Preference(&'static str, String),
    Exchange(tiez_core::services::exchange::Action, String, String),
    OpenFolder { exchange: bool },
    Ai(crate::assistant::Change),
    Mqtt(crate::mqtt::Command),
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
            Self::Ai(change) => crate::assistant::save(core, change),
            Self::Mqtt(action) => crate::mqtt::configure(core, action),
            Self::Exchange(action, name, cursor) => tiez_core::services::exchange::execute(core, action, name, cursor),
            Self::OpenFolder { exchange } => {
                tiez_core::services::exchange::open_folder(core, exchange, crate::win32::open_default)?;
                Ok("已打开目录。".into())
            }
            Self::Preview(rules, sample) => {
                tiez_core::services::clipboard::validate_rules(&rules, Some(&sample))
            }
            Self::Preference("app.quick_paste_modifier", value) => crate::win32::hotkeys::save_quick(core, value),
            Self::Preference(key, value) => {
                core.save_setting(key.to_owned(), value)?;
                Ok("设置已保存。".into())
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Draft {
    pub fields: HashMap<&'static str, Entity<InputState>>,
    pub areas: HashMap<&'static str, Entity<TextareaState>>,
    pub import: Option<(tiez_core::services::exchange::Action, String)>,
    pub ai_edit: Option<String>,
    pub ai_delete: Option<String>,
    pub ai_thinking: bool,
    pub ai_saved: bool,
    pub mqtt_clear: bool,
    pub mqtt_apply: bool,
    pub mqtt_notify: Option<bool>,
    pub busy: bool,
}

impl SettingsModel {
    pub(super) fn submit(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.form.busy || self.reset_pending || !self.writes_enabled.load(Ordering::SeqCst) { return; }
        self.form.ai_saved = matches!(&command, Command::Ai(crate::assistant::Change::Save { .. } | crate::assistant::Change::Delete(_)));
        if self.form.ai_saved { self.form.fields.remove("ai-key"); }
        self.form.mqtt_apply = matches!(&command, Command::Mqtt(crate::mqtt::Command::Connect(_)));
        if self.form.mqtt_apply {
            self.form.fields.remove("mqtt-password");
            self.form.fields.remove("mqtt-user");
        }
        self.form.busy = self.ops_tx.send(OpRequest::Configure(command)).is_ok();
        self.hint = Some(if self.form.busy { "正在处理…".into() } else { "设置工作线程不可用。".into() });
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
            .child(div().text_size(px(11.)).text_color(cx.theme().muted_foreground).child(label))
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

    pub(super) fn hotkeys(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::win32::hotkeys::FIELDS;
        let mut root = v_flex().flex_none().w_full().gap_2()
            .child(section_title("全局快捷键"))
            .child(note("输入组合，如 Ctrl+Shift+Space。除呼出键外可留空停用。填写顺序键会开启队列，清空会关闭队列。保存后立即生效。", cx));
        for (key, label) in FIELDS {
            let default = if key == "app.sequential_hotkey" && !self.val_bool("app.sequential_mode") {
                String::new()
            } else { self.val(key) };
            root = root.child(self.field(key, label, default, false, window, cx));
        }
        root.child(nav_card("apply-hotkeys", "注册并保存", "有冲突时保留之前的组合。",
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
