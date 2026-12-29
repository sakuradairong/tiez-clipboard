pub mod encryption;
pub mod repository;
#[cfg(target_os = "macos")]
pub mod macos_api;
#[cfg(target_os = "windows")]
pub mod windows_api;
#[cfg(not(target_os = "windows"))]
pub mod windows_api {
    pub mod win_clipboard {
        #[derive(Clone)]
        pub struct ImageData {
            pub width: usize,
            pub height: usize,
            pub bytes: Vec<u8>,
        }

        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct NamedClipboardFormat {
            pub name: String,
            pub data: Vec<u8>,
        }

        pub fn get_clipboard_sequence_number() -> u32 {
            #[cfg(target_os = "macos")]
            {
                return crate::infrastructure::macos_api::change_count();
            }
            #[cfg(not(target_os = "macos"))]
            {
                static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        }
        pub unsafe fn get_clipboard_image() -> Option<ImageData> {
            #[cfg(target_os = "macos")]
            {
                let bytes = crate::infrastructure::macos_api::read_png_or_tiff()?;
                let image = image::load_from_memory(&bytes).ok()?.into_rgba8();
                return Some(ImageData {
                    width: image.width() as usize,
                    height: image.height() as usize,
                    bytes: image.into_raw(),
                });
            }
            #[cfg(not(target_os = "macos"))]
            None
        }
        pub unsafe fn get_clipboard_files() -> Option<Vec<String>> {
            #[cfg(target_os = "macos")]
            {
                return crate::infrastructure::macos_api::read_files();
            }
            #[cfg(not(target_os = "macos"))]
            None
        }
        pub unsafe fn get_clipboard_raw_format(_name: &str) -> Option<Vec<u8>> {
            None
        }
        pub unsafe fn get_named_clipboard_formats(
            _max_formats: usize,
            _max_format_bytes: usize,
            _max_total_bytes: usize,
        ) -> Vec<NamedClipboardFormat> {
            Vec::new()
        }
        pub unsafe fn set_clipboard_files(paths: Vec<String>) -> Result<(), String> {
            #[cfg(target_os = "macos")]
            {
                return crate::infrastructure::macos_api::write_files(&paths);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = paths;
                Err("当前平台尚未实现文件列表剪贴板写入。".into())
            }
        }
        pub unsafe fn set_clipboard_text_and_html(text: &str, html: &str) -> Result<(), String> {
            #[cfg(target_os = "macos")]
            {
                return crate::infrastructure::macos_api::write_html(text, html);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (text, html);
                Err("当前平台尚未实现受保护的文本/HTML 剪贴板写入。".into())
            }
        }
        pub unsafe fn append_clipboard_text_and_html(
            _text: &str,
            _cf_html: &str,
        ) -> Result<(), String> {
            Err("当前平台尚未实现受保护的文本/HTML 剪贴板追加。".into())
        }
        pub unsafe fn append_named_clipboard_formats(
            _formats: &[NamedClipboardFormat],
        ) -> Result<(), String> {
            Err("当前平台尚未实现命名剪贴板格式写入。".into())
        }
        pub unsafe fn set_clipboard_image_with_formats(
            _image: ImageData,
            _gif_data: Option<&[u8]>,
            _png_data: Option<&[u8]>,
        ) -> Result<Option<String>, String> {
            Err("当前平台尚未实现图片剪贴板写入。".into())
        }

        pub enum DecodedText {
            Unicode(String),
            Unavailable,
        }

        pub fn read_bounded_text() -> Result<Option<DecodedText>, String> {
            #[cfg(target_os = "macos")]
            {
                return Ok(crate::infrastructure::macos_api::read_text().map(DecodedText::Unicode));
            }
            #[cfg(not(target_os = "macos"))]
            {
                let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
                match clipboard.get_text() {
                    Ok(text) if !text.is_empty() => Ok(Some(DecodedText::Unicode(text))),
                    Ok(_) => Ok(None),
                    Err(_) => Ok(Some(DecodedText::Unavailable)),
                }
            }
        }
    }

    pub mod window_tracker {
        #[derive(Debug, Clone, Default)]
        pub struct ActiveAppInfo {
            pub app_name: String,
            pub process_path: Option<String>,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct PasteTarget {
            pid: u32,
        }

