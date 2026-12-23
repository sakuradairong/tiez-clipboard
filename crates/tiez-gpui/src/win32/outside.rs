//! Visible-panel mouse subscription on the existing hotkey message pump.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{
        Input::KeyboardAndMouse::{GetCapture, IsWindowEnabled},
        Shell::GetWindowSubclass,
        WindowsAndMessaging::*,
    },
};

static PUMP: AtomicU32 = AtomicU32::new(0);
// Generation and requested state are a single snapshot. A missed wakeup on
// a saturated queue is also reconciled on the next ordinary pump message.
static REQUEST: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU32 = AtomicU32::new(0);
// A tray down can claim only the latest physical left down once. Further
// observed presses (including right/middle) invalidate an unclaimed down.
static LEFT_STAMP: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
const WATCH: u32 = WM_APP + 112;
const LEFT: u32 = WM_APP + 113;
const RIGHT: u32 = WM_APP + 114;
const MIDDLE: u32 = WM_APP + 115;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug)]
pub struct Press {
    pub time: u32,
    pub button: Button,
    pub x: i32,
    pub y: i32,
}

impl Press {
    pub fn claim_tray_down(self) -> Option<Self> {
        let stamp = LEFT_STAMP.swap(0, Ordering::AcqRel);
        (stamp != 0 && self.time.wrapping_sub((stamp >> 32) as u32) <= 50).then_some(Self {
            time: (stamp >> 32) as u32,
            ..self
        })
    }

    pub fn matches_tray(self, down: Self, up: Self) -> bool {
        // Explorer posts a separate pair. Require its *down*, not just a
        // nearby up. GetMessageTime and MSLLHOOKSTRUCT.time use system ticks.
        self.button == Button::Left
            && down.button == Button::Left
            && up.button == Button::Left
            && down.time == self.time
            && up.time.wrapping_sub(down.time) < 10_000
            && self.x == down.x
            && self.y == down.y
            && down.x.abs_diff(up.x) <= 8
            && down.y.abs_diff(up.y) <= 8
    }
}

pub fn watch(visible: bool, ui: smol::channel::Sender<crate::UiMsg>) -> u32 {
    let epoch = (REQUEST.load(Ordering::Acquire) as u32)
        .wrapping_add(1)
        .max(1);
    REQUEST.store(epoch as u64 | ((visible as u64) << 32), Ordering::Release);
    let thread = PUMP.load(Ordering::Acquire);
    if thread != 0 {
        for _ in 0..3 {
            if unsafe { PostThreadMessageW(thread, WATCH, WPARAM(0), LPARAM(0)) }.is_ok() {
                return epoch;
            }
        }
    }
    let _ = ui.try_send(crate::UiMsg::Win(crate::WinEvent::MouseUnavailable {
        epoch,
    }));
    epoch
}

