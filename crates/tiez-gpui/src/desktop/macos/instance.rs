use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

pub struct InstanceGuard {
    _file: File,
}

impl InstanceGuard {
    pub fn acquire() -> Result<Option<Self>, String> {
        let dir = instance_dir()?;
        std::fs::create_dir_all(&dir).map_err(|_| "无法创建单实例目录。".to_string())?;
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(dir.join("instance.lock"))
            .map_err(|_| "无法创建单实例锁。".to_string())?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Ok(None);
        }
        Ok(Some(Self { _file: file }))
    }

    pub fn activation_event(&self) -> usize { 0 }
}

fn instance_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "无法读取用户主目录。".to_string())?;
    Ok(PathBuf::from(home).join("Library").join("Application Support").join("com.tiez.gpui"))
}

pub fn lock_data_dir(dir: &Path) -> Result<File, String> {
    std::fs::create_dir_all(dir).map_err(|_| "无法创建数据目录，请检查目录权限。".to_owned())?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(dir.join(".tiez-host.lock"))
        .map_err(|_| "无法独占此数据目录（可能有另一个 GPUI 宿主）。".to_owned())?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err("无法独占此数据目录（可能有另一个 GPUI 宿主）。".into());
    }
    Ok(file)
}
