//! GPUI host adapter: forwards `tiez_core::Event`s to the UI thread and
//! implements the panel-side operations the core's paste flow needs
//! (`panel_hwnd`, focus state, pinned state, `disable_panel_focus`,
//! `hide_panel`).
//!
//! Contract: `publish` only enqueues — it never touches storage or blocks.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::UiMsg;

/// Shared panel state mirrored from the UI thread (atoms, lock-free).
pub struct HostShared {
    pub hwnd: AtomicUsize,
    pub focused: AtomicBool,
    /// Pinned mode == `WS_EX_NOACTIVATE` summon mode.
    pub pinned: AtomicBool,
}

impl HostShared {
    pub fn new() -> Self {
        Self {
            hwnd: AtomicUsize::new(0),
            focused: AtomicBool::new(false),
            pinned: AtomicBool::new(false),
        }
    }

    pub fn set_hwnd(&self, hwnd: usize) {
        self.hwnd.store(hwnd, Ordering::SeqCst);
    }

    pub fn hwnd(&self) -> usize {
        self.hwnd.load(Ordering::SeqCst)
    }
}

pub struct PanelHost {
    ui_tx: smol::channel::Sender<UiMsg>,
    shared: Arc<HostShared>,
}

impl PanelHost {
    pub fn new(ui_tx: smol::channel::Sender<UiMsg>, shared: Arc<HostShared>) -> Self {
        Self { ui_tx, shared }
    }
}

impl tiez_core::Host for PanelHost {
    fn publish(&self, event: tiez_core::Event) {
        // Non-blocking enqueue from arbitrary producer threads (clipboard
        // listener, ops worker, settings observer). `send` on a smol channel
        // is a future — from sync code it must be `try_send`/`send_blocking`
        // or the message is silently dropped with the unpolled future.
        let _ = self.ui_tx.try_send(UiMsg::Core(event));
    }

    fn panel_hwnd(&self) -> Option<usize> {
        let hwnd = self.shared.hwnd();
        if hwnd == 0 { None } else { Some(hwnd) }
    }

    fn panel_focused(&self) -> bool {
        self.shared.focused.load(Ordering::SeqCst)
    }

    fn panel_pinned(&self) -> bool {
        self.shared.pinned.load(Ordering::SeqCst)
    }

    fn disable_panel_focus(&self) {
        // Pinned-mode paste path: give focus back to the real target window
        // while the panel stays visible. Runs on the paste worker thread;
        // the Win32 focus dance is thread-safe (AttachThreadInput).
        #[cfg(windows)]
        {
            let hwnd = self.shared.hwnd();
            if hwnd != 0 {
                crate::win32::deactivate_panel(crate::win32::HWND(hwnd as *mut _));
            }
        }
    }

    fn hide_panel(&self, after_paste: bool) -> bool {
        let hwnd = self.shared.hwnd();
        if hwnd == 0 {
            return false;
        }
        #[cfg(windows)]
        crate::win32::hide_panel_window(crate::win32::HWND(hwnd as *mut _));
        self.shared.focused.store(false, Ordering::SeqCst);
        // Keep the model's `visible` in sync with core-initiated hides
        // (paste flow hides via the host, not via a UI action).
        let _ = self.ui_tx.try_send(UiMsg::Win(crate::WinEvent::PanelHidden));
        if after_paste {
            // Clear navigation state in the UI (TieZ behavior after paste).
            let _ = self.ui_tx.try_send(UiMsg::Win(crate::WinEvent::ResetNav));
        }
        true
    }
}
