use crate::global_state::LAST_ACTIVE_HWND;
use std::sync::{atomic::Ordering, Mutex};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::DataExchange::GetClipboardOwner;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    GA_ROOT, GUITHREADINFO, IsIconic,
    IsWindowVisible, SendMessageTimeoutW, SetForegroundWindow,
    EVENT_SYSTEM_FOREGROUND, SMTO_ABORTIFHUNG, WINEVENT_OUTOFCONTEXT, WM_NULL,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};

#[derive(Debug, Clone, Default)]
pub struct ActiveAppInfo {
    pub app_name: String,
    pub process_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowIdentity {
    hwnd: usize,
    pid: u32,
    thread: u32,
}

impl WindowIdentity {
    fn capture(hwnd: HWND) -> Option<Self> {
        if hwnd.0.is_null() || !is_window_visible(hwnd) {
            return None;
        }
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (pid != 0 && thread != 0).then_some(Self { hwnd: hwnd.0 as usize, pid, thread })
    }

    fn handle(self) -> HWND {
        HWND(self.hwnd as _)
    }
}

/// A live external foreground window, with its process and GUI thread identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteTarget {
    window: WindowIdentity,
    native_edit: Option<WindowIdentity>,
}

/// Return destination for a specific tray interaction.
pub struct TrayFocus {
    target: PasteTarget,
    tray: Option<WindowIdentity>,
}

impl TrayFocus {
    pub fn capture() -> Option<Self> {
        if let Some(target) = PasteTarget::capture() { return Some(Self { target, tray: None }); }
        let origin = WindowIdentity::capture(unsafe { GetForegroundWindow() })?;
        let TrackedForeground::Tray(tray, Some(target)) = *TRACKED_FOREGROUND.lock().ok()? else {
            return None;
        };
        (tray == origin && is_tray_class(&window_class(origin.handle())) && target.is_live())
            .then_some(Self { target, tray: Some(tray) })
    }

    pub fn restore(self, menu_owner: Option<usize>) -> bool {
        if self.target.is_foreground() { return true; }
        if let Some(owner) = menu_owner {
            if unsafe { GetForegroundWindow().0 as usize } == owner {
                return self.target.restore_from_owned_window(owner);
            }
        }
        let Some(tray) = self.tray else { return false; };
        self.origin_is_foreground() && self.target.restore_from(tray.handle())
    }

    pub fn origin_is_foreground(&self) -> bool {
        let Some(tray) = self.tray else { return self.target.is_foreground(); };
        let Ok(foreground) = TRACKED_FOREGROUND.lock() else { return false; };
        let unchanged = matches!(*foreground, TrackedForeground::Tray(origin, Some(target))
            if origin == tray && target == self.target);
        drop(foreground);
        unchanged && WindowIdentity::capture(tray.handle()) == Some(tray)
            && unsafe { GetForegroundWindow() == tray.handle() }
    }
}

#[derive(Clone, Copy)]
enum TrackedForeground {
    Other,
    App(PasteTarget),
    Tray(WindowIdentity, Option<PasteTarget>),
}

static TRACKED_FOREGROUND: Mutex<TrackedForeground> = Mutex::new(TrackedForeground::Other);

impl PasteTarget {
    pub fn capture() -> Option<Self> {
        let window = WindowIdentity::capture(unsafe { GetForegroundWindow() })?;
        let target = Self { window, native_edit: None };
        target.is_foreground().then_some(target)
    }

    /// A global paste command binds on WM_HOTKEY, before crossing the UI queue.
    pub fn capture_for_action() -> Option<Self> {
        let target = Self::capture()?.at_submission();
        target.is_foreground().then_some(target)
    }

    // Bind only when an action is submitted, after any explicit panel
    // handoff. Tray tracking and search never freeze a previous edit field.
    pub(crate) fn at_submission(mut self) -> Self {
        self.native_edit = self.native_edit.or_else(|| self.focused_native_edit());
        self
    }

