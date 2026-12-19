//! Acquire before resolving storage or opening Core: a second launch only
//! signals the first process, never starts another clipboard listener.

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId};

pub struct InstanceGuard {
    mutex: HANDLE,
    event: HANDLE,
}

impl InstanceGuard {
    pub fn acquire() -> Result<Option<Self>, String> {
        unsafe {
            // Create the auto-reset event first, so it is ready even if a
            // second process launches immediately after the mutex is created.
            let event = CreateEventW(None, false, false, w!("Local\\TieZ.GPUI.Activate"))
                .map_err(|e| format!("创建单实例唤起事件失败: {e}"))?;
            let mutex = match CreateMutexW(None, false, w!("Local\\TieZ.GPUI.Instance")) {
                Ok(handle) => handle,
                Err(e) => {
                    let _ = CloseHandle(event);
                    return Err(format!("创建单实例锁失败: {e}"));
                }
            };
            let already_running = GetLastError() == ERROR_ALREADY_EXISTS;
            let guard = Self { mutex, event };
            if already_running {
                // A user-launched second process can grant the first process
                // permission to take foreground focus, not only unhide it.
                if let Ok(hwnd) = FindWindowW(w!("TieZ.GPUI.DesktopHost"), None) {
                    let mut process_id = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut process_id));
                    if process_id != 0 { let _ = AllowSetForegroundWindow(process_id); }
                }
                SetEvent(event).map_err(|e| format!("唤起已有实例失败: {e}"))?;
                return Ok(None);
            }
            Ok(Some(guard))
        }
    }

    pub fn activation_event(&self) -> usize {
        self.event.0 as usize
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.mutex);
        }
    }
}
