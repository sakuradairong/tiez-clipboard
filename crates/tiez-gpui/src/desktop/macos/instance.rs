use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

pub struct InstanceGuard {
    _file: File,
    listener: UnixListener,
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
            wake_existing(&dir);
            return Ok(None);
        }
        let sock = dir.join("activate.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).map_err(|_| "无法创建单实例唤醒套接字。".to_string())?;
        listener.set_nonblocking(true).map_err(|_| "无法设置唤醒套接字。".to_string())?;
        Ok(Some(Self { _file: file, listener }))
    }

    pub fn activation_event(&self) -> usize {
        self.listener.as_raw_fd() as usize
    }
}

fn instance_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or_else(|| "无法读取用户主目录。".to_string())?;
    Ok(PathBuf::from(home).join("Library").join("Application Support").join("com.tiez.gpui"))
}

fn wake_existing(dir: &Path) {
    let sock = dir.join("activate.sock");
    for _ in 0..10 {
        if UnixStream::connect(&sock).and_then(|stream| {
            use std::io::Write;
            let mut stream = stream;
            stream.write_all(b"activate")
        }).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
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
