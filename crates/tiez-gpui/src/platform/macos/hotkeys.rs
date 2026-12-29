use super::{hotkey_label, parse_hotkey, HotkeyCombo, MOD_ALT, MOD_CMD, MOD_CTRL, MOD_SHIFT};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Mutex, OnceLock,
};
use tiez_core::error::{AppError, AppResult};
use tiez_core::infrastructure::repository::settings_repo::SettingsRepository;
use tiez_core::infrastructure::windows_api::window_tracker::PasteTarget;
use tiez_core::infrastructure::windows_api::win_clipboard;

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

pub type Map = Vec<(HotkeyCombo, Action)>;
const ACTIONS: [Action; 7] = [Action::Toggle, Action::Search, Action::Rich, Action::Plain,
    Action::Next, Action::RelaySend, Action::RelayFetch];
pub const RELAY: &str = "app.gpui_relay_shortcuts";
type Values = HashMap<String, String>;

static STOP: AtomicBool = AtomicBool::new(false);
static UI: OnceLock<smol::channel::Sender<crate::UiMsg>> = OnceLock::new();
static ACTIVE: Mutex<Vec<(u32, HotkeyCombo, Action)>> = Mutex::new(Vec::new());
static SAVE_TX: OnceLock<mpsc::Sender<Map>> = OnceLock::new();

pub fn save_quick(core: &tiez_core::Core, modifier: String) -> AppResult<String> {
    core.save_setting("app.quick_paste_modifier".into(), modifier.clone())?;
    Ok(modifier)
}

pub fn startup(values: &Values, combo: HotkeyCombo, _disabled: bool) -> Map {
    let mut result = Vec::new();
    for ((key, _), action) in FIELDS.into_iter().zip(ACTIONS) {
        let raw = if action == Action::Toggle {
            values.get(key).map(|v| v.as_str()).unwrap_or("Cmd+Shift+V")
        } else {
            values.get(key).map(|v| v.trim()).unwrap_or_default()
        };
        if raw.is_empty() && action != Action::Toggle { continue; }
        if let Some(parsed) = parse_hotkey(raw).or_else(|| (action == Action::Toggle).then_some(combo)) {
            result.push((parsed, action));
        }
    }
    result
}

pub fn edge_keys(ticket: u64, modifier: &str, rows: u16) {
    let modifiers = match modifier { "ctrl" => MOD_CTRL, "alt" | "option" => MOD_ALT, "cmd" => MOD_CMD, _ => 0 };
    let mut map = Vec::new();
    if modifiers != 0 {
        for row in 0..9 {
            if rows & (1 << row) == 0 { continue; }
            if let Some(key) = parse_hotkey(&format!("{}", row + 1)).map(|c| c.key) {
                map.push((HotkeyCombo { modifiers, key }, Action::Edge { ticket, row: row as usize }));
            }
        }
    }
    if let Some(tx) = SAVE_TX.get() {
        let _ = tx.send(map);
    }
}

pub fn save(core: &tiez_core::Core, draft: Values) -> AppResult<String> {
    let mut map = Vec::new();
    for ((key, _), action) in FIELDS.into_iter().zip(ACTIONS) {
        if let Some(value) = draft.get(key) {
            if !value.trim().is_empty() && parse_hotkey(value).is_none() {
                return Err(AppError::Validation(format!("快捷键无效: {value}")));
            }
            core.save_setting(key.into(), value.clone())?;
            if let Some(parsed) = parse_hotkey(value) {
                map.push((parsed, action));
            }
        }
    }
    if let Some(tx) = SAVE_TX.get() {
        let _ = tx.send(map);
    }
    Ok(hotkey_label(resolve_from_draft(&draft)))
}

fn resolve_from_draft(draft: &Values) -> HotkeyCombo {
    draft.get("app.hotkey").and_then(|v| parse_hotkey(v))
        .unwrap_or_else(|| parse_hotkey("Cmd+Shift+V").expect("fallback"))
}

pub fn stop() { STOP.store(true, Ordering::Release); }