    fn focused_native_edit(self) -> Option<WindowIdentity> {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetForegroundWindow() != self.window.handle() { return None; }
            GetGUIThreadInfo(self.window.thread, &mut info).ok()?;
            if info.hwndActive != self.window.handle() || info.hwndFocus.0.is_null()
                || info.hwndFocus == self.window.handle()
                || GetAncestor(info.hwndFocus, GA_ROOT) != self.window.handle()
            {
                return None;
            }
        }
        let control = WindowIdentity::capture(info.hwndFocus)?;
        if control.pid != self.window.pid { return None; }
        // Exact native classes only. Chromium renderer HWNDs do not identify
        // individual DOM fields and can disappear or change between actions.
        let class = window_class(info.hwndFocus).to_ascii_lowercase();
        matches!(class.as_str(), "edit" | "richedit" | "richedit20a" | "richedit20w"
            | "richedit50w" | "richedit60w" | "richeditd2d" | "richeditd2dpt")
            .then_some(control)
    }

    fn is_live(self) -> bool {
        WindowIdentity::capture(self.window.handle()) == Some(self.window)
            && !unsafe { IsIconic(self.window.handle()).as_bool() }
            && trusted_application(self.window, &window_class(self.window.handle()))
    }

    /// Restore a captured target while the explicit TieZ interaction still owns focus.
    pub fn restore_from_owned_window(self, origin: usize) -> bool {
        let origin = HWND(origin as _);
        is_own_process_window(origin) && self.restore_from(origin)
    }

    fn restore_from(self, origin: HWND) -> bool {
        unsafe {
            if !self.is_live() || GetForegroundWindow() != origin {
                return false;
            }
            if !SetForegroundWindow(self.window.handle()).as_bool() {
                return self.is_foreground();
            }
            // An external input queue may process activation asynchronously.
            let _ = SendMessageTimeoutW(self.window.handle(), WM_NULL, WPARAM(0), LPARAM(0),
                SMTO_ABORTIFHUNG, 100, None);
        }
        self.is_foreground()
    }

    pub(crate) fn window_handle(self) -> HWND {
        self.window.handle()
    }

    pub fn is_foreground(self) -> bool {
        (unsafe { GetForegroundWindow() == self.window.handle() })
            && self.is_live()
            && self.native_edit.is_none_or(|original| {
                self.focused_native_edit().is_none_or(|current| current == original)
            })
            && unsafe { GetForegroundWindow() == self.window.handle() }
    }
}

fn unknown_app_info() -> ActiveAppInfo {
    ActiveAppInfo {
        app_name: "Unknown".to_string(),
        process_path: None,
    }
}

fn process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let queried = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32,
            windows::core::PWSTR(path.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        if queried.is_err() || len == 0 || len as usize >= path.len() { return None; }
        let path = String::from_utf16(&path[..len as usize]).ok()?;
        let (dir, name) = path.rsplit_once('\\')?;
        if dir.is_empty() || name.is_empty() || path.contains('\0') { return None; }
        Some(path)
    }
}

/// Used only for deciding whether a click may be directed at an IME popup.
pub fn is_input_process(pid: u32) -> bool {
    process_image_path(pid).is_some_and(|path| {
        let name = path.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
        matches!(name.as_str(), "textinputhost.exe" | "inputapp.exe" | "ctfmon.exe"
            | "chxsmartimeshim.exe" | "tabtip.exe" | "weaselserver.exe"
            | "sogoucloud.exe" | "sogouimeservice.exe" | "baidupinyin.exe" | "qqpinyin.exe"
            | "sogouime.exe" | "baiduime.exe" | "googlepinyinime.exe" | "msime.exe")
    })
}

// Clipboard owners can be hidden message windows. Source attribution needs
// a stable process identity, not eligibility to receive simulated input.
fn resolve_app_info_from_hwnd(hwnd: HWND) -> Option<ActiveAppInfo> {
    if hwnd.0.is_null() { return None; }
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || thread == 0 || pid == unsafe { GetCurrentProcessId() } { return None; }
    let path = process_image_path(pid)?;
    let mut current_pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut current_pid)) } != thread || current_pid != pid {
        return None;
    }
    Some(ActiveAppInfo {
        app_name: path.rsplit_once('\\')?.1.to_owned(),
        process_path: Some(path),
    })
}

/// The path is capture metadata, never a command. Only pass a checked
/// local executable to the host's resource reader while the file is pinned.
pub fn with_icon_source<T>(raw: &str, name: &str, read: impl FnOnce(&std::ffi::OsStr) -> Option<T>) -> Option<T> {
    use std::io::Read;
    use std::path::{Component, Path, Prefix};
    let path = Path::new(raw);
    if raw.len() > 4096 || name.is_empty() || raw.chars().any(char::is_control)
        || !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || raw[2..].contains([':', '/', '*', '?', '"', '<', '>', '|']) || !path.is_absolute()
        || crate::managed_file::ambiguous_component(path)
        || !path.file_name()?.to_str()?.eq_ignore_ascii_case(name)
        || !path.extension()?.eq_ignore_ascii_case("exe") { return None; }
    let mut file = crate::services::clipboard::open_local_capture_file(path)?;
    let actual = crate::managed_file::opened_path(&file).ok()?;
    if !actual.to_str()?.strip_prefix(r"\\?\")?.eq_ignore_ascii_case(raw)
        || file.metadata().ok()?.len() > 512 * 1024 * 1024 { return None; }
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic).ok()?;
    if magic != *b"MZ" { return None; }
    let _parent = crate::managed_file::lease_directory(actual.parent()?).ok()?;
    if crate::managed_file::opened_path(&file).ok()? != actual { return None; }
    read(path.as_os_str())
}

pub fn get_active_app_info() -> ActiveAppInfo {
    let hwnd = unsafe { GetForegroundWindow() };
    if is_system_focus_window(hwnd) { return unknown_app_info(); }
    resolve_app_info_from_hwnd(hwnd)
        .filter(|_| unsafe { GetForegroundWindow() == hwnd })
        .unwrap_or_else(unknown_app_info)
}

fn clipboard_owner_info(owner: HWND) -> ActiveAppInfo {
    resolve_app_info_from_hwnd(owner)
        .filter(|_| unsafe { GetClipboardOwner().ok() == Some(owner) })
        .unwrap_or_else(unknown_app_info)
}

