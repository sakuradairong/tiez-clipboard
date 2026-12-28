//! Shared in-process clipboard services. A host supplies event delivery and panel operations.
pub mod app_state;
pub mod database;
pub mod domain;
pub mod error;
pub mod global_state;
pub mod infrastructure;
pub mod logger;
pub mod migration;
mod managed_file;
#[cfg(windows)]
pub mod transfer_file;
#[cfg(windows)]
mod default_open;
mod panel;
pub use panel::EntrySnapshot;
pub const PORTABLE_BUILD: bool = cfg!(feature = "portable");
mod shutdown;
pub mod relocate;
pub mod services;
pub mod startup;
pub mod thumbnail_cache;

use app_state::{AppDataDir, PasteQueue, SessionHistory, SettingsState};
use database::{ClipboardEntry, DbState};
use global_state::*;
use infrastructure::repository::{
    clipboard_repo::SqliteClipboardRepository, settings_repo::SqliteSettingsRepository,
    tag_repo::SqliteTagRepository,
};
use services::encryption_queue::{init_encryption_queue, EncryptionQueue};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub enum Event {
    ClipboardUpdated(ClipboardEntry),
    ClipboardRemoved(i64),
    ClipboardChanged,
    CaptureStatus(Option<String>),
    PasteNotice(String),
    SettingsChanged { appearance: bool },
    QueueFinished,
    QueueItemPasted(i64),
    PlaySound(&'static str),
    SyncRequested,
}

/// Called on the producing thread. Enqueue events, never re-enter storage synchronously.
pub trait Host: Send + Sync + 'static {
    fn publish(&self, event: Event);
    fn panel_hwnd(&self) -> Option<usize>;
    fn panel_focused(&self) -> bool;
    fn panel_pinned(&self) -> bool;
    fn disable_panel_focus(&self);
    /// Hide and optionally clear navigation state.
    fn hide_panel(&self, after_paste: bool) -> bool;
}

/// Cheap clones share the same connection, runtime settings and transient queues.
#[derive(Clone)]
pub struct Core {
    pub db: Arc<DbState>,
    pub settings: Arc<SettingsState>,
    pub session: Arc<SessionHistory>,
    pub data_dir: Arc<AppDataDir>,
    pub paste_queue: Arc<PasteQueue>,
    pub host: Arc<dyn Host>,
    encryption: EncryptionQueue,
    shutdown: Arc<shutdown::WriteLifecycle>,
    alignment_completed: Arc<std::sync::atomic::AtomicBool>,
    thumbnail_cache: Option<Arc<thumbnail_cache::Cards>>,
}

impl Core {
    /// For a resolved data directory. Run before starting any clipboard listeners.
    pub fn open(dir: PathBuf, host: Arc<dyn Host>) -> Result<Self, Box<dyn std::error::Error>> {
        std::fs::create_dir_all(&dir)?;
        services::backup::apply_pending_restore(&dir)?;
        let stamp = infrastructure::repository::search_index::source_stamp(&dir);
        let conn = database::init_db(&dir.join("clipboard.db").to_string_lossy())?;
        let thumbnail_cache = match thumbnail_cache::install(&conn, &dir) {
            Ok(cache) => Some(cache),
            Err(error) => {
                eprintln!("Thumbnail cache unavailable: {error}");
                None
            }
        };
        let conn = Arc::new(Mutex::new(conn));
        let settings = startup::load_settings(&SqliteSettingsRepository::new(conn.clone()));
        let mut core = Self::from_connection(conn, dir.clone(), &settings, host);
        core.thumbnail_cache = thumbnail_cache;
        infrastructure::repository::search_index::spawn(&core.db, &core.shutdown, &dir, stamp);
        core.alignment_completed = services::sensitive_align::spawn_sensitive_alignment(core.db.clone());
        Ok(core)
    }

    /// Start once per process, after installing the host's window callbacks.
    /// The native listener and foreground tracker live until process exit.
    pub fn start_monitoring(&self) {
        infrastructure::windows_api::window_tracker::start_window_tracking();
        services::clipboard::start_clipboard_monitor(self.clone());
    }

    /// For hosts that perform extra migrations between init_db and loading settings.
    pub fn from_connection(
        conn: Arc<Mutex<rusqlite::Connection>>,
        dir: PathBuf,
        startup: &startup::StartupSettings,
        host: Arc<dyn Host>,
    ) -> Self {
        let events = host.clone();
        let db = Arc::new(DbState {
            repo: SqliteClipboardRepository::new(conn.clone()),
            settings_repo: SqliteSettingsRepository::new(conn.clone()).with_observer(move |keys| {
                let appearance = keys
                    .iter()
                    .any(|key| services::settings::is_appearance_setting(key));
                events.publish(Event::SettingsChanged { appearance });
            }),
            tag_repo: SqliteTagRepository::new(conn.clone()),
            conn,
        });
        let data_dir = Arc::new(AppDataDir(Mutex::new(dir)));
        Self {
            shutdown: Arc::default(),
            alignment_completed: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            thumbnail_cache: None,
            encryption: init_encryption_queue(db.clone()),
            db,
            data_dir,
            host,
            settings: Arc::new(SettingsState::from_startup(startup)),
            session: Arc::new(SessionHistory(Mutex::default())),
            paste_queue: Arc::default(),
        }
    }
}