pub fn spawn(bindings: Map, fallback: HotkeyCombo, ui: smol::channel::Sender<crate::UiMsg>) -> std::thread::JoinHandle<()> {
    STOP.store(false, Ordering::Release);
    let _ = UI.set(ui.clone());
    let (tx, rx) = mpsc::channel();
    let _ = SAVE_TX.set(tx);
    std::thread::Builder::new().name("tiez-gpui-hotkeys".into()).spawn(move || {
        carbon::run(bindings, fallback, ui, rx);
    }).expect("hotkey thread")
}

fn emit_action(action: Action) {
    let Some(ui) = UI.get() else { return; };
    let event = match action {
        Action::Toggle => crate::WinEvent::HotkeyToggle,
        Action::Search => crate::WinEvent::HotkeySearch,
        Action::RelaySend | Action::RelayFetch => crate::WinEvent::HotkeyRelay {
            send: action == Action::RelaySend,
            sequence: win_clipboard::get_clipboard_sequence_number(),
            at: std::time::Instant::now(),
        },
        other => {
            let Some(target) = PasteTarget::capture_for_action() else { return; };
            crate::WinEvent::HotkeyPaste {
                action: other,
                target,
                sequence: win_clipboard::get_clipboard_sequence_number(),
            }
        }
    };
    let _ = ui.try_send(crate::UiMsg::Win(event));
}

mod carbon {
    use super::*;
    use std::ffi::c_void;

    #[repr(C)]
    struct EventHotKeyID { signature: u32, id: u32 }
    #[repr(C)]
    struct EventTypeSpec { event_class: u32, event_kind: u32 }

    type EventTargetRef = *mut c_void;
    type EventHandlerRef = *mut c_void;
    type EventHotKeyRef = *mut c_void;
    type EventRef = *mut c_void;
    type OSStatus = i32;

