use std::cell::RefCell;
use std::collections::BTreeMap;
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
