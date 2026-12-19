//! Acquire before resolving storage or opening Core: a second launch only
//! signals the first process, never starts another clipboard listener.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct InstanceGuard {
    mutex: HANDLE,
    event: HANDLE,
    legacy_mutexes: Vec<HANDLE>,
    legacy_windows: Vec<HWND>,
    user: Option<super::session::UserGuard>,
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
            let mut guard = Self { mutex, event, legacy_mutexes: Vec::new(), legacy_windows: Vec::new(), user: None };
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
            guard.user = Some(super::session::UserGuard::acquire()?);
            // Tauri plugin 2.4.0 checks *both* the mutex and an IPC window.
            // Reserving its mutex alone does not stop a legacy launch: when
            // FindWindow fails, that plugin continues into database startup.
            // Publish the inert IPC windows before reserving the mutexes.
            let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            for (class, title, name) in [
                (w!("com.tiez-sic"), w!("com.tiez-siw"), w!("com.tiez-sim")),
                (w!("com.tiez.app-sic"), w!("com.tiez.app-siw"), w!("com.tiez.app-sim")),
            ] {
                let wc = WNDCLASSW {
                    hInstance: module.into(), lpfnWndProc: Some(legacy_window_proc),
                    lpszClassName: class, ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    return Err(format!("无法注册旧宿主互斥窗口: {}", windows::core::Error::from_thread()));
                }
                let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class, title, WS_OVERLAPPED,
                    0, 0, 0, 0, None, None, Some(module.into()), None).map_err(|e| e.to_string())?;
                guard.legacy_windows.push(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, event.0 as isize);
                let legacy = CreateMutexW(None, false, PCWSTR(name.0)).map_err(|e| e.to_string())?;
                let exists = GetLastError() == ERROR_ALREADY_EXISTS;
                guard.legacy_mutexes.push(legacy);
                if exists {
                    return Err("旧版 TieZ 正在运行，已阻止 GPUI 打开数据；请从旧版托盘退出后重试".into());
                }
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
            for hwnd in self.legacy_windows.drain(..) { let _ = DestroyWindow(hwnd); }
            for mutex in self.legacy_mutexes.drain(..) { let _ = CloseHandle(mutex); }
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.mutex);
        }
    }
}

// Never interpret or execute a legacy launch's argv / WM_COPYDATA payload.
// Return success so the old plugin exits; activation uses our existing event.
unsafe extern "system" fn legacy_window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA {
        let event = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        if event != 0 { let _ = SetEvent(HANDLE(event as *mut _)); }
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Cross-session GPUI exclusion, bound to the resolved directory rather than
/// its spelling (junctions/aliases refer to the same Windows file object).
/// Retain this handle until process exit; never delete the marker on drop.
pub fn lock_data_dir(dir: &std::path::Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new().read(true).write(true).create(true)
        .truncate(false).share_mode(0).open(dir.join(".tiez-host.lock"))
        .map_err(|e| format!("无法独占此数据目录（可能有另一个 GPUI 宿主）: {e}"))
}
