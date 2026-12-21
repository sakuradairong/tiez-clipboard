//! Included only in the two temporary benchmark builds.
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering, Arc, OnceLock};
use std::time::{Duration, Instant};

use gpui::{px, size, AppContext as _, Bounds, WindowBounds, WindowKind, WindowOptions};
use tiez_core::{Core, Event, Host};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

const PAGES: usize = 50;
const IDLE: Duration = Duration::from_secs(6);

struct QuietHost;
impl Host for QuietHost {
    fn publish(&self, _: Event) {}
    fn panel_hwnd(&self) -> Option<usize> { None }
    fn panel_focused(&self) -> bool { false }
    fn panel_pinned(&self) -> bool { false }
    fn disable_panel_focus(&self) {}
    fn hide_panel(&self, _: bool) -> bool { false }
}

struct Samples(BufWriter<File>);
impl Samples {
    fn new(output: &Path) -> Self {
        let mut file = BufWriter::new(File::create(output).expect("sample file"));
        writeln!(file, "metric,sample,unit,value").unwrap();
        Self(file)
    }

    fn record(&mut self, metric: &str, sample: usize, unit: &str, value: f64) {
        writeln!(self.0, "{metric},{sample},{unit},{value:.6}").unwrap();
        self.0.flush().unwrap();
    }

    fn time(&mut self, metric: &str, sample: usize, since: Instant) {
        self.record(metric, sample, "ms", since.elapsed().as_secs_f64() * 1e3);
    }

    fn memory(&mut self, suffix: &str, sample: usize) {
        let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
        let cb = std::mem::size_of_val(&memory) as u32;
        unsafe {
            GetProcessMemoryInfo(GetCurrentProcess(), (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), cb)
                .expect("own process memory");
        }
        self.record(&format!("working_set_{suffix}"), sample, "bytes", memory.WorkingSetSize as f64);
        self.record(&format!("private_{suffix}"), sample, "bytes", memory.PrivateUsage as f64);
    }
}

fn cpu_ticks() -> u64 {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user)
            .expect("own process CPU time");
    }
    let ticks = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

