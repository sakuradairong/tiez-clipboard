use crate::desktop::{autostart::Autostart, join_bounded, Preferences, TrayHit};
use crate::UiMsg;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, atomic::AtomicBool};
use std::thread::JoinHandle;

pub enum Command {
    Preferences(Preferences),
    SetAutostart(bool),
    Notify { title: String, body: String },
    OpenUrl(String),
    Shutdown,
}

#[derive(Clone)]
pub struct Handle {
    tx: Sender<Command>,
    tray_available: Arc<AtomicBool>,
}

impl Handle {
    pub fn hit_icon(&self, _x: i32, _y: i32) -> TrayHit { TrayHit::Unavailable }
    pub fn tray_available(&self) -> bool { self.tray_available.load(std::sync::atomic::Ordering::Acquire) }
    pub fn send(&self, command: Command) -> Result<(), String> {
        self.tx.send(command).map_err(|_| "桌面集成线程已停止".to_string())
    }
}

pub struct Runtime {
    pub handle: Handle,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.handle.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            join_bounded(thread, "desktop native thread");
        }
    }
}

pub fn start(
    _ui: smol::channel::Sender<UiMsg>,
    _activation_event: usize,
    _prefs: Preferences,
    _autostart: Autostart,
) -> Result<Runtime, String> {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new().name("tiez-gpui-desktop".into())
        .spawn(move || {
            while let Ok(command) = rx.recv() {
                if matches!(command, Command::Shutdown) { break; }
                if let Command::OpenUrl(url) = command {
                    let _ = std::process::Command::new("/usr/bin/open").arg(url).status();
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Runtime {
        handle: Handle { tx, tray_available: Arc::new(AtomicBool::new(false)) },
        thread: Some(thread),
    })
}
