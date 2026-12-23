//! Visible-panel mouse subscription on the existing hotkey message pump.
use std::sync::atomic::{AtomicU32, Ordering};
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
static EPOCH: AtomicU32 = AtomicU32::new(0);
const WATCH: u32 = WM_APP + 112;
const PRESS: u32 = WM_APP + 113;

pub fn watch(visible: bool) -> u32 {
    let epoch = EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    unsafe {
        let _ = PostThreadMessageW(
            PUMP.load(Ordering::Acquire),
            WATCH,
            WPARAM(visible as usize),
            LPARAM(epoch as isize),
        );
    }
    epoch
}

// No window queries, locks, GPUI work or focus changes on the input chain.
// On x64 the two signed physical coordinates fit losslessly in one LPARAM.
unsafe extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0
        && matches!(
            wp.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
        )
    {
        let point = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
        let packed = (point.x as u32 as usize) | ((point.y as u32 as usize) << 32);
        let _ = PostThreadMessageW(
            GetCurrentThreadId(),
            PRESS,
            WPARAM(EPOCH.load(Ordering::Acquire) as usize),
            LPARAM(packed as isize),
        );
    }
    CallNextHookEx(None, code, wp, lp)
}

#[derive(Default)]
pub(super) struct Listener(Option<HHOOK>);

impl Listener {
    pub(super) fn init() -> Self {
        PUMP.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        Self::default()
    }

    fn stop(&mut self) {
        if let Some(hook) = self.0.take() {
            unsafe {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }

    pub(super) fn dispatch(&mut self, msg: &MSG) -> Option<crate::WinEvent> {
        let epoch = EPOCH.load(Ordering::Acquire);
        match msg.message {
            WATCH if msg.lParam.0 as u32 == epoch => {
                self.stop();
                if msg.wParam.0 != 0 {
                    self.0 = unsafe {
                        let module = GetModuleHandleW(None).ok().map(Into::into);
                        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0).ok()
                    };
                    if self.0.is_none() {
                        return Some(crate::WinEvent::MouseUnavailable);
                    }
                }
            }
            PRESS if self.0.is_some() && msg.wParam.0 as u32 == epoch => {
                return Some(crate::WinEvent::MousePress {
                    epoch,
                    x: msg.lParam.0 as i32,
                    y: (msg.lParam.0 >> 32) as i32,
                });
            }
            _ => {}
        }
        None
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        PUMP.store(0, Ordering::Release);
        self.stop();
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
fn input_surface(target: HWND) -> bool {
    unsafe {
        for window in [target, GetAncestor(target, GA_ROOT)] {
            let mut class = [0u16; 128];
            let len = GetClassNameW(window, &mut class);
            let name = String::from_utf16_lossy(&class[..len as usize]).to_ascii_lowercase();
            if name == "ime" || name.starts_with("msctfime") || name.starts_with("cicero")
                || name.contains("candidate") || name.contains("imeui") || name.contains("imewnd")
                || name.contains("imeclass") || name.contains("inputsite")
                || name == "iptip_main_window" || name == "microsoft.windows.inputsite.windowclass" {
                return true;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            if pid != 0 && tiez_core::infrastructure::windows_api::window_tracker::is_input_process(pid) { return true; }
        }
        false
    }
}

pub fn foreground_changed(hwnd: HWND) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.is_invalid() && !belongs_to_tiez(foreground) && !input_surface(foreground) && dismissible(hwnd)
}

pub fn external(hwnd: HWND, x: i32, y: i32) -> bool {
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
        !belongs_to_tiez(target) && !input_surface(target)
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
