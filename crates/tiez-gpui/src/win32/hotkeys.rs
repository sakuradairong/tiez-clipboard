//! The message pump owns registrations. Reserve the new chords before
//! persistence, keep the old set on error, and never wait for SQLite here.
use super::{hotkey_label, parse_hotkey, HotkeyCombo};
use crate::{UiMsg, WinEvent};
use std::collections::HashMap;
use std::sync::{mpsc, OnceLock, atomic::Ordering};
use std::time::Duration;
use tiez_core::error::{AppError, AppResult};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tiez_core::infrastructure::windows_api::{win_clipboard, window_tracker::PasteTarget};
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT},
        WindowsAndMessaging::{PostThreadMessageW, WM_APP},
    },
};

pub const FIELDS: [(&str, &str); 7] = [
    ("app.hotkey", "呼出或收起"),
    ("app.search_hotkey", "显示搜索框"),
    ("app.rich_paste_hotkey", "粘贴首条，保留格式"),
    ("app.plain_paste_hotkey", "粘贴首条纯文本"),
    ("app.sequential_hotkey", "按采集顺序粘贴"),
    ("app.relay_send_hotkey", "加密发送当前剪贴板文本"),
    ("app.relay_fetch_hotkey", "从接力取回到剪贴板"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action { Toggle, Search, Rich, Plain, Next, RelaySend, RelayFetch, Edge { ticket: u64, row: usize } }

type Map = Vec<(HotkeyCombo, Action)>;
const ACTIONS: [Action; 7] = [Action::Toggle, Action::Search, Action::Rich, Action::Plain,
    Action::Next, Action::RelaySend, Action::RelayFetch];
const WAKE: u32 = WM_APP + 116;
const ENABLED: &str = "app.gpui_shortcuts_configured";
pub const RELAY: &str = "app.gpui_relay_shortcuts";
type Values = HashMap<String, String>;

fn invalid(text: impl Into<String>) -> AppError { AppError::Validation(text.into()) }

fn bindings(values: &Values, main: Option<HotkeyCombo>) -> AppResult<Map> {
    let mut result: Map = Vec::new();
    for ((key, label), action) in FIELDS.into_iter().zip(ACTIONS) {
        let raw = values.get(key).map(|v| v.trim()).unwrap_or_default();
        if raw.is_empty() && action != Action::Toggle { continue; }
        if matches!(action, Action::RelaySend | Action::RelayFetch) && main.is_some()
            && (tiez_core::PORTABLE_BUILD || values.get(RELAY).is_none_or(|v| v != "true")) {
            continue;
        }
        let combo = if let (Action::Toggle, Some(combo)) = (action, main) {
            combo
        } else {
            let combo = parse_hotkey(raw).filter(|combo| {
                raw.len() <= 64 && raw.split('+').count() == combo.modifiers.count_ones() as usize + 1
                    && (combo.modifiers & !4 != 0 || (0x70..=0x87).contains(&combo.key))
                    && combo.key != 0x7b
            }).ok_or_else(|| invalid(format!("{label}请使用 Ctrl、Alt 或 Win 加一个按键，或使用功能键（保留 F12）。")))?;
            if ["Ctrl+V", "Ctrl+C", "Ctrl+X", "Shift+Insert", "Ctrl+Insert", "Ctrl+Shift+Delete",
                "Alt+Tab", "Alt+F4", "Alt+Up", "Alt+Down", "Alt+S", "Alt+G", "Alt+X", "Alt+D", "Alt+P",
                "Alt+Shift+T", "Alt+Shift+N", "Alt+Shift+L"]
                .iter().any(|s| parse_hotkey(s) == Some(combo)) {
                return Err(invalid(format!("{label}与系统或面板快捷键冲突。")));
            }
            combo
        };
        if result.iter().any(|(existing, _)| *existing == combo)
            || conflicts_with_quick(combo, values.get("app.quick_paste_modifier").map(String::as_str))
        {
            return Err(invalid(format!("{label}与另一项热键冲突。")));
        }
        result.push((combo, action));
    }
    Ok(result)
}

fn conflicts_with_quick(combo: HotkeyCombo, key: Option<&str>) -> bool {
    let Some(modifier) = key.filter(|s| matches!(*s, "ctrl" | "alt" | "shift" | "win")) else { return false; };
    (1..=9).any(|n| parse_hotkey(&format!("{modifier}+{n}")) == Some(combo))
}

pub fn save_quick(core: &tiez_core::Core, modifier: String) -> AppResult<String> {
    for (key, _) in FIELDS {
        if key.starts_with("app.relay_") && core.db.settings_repo.get(RELAY)?.as_deref() != Some("true") {
            continue;
        }
        if let Some(combo) = core.db.settings_repo.get(key)?.and_then(|raw| parse_hotkey(&raw)) {
            if conflicts_with_quick(combo, Some(&modifier)) {
                return Err(invalid("数字快贴与已有热键冲突，请更换修饰键。"));
            }
        }
    }
    core.save_setting("app.quick_paste_modifier".into(), modifier)?;
    Ok("数字快贴设置已保存。".into())
}

pub fn startup(values: &Values, combo: HotkeyCombo, disabled: bool) -> Map {
    if !disabled && values.get(ENABLED).is_some_and(|v| v == "true") {
        if let Ok(map) = bindings(values, Some(combo)) { return map; }
    }
    vec![(combo, Action::Toggle)]
}

struct Control {
    id: u32,
    tx: mpsc::Sender<Proposal>,
    edge: mpsc::Sender<EdgeKeys>,
    forced: bool,
}

#[derive(Clone, Copy)]
struct EdgeKeys { ticket: u64, modifiers: u32, rows: u16 }

/// Temporary registrations exist only for this explicitly opted-in parked
/// list. No key hook, keyboard polling or permanent digit shortcuts.
pub fn edge_keys(ticket: u64, modifier: &str, rows: u16) {
    let Some(control) = CONTROL.get() else { return; };
    let modifiers = match modifier { "ctrl" => 2, "alt" => 1, _ => 0 };
    if control.edge.send(EdgeKeys { ticket, modifiers, rows }).is_ok() { wake(control); }
}

struct Proposal {
    map: Map,
    prepared: mpsc::SyncSender<AppResult<()>>,
    finish: mpsc::Receiver<bool>,
    done: mpsc::SyncSender<()>,
}

static CONTROL: OnceLock<Control> = OnceLock::new();

fn wake(control: &Control) {
    // A full queue is fine. The pump also checks commands on ordinary messages.
    let _ = unsafe { PostThreadMessageW(control.id, WAKE, WPARAM(0), LPARAM(0)) };
}

/// Called only by the serialized ops worker. No DB lock crosses a Win32 call.
pub fn save(core: &tiez_core::Core, mut draft: Values) -> AppResult<String> {
    let ctl = CONTROL.get().ok_or_else(|| invalid("全局热键线程不可用。"))?;
    if ctl.forced { return Err(invalid("命令行已指定热键，本次运行不能重新注册。")); }
    if draft.len() != FIELDS.len() || FIELDS.iter().any(|(key, _)| !draft.contains_key(*key)) {
        return Err(invalid("缺少热键设置，请重新打开设置页。"));
    }
    if let Some(value) = core.db.settings_repo.get("app.quick_paste_modifier")? {
        draft.insert("app.quick_paste_modifier".into(), value);
    }
    let map = bindings(&draft, None)?;
    let mut values = Values::new();
    let had_relay = core.db.settings_repo.get(RELAY)?.as_deref() == Some("true");
    let relay = map.iter().any(|(_, a)| matches!(a, Action::RelaySend | Action::RelayFetch));
    for ((key, _), action) in FIELDS.into_iter().zip(ACTIONS) {
        // Preserve legacy-only bindings when editing unrelated GPUI shortcuts.
        if !had_relay && !relay && key.starts_with("app.relay_") { continue; }
        let value = map.iter().find(|(_, a)| *a == action).map(|(c, _)| hotkey_label(*c)).unwrap_or_default();
        values.insert(key.into(), value);
    }
    let sequential = map.iter().any(|(_, a)| *a == Action::Next);
    if relay {
        if tiez_core::PORTABLE_BUILD { return Err(invalid("便携模式不支持接力，请清空两项接力热键。")); }
        let mut id = [0u8; 4];
        if core.db.settings_repo.get("app.gpui_relay_id")?.is_none() {
            getrandom::getrandom(&mut id).map_err(|_| invalid("无法初始化接力设备编号。"))?;
            values.insert("app.gpui_relay_id".into(), format!("{:08x}", u32::from_le_bytes(id)));
        }
    }
    values.insert(RELAY.into(), relay.to_string());
    values.insert("app.sequential_mode".into(), sequential.to_string());
    values.insert(ENABLED.into(), "true".into());
    let (prepared, ready) = mpsc::sync_channel(1);
    let (finish, decision) = mpsc::sync_channel(1);
    let (done, applied) = mpsc::sync_channel(1);
    ctl.tx.send(Proposal { map, prepared, finish: decision, done })
        .map_err(|_| invalid("热键线程已停止，未保存。"))?;
    wake(ctl);
    let timeout = Duration::from_secs(1);
    ready.recv_timeout(timeout).map_err(|_| invalid("注册热键超时，未保存。"))??;
    let saved = core.db.settings_repo.set_many(&values);
    if saved.is_ok() {
        core.settings.sequential_mode.store(sequential, Ordering::Release);
        if !sequential {
            tiez_core::services::paste_queue::set_paste_queue(core, &core.paste_queue, Vec::new())?;
        }
    }
    let _ = finish.send(saved.is_ok());
    wake(ctl);
    saved.map_err(|_| AppError::Database("热键未保存，已保留原有组合。".into()))?;
    applied.recv_timeout(timeout).map_err(|_| invalid("已保存，未收到热键生效确认，请重新启动。"))?;
    Ok("快捷键已生效。".into())
}

#[derive(Clone, Copy)]
struct Registration { id: i32, combo: HotkeyCombo, action: Action }
struct Pending { request: Proposal, fresh: Vec<Registration> }

pub(super) struct Pump {
    tx: smol::channel::Sender<UiMsg>,
    rx: mpsc::Receiver<Proposal>,
    active: Vec<Registration>,
    edge: Vec<Registration>,
    edge_rx: mpsc::Receiver<EdgeKeys>,
    pending: Option<Pending>,
    next: i32,
}

fn release(registrations: &[Registration], keep: &[Registration]) {
    for old in registrations {
        if !keep.iter().any(|key| key.id == old.id) {
            let _ = unsafe { UnregisterHotKey(None, old.id) };
        }
    }
}

impl Pump {
    pub fn new(map: Map, fallback: HotkeyCombo, forced: bool, ui: smol::channel::Sender<UiMsg>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (edge, edge_rx) = mpsc::channel();
        let _ = CONTROL.set(Control { tx, edge, forced, id: unsafe { GetCurrentThreadId() } });
        let mut pump = Self { tx: ui, rx, active: Vec::new(), edge: Vec::new(), edge_rx, pending: None, next: 1 };
        let mut conflicts = Vec::new();
        for (key, action) in map {
            if pump.active.iter().any(|r| r.combo == key) {
                conflicts.push(hotkey_label(key));
            } else if let Some(r) = pump.register(key, action) {
                pump.active.push(r);
            } else if action == Action::Toggle {
                if let Some(r) = pump.register(fallback, action) { pump.active.push(r); }
            } else {
                conflicts.push(hotkey_label(key));
            }
        }
        pump.ready();
        if !conflicts.is_empty() {
            let _ = pump.tx.try_send(UiMsg::Win(WinEvent::HotkeyConflict(conflicts.join("、"))));
        }
        pump
    }

    fn ready(&self) {
        let label = self.active.iter().find(|r| r.action == Action::Toggle).map(|r| hotkey_label(r.combo));
        let _ = self.tx.try_send(UiMsg::Win(WinEvent::HotkeyReady {
            ok: label.is_some(), label: label.unwrap_or_default(),
        }));
    }

    fn register(&mut self, combo: HotkeyCombo, action: Action) -> Option<Registration> {
        if let Some(old) = self.active.iter().find(|r| r.combo == combo) {
            return Some(Registration { action, ..*old });
        }
        if self.next >= 0x8000 { return None; }
        let id = self.next;
        self.next += 1;
        unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(combo.modifiers | MOD_NOREPEAT.0), combo.key) }.ok()?;
        Some(Registration { id, combo, action })
    }

    pub fn reconcile(&mut self) {
        if let Some(request) = self.edge_rx.try_iter().last() {
            release(&self.edge, &[]);
            self.edge.clear();
            if self.pending.is_none() && request.modifiers != 0 {
                for row in 0..9 {
                    if request.rows & (1 << row) == 0 { continue; }
                    let combo = HotkeyCombo { modifiers: request.modifiers, key: 0x31 + row as u32 };
                    let id = 0x8000 + ((request.ticket % 1024) as i32) * 10 + row as i32;
                    if unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(combo.modifiers | MOD_NOREPEAT.0), combo.key) }.is_err() {
                        release(&self.edge, &[]);
                        self.edge.clear();
                        let _ = self.tx.try_send(UiMsg::Win(WinEvent::HotkeyConflict(hotkey_label(combo))));
                        break;
                    }
                    self.edge.push(Registration { id, combo, action: Action::Edge { ticket: request.ticket, row } });
                }
            }
        }
        if let Some(pending) = self.pending.take() {
            match pending.request.finish.try_recv() {
                Err(mpsc::TryRecvError::Empty) => { self.pending = Some(pending); return; }
                Ok(true) => {
                    release(&self.active, &pending.fresh);
                    self.active = pending.fresh;
                    self.ready();
                }
                _ => release(&pending.fresh, &self.active),
            }
            let _ = pending.request.done.send(());
        }
        while let Ok(request) = self.rx.try_recv() {
            let mut fresh = Vec::new();
            for &(combo, action) in &request.map {
                let Some(key) = self.register(combo, action) else {
                    let _ = request.prepared.send(Err(invalid(format!("{} 已被占用或无法注册，未更改。", hotkey_label(combo)))));
                    break;
                };
                fresh.push(key);
            }
            if fresh.len() == request.map.len() && request.prepared.send(Ok(())).is_ok() {
                self.pending = Some(Pending { request, fresh });
                return;
            }
            release(&fresh, &self.active);
        }
    }

    pub fn press(&self, id: i32) {
        let Some(key) = self.active.iter().chain(&self.edge).find(|r| r.id == id) else { return; };
        if self.pending.is_some() && key.action != Action::Toggle { return; }
        let event = match key.action {
            Action::Toggle => WinEvent::HotkeyToggle,
            Action::Search => WinEvent::HotkeySearch,
            Action::RelaySend | Action::RelayFetch => WinEvent::HotkeyRelay {
                send: key.action == Action::RelaySend,
                sequence: win_clipboard::get_clipboard_sequence_number(),
                at: std::time::Instant::now(),
            },
            action => {
                let Some(target) = PasteTarget::capture_for_action() else { return; };
                WinEvent::HotkeyPaste { action, target, sequence: win_clipboard::get_clipboard_sequence_number() }
            }
        };
        let _ = self.tx.try_send(UiMsg::Win(event));
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        release(&self.edge, &[]);
        if let Some(pending) = &self.pending { release(&pending.fresh, &self.active); }
        release(&self.active, &[]);
        let _ = self.tx.try_send(UiMsg::Win(WinEvent::HotkeyReady { ok: false, label: String::new() }));
    }
}
