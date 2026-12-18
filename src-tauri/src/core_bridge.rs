use crate::global_state::*;
use std::sync::atomic::Ordering;
use tauri::{Emitter, Manager};
use tiez_core::{Event, Host};

/// Stateless so the managed core never holds a strong reference back to the app.
pub struct TauriHost;

fn panel() -> Option<tauri::WebviewWindow> {
    GLOBAL_APP_HANDLE.get()?.get_webview_window("main")
}

impl Host for TauriHost {
    fn publish(&self, event: Event) {
        let Some(app) = GLOBAL_APP_HANDLE.get() else {
            return;
        };
        let _ = match event {
            Event::ClipboardUpdated(entry) => app.emit("clipboard-updated", entry),
            Event::ClipboardRemoved(id) => app.emit("clipboard-removed", id),
            Event::ClipboardChanged => app.emit("clipboard-changed", ()),
            // The webview listens only for appearance changes. Other settings
            // have their own command responses and plugin side effects.
            Event::SettingsChanged { appearance: false } => return,
            Event::SettingsChanged { appearance: true } => app.emit("settings-changed", ()),
            Event::QueueFinished => app.emit("queue-finished", ()),
            Event::QueueItemPasted(id) => app.emit("queue-item-pasted", id),
            Event::PlaySound(kind) => app.emit("play-sound", kind),
            Event::SyncRequested => {
                return crate::services::cloud_sync::request_cloud_sync(app.clone())
            }
        };
    }
    fn panel_hwnd(&self) -> Option<usize> {
        #[cfg(windows)]
        {
            panel()?.hwnd().ok().map(|hwnd| hwnd.0 as usize)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
    fn panel_focused(&self) -> bool {
        IS_MAIN_WINDOW_FOCUSED.load(Ordering::Relaxed)
    }
    fn panel_pinned(&self) -> bool {
        WINDOW_PINNED.load(Ordering::Relaxed)
    }
    fn disable_panel_focus(&self) {
        if let Some(window) = panel() {
            let _ = window.set_focusable(false);
        }
    }
    fn hide_panel(&self, after_paste: bool) -> bool {
        let Some(window) = panel() else { return false };
        if after_paste {
            let _ = window.set_focusable(false);
        }
        let _ = window.hide();
        IS_HIDDEN.store(false, Ordering::Relaxed);
        if after_paste {
            NAVIGATION_ENABLED.store(false, Ordering::Relaxed);
        }
        crate::app::window_manager::release_win_keys();
        true
    }
}