pub fn get_clipboard_source_app_info() -> ActiveAppInfo {
    unsafe { GetClipboardOwner() }.map(clipboard_owner_info).unwrap_or_else(|_| unknown_app_info())
}

/// An ownerless copy may still need the foreground app's format heuristics.
/// Never use the hint for source policies, history, or disclosure.
pub(crate) fn capture_source() -> (ActiveAppInfo, Option<ActiveAppInfo>) {
    if let Ok(owner) = unsafe { GetClipboardOwner() } {
        return (clipboard_owner_info(owner), None);
    }
    let hint = get_active_app_info();
    let stable = unsafe { GetClipboardOwner().is_err() } && hint.process_path.is_some();
    (unknown_app_info(), stable.then_some(hint))
}

pub fn start_window_tracking() {
    std::thread::spawn(move || {
        unsafe {
            // Register hook to monitor window foreground changes
            let _hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(event_hook_callback),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            // Setup may start after the user's last focus change.
            event_hook_callback(_hook, EVENT_SYSTEM_FOREGROUND, GetForegroundWindow(), 0, 0, 0, 0);

            // Keep the thread alive and processing messages
            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, None, 0, 0)
                .as_bool()
            {
                let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
                windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
            }
        }
    });
}

pub(crate) fn is_own_process_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut process_id = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
    }
    process_id != 0 && process_id == unsafe { GetCurrentProcessId() }
}

pub fn is_window_visible(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn window_class(hwnd: HWND) -> String {
    let mut class_name = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut class_name) };
    String::from_utf16_lossy(&class_name[..len.max(0) as usize])
}

fn is_tray_class(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "TrayNotifyWnd"
        | "NotifyIconOverflowWindow" | "TopLevelWindowForOverflowXamlIsland")
}

fn is_system_focus_window(hwnd: HWND) -> bool {
    hwnd.0.is_null() || is_system_focus_class(&window_class(hwnd))
}

fn is_system_focus_class(class: &str) -> bool {
    is_tray_class(class) || matches!(class, "ReBarWindow32" | "MSTaskSwWClass" | "Button"
        | "ImmersiveLauncher" | "ShellExperienceHost" | "TaskSwitcherWnd" | "MultitaskingViewFrame")
}

fn system_folder_window(hwnd: HWND, class: &str, directory: &str, name: &str) -> bool {
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    if class != "CabinetWClass" || !name.eq_ignore_ascii_case("explorer.exe")
        || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
    {
        return false;
    }
    // Query the shared Windows directory, independent of environment overrides.
    let mut buffer = [0u16; 1024];
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() { return false; }
    String::from_utf16(&buffer[..len]).is_ok_and(|windows| {
        directory.eq_ignore_ascii_case(windows.trim_end_matches('\\'))
    })
}

// A class alone cannot establish application identity. Generic shell hosts
// are ambiguous, and familiar shell processes may change their window class.
fn trusted_application(window: WindowIdentity, class: &str) -> bool {
    if window.pid == unsafe { GetCurrentProcessId() } || class.is_empty()
        || is_system_focus_class(class)
        || matches!(class, "Progman" | "WorkerW" | "#32768"
            | "Windows.UI.Core.CoreWindow" | "ApplicationFrameWindow"
            | "XamlExplorerHostIslandWindow" | "Microsoft.UI.Content.DesktopChildSiteBridge")
    {
        return false;
    }
    let Some(path) = process_image_path(window.pid) else { return false; };
    let Some((directory, name)) = path.rsplit_once('\\') else { return false; };
    if (name.eq_ignore_ascii_case("explorer.exe") || class == "CabinetWClass")
        && !system_folder_window(window.handle(), class, directory, name)
    {
        return false;
    }
    !["StartMenuExperienceHost.exe", "ShellExperienceHost.exe", "ShellHost.exe",
        "SearchHost.exe", "SearchApp.exe", "SearchUI.exe",
        "TextInputHost.exe", "LockApp.exe"].iter().any(|shell| name.eq_ignore_ascii_case(shell))
        && WindowIdentity::capture(window.handle()) == Some(window)
}

unsafe extern "system" fn event_hook_callback(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _dw_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND { return; }
    let mut foreground = match TRACKED_FOREGROUND.lock() {
        Ok(foreground) => foreground,
        Err(_) => return,
    };
    let Some(window) = WindowIdentity::capture(hwnd) else {
        *foreground = TrackedForeground::Other;
        return;
    };
    let class = window_class(hwnd);
    let own = window.pid == unsafe { GetCurrentProcessId() };
    *foreground = match *foreground {
        previous if !own && is_tray_class(&class) => {
            let previous = match previous {
                TrackedForeground::App(target) => Some(target),
                TrackedForeground::Tray(_, previous) => previous,
                TrackedForeground::Other => None,
            };
            TrackedForeground::Tray(window, previous)
        }
        _ if trusted_application(window, &class) => {
            LAST_ACTIVE_HWND.store(window.hwnd, Ordering::SeqCst);
            TrackedForeground::App(PasteTarget { window, native_edit: None })
        }
        _ => TrackedForeground::Other,
    };
}