fn seed(root: &Path) {
    let fixture_rows = fixture_rows();
    std::fs::create_dir_all(root).unwrap();
    let mut db = tiez_core::database::init_db(root.join("clipboard.db").to_str().unwrap()).unwrap();
    if round3() {
        // The original database opens at the schema immediately before the
        // second-round partial indexes. Both revisions receive a copy.
        db.execute_batch("DROP INDEX IF EXISTS idx_clipboard_history_encrypted;
            DROP INDEX IF EXISTS idx_clipboard_history_prunable;
            DELETE FROM schema_migrations WHERE version = 16;").unwrap();
    }
    let images: Vec<_> = (0..8u32).map(|n| {
        let path = root.join(format!("card-{n}.png"));
        let image = image::RgbImage::from_fn(3840, 2160, |x, y| {
            image::Rgb([(x + n * 17) as u8, (y + n * 29) as u8, ((x ^ y) + n * 3) as u8])
        });
        image.save(&path).unwrap();
        path.to_string_lossy().into_owned()
    }).collect();
    let tx = db.transaction().unwrap();
    let plain = "synthetic clipboard content with multiline text\n中文和 emoji 😃 ".repeat(40);
    let rich = format!("<p>{}</p>", "<b>synthetic rich text 内容</b><br>".repeat(140));
    {
        let mut insert = tx.prepare("INSERT INTO clipboard_history
            (id, content_type, content, html_content, source_app, timestamp, preview,
             is_pinned, pinned_order, is_external, tags, content_hash)
            VALUES (?1, ?2, ?3, ?4, 'Synthetic Editor', ?5, ?6, ?7, ?8, ?9, ?10, ?1)").unwrap();
        let mut tag = tx.prepare("INSERT INTO entry_tags(entry_id, tag) VALUES (?1, 'fixture-tag')").unwrap();
        for id in 1..=fixture_rows {
            let image_index = if id >= fixture_rows - 14 && id % 2 == 0 {
                Some(((fixture_rows - id) / 2) as usize)
            } else { None };
            let kind = if image_index.is_some() { "image" } else if id % 16 == 0 { "rich_text" } else { "text" };
            let text = if let Some(index) = image_index {
                images[index].clone()
            } else {
                let sparse = if id % 1543 == 0 { "needle-fragment" } else { "" };
                let chinese = if round3() && id % 1879 == 0 { "隔离稀疏标记" } else { "" };
                format!("synthetic row {id} {sparse}{chinese} {plain}")
            };
            let tagged = id % 37 == 0;
            let tags = if tagged { "[\"fixture-tag\"]" } else { "[]" };
            let pinned = id % 1999 == 0;
            insert.execute(rusqlite::params![id, kind, text, (kind == "rich_text").then_some(&rich),
                1_700_000_000_000_i64 + id, if kind == "image" { "[Image Content]" } else { "Synthetic text" },
                pinned, if pinned { id } else { 0 }, kind == "image", tags]).unwrap();
            if tagged { tag.execute([id]).unwrap(); }
        }
    }
    tx.execute("INSERT OR REPLACE INTO settings(key,value)
        VALUES ('db.sensitive_alignment_done','true'), ('app.color_mode','dark')", []).unwrap();
    tx.commit().unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
}

fn round3() -> bool {
    std::env::var_os("TIEZ_PERF_ROUND3").is_some_and(|value| value == "1")
}

fn fixture_rows() -> i64 {
    std::env::var("TIEZ_PERF_ROWS").unwrap().parse().unwrap()
}

async fn wait_page(
    handle: gpui::WindowHandle<crate::model::PanelModel>,
    cx: &mut gpui::AsyncApp,
    rx: &smol::channel::Receiver<crate::UiMsg>,
) {
    loop {
        let loading = handle.update(cx, |panel, _, _| panel.loading).unwrap();
        if !loading { return; }
        let msg = rx.recv().await.expect("ops reply");
        handle.update(cx, |panel, window, cx| panel.handle_ui_msg(msg, window, cx)).unwrap();
    }
}

fn capture_samples(capture: &Core, label: &str, samples: &mut Samples, wal: Option<&Path>) {
    capture.save_setting("app.persistent_limit".into(), "12000".into()).unwrap();
    capture.settings.persistent.store(true, Ordering::Relaxed);
    capture.settings.deduplicate.store(true, Ordering::Relaxed);
    if round3() && wal.is_some() {
        wait_search_index(capture);
        let conn = capture.db.conn.lock().unwrap();
        tiez_core::performance_capture_timing::install_wal_timer(&conn);
    }
    let time_metric = format!("{label}_batch_100");
    let cpu_metric = format!("{label}_cpu_100");
    let body = "Synthetic capture payload 中文 abc\n".repeat(64);
    let insert_batch = |batch| {
        for entry in 0..100 {
            tiez_core::services::clipboard::process_new_entry(capture,
                tiez_core::services::clipboard::ClipboardData::Text(format!("{batch}-{entry} {body}")),
                Some("Synthetic Editor".into()),
                Some(tiez_core::infrastructure::windows_api::window_tracker::ActiveAppInfo {
                    app_name: "Synthetic Editor".into(), process_path: None,
                }));
        }
    };
    for batch in 0..13 {
        tiez_core::performance_capture_timing::begin();
        let cpu = cpu_ticks();
        let since = Instant::now();
        insert_batch(batch);
        samples.time(&time_metric, batch, since);
        samples.record(&cpu_metric, batch, "ms", (cpu_ticks() - cpu) as f64 / 1e4);
        let mut timings = tiez_core::performance_capture_timing::end();
        if round3() && wal.is_some() { timings.entry("auto_checkpoint").or_default(); }
        for (phase, (duration, calls)) in timings {
            samples.record(&format!("{label}_{phase}"), batch, "ms", duration.as_secs_f64() * 1e3);
            samples.record(&format!("{label}_{phase}_calls"), batch, "calls", calls as f64);
        }
        if let Some(path) = wal {
            let bytes = std::fs::metadata(path).map_or(0, |metadata| metadata.len());
            samples.record("capture_disk_wal_bytes", batch, "bytes", bytes as f64);
        }
    }
    let rows: i64 = capture.db.conn.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM clipboard_history", [], |row| row.get(0)).unwrap();
    samples.record(&format!("{label}_rows"), 0, "rows", rows as f64);
    if wal.is_some() {
        if round3() {
            let (duration, calls) = tiez_core::performance_capture_timing::background_totals();
            samples.record("capture_disk_background_checkpoint_total", 0, "ms", duration.as_secs_f64() * 1e3);
            samples.record("capture_disk_background_checkpoint_calls", 0, "calls", calls as f64);
        }
        let since = Instant::now();
        let (_, frames, checkpointed): (i64, i64, i64) = capture.db.conn.lock().unwrap().query_row(
            "PRAGMA wal_checkpoint(PASSIVE)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).unwrap();
        samples.time("capture_disk_final_checkpoint", 0, since);
        samples.record("capture_disk_final_wal_frames", 0, "frames", frames as f64);
        samples.record("capture_disk_final_checkpoint_frames", 0, "frames", checkpointed as f64);
    }
    if label == "capture_memory" {
        for batch in 0..6 {
            let since = Instant::now();
            insert_batch(batch);
            samples.time("deduplicate_memory_batch_100", batch, since);
        }
        let rows: i64 = capture.db.conn.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM clipboard_history", [], |row| row.get(0)).unwrap();
        samples.record("deduplicate_memory_rows", 0, "rows", rows as f64);
    }
}

fn wait_search_index(core: &Core) {
    let start = Instant::now();
    while !fixture_index_ready(core) {
        assert!(start.elapsed() < Duration::from_secs(180), "FTS index did not become ready");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn measure_cards(fixture: &Path, samples: &mut Samples, hot: bool) {
    let root = PathBuf::from(std::env::var_os("TIEZ_PERF_CARD_DIR").expect("isolated card directory"));
    let attachments = root.join("attachments");
    let core = Core::open(root, Arc::new(QuietHost)).unwrap();
    if !hot {
        std::fs::create_dir_all(&attachments).unwrap();
        let conn = core.db.conn.lock().unwrap();
        for id in 1..=12 {
            let path = attachments.join(format!("img_{id:x}.png"));
            std::fs::copy(fixture.join(format!("card-{}.png", (id - 1) % 8)), &path).unwrap();
            conn.execute("INSERT INTO clipboard_history
                (id, content_type, content, source_app, timestamp, preview, is_external)
                VALUES (?1, 'image', ?2, 'Synthetic Editor', ?1, 'Synthetic card', 1)",
                rusqlite::params![id, path.to_str().unwrap()]).unwrap();
        }
    }
    let metric = if hot { "card_after_restart" } else { "card_first_decode" };
    for id in 1..=12 {
        let path = attachments.join(format!("img_{id:x}.png"));
        let since = Instant::now();
        let (image, hit) = paint_persistent_card(&core, id, path.to_str().unwrap());
        samples.time(metric, (id - 1) as usize, since);
        samples.record(&format!("{metric}_hits"), (id - 1) as usize, "hits", f64::from(u8::from(hit)));
        std::hint::black_box(image.expect("managed card decoded"));
    }
}

fn core_samples(core: &Core, fixture: &Path, capture_dir: PathBuf, index_start: Instant, samples: &mut Samples) {
    let path = fixture.join("card-0.png");
    let path = path.to_str().unwrap();
    for i in 0..12 {
        let since = Instant::now();
        let image = paint_card_fixture(path).expect("fixture decoded");
        samples.time("card_decode", i, since);
        let image_size = image.size(0);
        samples.record("card_decoded_bgra", i, "bytes",
            f64::from(i32::from(image_size.width)) * f64::from(i32::from(image_size.height)) * 4.0);
        std::hint::black_box(image);
    }
    let mut searches = vec![
        ("search_sparse", "needle-fragment", false),
        ("search_tag", "fixture-tag", true),
        ("search_no_match", "不存在的合成查询", false),
    ];
    if round3() {
        searches.extend([
            ("search_chinese", "隔离稀疏标记", false),
            ("search_short_one", "中", false),
            ("search_short_two", "中文", false),
        ]);
        if !fixture_index_ready(core) { wait_search_index(core); }
        samples.time("search_index_observed_ready", 0, index_start);
        samples.memory("index_ready", 0);
    }
    for (name, term, tags) in searches {
        for i in 0..if round3() { 7 } else { 16 } {
            let since = Instant::now();
            let rows = core.search(term.into(), 500, tags).unwrap();
            samples.time(name, i, since);
            samples.record(&format!("{name}_rows"), i, "rows", rows.len() as f64);
            std::hint::black_box(rows);
        }
    }
    samples.memory("after_search", 0);
    for (name, offset) in [
        ("page_shallow", 100),
        ("page_middle", (fixture_rows() / 2) as i32),
        ("page_deep", (fixture_rows() - 200) as i32),
    ] {
        let anchor = core.history(1, offset, None).unwrap().pop().unwrap();
        for sample in 0..12 {
            let since = Instant::now();
            let rows = load_fixture_page(core, offset, &anchor);
            samples.time(name, sample, since);
            samples.record(&format!("{name}_rows"), sample, "rows", rows.len() as f64);
            std::hint::black_box(rows);
        }
    }
    let disk = Core::open(capture_dir.clone(), Arc::new(QuietHost)).unwrap();
    capture_samples(&disk, "capture_disk", samples, Some(&capture_dir.join("clipboard.db-wal")));
    drop(disk);
    let conn = Arc::new(std::sync::Mutex::new(tiez_core::database::init_db(":memory:").unwrap()));
    let repo = tiez_core::infrastructure::repository::settings_repo::SqliteSettingsRepository::new(conn.clone());
    let settings = tiez_core::startup::load_settings(&repo);
    let memory = Core::from_connection(conn, capture_dir, &settings, Arc::new(QuietHost));
    capture_samples(&memory, "capture_memory", samples, None);
    samples.memory("after_capture", 0);
    if round3() { measure_cards(fixture, samples, false); }
}

pub(super) fn run(mode: std::ffi::OsString) {
    let start = Instant::now();
    let fixture = PathBuf::from(std::env::var_os("TIEZ_PERF_FIXTURE").expect("fixture path"));
    if mode == "seed" { seed(&fixture); return; }
    let out = PathBuf::from(std::env::var_os("TIEZ_PERF_OUTPUT").expect("output directory"));
    let mut samples = Samples::new(&out.join("samples.csv"));
    if mode == "measure_hot" { measure_cards(&fixture, &mut samples, true); return; }
    if mode == "measure_tag" {
        let core = Core::open(out.join("fixture"), Arc::new(QuietHost)).unwrap();
        samples.time("core_open", 0, start);
        for sample in 0..16 {
            let since = Instant::now();
            let rows = core.search("fixture-tag".into(), 500, true).unwrap();
            samples.time("search_tag", sample, since);
            samples.record("search_tag_rows", sample, "rows", rows.len() as f64);
            std::hint::black_box(rows);
        }
        samples.memory("after_search", 0);
        return;
    }
    assert_eq!(mode, "measure");
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let runtime = RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap());
    let (tx, rx) = smol::channel::unbounded();
    let shared = Arc::new(crate::HostShared::new());
    let since = Instant::now();
    let core = Core::open(out.join("fixture"), Arc::new(crate::PanelHost::new(tx.clone(), shared.clone()))).unwrap();
    samples.time("core_open", 0, since);
    let index_start = Instant::now();
    // Observe indexing independently of drawing. Measure steady-state idle
    // after this separate startup phase has finished.
    let index_core = core.clone();
    let index = round3().then(|| std::thread::spawn(move || {
        wait_search_index(&index_core);
        index_start.elapsed()
    }));
    let (ops_tx, ops_rx) = crate::ops::channel();
    crate::ops::spawn_worker(core.clone(), ops_tx.clone(), ops_rx, tx.clone(), runtime);
    gpui_platform::application().with_assets(crate::ui::UiAssets).with_quit_mode(gpui::QuitMode::Explicit).run(move |cx| {
        gpui_component::init(cx);
        crate::model::install_keybindings(cx);
        cx.spawn(async move |cx| {
            let desktop = crate::desktop::performance_state(tx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui::Point::default(), size: size(px(362.), px(752.)),
                })),
                focus: false, show: false, kind: WindowKind::PopUp,
                ..WindowOptions::default()
            };
            let handle = cx.open_window(options, move |window, cx| {
                let input = cx.new(|cx| gpui_component::input::InputState::new(window, cx));
                cx.new(|cx| {
                    let config = crate::model::PanelConfig {
                        light: false, pinned: false, hotkey_label: "Synthetic".into(),
                        data_dir: String::new(), width: 362., height: 752., smoke: false,
                        start_hidden: true, desktop, theme_id: crate::theme::DEFAULT_THEME.into(),
                        color_mode: "dark".into(), compact_mode: false, item_font_size: 13,
                        tag_font_size: 11, custom_background: String::new(),
                        custom_background_opacity: 45, customization: Default::default(),
                    };
                    let mut panel = crate::model::PanelModel::new(window, cx, config, shared, ops_tx, input);
                    // Suppress boot without using the production smoke switch.
                    panel.extensions.booted = true;
                    panel
                })
            }).await.unwrap();
            samples.time("hidden_window_open", 0, start);
            wait_page(handle, cx, &rx).await;
            samples.time("initial_history_ready", 0, start);
            while let Ok(msg) = rx.try_recv() {
                handle.update(cx, |panel, window, cx| panel.handle_ui_msg(msg, window, cx)).unwrap();
            }
            if let Some(index) = index {
                let duration = cx.background_executor().spawn(async move { index.join().unwrap() }).await;
                samples.record("search_index_ready", 0, "ms", duration.as_secs_f64() * 1e3);
                samples.memory("index_ready_before_idle", 0);
            }
            let idle_start = Instant::now();
            let cpu = cpu_ticks();
            smol::Timer::after(IDLE).await;
            samples.record("hidden_idle_cpu_one_core", 0, "percent",
                (cpu_ticks() - cpu) as f64 / 1e7 / idle_start.elapsed().as_secs_f64() * 100.0);
            samples.memory("idle", 0);
            for frame in 0..36 {
                let since = Instant::now();
                // Only toggle the model flag. No HWND is shown or activated.
                handle.update(cx, |panel, _, _| {
                    panel.visible = true;
                    let row = if frame < 16 { 0 } else { (frame - 16) * 2 };
                    panel.scroll.scroll_to(gpui::ListOffset { item_ix: row, offset_in_item: px(0.) });
                }).unwrap();
                cx.update_window(handle.into(), |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                }).unwrap();
                samples.time(if frame == 0 { "resume_first_cpu_draw" } else if frame < 16 {
                    "repeat_image_view_cpu_draw"
                } else { "scroll_cpu_draw" }, frame, since);
                let turn = Instant::now();
                smol::Timer::after(Duration::from_millis(20)).await;
                if frame == 0 {
                    samples.time("post_image_draw_ui_turn", 0, turn);
                    smol::Timer::after(Duration::from_millis(700)).await;
                }
                if frame == 15 { samples.memory("image_view", 0); }
            }
            for page in 0..PAGES {
                let since = Instant::now();
                handle.update(cx, |panel, _, cx| {
                    panel.scroll.scroll_to(gpui::ListOffset {
                        item_ix: panel.filtered.len().saturating_sub(1), offset_in_item: px(0.),
                    });
                    panel.load_more_for_viewport(cx);
                }).unwrap();
                wait_page(handle, cx, &rx).await;
                let rows = handle.update(cx, |panel, _, _| panel.filtered.len()).unwrap();
                samples.time("append_page", page, since);
                samples.record("append_page_rows", page, "rows", rows as f64);
                if page == 19 { samples.memory("history_2100", 0); }
            }
            samples.memory("loaded_history", 0);
            for frame in 0..20 {
                let since = Instant::now();
                handle.update(cx, |panel, _, _| {
                    panel.scroll.scroll_to(gpui::ListOffset { item_ix: 4500 + frame * 3, offset_in_item: px(0.) });
                }).unwrap();
                cx.update_window(handle.into(), |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                }).unwrap();
                samples.time("scroll_long_cpu_draw", frame, since);
                smol::Timer::after(Duration::from_millis(20)).await;
            }
            // Core paths use synthetic file data on the benchmark worker.
            let samples = cx.background_executor().spawn(async move {
                core_samples(&core, &fixture, out.join("capture"), index_start, &mut samples);
                samples
            }).await;
            drop(samples);
            cx.update(|cx| cx.quit());
        }).detach();
    });
}
