use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Timings = BTreeMap<&'static str, (Duration, usize)>;

thread_local! {
    static ACTIVE: RefCell<Option<Timings>> = const { RefCell::new(None) };
}

pub fn begin() {
    ACTIVE.with(|active| *active.borrow_mut() = Some(BTreeMap::new()));
}

pub fn end() -> Timings {
    ACTIVE.with(|active| active.borrow_mut().take().unwrap())
}

pub(crate) struct Scope(&'static str, Option<Instant>);

pub(crate) fn scope(phase: &'static str) -> Scope {
    Scope(phase, ACTIVE.with(|active| active.borrow().is_some().then(Instant::now)))
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            let elapsed = start.elapsed();
            ACTIVE.with(|active| {
                if let Some(timings) = active.borrow_mut().as_mut() {
                    let (duration, calls) = timings.entry(self.0).or_default();
                    *duration += elapsed;
                    *calls += 1;
                }
            });
        }
    }
}

pub fn install_wal_timer(conn: &rusqlite::Connection) {
    use rusqlite::ffi;
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" fn auto_checkpoint(
        _: *mut c_void, db: *mut ffi::sqlite3, name: *const c_char, frames: c_int,
    ) -> c_int {
        // Mirror this bundled SQLite revision's default threshold and passive
        // operation, with a separate timer nested in the commit timer.
        if frames >= 1000 {
            let _timer = scope("auto_checkpoint");
            unsafe { ffi::sqlite3_wal_checkpoint(db, name) };
        }
        ffi::SQLITE_OK
    }

    let threshold: i32 = conn.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0)).unwrap();
    assert_eq!(threshold, 1000);
    unsafe { ffi::sqlite3_wal_hook(conn.handle(), Some(auto_checkpoint), std::ptr::null_mut()) };
}

static BACKGROUND_NS: AtomicU64 = AtomicU64::new(0);
static BACKGROUND_CALLS: AtomicU64 = AtomicU64::new(0);

pub fn background_checkpoint(run: impl FnOnce()) {
    let start = Instant::now();
    run();
    BACKGROUND_NS.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    BACKGROUND_CALLS.fetch_add(1, Ordering::Relaxed);
}

pub fn background_totals() -> (Duration, u64) {
    (Duration::from_nanos(BACKGROUND_NS.load(Ordering::Relaxed)), BACKGROUND_CALLS.load(Ordering::Relaxed))
}
