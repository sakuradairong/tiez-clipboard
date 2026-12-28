//! A single shortcut draft in the focused settings view. The GPUI
//! subscription is removed before committing the chord to its input.
use super::*;
use crate::win32;

pub(super) struct Recording {
    key: &'static str,
    request: Arc<()>,
    _keys: gpui::Subscription,
    _blur: gpui::Subscription,
    _activation: gpui::Subscription,
}

fn chord(stroke: &gpui::Keystroke) -> Option<String> {
    let modifiers = stroke.modifiers;
    // Shifted punctuation can lose its physical modifier in the Windows
    // backend. Keep manual entry available for layout-dependent symbols.
    let key = stroke.key.as_str();
    if modifiers.function || !key.bytes().all(|b| b.is_ascii_alphanumeric()) { return None; }
    let mut parts = Vec::new();
    if modifiers.control { parts.push("Ctrl"); }
    if modifiers.alt { parts.push("Alt"); }
    if modifiers.shift { parts.push("Shift"); }
    if modifiers.platform { parts.push("Win"); }
    parts.push(key);
    let combo = win32::parse_hotkey(&parts.join("+"))?;
    if (!modifiers.control && !modifiers.alt && !modifiers.platform && !(0x70..=0x87).contains(&combo.key))
        || combo.key == 0x7b { return None; }
    Some(win32::hotkey_label(combo))
}

impl SettingsModel {
    pub(crate) fn cancel_recording(&mut self, cx: &mut Context<Self>) -> bool {
        if self.form.recording.take().is_none() { return false; }
        cx.notify();
        true
    }

    fn record_shortcut(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        window.prevent_default();
        let same = self.form.recording.as_ref().is_some_and(|r| r.key == key);
        self.cancel_recording(cx);
        if same || self.form.busy || self.input_is_composing(window, cx)
            || !self.writes_enabled.load(Ordering::SeqCst) { return; }
        let Some(hwnd) = crate::model::hwnd_of(window).filter(|h| *h != 0) else { return; };
        if !win32::activate_panel(win32::HWND(hwnd as *mut _)) { return; }
        self.focus_handle.focus(window, cx);
        let focus = self.focus_handle.clone();
        let weak = cx.weak_entity();
        let request = Arc::new(());
        let active = request.clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if !focus.is_focused(window) || !window.is_window_active()
                || crate::model::hwnd_of(window) != Some(hwnd)
                || !win32::panel_is_foreground(win32::HWND(hwnd as *mut _)) { return; }
            let stroke = &event.keystroke;
            if matches!(stroke.key.as_str(), "shift" | "control" | "alt" | "platform" | "function") { return; }
            let _ = weak.update(cx, |m, cx| {
                if !m.form.recording.as_ref().is_some_and(|r| Arc::ptr_eq(&r.request, &active)) { return; }
                m.cancel_recording(cx);
                if std::time::Instant::now() >= deadline || m.form.busy
                    || !m.writes_enabled.load(Ordering::SeqCst) || m.input_is_composing(window, cx) { return; }
                cx.stop_propagation();
                window.prevent_default();
                if stroke.key == "escape" { return; }
                if let (Some(value), Some(input)) = (chord(stroke), m.form.fields.get(key)) {
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                    m.hint = None;
                } else {
                    m.hint = Some(tiez_core::error::AppError::Validation(
                        "无法录入此组合，请使用 Ctrl、Alt 或 Win 加字母等按键，或手动填写。".into()
                    ).to_string());
                }
            });
        });
        let blur = cx.on_blur(&self.focus_handle, window, |m, _, cx| { m.cancel_recording(cx); });
        let activation = cx.observe_window_activation(window, |m, window, cx| {
            if !window.is_window_active() { m.cancel_recording(cx); }
        });
        self.form.recording = Some(Recording {
            key, request: request.clone(), _keys: keys, _blur: blur, _activation: activation,
        });
        cx.spawn(async move |this, cx| {
            smol::Timer::at(deadline).await;
            let _ = this.update(cx, |m, cx| {
                if m.form.recording.as_ref().is_some_and(|r| Arc::ptr_eq(&r.request, &request)) {
                    m.cancel_recording(cx);
                }
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn shortcut_field(&mut self, key: &'static str, label: &'static str, value: String,
        window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let active = self.form.recording.as_ref().is_some_and(|r| r.key == key);
        let button = ui::keyboard_button(div().id(key).rounded_md().flex_none().px_2().py_1()
            .bg(cx.theme().secondary).text_size(px(11.)).cursor_pointer().block_mouse_except_scroll()
            .hover(|s| s.bg(cx.theme().secondary_hover)), cx.theme().accent,
            cx.listener(move |m, _, window, cx| m.record_shortcut(key, window, cx)))
            .child(if active { tr("取消录入") } else { tr("按键录入") });
        v_flex().flex_none().w_full().gap_1()
            .child(h_flex().w_full().gap_2().items_end()
                .child(div().flex_1().min_w_0().child(self.field(key, label, value, false, window, cx)))
                .child(button))
            .when(active, |row| row.child(note(tr("请按组合键，Esc 取消。15 秒内未收到按键会停止。系统占用的组合可尝试手动填写。"), cx)))
            .into_any_element()
    }
}
