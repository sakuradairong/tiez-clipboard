//! TieZ native Windows clipboard manager.
//!
//! Boots `tiez-core` (real clipboard monitoring + SQLite), renders the main
//! panel with gpui, and bridges core events / background ops / Win32
//! integration into one UI message loop.
//!
//! Debug & safety flags:
//! - `--data-dir <path>`   explicit storage (use a new directory for isolation;
//!                          a production path will open production data)
//! - `--no-monitor`        skip clipboard listener (offline UI debugging)
//! - `--hotkey <combo>`    override the toggle hotkey (e.g. "Ctrl+Shift+Space")
//! - `--minimized`        start hidden (also accepts the legacy --autostart)
//! - `--smoke`             automated end-to-end verification (forces the
//!                          Alt+Shift+V fallback hotkey), then exits
//! - `--paste-target`      internal helper window used by --smoke
//!
//! Without `--data-dir`, storage reuses TieZ's data selection rules
//! (`%APPDATA%\com.tiez` + portable/redirect rules via
//! `tiez_core::startup::resolve_data_dir_preserving_installations`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assistant;
mod card_layout;
mod extensions;
mod host;
mod model;
mod mqtt;
mod ops;
mod panel_options;
mod preview;
mod settings;
mod i18n;
#[cfg(windows)]
mod smoke;
mod source_icons;
mod theme;
mod thumbnails;
mod ui;

mod desktop;
mod platform;
mod win32;

use crate::i18n::tr;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowKind, WindowOptions, px,
    size,
};

use crate::host::{HostShared, PanelHost};
use tiez_core::Core;

/// Everything the UI loop consumes, from any producer thread.
pub enum UiMsg {
    Core(tiez_core::Event),
    Win(WinEvent),
    Op(ops::OpReply),
    Desktop(desktop::UiEvent),
}

pub enum WinEvent {
    HotkeyToggle,
    HotkeySearch,
    HotkeyRelay { send: bool, sequence: u32, at: std::time::Instant },
    HotkeyConflict(String),
    HotkeyPaste {
        action: win32::hotkeys::Action,
        target: tiez_core::infrastructure::windows_api::window_tracker::PasteTarget,
        sequence: u32,
    },
    MousePress { epoch: u32, press: win32::outside::Press },
    MouseUnavailable { epoch: u32 },
    HotkeyReady { label: String, ok: bool },
    ReconcileFrame(std::sync::Arc<std::sync::atomic::AtomicBool>),
    UserResize { before: (f32, f32), after: (f32, f32) },
    /// The core hid the panel (paste flow) — sync the model's `visible`.
    PanelHidden,
    /// TieZ clears navigation state after a paste.
    ResetNav,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg_value = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let data_dir_arg = arg_value("--data-dir");
    let hotkey_arg = arg_value("--hotkey");
    let no_monitor = args.iter().any(|a| a == "--no-monitor");
    let smoke = args.iter().any(|a| a == "--smoke");
    let minimized = args.iter().any(|a| matches!(a.as_str(), "--minimized" | "--autostart"));

    #[cfg(windows)]
    if args.iter().any(|a| a == "--paste-target") {
        std::process::exit(win32::run_paste_target());
    }

    windows_main(data_dir_arg, hotkey_arg, no_monitor, smoke, minimized);
}

