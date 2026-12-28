use crate::domain::models::ClipboardEntry;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

pub struct SettingsState {
    pub(crate) capture_generation: std::sync::RwLock<u64>,
    pub(crate) capture_notice_generation: std::sync::atomic::AtomicU64,
    pub deduplicate: AtomicBool,
    pub persistent: AtomicBool,
    pub file_server_auto_close: AtomicBool,
    pub theme: Mutex<String>,
    pub capture_files: AtomicBool,
    pub capture_rich_text: AtomicBool,
    pub auto_copy_file: AtomicBool,
    pub silent_start: AtomicBool,
    pub delete_after_paste: AtomicBool,
    pub privacy_protection: AtomicBool,
    pub privacy_protection_kinds: Mutex<Vec<String>>,
    pub privacy_protection_custom_rules: Mutex<Vec<String>>,
    pub cleanup_rules: Mutex<String>,
    pub app_cleanup_policies: Mutex<String>,
    pub sequential_mode: AtomicBool,
    pub sequential_paste_hotkey: Mutex<String>,
    pub rich_paste_hotkey: Mutex<String>,
    pub plain_paste_hotkey: Mutex<String>,
    pub search_hotkey: Mutex<String>,
    pub relay_send_hotkey: Mutex<String>,
    pub relay_fetch_hotkey: Mutex<String>,
    pub quick_paste_modifier: Mutex<String>,
    pub quick_paste_when_edge_hidden: AtomicBool,
    pub sound_enabled: AtomicBool,
    pub sound_paste_enabled: AtomicBool,
    pub hide_tray_icon: AtomicBool,
    pub edge_docking: AtomicBool,
    pub follow_mouse: AtomicBool,
    pub arrow_key_selection: AtomicBool,
    pub main_hotkey: Mutex<String>,
}

#[derive(Default)]
pub struct PasteQueueState {
    pub items: VecDeque<i64>,
    pub(crate) revisions: VecDeque<(i64, u64, u64)>,
    pub(crate) next_ticket: u64,
    pub last_action_was_paste: bool,
    pub last_pasted_content: Option<String>,
    pub last_pasted_fingerprint: Option<String>,
    pub last_paste_timestamp_ms: u64,
}

#[derive(Default)]
pub struct PasteQueue(pub Mutex<PasteQueueState>);

pub struct SessionHistory(pub Mutex<SessionEntries>);

// No Clone/Debug/Serialize. A subscription change invalidates a code even
// while the subscriber is still completing its network disconnect.
pub(crate) struct SessionCode {
    pub id: i64,
    pub digits: String,
    pub expires: std::time::Instant,
    pub connected: std::sync::Arc<AtomicBool>,
    // The connection can survive a replacement and reconnect. Keep a
    // separate, single-use permit alive until the actual input handoff.
    pub unused: std::sync::Arc<AtomicBool>,
}

#[derive(Default)]
pub struct SessionEntries {
    entries: VecDeque<ClipboardEntry>,
    privacy_pending: std::collections::HashSet<i64>,
    // Never copy a code into a card, tag revision, clipboard snapshot or UI event.
    pub(crate) code: Option<SessionCode>,
}

impl From<VecDeque<ClipboardEntry>> for SessionEntries {
    fn from(entries: VecDeque<ClipboardEntry>) -> Self {
        Self { entries, ..Self::default() }
    }
}

impl std::ops::Deref for SessionEntries {
    type Target = VecDeque<ClipboardEntry>;
    fn deref(&self) -> &Self::Target { &self.entries }
}

impl std::ops::DerefMut for SessionEntries {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.entries }
}

impl SessionEntries {
    pub(crate) fn mark_privacy_pending(&mut self, id: i64) {
        self.privacy_pending.insert(id);
    }

    pub(crate) fn is_privacy_pending(&self, id: i64) -> bool {
        self.privacy_pending.contains(&id)
    }

    pub(crate) fn remove(&mut self, index: usize) -> Option<ClipboardEntry> {
        let removed = self.entries.remove(index)?;
        self.privacy_pending.remove(&removed.id);
        if self.code.as_ref().is_some_and(|c| c.id == removed.id) { self.code = None; }
        Some(removed)
    }

    pub(crate) fn pop_front(&mut self) -> Option<ClipboardEntry> {
        self.remove(0)
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&ClipboardEntry) -> bool) {
        self.retain_mut(|entry| keep(entry));
    }

    pub(crate) fn retain_mut(&mut self, mut keep: impl FnMut(&mut ClipboardEntry) -> bool) {
        let privacy = &mut self.privacy_pending;
        let code = &mut self.code;
        self.entries.retain_mut(|entry| {
            if keep(entry) { return true; }
            privacy.remove(&entry.id);
            if code.as_ref().is_some_and(|c| c.id == entry.id) { *code = None; }
            false
        });
    }
}

pub struct AppDataDir(pub Mutex<std::path::PathBuf>);
