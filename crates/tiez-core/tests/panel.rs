use std::sync::{mpsc, Arc, Mutex};
use tiez_core::infrastructure::repository::settings_repo::SqliteSettingsRepository;
use tiez_core::infrastructure::windows_api::window_tracker::ActiveAppInfo;
use tiez_core::services::clipboard::{process_new_entry, ClipboardData};
use tiez_core::{database, startup, Core, Event, Host};

struct TestHost(mpsc::Sender<Event>);

impl Host for TestHost {
    fn publish(&self, event: Event) {
        self.0.send(event).unwrap();
    }
    fn panel_hwnd(&self) -> Option<usize> {
        None
    }
    fn panel_focused(&self) -> bool {
        false
    }
    fn panel_pinned(&self) -> bool {
        false
    }
    fn disable_panel_focus(&self) {
        unreachable!()
    }
    fn hide_panel(&self, _: bool) -> bool {
        unreachable!()
    }
}

fn fixture() -> (Core, mpsc::Receiver<Event>) {
    let conn = Arc::new(Mutex::new(database::init_db(":memory:").unwrap()));
    let settings = startup::load_settings(&SqliteSettingsRepository::new(conn.clone()));
    let (tx, rx) = mpsc::channel();
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let core = Core::from_connection(conn, dir, &settings, Arc::new(TestHost(tx)));
    (core, rx)
}

#[test]
fn session_capture_and_pin_share_one_runtime_and_publish_in_order() {
    let (core, events) = fixture();
    let listener = core.clone();
    core.save_setting("app.persistent".into(), "false".into())
        .unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(Event::SettingsChanged { appearance: false })
    ));
    process_new_entry(
        &listener,
        ClipboardData::Text("  panel\r\ntext  ".into()),
        None,
        Some(ActiveAppInfo::default()),
    );
    let Event::ClipboardUpdated(entry) = events.try_recv().unwrap() else {
        panic!("no update")
    };
    assert!(entry.id < 0);
    assert!(events.try_recv().is_err());
    assert_eq!(core.content(entry.id).unwrap(), "  panel\ntext  ");
    assert_eq!(core.history(20, 0, Some("text".into())).unwrap().len(), 1);
    let id = core.pin(entry.id, true).unwrap();
    assert!(id > 0);
    assert!(matches!(events.try_recv(), Ok(Event::ClipboardChanged)));
    assert!(matches!(events.try_recv(), Ok(Event::SyncRequested)));
    assert!(core.content(entry.id).is_err());
    assert_eq!(core.history(20, 0, None).unwrap().len(), 1);
    core.clear_history().unwrap();
    assert_eq!(core.search("panel".into(), 20, false).unwrap()[0].id, id);
    core.delete(id).unwrap();
    assert!(core.history(20, 0, None).unwrap().is_empty());
}

#[test]
fn settings_events_follow_successful_writes_without_exposing_values() {
    let (core, events) = fixture();
    core.save_setting("app.theme".into(), "mica".into())
        .unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(Event::SettingsChanged { appearance: true })
    ));
    assert!(core
        .save_setting("clipboard_relay_shared_key".into(), "secret".into())
        .is_err());
    core.db
        .conn
        .lock()
        .unwrap()
        .execute_batch("PRAGMA query_only = ON")
        .unwrap();
    assert!(core
        .save_setting("app.theme".into(), "retro".into())
        .is_err());
    assert!(events.try_recv().is_err());
}
