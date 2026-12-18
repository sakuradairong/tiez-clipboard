pub mod encryption;
pub mod repository;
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

        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        pub fn get_clipboard_sequence_number() -> u32 {
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        }
        pub unsafe fn get_clipboard_image() -> Option<ImageData> {
            None
        }
        pub unsafe fn get_clipboard_files() -> Option<Vec<String>> {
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
        pub unsafe fn set_clipboard_files(_paths: Vec<String>) -> Result<(), String> {
            Ok(())
        }
        pub unsafe fn set_clipboard_text_and_html(_text: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        pub unsafe fn append_clipboard_text_and_html(
            _text: &str,
            _cf_html: &str,
        ) -> Result<(), String> {
            Ok(())
        }
        pub unsafe fn append_named_clipboard_formats(
            _formats: &[NamedClipboardFormat],
        ) -> Result<(), String> {
            Ok(())
        }
        pub unsafe fn set_clipboard_image_with_formats(
            _image: ImageData,
            _gif_data: Option<&[u8]>,
            _png_data: Option<&[u8]>,
        ) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    pub mod window_tracker {
        pub fn start_window_tracking() {}
        #[derive(Debug, Clone, Default)]
        pub struct ActiveAppInfo {
            pub app_name: String,
            pub process_path: Option<String>,
        }
        pub fn get_active_app_info() -> ActiveAppInfo {
            ActiveAppInfo {
                app_name: "FallbackApp".into(),
                process_path: None,
            }
        }
        pub fn get_clipboard_source_app_info() -> ActiveAppInfo {
            ActiveAppInfo {
                app_name: "FallbackApp".into(),
                process_path: None,
            }
        }
    }
}