        #[derive(Clone, Copy, Debug)]
        pub struct TrayFocus {
            target: PasteTarget,
        }

        impl PasteTarget {
            pub fn capture() -> Option<Self> {
                let info = get_active_app_info();
                let pid = foreground_pid()?;
                if pid == 0 || pid == std::process::id() {
                    return None;
                }
                let _ = info;
                Some(Self { pid })
            }

            pub fn capture_for_action() -> Option<Self> {
                Some(Self::capture()?.at_submission())
            }

            pub(crate) fn at_submission(self) -> Self {
                self
            }

            pub fn is_foreground(&self) -> bool {
                foreground_pid() == Some(self.pid)
            }

            pub fn restore_from_owned_window(self, _origin: usize) -> bool {
                activate_pid(self.pid)
            }
        }

        impl TrayFocus {
            pub fn capture() -> Option<Self> {
                PasteTarget::capture().map(|target| Self { target })
            }

            pub fn restore(self, _menu_owner: Option<usize>) -> bool {
                activate_pid(self.target.pid)
            }

            pub fn origin_is_foreground(&self) -> bool {
                self.target.is_foreground()
            }
        }

        pub fn start_window_tracking() {}

        pub fn with_icon_source<T>(
            raw: &str,
            name: &str,
            read: impl FnOnce(&std::ffi::OsStr) -> Option<T>,
        ) -> Option<T> {
            let path = std::path::Path::new(raw);
            let name_ok = path.file_name().and_then(|n| n.to_str()).is_some_and(|file| file.eq_ignore_ascii_case(name))
                || path.file_stem().and_then(|n| n.to_str()).is_some_and(|stem| stem.eq_ignore_ascii_case(name));
            if raw.len() > 4096
                || name.is_empty()
                || raw.chars().any(char::is_control)
                || !path.is_absolute()
                || crate::managed_file::ambiguous_component(path)
                || !name_ok
            {
                return None;
            }
            read(path.as_os_str())
        }

        pub fn get_active_app_info() -> ActiveAppInfo {
            #[cfg(target_os = "macos")]
            {
                macos_frontmost().unwrap_or_else(unknown_app_info)
            }
            #[cfg(not(target_os = "macos"))]
            {
                unknown_app_info()
            }
        }

        pub fn get_clipboard_source_app_info() -> ActiveAppInfo {
            get_active_app_info()
        }

        fn unknown_app_info() -> ActiveAppInfo {
            ActiveAppInfo {
                app_name: "Unknown".into(),
                process_path: None,
            }
        }

        fn foreground_pid() -> Option<u32> {
            #[cfg(target_os = "macos")]
            {
                macos_frontmost_pid()
            }
            #[cfg(not(target_os = "macos"))]
            {
                None
            }
        }

        fn activate_pid(pid: u32) -> bool {
            #[cfg(target_os = "macos")]
            {
                macos_activate_pid(pid)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = pid;
                false
            }
        }

        #[cfg(target_os = "macos")]
        fn macos_frontmost() -> Option<ActiveAppInfo> {
            use objc2_app_kit::NSWorkspace;
            let workspace = NSWorkspace::sharedWorkspace();
            let app = workspace.frontmostApplication()?;
            let name = app.localizedName()?.to_string();
            let process_path = app.bundleURL().and_then(|url| url.path()).map(|p| p.to_string());
            Some(ActiveAppInfo {
                app_name: if name.is_empty() { "Unknown".into() } else { name },
                process_path,
            })
        }

        #[cfg(target_os = "macos")]
        fn macos_frontmost_pid() -> Option<u32> {
            use objc2_app_kit::NSWorkspace;
            let workspace = NSWorkspace::sharedWorkspace();
            let app = workspace.frontmostApplication()?;
            let pid = app.processIdentifier();
            (pid > 0).then_some(pid as u32)
        }

        #[cfg(target_os = "macos")]
        fn macos_activate_pid(pid: u32) -> bool {
            use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
            let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32) else {
                return false;
            };
            app.activateWithOptions(NSApplicationActivationOptions::empty())
        }
    }
}