pub(super) fn stop_pump(thread: u32) {
    STOP.store(true, Ordering::Release);
    for _ in 0..3 {
        if PUMP.load(Ordering::Acquire) != thread
            || unsafe { PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
        {
            break;
        }
    }
}

pub(super) fn stopping() -> bool {
    STOP.load(Ordering::Acquire)
}
pub(super) fn epoch() -> u32 {
    REQUEST.load(Ordering::Acquire) as u32
}

// No allocation, window queries, focus changes or locks on the input chain.
// Two bounded nonblocking posts at most. The pump reports failed delivery.
unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let msg = match wp.0 as u32 {
        WM_LBUTTONDOWN => LEFT,
        WM_RBUTTONDOWN => RIGHT,
        WM_MBUTTONDOWN => MIDDLE,
        _ => 0,
    };
    let request = REQUEST.load(Ordering::Acquire);
    if code >= 0 && msg != 0 && request >> 32 != 0 {
        let event = &*(lp.0 as *const MSLLHOOKSTRUCT);
        let pos = (event.pt.x as u32 as usize) | ((event.pt.y as u32 as usize) << 32);
        let stamp = request as u32 as usize | ((event.time as usize) << 32);
        LEFT_STAMP.store(if msg == LEFT { stamp as u64 } else { 0 }, Ordering::Release);
        let post = || {
            PostThreadMessageW(
                GetCurrentThreadId(),
                msg,
                WPARAM(stamp),
                LPARAM(pos as isize),
            )
        };
        if post().is_err() && post().is_err() {
            LOST.store(request as u32, Ordering::Release);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

#[derive(Default)]
pub(super) struct Listener {
    hook: Option<HHOOK>,
    applied: u32,
    attempts: u8,
}

impl Listener {
    pub(super) fn init() -> Self {
        PUMP.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        Self::default()
    }

    fn stop(&mut self) -> bool {
        let Some(hook) = self.hook else {
            return true;
        };
        for _ in 0..3 {
            use windows::Win32::Foundation::ERROR_INVALID_HOOK_HANDLE;
            match unsafe { UnhookWindowsHookEx(hook) } {
                Err(error) if error.code() != ERROR_INVALID_HOOK_HANDLE.to_hresult() => continue,
                _ => {
                    self.hook = None;
                    return true;
                }
            }
        }
        // Keep the handle on an ambiguous failure. Never install a second hook.
        false
    }

    pub(super) fn lost_event(&self) -> Option<crate::WinEvent> {
        let epoch = LOST.swap(0, Ordering::AcqRel);
        (epoch != 0).then_some(crate::WinEvent::MouseUnavailable { epoch })
    }

    pub(super) fn dispatch(&mut self, msg: &MSG) -> Option<crate::WinEvent> {
        let request = REQUEST.load(Ordering::Acquire);
        let epoch = request as u32;
        if self.applied != epoch {
            self.applied = epoch;
            self.attempts = 0;
        }
        let enabled = request >> 32 != 0;
        if (enabled != self.hook.is_some()) && self.attempts < 3 {
            self.attempts += 1;
            if enabled {
                self.hook = unsafe {
                    let module = GetModuleHandleW(None).ok().map(Into::into);
                    SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0).ok()
                };
            } else {
                self.stop();
            }
            if enabled != self.hook.is_some() {
                if self.attempts < 3
                    && unsafe {
                        PostThreadMessageW(GetCurrentThreadId(), WATCH, WPARAM(0), LPARAM(0))
                    }
                    .is_ok()
                {
                    return None;
                }
                return Some(crate::WinEvent::MouseUnavailable { epoch });
            }
        }
        if !enabled || self.hook.is_none() || msg.wParam.0 as u32 != epoch {
            return None;
        }
        let button = match msg.message {
            LEFT => Button::Left,
            RIGHT => Button::Right,
            MIDDLE => Button::Middle,
            _ => return None,
        };
        Some(crate::WinEvent::MousePress {
            epoch,
            press: Press {
                button,
                time: (msg.wParam.0 >> 32) as u32,
                x: msg.lParam.0 as i32,
                y: (msg.lParam.0 >> 32) as i32,
            },
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        PUMP.store(0, Ordering::Release);
        if !self.stop() {
            eprintln!("鼠标监听卸载失败，随所属消息线程退出释放。");
        }
    }
}

fn dismissible(hwnd: HWND) -> bool {
    // Only the panel thread may inspect frame state and capture.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool()
            || !IsWindowEnabled(hwnd).as_bool()
            || !GetCapture().is_invalid()
        {
            return false;
        }
        let mut data = 0;
        if GetWindowSubclass(
            hwnd,
            Some(super::panel_frame_proc),
            0x54495a,
            Some(&mut data),
        )
        .as_bool()
        {
            let frame = &*(data as *const super::PanelFrame);
            if frame.drag.is_some() || frame.native_sizing {
                return false;
            }
        }
        true
    }
}

fn belongs_to_tiez(target: HWND) -> bool {
    unsafe {
        for window in [target, GetAncestor(target, GA_ROOTOWNER)] {
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid == std::process::id() {
                return true;
            }
        }
        false
    }
}

// Candidate UI is commonly hosted by a different process. Query both the
// leaf and the root, even when the composition finished before UI dispatch.
fn input_surface(target: HWND, editing: bool) -> bool {
    unsafe {
        for window in [target, GetAncestor(target, GA_ROOT)] {
            let mut class = [0u16; 128];
            let len = GetClassNameW(window, &mut class);
            let name = String::from_utf16_lossy(&class[..len as usize]).to_ascii_lowercase();
            if matches!(name.as_str(), "ime" | "msctfime ui" | "iptip_main_window") {
                return true;
            }
            if !editing { continue; }
            if name.starts_with("msctfime") || name.starts_with("cicero")
                || name.contains("candidate") || name.contains("imeui")
                || name.contains("imewnd") || name.contains("imeclass")
            {
                return true;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid != 0
                && tiez_core::infrastructure::windows_api::window_tracker::is_input_process(pid)
            {
                return true;
            }
        }
        false
    }
}

pub fn foreground_changed(hwnd: HWND, editing: bool) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.is_invalid()
        && !belongs_to_tiez(foreground)
        && !input_surface(foreground, editing)
        && dismissible(hwnd)
}

pub fn external(hwnd: HWND, x: i32, y: i32, editing: bool) -> bool {
    if !dismissible(hwnd) {
        return false;
    }
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err()
            || ((rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y))
        {
            return false;
        }
        let target = WindowFromPoint(POINT { x, y });
        !belongs_to_tiez(target) && !input_surface(target, editing)
    }
}

/// Only debounce an ambiguous taskbar click. A normal desktop click must
/// never suppress a separate click on our notification icon.
pub fn taskbar_at(x: i32, y: i32) -> bool {
    unsafe {
        let root = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        let mut name = [0u16; 128];
        let len = GetClassNameW(root, &mut name);
        matches!(
            String::from_utf16_lossy(&name[..len as usize]).as_str(),
            "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "NotifyIconOverflowWindow"
                | "TopLevelWindowForOverflowXamlIsland"
                | "TrayNotifyWnd"
        )
    }
}