fn windows_main(data_dir_arg: Option<String>, hotkey_arg: Option<String>, no_monitor: bool, smoke: bool, minimized: bool) {
    // Refuse to run the smoke suite against anything but an isolated dir.
    if smoke && data_dir_arg.is_none() {
        eprintln!("--smoke requires --data-dir <temp path> to guarantee isolation from the production TieZ database.");
        std::process::exit(2);
    }

    // Before storage resolution: a duplicate launch must not open SQLite,
    // apply pending restores, or start a second clipboard listener.
    let instance = match desktop::InstanceGuard::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(e) => { startup_error(&tiez_core::error::AppError::Validation(e).to_string()); return; }
    };
    let explicit_data_dir = data_dir_arg.as_ref().map(PathBuf::from);

    // Tokio runtime with the time driver: the core's paste flow sleeps via
    // tokio::time, and the GPUI executor provides no Tokio time driver.
    // Runtime input (builder config) → OnceLock, per global-state rules.
    let runtime: &'static tokio::runtime::Runtime = {
        static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime")
        })
    };

    let (ui_tx, ui_rx) = smol::channel::unbounded::<UiMsg>();

    // ------------------------------------------------------------------
    // Data directory: isolated override or the production resolution chain.
    // ------------------------------------------------------------------
    let selected = if data_dir_arg.is_none() {
        match startup::location::selected() {
            Ok(selected) => selected,
            Err(e) => { startup_error(&e.to_string()); return; }
        }
    } else { None };
    let data_dir: PathBuf = match (data_dir_arg, selected.as_ref()) {
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(location)) => location.path().to_owned(),
        (None, None) => {
            let base = default_data_dir();
            // Legacy-directory confirmation without a GUI dialog: never
            // block startup; keep the legacy dir untouched and use the
            // default one. An explicit --data-dir selects the other database.
            match startup::resolve_data_dir_preserving_installations(&base, &|_, _| {
                eprintln!("检测到两份数据，已使用默认目录，保留旧版目录。");
                false
            }) {
                Ok(dir) => dir,
                Err(_) => {
                    startup_error(&tiez_core::error::AppError::IO("无法确定数据目录，请检查保存位置和目录权限。".into()).to_string());
                    return;
                }
            }
        }
    };

    // ------------------------------------------------------------------
    // Core + host
    // ------------------------------------------------------------------
    let shared = Arc::new(HostShared::new());
    let host = Arc::new(PanelHost::new(ui_tx.clone(), shared.clone()));
    let _data_lock = match desktop::instance_data_lock(&data_dir) {
        Ok(lock) => lock,
        Err(e) => { startup_error(&tiez_core::error::AppError::IO(e).to_string()); return; }
    };
    if let Some(location) = &selected {
        if let Err(e) = location.verify_locked(false) {
            startup_error(&format!("{e}\n未打开该目录。可使用 --data-dir 指定可信目录后恢复原有选择。"));
            return;
        }
    }
    let core = match Core::open(data_dir.clone(), host) {
        Ok(core) => core,
        Err(error) => {
            let reason = error.downcast_ref::<tiez_core::error::AppError>().map(ToString::to_string)
                .unwrap_or_else(|| tiez_core::error::AppError::Database(
                    "请检查磁盘空间、数据目录权限和文件占用，保留原数据及恢复材料。".into()
                ).to_string());
            startup_error(&format!("无法打开 TieZ 数据。{reason}"));
            return;
        }
    };

    // Settings snapshot before the window exists (sync DB read at boot).
    let settings = assistant::ui_settings(&core).unwrap_or_default();
    i18n::apply(&settings);
    let color_mode = settings.get("app.color_mode").cloned().unwrap_or_else(|| "system".into());
    let system_light = settings.get(win32::material::SYSTEM_LIGHT).is_some_and(|s| s == "true");
    let start_light = theme::prefers_light(&color_mode, system_light);
    let surface = win32::material::Surface::new(&settings);
    // Keep the raw value: store-* ids must survive persistence; the palette
    // lookup falls back to the default for them.
    let theme_id = settings
        .get("app.theme")
        .cloned()
        .unwrap_or_else(|| theme::DEFAULT_THEME.to_string());
    let compact_mode = settings.get("app.compact_mode").map(|v| v == "true").unwrap_or(false);
    let item_font_size = settings
        .get("app.clipboard_item_font_size")
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(11, 18))
        .unwrap_or(13);
    let tag_font_size = settings
        .get("app.clipboard_tag_font_size")
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(8, 14))
        .unwrap_or(11);
    let custom_background = settings.get("app.custom_background").cloned().unwrap_or_default();
    let custom_background_opacity = settings
        .get("app.custom_background_opacity")
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(0, 100))
        .unwrap_or(45);
    let customization =
        theme::Customization::parse(settings.get("app.theme_customization").map(|s| s.as_str()).unwrap_or(""));
    let start_pinned = settings.get("app.window_pinned").map(|v| v == "true").unwrap_or(false);
    let hotkey_setting = settings.get("app.hotkey").cloned();
    let width = settings
        .get("app.window_width")
        .and_then(|v| v.parse::<u32>().ok())
        .map(|v| (v as f32).clamp(win32::PANEL_MIN_WIDTH, win32::PANEL_MAX_WIDTH))
        .unwrap_or(362.);
    let height = settings
        .get("app.window_height")
        .and_then(|v| v.parse::<u32>().ok())
        .map(|v| (v as f32).clamp(win32::PANEL_MIN_HEIGHT, win32::PANEL_MAX_HEIGHT))
        .unwrap_or(752.);

    // Hotkey: CLI > app.hotkey setting > Alt+Shift+V fallback. Smoke forces
    // the fallback so the injected chord always matches the registered one.
    let fallback = win32::parse_hotkey(if cfg!(windows) { "Alt+Shift+V" } else { "Cmd+Shift+V" }).expect("fallback hotkey");
    let combo = if smoke {
        fallback
    } else {
        win32::resolve_hotkey(hotkey_arg.as_deref(), hotkey_setting.as_deref())
    };
    let bindings = win32::hotkeys::startup(&settings, combo, smoke);
    let _hotkey_runtime = win32::spawn_integration(bindings, fallback, hotkey_arg.is_some() || smoke, ui_tx.clone());

    let (_desktop_runtime, desktop_state) = desktop::start(
        &instance, ui_tx.clone(), &settings, explicit_data_dir, runtime, !smoke,
    );
    let start_hidden = !smoke && desktop_state.can_start_hidden()
        && (minimized || desktop::Preferences::from_settings(&settings).silent);

    // UI storage requests serialize on ops; transfer tasks share Core's
    // connection lock. Paste runs on Tokio.
    let (ops_tx, ops_rx) = ops::channel();
    ops::spawn_worker(core.clone(), ops_tx.clone(), ops_rx, ui_tx.clone(), runtime);
    if !smoke { mqtt::start(core.clone(), runtime, ui_tx.clone()); }

    win32::log_memory("startup");

    gpui_platform::application().with_assets(ui::UiAssets).with_quit_mode(gpui::QuitMode::Explicit).run(move |cx: &mut App| {
        gpui_component::init(cx);
        model::install_keybindings(cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: gpui::Point::default(),
                size: size(px(width), px(height)),
            })),
            titlebar: Some(TitlebarOptions {
                title: Some("TieZ GPUI".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            focus: false,
            show: false, // shown via show_panel near the cursor
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: true,
            window_min_size: Some(size(px(win32::PANEL_MIN_WIDTH), px(win32::PANEL_MIN_HEIGHT))),
            ..WindowOptions::default()
        };

        let config = model::PanelConfig {
            light: start_light,
            system_light,
            surface,
            pinned: start_pinned,
            hotkey_label: win32::hotkey_label(combo),
            data_dir: data_dir.display().to_string(),
            width,
            height,
            smoke,
            start_hidden,
            desktop: desktop_state,
            theme_id,
            color_mode: color_mode.clone(),
            compact_mode,
            item_font_size,
            tag_font_size,
            custom_background,
            custom_background_opacity,
            customization,
        };

        cx.spawn(async move |cx| {
            let opened = cx
                .open_window(options, move |window, cx| {
                    let input = cx.new(|cx| {
                        gpui_component::input::InputState::new(window, cx)
                            .placeholder(tr("搜索剪贴板…"))
                    });
                    cx.new(|cx| {
                        model::PanelModel::new(
                            window,
                            cx,
                            config,
                            shared.clone(),
                            ops_tx.clone(),
                            input,
                        )
                    })
                })
                .await;
            let handle = match opened {
                Ok(h) => h,
                Err(e) => {
                    log::error!("open_window failed: {e}");
                    let _ = cx.update(|cx| cx.quit());
                    return;
                }
            };

            // Window callbacks are installed; safe to start the native
            // clipboard listener + foreground tracker (once per process).
            if !no_monitor {
                core.start_monitoring();
                println!("[startup] clipboard monitoring started");
            } else {
                println!("[startup] --no-monitor: clipboard listener disabled");
            }

            #[cfg(windows)]
            if smoke {
                let smoke_handle = handle.clone();
                cx.spawn(async move |cx| smoke::run(smoke_handle, cx).await).detach();
            }
            #[cfg(not(windows))]
            let _ = smoke;

            // Single UI bridge loop: core events, Win32 integration events
            // and op replies all funnel through here.
            while let Ok(msg) = ui_rx.recv().await {
                let dispatch = handle.update(cx, |model, window, cx| {
                    model.handle_ui_msg(msg, window, cx);
                });
                if dispatch.is_err() {
                    break; // window closed
                }
            }
        })
        .detach();
    });
}

// Re-export for the handoff docs: the startup helper comes from tiez-core.
use tiez_core::startup;

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("com.tiez")
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("Application Support")
            .join("com.tiez")
    }
}

fn startup_error(message: &str) {
    #[cfg(windows)]
    {
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_OK, MB_ICONERROR};
        eprintln!("[startup] {message}");
        let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        unsafe { MessageBoxW(None, PCWSTR(wide.as_ptr()), w!("TieZ GPUI"), MB_OK | MB_ICONERROR); }
    }
    #[cfg(not(windows))]
    eprintln!("[startup] {message}");
}
