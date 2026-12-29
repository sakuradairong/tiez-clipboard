use std::path::PathBuf;

#[derive(Clone)]
pub struct Autostart {
    _data_dir: Option<PathBuf>,
}

impl Autostart {
    pub fn new(data_dir: Option<PathBuf>) -> Result<Self, String> {
        Ok(Self { _data_dir: data_dir })
    }
    pub fn enabled(&self) -> Result<bool, String> {
        Err("macOS 登录自启将在后续阶段接入 LaunchAgents。".into())
    }
    pub fn set_enabled(&self, _enabled: bool) -> Result<bool, String> {
        Err("macOS 登录自启将在后续阶段接入 LaunchAgents。".into())
    }
}

pub(super) fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