    const SIGNATURE: u32 = u32::from_be_bytes(*b"TieZ");
    const KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const HOTKEY_PRESSED: u32 = 5;
    const CMD: u32 = 256;
    const SHIFT: u32 = 512;
    const OPTION: u32 = 2048;
    const CONTROL: u32 = 4096;

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        fn GetEventDispatcherTarget() -> EventTargetRef;
        fn RegisterEventHotKey(
            code: u32, modifiers: u32, id: EventHotKeyID, target: EventTargetRef,
            options: u32, out: *mut EventHotKeyRef,
        ) -> OSStatus;
        fn UnregisterEventHotKey(hotkey: EventHotKeyRef) -> OSStatus;
        fn InstallEventHandler(
            target: EventTargetRef,
            handler: unsafe extern "C" fn(*mut c_void, EventRef, *mut c_void) -> OSStatus,
            count: u32, types: *const EventTypeSpec, user: *mut c_void, out: *mut EventHandlerRef,
        ) -> OSStatus;
        fn GetEventParameter(
            event: EventRef, name: u32, desired: u32, actual: *mut u32, size: u32,
            out_size: *mut u32, data: *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRunLoopRun();
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopStop(rl: *mut c_void);
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: u8) -> i32;
        static kCFRunLoopDefaultMode: *const c_void;
    }

    static mut HANDLER_INSTALLED: bool = false;
    static REFS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static RUNLOOP: Mutex<usize> = Mutex::new(0);

    fn carbon_modifiers(combo: HotkeyCombo) -> u32 {
        let mut flags = 0;
        if combo.modifiers & MOD_CMD != 0 { flags |= CMD; }
        if combo.modifiers & MOD_SHIFT != 0 { flags |= SHIFT; }
        if combo.modifiers & MOD_ALT != 0 { flags |= OPTION; }
        if combo.modifiers & MOD_CTRL != 0 { flags |= CONTROL; }
        flags
    }

    unsafe extern "C" fn handler(_next: *mut c_void, event: EventRef, _user: *mut c_void) -> OSStatus {
        let mut id = EventHotKeyID { signature: 0, id: 0 };
        let status = GetEventParameter(
            event, u32::from_be_bytes(*b"hkid"), u32::from_be_bytes(*b"hkid"),
            std::ptr::null_mut(), std::mem::size_of::<EventHotKeyID>() as u32,
            std::ptr::null_mut(), (&mut id as *mut EventHotKeyID).cast(),
        );
        if status == 0 {
            if let Ok(active) = ACTIVE.lock() {
                if let Some((_, _, action)) = active.iter().find(|(hot_id, _, _)| *hot_id == id.id) {
                    emit_action(*action);
                }
            }
        }
        0
    }

    fn unregister_all() {
        if let Ok(mut refs) = REFS.lock() {
            for item in refs.drain(..) {
                unsafe { UnregisterEventHotKey(item as EventHotKeyRef); }
            }
        }
        if let Ok(mut active) = ACTIVE.lock() { active.clear(); }
    }

    fn register_map(map: &Map, fallback: HotkeyCombo, ui: &smol::channel::Sender<crate::UiMsg>) {
        unregister_all();
        let mut conflicts = Vec::new();
        let mut next = 1u32;
        let mut registered = Vec::new();
        let mut refs = Vec::new();
        let mut try_register = |registered: &mut Vec<(u32, HotkeyCombo, Action)>, refs: &mut Vec<usize>, next: &mut u32, combo: HotkeyCombo, action: Action| {
            let mut hot = std::ptr::null_mut();
            let id = EventHotKeyID { signature: SIGNATURE, id: *next };
            let status = unsafe {
                RegisterEventHotKey(combo.key, carbon_modifiers(combo), id, GetEventDispatcherTarget(), 0, &mut hot)
            };
            if status == 0 && !hot.is_null() {
                registered.push((*next, combo, action));
                refs.push(hot as usize);
                *next += 1;
                true
            } else {
                false
            }
        };
        for (combo, action) in map {
            let duplicate = registered.iter().any(|(_, existing, _)| existing == combo);
            if duplicate {
                conflicts.push(hotkey_label(*combo));
            } else if !try_register(&mut registered, &mut refs, &mut next, *combo, *action) {
                if *action == Action::Toggle {
                    let _ = try_register(&mut registered, &mut refs, &mut next, fallback, Action::Toggle);
                } else {
                    conflicts.push(hotkey_label(*combo));
                }
            }
        }
        if registered.iter().all(|(_, _, action)| *action != Action::Toggle) {
            let _ = try_register(&mut registered, &mut refs, &mut next, fallback, Action::Toggle);
        }
        if let Ok(mut active) = ACTIVE.lock() { *active = registered.clone(); }
        if let Ok(mut stored) = REFS.lock() { *stored = refs; }
        let label = registered.iter().find(|(_, _, action)| *action == Action::Toggle)
            .map(|(_, combo, _)| hotkey_label(*combo));
        let _ = ui.try_send(crate::UiMsg::Win(crate::WinEvent::HotkeyReady {
            ok: label.is_some(),
            label: label.unwrap_or_default(),
        }));
        if !conflicts.is_empty() {
            let _ = ui.try_send(crate::UiMsg::Win(crate::WinEvent::HotkeyConflict(conflicts.join("、"))));
        }
    }

    pub fn run(bindings: Map, fallback: HotkeyCombo, ui: smol::channel::Sender<crate::UiMsg>, rx: mpsc::Receiver<Map>) {
        unsafe {
            if !HANDLER_INSTALLED {
                let spec = EventTypeSpec { event_class: KEYBOARD, event_kind: HOTKEY_PRESSED };
                let mut handler_ref = std::ptr::null_mut();
                let _ = InstallEventHandler(
                    GetEventDispatcherTarget(), handler, 1, &spec, std::ptr::null_mut(), &mut handler_ref,
                );
                HANDLER_INSTALLED = true;
            }
            if let Ok(mut slot) = RUNLOOP.lock() { *slot = CFRunLoopGetCurrent() as usize; }
        }
        register_map(&bindings, fallback, &ui);
        while !STOP.load(Ordering::Acquire) {
            unsafe {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.15, 1);
            }
            match rx.try_recv() {
                Ok(map) if !map.is_empty() => register_map(&map, fallback, &ui),
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        unregister_all();
        if let Ok(slot) = RUNLOOP.lock() {
            if *slot != 0 { unsafe { CFRunLoopStop(*slot as *mut _); } }
        }
    }

    #[allow(dead_code)]
    fn _keep_runloop() { unsafe { CFRunLoopRun(); } }
}

#[allow(dead_code)]
fn _keep_repo(_: &dyn SettingsRepository) {}
