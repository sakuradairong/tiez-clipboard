use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::{hash::Hash, time::Duration};
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    RegisterClassW, SetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WNDCLASSW,
};

#[cfg(target_os = "windows")]
pub(crate) fn listen_clipboard(
    generation: impl Fn() -> Option<u64> + Send + Sync + 'static,
    callback: impl Fn(u32, u64) + Send + 'static,
    status: impl Fn(Option<String>) + Clone + Send + 'static,
) {
    let (notify_tx, notify_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let latest = Arc::new(std::sync::Mutex::new(None::<(u32, u64)>));
    let pending = latest.clone();
    let reader_status = status.clone();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while notify_rx.recv().is_ok() {
                let notification = pending.lock().unwrap().take();
                if let Some((sequence, generation)) = notification {
                    callback(sequence, generation);
                }
            }
        }));
        if result.is_err() {
            reader_status(Some("剪贴板读取线程异常停止。".into()));
        }
    });
    let notifier: Arc<dyn Fn() + Send + Sync + 'static> = Arc::new(move || {
        if crate::CLIPBOARD_MONITOR_PAUSED.load(std::sync::atomic::Ordering::Acquire) { return; }
        let sequence = crate::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number();
        let Some(generation) = generation() else { return; };
        if let Ok(mut pending) = latest.lock() {
            *pending = Some((sequence, generation));
            let _ = notify_tx.try_send(());
        }
    });
        std::thread::spawn(move || {
            unsafe {
                let Ok(instance) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) else {
                    status(Some("剪贴板监听初始化失败。".into()));
                    return;
                };
                let window_class = "TieZClipboardListener";
                let window_class_w: Vec<u16> = window_class
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();

                let wnd_class = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: PCWSTR(window_class_w.as_ptr()),
                    ..Default::default()
                };

                RegisterClassW(&wnd_class);

                let hwnd = match CreateWindowExW(
                    Default::default(),
                    PCWSTR(window_class_w.as_ptr()),
                    PCWSTR(std::ptr::null()),
                    Default::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE), // Use HWND_MESSAGE for invisible message-only window
                    None,
                    Some(HINSTANCE(instance.0)),
                    None,
                ) {
                    Ok(hwnd) => hwnd,
                    Err(e) => {
                        eprintln!("Clipboard listener window failed: {e}");
                        status(Some("剪贴板监听窗口创建失败。".into()));
                        return;
                    }
                };

                // Wrap callback in a Box to store in window user data
                let boxed_callback = Box::new(notifier);
                let ptr = Box::into_raw(boxed_callback);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

                if let Err(e) = AddClipboardFormatListener(hwnd) {
                    eprintln!("[ERROR] Failed to add clipboard listener: {:?}", e);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = Box::from_raw(ptr);
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                    status(Some("系统剪贴板监听注册失败。".into()));
                    return;
                }

                status(None);

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                }

                let _ = RemoveClipboardFormatListener(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Box::from_raw(ptr);
                status(Some("系统剪贴板监听已停止。".into()));
            }
        });
}

#[cfg(not(target_os = "windows"))]
pub fn listen_clipboard(callback: Arc<dyn Fn() + Send + Sync + 'static>) {
    #[cfg(target_os = "macos")]
    std::thread::spawn(move || {
        use objc2::rc::autoreleasepool;
        use objc2_app_kit::NSPasteboard;

        let pasteboard = autoreleasepool(|_| NSPasteboard::generalPasteboard());
        let mut last_change_count = autoreleasepool(|_| pasteboard.changeCount());
        println!(">>> [CLIPBOARD] macOS change-count listener started.");

        loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let change_count = autoreleasepool(|_| pasteboard.changeCount());
            if change_count != last_change_count {
                last_change_count = change_count;
                callback();
            }
        }
    });

    #[cfg(target_os = "linux")]
    std::thread::spawn(move || {
        use clipboard_rs::{ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext};

        struct CallbackHandler {
            callback: Arc<dyn Fn() + Send + Sync + 'static>,
        }

        impl ClipboardHandler for CallbackHandler {
            fn on_clipboard_change(&mut self) {
                (self.callback)();
            }
        }

        let watcher_callback = callback.clone();
        let watcher_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut watcher = ClipboardWatcherContext::<CallbackHandler>::new()
                .expect("failed to initialize X11 clipboard watcher");
            watcher.add_handler(CallbackHandler {
                callback: watcher_callback,
            });
            println!(">>> [CLIPBOARD] Linux XFixes listener started.");
            watcher.start_watch();
        }));

        if watcher_result.is_err() {
            eprintln!(
                "[WARN] XFixes clipboard listener unavailable; using content polling fallback"
            );
            poll_linux_clipboard(callback);
        }
    });
}

#[cfg(target_os = "linux")]
fn poll_linux_clipboard(callback: Arc<dyn Fn() + Send + Sync + 'static>) {
    let mut clipboard = None;
    let mut last_fingerprint = None;

    loop {
        if clipboard.is_none() {
            match arboard::Clipboard::new() {
                Ok(mut value) => {
                    last_fingerprint = linux_clipboard_fingerprint(&mut value);
                    clipboard = Some(value);
                }
                Err(error) => {
                    eprintln!("[WARN] Clipboard initialization failed: {error}");
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            }
        }

        std::thread::sleep(Duration::from_millis(300));
        let current = clipboard.as_mut().and_then(linux_clipboard_fingerprint);

        if let Some(current_fingerprint) = current {
            if last_fingerprint.is_some() && last_fingerprint != Some(current_fingerprint) {
                callback();
            }
            last_fingerprint = Some(current_fingerprint);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_clipboard_fingerprint(clipboard: &mut arboard::Clipboard) -> Option<u64> {
    use std::hash::Hasher;

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut found = false;

    if let Ok(files) = clipboard.get().file_list() {
        "files".hash(&mut hasher);
        files.hash(&mut hasher);
        found = true;
    }
    {
        use clipboard_rs::{Clipboard as _, ClipboardContext};
        if let Ok(context) = ClipboardContext::new() {
            if let Ok(html) = context.get_html() {
                "html".hash(&mut hasher);
                html.hash(&mut hasher);
                found = true;
            }
        }
    }
    if let Ok(text) = clipboard.get_text() {
        "text".hash(&mut hasher);
        text.hash(&mut hasher);
        found = true;
    }
    if let Ok(image) = clipboard.get_image() {
        "image".hash(&mut hasher);
        image.width.hash(&mut hasher);
        image.height.hash(&mut hasher);
        image.bytes.hash(&mut hasher);
        found = true;
    }

    found.then(|| hasher.finish())
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
            if ptr != 0 {
                let callback = &*(ptr as *const Arc<dyn Fn() + Send + Sync + 'static>);
                callback();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
