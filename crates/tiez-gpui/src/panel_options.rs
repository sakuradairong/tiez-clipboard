//! Display and input preferences shared by the header and the list.
use std::collections::HashMap;
use std::sync::{OnceLock, mpsc};

pub(crate) struct Options {
    pub search: bool,
    pub temporary_search: bool,
    pub to_top: bool,
    pub tags: bool,
    pub quick: String,
    pub volume: f32,
    pub arrows: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { search: true, temporary_search: false, to_top: true, tags: true,
            quick: String::new(), volume: 1.0, arrows: true }
    }
}

impl Options {
    pub fn apply(&mut self, map: &HashMap<String, String>) {
        let enabled = |k| map.get(k).is_none_or(|v| v != "false");
        self.search = enabled("app.show_search_box");
        self.to_top = enabled("app.show_scroll_top_button");
        self.tags = enabled("app.tag_manager_enabled");
        // The old switch controlled system-wide arrow interception. This
        // preference only applies inside the active panel.
        self.arrows = enabled("app.gpui_list_arrows");
        self.quick = map.get("app.quick_paste_modifier").cloned().unwrap_or_default();
        self.volume = map.get("app.sound_volume").and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite()).unwrap_or(1.).clamp(0., 1.);
    }

    pub fn matches(&self, modifiers: gpui::Modifiers) -> bool {
        modifiers.number_of_modifiers() == 1 && match self.quick.as_str() {
            "ctrl" => modifiers.control,
            "alt" => modifiers.alt,
            "shift" => modifiers.shift,
            "win" => modifiers.platform,
            _ => false,
        }
    }
}

// Only short local UI ticks. Drop bursts instead of queuing stale sounds or
// passing user-supplied file names to the Windows multimedia API.
pub fn tick(paste: bool, volume: f32) {
    static TX: OnceLock<mpsc::SyncSender<(bool, f32)>> = OnceLock::new();
    if volume <= 0. { return; }
    let _ = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new().name("tiez-feedback".into()).spawn(move || {
            for (paste, volume) in rx { play(paste, volume); }
        });
        tx
    }).try_send((paste, volume));
}

fn play(paste: bool, volume: f32) {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(wave: *const u8, module: *mut std::ffi::c_void, flags: u32) -> i32;
    }
    let mut wave = Vec::with_capacity(1644);
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&1636u32.to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&[1, 0, 1, 0]);
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&32000u32.to_le_bytes());
    wave.extend_from_slice(&[2, 0, 16, 0]);
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&1600u32.to_le_bytes());
    let step = std::f32::consts::TAU * if paste { 680. } else { 920. } / 16000.;
    for n in 0..800 {
        let time = n as f32;
        let amplitude = 4800. * volume * (time / 32.).min(1.) * (1. - time / 800.).powi(3);
        wave.extend_from_slice(&((amplitude * (time * step).sin()) as i16).to_le_bytes());
    }
    // SND_MEMORY | SND_NODEFAULT, synchronous on the dedicated worker.
    unsafe { PlaySoundW(wave.as_ptr(), std::ptr::null_mut(), 0x0006); }
}
