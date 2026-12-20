// Included in the temporary benchmark checkout's desktop module.
// The performance process never creates a tray, instance guard or registry adapter.
pub(super) fn performance_state(ui: smol::channel::Sender<UiMsg>) -> State {
    let settings = HashMap::new();
    State {
        open: false,
        quitting: false,
        prefs: Preferences::from_settings(&settings),
        native: None,
        ui,
        updater: UpdateConfig::from_settings(&settings),
        autostart: None,
        autostart_pending: false,
        pending_preferences: HashSet::new(),
        checking: false,
        update_epoch: 0,
        available: None,
        staged: None,
        downloading: false,
        download_cancelled: Arc::new(AtomicBool::new(false)),
        confirm_install: false,
        shutdown_attempt: 0,
        install_after_drain: false,
        shutdown_deadline: None,
        waiting_extensions: false,
        waiting_writes: false,
        previously_paused: false,
        status: String::new(),
        hotkey_available: false,
    }
}
