use std::sync::{atomic::AtomicBool, Arc};
use tiez_core::app_state as core;

pub type SettingsState = Arc<core::SettingsState>;
pub type PasteQueue = Arc<core::PasteQueue>;
pub type SessionHistory = Arc<core::SessionHistory>;
pub type AppDataDir = Arc<core::AppDataDir>;

/// Startup readiness: false until `app::setup::init` finishes managing all
/// backend state; flips to true together with the `app-ready` event.
#[derive(Default)]
pub struct AppReady(pub AtomicBool);
