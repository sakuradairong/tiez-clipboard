pub use tiez_core::infrastructure::{encryption, repository};
#[cfg(target_os = "windows")]
pub mod windows_ext;

#[cfg(not(target_os = "windows"))]
pub mod windows_ext {
    /// 安全封装的窗口辅助工具（非 Windows 存根）
    pub struct WindowExt;

    impl WindowExt {
        /// 弹出错误消息框
        pub fn show_error_box(_title: &str, _msg: &str) {}

        /// 弹出“是/否”确认消息框；非 Windows 保持默认选择（false）。
        pub fn show_confirm_box(_title: &str, _msg: &str) -> bool {
            false
        }
    }
}

#[cfg(target_os = "windows")]
pub mod windows_api;

#[cfg(not(target_os = "windows"))]
pub mod windows_api {
    pub use tiez_core::infrastructure::windows_api::*;

    pub mod apps {
        use crate::error::AppResult;
        use serde::{Deserialize, Serialize};

        #[derive(Serialize, Deserialize, Clone, Debug)]
        pub struct AppInfo {
            pub name: String,
            pub path: String,
        }

        pub async fn launch_uwp_with_file(_app_id: &str, _file_path: &str) -> AppResult<()> {
            Ok(())
        }

        #[tauri::command]
        pub fn get_system_default_app(_content_type: String) -> AppResult<String> {
            Ok(String::new())
        }

        #[tauri::command]
        pub fn get_executable_icon(_executable_path: String) -> AppResult<Option<String>> {
            Ok(None)
        }

        #[tauri::command]
        pub fn get_file_icon(_file_path: String) -> AppResult<Option<String>> {
            Ok(None)
        }

        #[tauri::command]
        pub async fn scan_installed_apps() -> AppResult<Vec<AppInfo>> {
            Ok(Vec::new())
        }

        #[tauri::command]
        pub async fn get_associated_apps(_extension: String) -> AppResult<Vec<AppInfo>> {
            Ok(Vec::new())
        }
    }

    pub mod drag_drop {
        pub fn register_emoji_drag_drop(_app_handle: tauri::AppHandle) {}
    }
}
