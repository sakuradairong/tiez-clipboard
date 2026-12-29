//! Panel state model: history entries, search/tag/category filtering,
//! selection, write operations, overlays, theme, pinned mode, and the panel
//! lifecycle. All storage access flows through `ops::OpRequest` replies and
//! `tiez_core::Event`s — the UI thread never touches the database directly.

use crate::i18n::tr;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    actions, px, size, App, AppContext, Bounds, Context, Entity, Focusable, ListAlignment, ListOffset, ListState,
    Window, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, prelude::*,
};
use gpui_component::input::InputState;
use tiez_core::infrastructure::windows_api::window_tracker::PasteTarget;

use crate::host::HostShared;
use crate::ops::{OpReply, OpRequest};
use crate::{preview, settings, theme, ui, win32};
use crate::{UiMsg, WinEvent};

use tiez_core::domain::models::ClipboardEntry;
mod edge;

actions!(
    tiez_gpui,
    [
        SelectNext,
        SelectPrev,
        PagePrev,
        PageNext,
        PasteSelected,
        PasteSelectedPlain,
        DismissPanel,
        ToggleThemeAct,
        TogglePinModeAct,
        ToggleTagOnlyAct,
        PinSelectedAct,
        DeleteSelectedAct,
        TagEditorAct,
        MovePinnedUpAct,
        MovePinnedDownAct,
        OpenDefaultAct,
        RequestClearHistoryAct,
        OpenSettingsAct,
    ]
);

/// Rebind the panel's navigation keys inside the text input's own key
/// context (`Input`). gpui resolves bindings latest-first, so these win over
/// the caret-movement bindings the component library registered for the
/// input, giving TieZ-style ↑/↓/Enter/Esc list navigation while typing.
pub fn install_keybindings(cx: &mut App) {
    use gpui::KeyBinding;
    cx.bind_keys([
        // Window-level fallbacks (input not focused).
        KeyBinding::new("down", SelectNext, None),
        KeyBinding::new("up", SelectPrev, None),
        KeyBinding::new("pageup", PagePrev, None),
        KeyBinding::new("pagedown", PageNext, None),
        KeyBinding::new("enter", PasteSelected, None),
        KeyBinding::new("shift-enter", PasteSelectedPlain, None),
        KeyBinding::new("escape", DismissPanel, None),
        KeyBinding::new("alt-shift-t", ToggleThemeAct, None),
        KeyBinding::new("alt-shift-T", ToggleThemeAct, None),
        KeyBinding::new("alt-s", OpenSettingsAct, None),
        KeyBinding::new("alt-S", OpenSettingsAct, None),
        KeyBinding::new("alt-shift-n", TogglePinModeAct, None),
        KeyBinding::new("alt-shift-N", TogglePinModeAct, None),
        KeyBinding::new("alt-shift-l", ToggleTagOnlyAct, None),
        KeyBinding::new("alt-shift-L", ToggleTagOnlyAct, None),
        KeyBinding::new("alt-p", PinSelectedAct, None),
        KeyBinding::new("alt-x", DeleteSelectedAct, None),
        KeyBinding::new("alt-g", TagEditorAct, None),
        KeyBinding::new("alt-d", OpenDefaultAct, None),
        KeyBinding::new("alt-up", MovePinnedUpAct, None),
        KeyBinding::new("alt-down", MovePinnedDownAct, None),
        KeyBinding::new("ctrl-shift-delete", RequestClearHistoryAct, None),
        // Overrides inside the input's own key context (latest-first wins).
        KeyBinding::new("down", SelectNext, Some("Input")),
        KeyBinding::new("up", SelectPrev, Some("Input")),
        KeyBinding::new("pageup", PagePrev, Some("Input")),
        KeyBinding::new("pagedown", PageNext, Some("Input")),
        KeyBinding::new("enter", PasteSelected, Some("Input")),
        KeyBinding::new("shift-enter", PasteSelectedPlain, Some("Input")),
        KeyBinding::new("escape", DismissPanel, Some("Input")),
    ]);
}

/// Assert the nav-key overrides are the newest matching bindings: gpui
/// resolves latest-first, so these win inside the input's key context.
pub fn verify_keybinding_overrides(cx: &App) -> bool {
    let km = cx.key_bindings();
    let km = km.borrow();
    let last_action_is = |key: &str, want_typeid: std::any::TypeId| {
        km.bindings()
            .filter(|b| {
                b.keystrokes().first().is_some_and(|k| {
                    // Plain keystrokes only: the shift-enter binding shares
                    // the "enter" key and must not shadow this check.
                    k.key() == key && !k.modifiers().shift
                })
            })
            .next_back()
            .map(|b| b.action().as_any().type_id() == want_typeid)
            .unwrap_or(false)
    };
    // Note: "shift-enter" parses to key "enter" + shift modifier, so it is
    // matched by the "enter" check below; the plain-key list stays
    // POC-proven.
    let wants = [
        ("down", std::any::TypeId::of::<SelectNext>()),
        ("up", std::any::TypeId::of::<SelectPrev>()),
        ("enter", std::any::TypeId::of::<PasteSelected>()),
        ("escape", std::any::TypeId::of::<DismissPanel>()),
    ];
    wants
        .iter()
        .all(|(key, tid)| last_action_is(key, *tid))
}

/// History filter category. Server-backed types go through
/// `core.history(_, _, Some(type))`; Pinned/Tag refine client/server side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Category {
    All,
    Text,
    RichText,
    Image,
    Url,
    Code,
    File,
    Video,
    Pinned,
    Tag(String),
}

impl Category {
    pub fn content_type(&self) -> Option<String> {
        match self {
            Category::All | Category::Pinned | Category::Tag(_) => None,
            Category::Text => Some("text".into()),
            Category::RichText => Some("rich_text".into()),
            Category::Image => Some("image".into()),
            Category::Url => Some("url".into()),
            Category::Code => Some("code".into()),
            Category::File => Some("file".into()),
            Category::Video => Some("video".into()),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Category::All => "全部",
            Category::Text => "文本",
            Category::RichText => "富文本",
            Category::Image => "图片",
            Category::Url => "URL",
            Category::Code => "代码",
            Category::File => "文件",
            Category::Video => "视频",
            Category::Pinned => "置顶",
            Category::Tag(_) => "标签",
        }
    }
}

/// At most one draft. Its lifetime is independent of the overlay, activation,
/// list refreshes and shutdown attempts. Only discard or successful save clears it.
pub struct TextDraft {
    pub expected: Arc<tiez_core::EntrySnapshot>,
    pub input: Entity<gpui_component::input::TextareaState>,
    pub request: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum Overlay {
    None,
    Assistant(crate::assistant::View),
    TextLoading { target: ListTarget, token: u64 },
    TextEditor,
    /// Tag editor for one entry: toggled existing tags + a free-input field.
    TagEditorLoading { target: ListTarget, token: u64 },
    TagEditor { entry_id: i64, expected: tiez_core::services::entries::EntryTagRevision, tags: Vec<String>, input: Entity<InputState> },
    /// Clear-history confirmation (Enter = confirm, Esc = cancel).
    ConfirmClear,
    ConfirmDelete { target: ListTarget, token: u64, snapshot: Option<Arc<tiez_core::EntrySnapshot>> },
    TagManager { input: Entity<InputState>, editing: Option<String>, deleting: Option<String> },
}

/// Counters observed from `tiez_core::Event`s — used by the smoke suite and
/// surfaced subtly in the footer.
#[derive(Debug, Default, Clone)]
pub struct EventCounters {
    pub clipboard_updated: u32,
    pub clipboard_removed: u32,
    pub clipboard_changed: u32,
    pub settings_appearance: u32,
    pub queue_finished: bool,
    pub queue_item_pasted: Option<i64>,
}

pub struct PanelConfig {
    pub light: bool,
    pub system_light: bool,
    pub surface: win32::material::Surface,
    pub pinned: bool,
    pub hotkey_label: String,
    pub data_dir: String,
    pub width: f32,
    pub height: f32,
    pub smoke: bool,
    pub start_hidden: bool,
    pub desktop: crate::desktop::State,
    /// Raw `app.theme`; store themes retain their id and render a fallback.
    pub theme_id: String,
    /// `app.color_mode` raw value ("system" | "light" | "dark").
    pub color_mode: String,
    /// `app.compact_mode` — gates the hover compact-preview popup.
    pub compact_mode: bool,
    /// `app.clipboard_item_font_size` (11..=18).
    pub item_font_size: i32,
    /// `app.clipboard_tag_font_size` (8..=14).
    pub tag_font_size: i32,
    /// `app.custom_background` (image file path; used only when the theme
    /// supports a custom background).
    pub custom_background: String,
    /// `app.custom_background_opacity` (0..=100, default 45).
    pub custom_background_opacity: i32,
    /// `app.theme_customization` (accent color + corner radius).
    pub customization: theme::Customization,
}

struct ListRevision {
    query: String,
    category: Category,
    tag_only: bool,
    epoch: u64,
    selected_id: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListTarget {
    pub id: i64,
    epoch: u64,
}

pub struct PanelModel {
    pub desktop: crate::desktop::State,
    pub entries: Vec<ClipboardEntry>,
    pub(crate) pinned_count: usize,
    pub filtered: Vec<usize>,
    pub query: String,
    pub tag_only: bool,
    pub category: Category,
    pub selected: usize,
    pub input: Entity<InputState>,
    pub scroll: ListState,
    pub category_scroll: gpui::ScrollHandle,
    list_rows: Vec<crate::card_layout::RowKey>,
    list_height: f32,
    row_positions: HashMap<i64, usize>,
    pub row_focus: HashMap<i64, gpui::FocusHandle>,
    pub overlay: Overlay,
    pub tags_info: HashMap<String, i32>,
    pub tag_colors: HashMap<String, String>,
    global_tag_load: Option<u64>,
    tag_save: Option<u64>,
    global_tag_edit: Option<tiez_core::services::history::GlobalTagEdit>,
    pub shared: Arc<HostShared>,
    pub visible: bool,
    edge: edge::Docking,
    pub(crate) panel_epoch: u32,
    last_outside: Option<win32::outside::Press>,
    pub(crate) file_picker_active: bool,
    pub pinned_mode: bool,
    /// Entry and emoji pastes share one in-flight destination.
    pub pasting: bool,
    editing_target: Option<PasteTarget>,
    pub(crate) editing_panel: bool,
    paste_cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub light: bool,
    system_light: bool,
    pub surface: win32::material::Surface,
    pub hotkey_label: String,
    pub data_dir: String,
    pub paste_status: Option<String>,
    pub status_hint: Option<String>,
    pub capture_status: Option<String>,
    pub search_incomplete: bool,
    pub width: f32,
    pub height: f32,
    pub page_size: i32,
    pub loaded_db_rows: i32,
    pub has_more: bool,
    pub loading: bool,
    /// A load was requested while one was in flight: re-request on reply.
    pending_reload: bool,
    search_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    requested_list: Option<ListRevision>,
    displayed_list: Option<ListRevision>,
    /// Positive rows still represent the same database prefix. A capture or
    /// deletion can change offsets, so the next page then reconciles first.
    history_prefix_clean: bool,
    history_changed_during_load: bool,
    history_anchor: Option<(i32, i64, i64, i64)>,
    entries_ordered: bool,
    /// Monotonic request counter; replies carry it and stale ones are dropped
    /// so an old page can never wipe newer event-driven upserts.
    pub request_epoch: u64,
    pub counters: EventCounters,
    pub ops_tx: std::sync::mpsc::Sender<OpRequest>,
    pub extensions: crate::extensions::Hub,
    pub smoke_mode: bool,
    /// `app.theme` normalized id; applied through `theme::apply`.
    pub theme_id: String,
    /// Raw `app.color_mode` value ("system" | "light" | "dark").
    pub color_mode: String,
    /// Whether hover shows the compact preview popup.
    pub compact_mode: bool,
    pub item_font_size: i32,
    pub tag_font_size: i32,
    /// Raw `app.custom_background` path (kept even if unsupported so an
    /// un-/re-supporting theme switch restores it like the old frontend).
    pub custom_background: String,
    pub custom_background_opacity: i32,
    pub customization: theme::Customization,
    /// Decoded custom background image (lazy, background decode) and the
    /// path it was decoded from.
    bg_image: Option<Arc<gpui::RenderImage>>,
    bg_path: Option<String>,
    bg_decoding: bool,
    /// Settings-center window (opened on demand, hidden instead of closed).
    pub settings_page: Option<Entity<settings::SettingsModel>>,
    pub options: crate::panel_options::Options,
    pub(crate) icons: crate::source_icons::Cache,
    pub ai_enabled: bool,
    pub settings_open: bool,
    pub tools_open: bool,
    pub action_menu: Option<ListTarget>,
    overlay_token: u64,
    pub text_draft: Option<TextDraft>,
    save_sequence: u64,
    pub pinned_collapsed: bool,
    pub extensions_from_settings: bool,
    pub(crate) transfer_from_emoji: bool,
    pub pin_drag_source: Option<i64>,
    pub pin_drop_target: Option<(i64, bool)>,
    pub pin_reorder_pending: bool,
    pin_drag_scroll: f32,
    pin_drag_epoch: u64,
    pin_drag_pointer: Option<gpui::Point<gpui::Pixels>>,
    settings_writes_enabled: Arc<std::sync::atomic::AtomicBool>,
    /// Compact-preview popup window (opened on first qualifying hover).
    pub preview_window: Option<WindowHandle<preview::PreviewModel>>,
    /// True while the preview window's async open is in flight.
    preview_opening: bool,
    /// Entry waiting for the preview window to finish opening, with the
    /// hover epoch it belongs to.
    preview_pending: Option<(u64, ClipboardEntry)>,
    /// Monotonic hover generation; bumping it cancels the pending 1s
    /// hover timer and any pending preview open.
    pub hover_epoch: u64,
    hover_entry_id: Option<i64>,
    hover_task: Option<gpui::Task<()>>,
    thumbnails: crate::thumbnails::Cache,
    _activation_sub: Option<gpui::Subscription>,
    _input_sub: Option<gpui::Subscription>,
}

impl PanelModel {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        config: PanelConfig,
        shared: Arc<HostShared>,
        ops_tx: std::sync::mpsc::Sender<OpRequest>,
        input: Entity<InputState>,
    ) -> Self {
        let panel_hwnd = hwnd_of(window).unwrap_or(0);
        let frame_ready = panel_hwnd != 0 && win32::install_panel_frame(
            win32::HWND(panel_hwnd as *mut _), config.desktop.event_sender(),
        );
        shared.set_hwnd(panel_hwnd as usize);
        shared.pinned.store(config.pinned, std::sync::atomic::Ordering::SeqCst);

        // Alt+F4/native close means hide; only the explicit Quit route exits.
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            let _ = weak.update(cx, |model, cx| model.hide_panel(cx));
            false
        });

        // Global theme: mode (gpui-component light/dark) + TieZ palette
        // override + user customization for the configured `app.theme`.
        theme::apply(&config.theme_id, config.light, &config.customization, Some(window), cx);
        let mut surface = config.surface;
        surface.set_frame_ready(frame_ready);
        surface.apply(window, &config.theme_id, config.light);

        // The search box drives live filtering (IME-safe via gpui platform
        // input handler; see stage-1 PoC report).
        let input_sub =
            cx.subscribe(&input, |this, _, ev: &gpui_component::input::InputEvent, cx| {
                if let gpui_component::input::InputEvent::Change = ev {
                    this.on_query_changed(cx);
                }
            });
        let extensions = crate::extensions::Hub::new();

        // Activation alone cannot distinguish an external click from a picker,
        // another TieZ window or a paste handoff. MousePress owns dismissal.
        let activation_sub = cx.observe_window_activation(window, |this, window, _cx| {
            let active = window.is_window_active();
            this.shared.focused.store(active, std::sync::atomic::Ordering::SeqCst);
            if !active {
                this.editing_panel = false;
                this.editing_target = None;
            }
        });

        let desktop_startup_hint = config.desktop.startup_hint().or_else(|| {
            (!frame_ready).then(|| "窗口缩放初始化失败，仍可使用剪贴板面板。".into())
        });
        let mut this = Self {
            desktop: config.desktop,
            entries: Vec::new(),
            pinned_count: 0,
            filtered: Vec::new(),
            query: String::new(),
            tag_only: false,
            category: Category::All,
            selected: 0,
            input,
            scroll: ListState::new(0, ListAlignment::Top, px(300.)),
            list_rows: Vec::new(), list_height: 0.0, row_positions: HashMap::new(), row_focus: HashMap::new(),
            overlay: Overlay::None,
            category_scroll: gpui::ScrollHandle::new(),
            global_tag_load: None,
            tag_save: None,
            global_tag_edit: None,
            tags_info: HashMap::new(),
            tag_colors: HashMap::new(),
            shared,
            visible: false, edge: edge::Docking::default(), panel_epoch: 0, last_outside: None, file_picker_active: false,
            pinned_mode: config.pinned,
            pasting: false,
            editing_target: None,
            editing_panel: false,
            paste_cancelled: None,
            light: config.light,
            system_light: config.system_light,
            surface,
            hotkey_label: config.hotkey_label,
            data_dir: config.data_dir,
            paste_status: None,
            status_hint: desktop_startup_hint,
            capture_status: None,
            search_incomplete: false,
            width: config.width,
            height: config.height,
            page_size: 100,
            loaded_db_rows: 0,
            has_more: false,
            loading: false,
            pending_reload: false,
            search_cancel: None,
            requested_list: None,
            displayed_list: None,
            history_prefix_clean: false,
            history_changed_during_load: false,
            history_anchor: None,
            entries_ordered: true,
            request_epoch: 0,
            counters: EventCounters::default(),
            ops_tx,
            extensions,
            smoke_mode: config.smoke,
            theme_id: config.theme_id,
            color_mode: config.color_mode,
            compact_mode: config.compact_mode,
            item_font_size: config.item_font_size,
            tag_font_size: config.tag_font_size,
            custom_background: config.custom_background,
            custom_background_opacity: config.custom_background_opacity,
            customization: config.customization,
            bg_image: None,
            bg_path: None,
            bg_decoding: false,
            settings_page: None,
            options: Default::default(),
            icons: Default::default(),
            ai_enabled: false,
            settings_open: false,
            tools_open: false,
            action_menu: None,
            overlay_token: 0, text_draft: None, save_sequence: 0,
            pinned_collapsed: false,
            extensions_from_settings: false, transfer_from_emoji: false,
            pin_drag_source: None, pin_drop_target: None,
            pin_reorder_pending: false, pin_drag_scroll: 0.0, pin_drag_epoch: 0, pin_drag_pointer: None,
            settings_writes_enabled: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            preview_window: None,
            preview_opening: false,
            preview_pending: None,
            hover_epoch: 0,
            hover_entry_id: None,
            hover_task: None,
            thumbnails: crate::thumbnails::Cache::default(),
            _activation_sub: Some(activation_sub),
            _input_sub: Some(input_sub),
        };
        this.scroll.set_scroll_handler(cx.listener(|m, ev: &gpui::ListScrollEvent, window, cx| {
            m.hover_preview_ended(cx);
            m.load_more_near(ev.visible_range.end, cx);
            m.check_thumbnail_visibility(window, cx);
        }));
        // Custom background: decode once at startup when usable.
        this.refresh_background_image(cx);
        this.request_tags_info();
        this.request_list();
        let _ = this.ops_tx.send(OpRequest::GetSettings);

        // Position at the cursor and show on startup.
        if !config.start_hidden {
            cx.defer_in(window, move |this, window, cx| {
                this.show_panel(window, cx);
            });
        }
        this
    }

    pub fn request_tags_info(&mut self) {
        let _ = self.ops_tx.send(OpRequest::TagsInfo);
    }

    // ------------------------------------------------------------------
    // Win32/UI message entry
    // ------------------------------------------------------------------

    pub fn handle_ui_msg(&mut self, msg: UiMsg, window: &mut Window, cx: &mut Context<Self>) {
        if self.desktop.quitting {
            match msg {
                UiMsg::Op(OpReply::ShutdownReady { attempt, error }) => {
                    crate::desktop::dispatch(self, crate::desktop::UiEvent::WritesDrained { attempt, error }, window, cx);
                }
                UiMsg::Desktop(event) => crate::desktop::dispatch(self, event, window, cx),
                UiMsg::Win(WinEvent::ReconcileFrame(pending)) => {
                    pending.store(false, std::sync::atomic::Ordering::Release);
                }
                UiMsg::Op(reply @ (OpReply::PasteDone { .. } | OpReply::TextEditLoaded { .. }
                    | OpReply::TextEditSaved { .. })) => self.handle_op_reply(reply, window, cx),
                UiMsg::Op(OpReply::Ext(reply)) => {
                    // Reconcile cloud generations even during exit: dropping
                    // this reply could leave the echo guard set after recovery.
                    let _ = self.extensions.apply(reply);
                }
                UiMsg::Op(reply @ (OpReply::SettingSaved { .. } | OpReply::AppearanceSaved { .. } | OpReply::Settings(_) | OpReply::PreferencesReset { .. } | OpReply::BackupDone { .. } | OpReply::Configured { .. })) => {
                    self.forward_op_reply(&reply, cx);
                }
                _ => {}
            }
            return;
        }
        match msg {
            UiMsg::Core(event) => self.handle_core_event(event, window, cx),
            UiMsg::Win(event) => self.handle_win_event(event, window, cx),
            UiMsg::Op(reply) => self.handle_op_reply(reply, window, cx),
            UiMsg::Desktop(event) => crate::desktop::dispatch(self, event, window, cx),
        }
    }

    fn handle_core_event(&mut self, event: tiez_core::Event, window: &mut Window, cx: &mut Context<Self>) {
        use tiez_core::Event as E;
        if matches!(&event, E::ClipboardUpdated(_) | E::ClipboardRemoved(_) | E::ClipboardChanged | E::SettingsChanged { .. }) {
            self.edge.disarm();
        }
        match event {
            E::ClipboardUpdated(entry) => {
                self.counters.clipboard_updated += 1;
                self.invalidate_changed_target(entry.id);
                self.upsert_entry(entry, cx);
            }
            E::ClipboardRemoved(id) => {
                self.counters.clipboard_removed += 1;
                self.invalidate_changed_target(id);
                self.remove_entry(id, cx);
            }
            E::ClipboardChanged => {
                self.counters.clipboard_changed += 1;
                if matches!(&self.overlay, Overlay::Assistant(_)) { self.overlay = Overlay::None; }
                // Broader change (dedup, pin reorder, sync): refresh view.
                self.thumbnails.clear(cx);
                self.hover_preview_ended(cx);
                self.request_list();
            }
            E::CaptureStatus(status) => {
                self.capture_status = status;
                cx.notify();
            }
            E::SettingsChanged { appearance } => {
                self.hover_preview_ended(cx);
                if appearance {
                    self.counters.settings_appearance += 1;
                    // Event carries no value: read settings, apply if changed.
                }
                // Extensions keep cloud, transfer, and emoji keys. Reading does not write.
                let _ = self.ops_tx.send(OpRequest::GetSettings);
            }
            E::QueueFinished => {
                self.counters.queue_finished = true;
                self.paste_status = Some("粘贴队列完成".into());
                self.desktop.notify("TieZ", "粘贴队列已完成。");
            }
            E::QueueItemPasted(id) => {
                self.counters.queue_item_pasted = Some(id);
            }
            E::PlaySound(kind) => crate::panel_options::tick(kind == "paste", self.options.volume),
            E::PasteNotice(message) => { self.status_hint = Some(message); cx.notify(); }
            E::SyncRequested => {
                // Remote apply publishes this too. The guard stays set until the
                // UI applies the sync reply, which is queued after those events.
                if self.extensions.cloud_enabled && self.extensions.cloud_auto
                    && !crate::extensions::cloud_apply_active()
                {
                    crate::extensions::request_cloud_soon();
                    if self.extensions.booted {
                        crate::extensions::queue_pulse(&self.ops_tx);
                    }
                }
            }
        }
        let _ = window;
    }

    fn handle_win_event(&mut self, event: WinEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            WinEvent::MouseUnavailable { epoch } => {
                if epoch != self.panel_epoch { return; }
                self.status_hint = Some("无法监听窗口外点击，请用热键或关闭按钮收起。".into());
                cx.notify();
            }
            WinEvent::MousePress { epoch, press } => {
                let (x, y) = (press.x, press.y);
                if epoch != self.panel_epoch || !self.visible || self.pinned_mode
                    || self.settings_open || self.desktop.open || self.file_picker_active
                    || self.input_is_composing(window, cx) || self.input.read(cx).is_composing()
                    || self.pin_drag_source.is_some() || cx.has_active_drag()
                    || !win32::outside::external(win32::HWND(self.shared.hwnd() as *mut _), x, y, self.editing_panel)
                    { return; }
                let tray = self.desktop.hit_tray(x, y);
                if tray == crate::desktop::TrayHit::Hit { return; }
                self.last_outside = (tray == crate::desktop::TrayHit::Unavailable
                    && press.button == win32::outside::Button::Left
                    && win32::outside::taskbar_at(x, y)).then_some(press);
                self.hide_without_restore(cx);
            }
            WinEvent::HotkeyConflict(combo) => {
                self.status_hint = Some(format!("快捷键 {combo} 不可用，请在设置中更换组合。"));
                if !self.visible && self.edge.parked() {
                    self.edge.disarm();
                    self.desktop.notify("贴边数字快贴未启用", "组合键已被占用，请展开面板并更换修饰键。");
                }
                cx.notify();
            }
            WinEvent::HotkeySearch => {
                if !self.visible { self.show_panel(window, cx); }
                if self.settings_open || self.desktop.open || self.extensions.lane.is_some()
                    || !matches!(self.overlay, Overlay::None) { return; }
                self.options.temporary_search = true;
                self.input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }
            WinEvent::HotkeyRelay { send, sequence, at } => {
                if self.desktop.quitting || crate::extensions::shutdown::requested() || self.pasting
                    || self.settings_open || self.desktop.open || self.editing_panel || self.file_picker_active
                    || self.input_is_composing(window, cx) || !matches!(self.overlay, Overlay::None)
                { return; }
                let request = OpRequest::Relay { send, sequence, at };
                self.status_hint = Some(if self.ops_tx.send(request).is_ok() {
                    "正在处理剪贴板接力…".into()
                } else { "无法启动接力，工作线程不可用。".into() });
                cx.notify();
            }
            WinEvent::HotkeyPaste { action, target, sequence } => {
                if self.settings_open || self.desktop.open || self.extensions.lane.is_some()
                    || self.file_picker_active || self.pin_drag_source.is_some() || self.editing_panel
                    || !matches!(self.overlay, Overlay::None) || self.input_is_composing(window, cx)
                { return; }
                let parked = if let win32::hotkeys::Action::Edge { ticket, row } = action {
                    let Some(item) = self.edge_item(ticket, row) else { return; };
                    Some(item)
                } else { None };
                self.submit_paste(cx, Some((target, sequence)), |destination| OpRequest::PasteShortcut {
                    action, parked, destination,
                });
            }
            WinEvent::HotkeyToggle => {
                if self.visible {
                    self.hide_panel(cx);
                } else {
                    self.show_panel(window, cx);
                }
            }
            WinEvent::HotkeyReady { label, ok } => {
                self.desktop.hotkey_available = ok;
                if !ok { self.show_panel(window, cx); }
                self.status_hint = Some(if ok {
                    format!("热键已注册: {label}")
                } else {
                    "全局热键注册失败（可能被生产版 TieZ 占用）".into()
                });
                if let Some(page) = &self.settings_page {
                    page.update(cx, |m, cx| { m.hotkey_label = label.clone(); cx.notify(); });
                }
                self.hotkey_label = label;
            }
            WinEvent::ReconcileFrame(pending) => {
                pending.store(false, std::sync::atomic::Ordering::Release);
                let size = window.viewport_size();
                let hwnd = win32::HWND(self.shared.hwnd() as *mut _);
                if (window.scale_factor() - win32::window_dpi_scale(hwnd)).abs() > f32::EPSILON
                    || win32::logical_client_size(hwnd).is_some_and(|(width, height)| {
                    (width - f32::from(size.width)).abs() > 0.99
                        || (height - f32::from(size.height)).abs() > 0.99
                }) {
                    window.bounds_changed(cx);
                }
            }
            WinEvent::UserResize { before, after } => {
                for (old, new, preferred, key) in [
                    (before.0, after.0, &mut self.width, "app.window_width"),
                    (before.1, after.1, &mut self.height, "app.window_height"),
                ] {
                    if new > 0. && (old - new).abs() > 1. {
                        *preferred = new.round();
                        let _ = self.ops_tx.send(OpRequest::SaveSetting { key: key.into(), value: preferred.to_string() });
                    }
                }
            }
            WinEvent::PanelHidden => {
                self.stop_search();
                if matches!(&self.overlay, Overlay::Assistant(_)) { self.overlay = Overlay::None; }
                self.invalidate_list_actions();
                // Core-initiated hide (paste flow): mirror the state so the
                // next hotkey toggle shows instead of hides.
                self.panel_epoch = win32::outside::watch(false, self.desktop.event_sender());
                self.release_gallery(cx);
                self.visible = false;
                self.editing_target = None;
                self.editing_panel = false;
                self.hover_preview_ended(cx);
                if !self.desktop.can_hide_panel() { self.show_panel(window, cx); }
                cx.notify();
            }
            WinEvent::ResetNav => {
                // TieZ clears navigation state after paste.
                self.selected = 0;
                self.scroll.scroll_to(ListOffset::default());
            }
        }
    }

    // ------------------------------------------------------------------
    // List state
    // ------------------------------------------------------------------

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        self.query = self.input.read(cx).value().to_string();
        self.selected = 0;
        self.scroll.scroll_to(ListOffset::default());
        self.request_list();
    }

    /// Programmatic query reset (clear button / smoke harness).
    /// `InputState::set_value` does not emit `InputEvent::Change`, so the
    /// filter refresh must be triggered explicitly here.
    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.on_query_changed(cx);
    }

    /// Collapse bursts (keystrokes, events) into one in-flight load; a
    /// request arriving mid-load is re-issued when the reply lands.
    fn finish_load(&mut self) -> bool {
        self.loading = false;
        std::mem::take(&mut self.pending_reload)
    }

    pub(crate) fn stop_search(&self) {
        if let Some(cancel) = &self.search_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(crate) fn reset_interrupted_loads(&mut self) {
        self.stop_search();
        self.search_cancel = None;
        self.request_epoch = self.request_epoch.wrapping_add(1);
        self.loading = false;
        self.pending_reload = false;
        self.history_anchor = None;
        self.requested_list = None;
        self.displayed_list = None;
        self.pin_reorder_pending = false;
        self.global_tag_load = None;
        self.tag_save = None;
    }

    /// Request the view's data source from the ops worker.
    pub fn request_list(&mut self) {
        self.search_incomplete = false;
        self.invalidate_list_actions();
        self.history_prefix_clean = false;
        let displayed = self.displayed_list.take();
        if self.loading {
            self.stop_search();
            if let Some(request) = &mut self.requested_list {
                request.selected_id = None;
            }
            self.pending_reload = true;
            return;
        }
        // A fresh summon clears the query. While hidden there is no need
        // to re-run a search for each clipboard notification.
        if !self.query.is_empty() && (!self.visible || self.desktop.quitting) { return; }
        self.loading = true;
        self.history_changed_during_load = false;
        self.history_anchor = None;
        self.request_epoch += 1;
        let epoch = self.request_epoch;
        self.requested_list = Some(ListRevision {
            query: self.query.clone(),
            category: self.category.clone(),
            tag_only: self.tag_only,
            epoch,
            selected_id: displayed.as_ref().filter(|list| self.list_matches(list))
                .and_then(|_| self.filtered.get(self.selected))
                .map(|&index| self.entries[index].id),
        });
        let req = if !self.query.is_empty() {
            let cancel = Arc::default();
            self.search_cancel = Some(Arc::clone(&cancel));
            OpRequest::Search {
                term: self.query.clone(),
                limit: 500,
                tag_only: self.tag_only,
                epoch,
                cancel,
            }
        } else if let Category::Tag(tag) = &self.category {
            OpRequest::TagItems { tag: tag.clone(), epoch }
        } else if self.category == Category::Pinned {
            // Pinned rows are few; load a generous prefix and filter locally.
            OpRequest::LoadHistory { limit: 1000, offset: 0, content_type: None, anchor: None, epoch }
        } else {
            OpRequest::LoadHistory {
                limit: self.loaded_db_rows.max(self.page_size).saturating_add(1),
                offset: 0,
                content_type: self.category.content_type(),
                anchor: None,
                epoch,
            }
        };
        if self.ops_tx.send(req).is_err() {
            self.loading = false;
            self.search_cancel = None;
            self.requested_list = None;
            self.status_hint = Some("列表加载失败，操作线程已停止。".into());
        }
    }

    fn invalidate_list_actions(&mut self) {
        self.edge.disarm();
        self.action_menu = None;
        if matches!(self.overlay, Overlay::ConfirmDelete { .. }) {
            self.overlay = Overlay::None;
            if let Some(cancelled) = &self.paste_cancelled {
                cancelled.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    pub(crate) fn list_target(&self, id: i64) -> Option<ListTarget> {
        let list = self.displayed_list.as_ref().filter(|list| self.list_matches(list))?;
        self.row_for_entry(id)?;
        Some(ListTarget { id, epoch: list.epoch })
    }

    pub(crate) fn target_is_current(&self, target: ListTarget) -> bool {
        self.list_target(target.id) == Some(target)
    }

    pub(crate) fn open_entry_menu(&mut self, id: i64, cx: &mut Context<Self>) {
        if !matches!(self.overlay, Overlay::None) { return; }
        self.action_menu = self.list_target(id);
        self.tools_open = false;
        cx.notify();
    }

    pub(crate) fn open_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.desktop.open || self.settings_open
            || self.extensions.lane.is_some() || self.pasting || self.file_picker_active
            || self.pin_drag_source.is_some() || cx.has_active_drag()
            || !matches!(self.overlay, Overlay::None) || self.input_is_composing(window, cx)
        { return; }
        self.hover_preview_ended(cx);
        self.action_menu = None;
        self.tools_open = !self.tools_open;
        cx.notify();
    }

    pub(crate) fn selected_image_target(&self) -> Option<ListTarget> {
        let entry = self.selected_entry().filter(|e| e.content_type == "image")?;
        self.list_target(entry.id)
    }

    pub(crate) fn take_menu_target(&mut self, action: ListTarget) -> bool {
        self.action_menu.take() == Some(action) && self.target_is_current(action)
    }

    fn invalidate_changed_target(&mut self, id: i64) {
        if matches!(&self.overlay, Overlay::Assistant(view) if view.id == id) {
            self.overlay = Overlay::None;
        }
        if self.action_menu.is_some_and(|target| target.id == id)
            || matches!(self.overlay, Overlay::ConfirmDelete { target, .. } if target.id == id)
        {
            self.invalidate_list_actions();
        }
    }

    fn list_matches(&self, list: &ListRevision) -> bool {
        list.query == self.query && list.category == self.category && list.tag_only == self.tag_only
    }

    pub(crate) fn selection_ready(&self) -> bool {
        self.displayed_list.as_ref().is_some_and(|list| self.list_matches(list))
    }

    fn accept_list(&mut self, epoch: u64) -> bool {
        self.displayed_list = self.requested_list.take().filter(|list| {
            list.epoch == epoch && self.list_matches(list)
        });
        self.displayed_list.is_some()
    }

    fn apply_entries(&mut self, entries: Vec<ClipboardEntry>, keep_id: Option<i64>, cx: &mut Context<Self>) {
        self.entries = entries;
        self.recompute_filtered(cx);
        self.restore_selection(keep_id);
        cx.notify();
    }

    fn append_history(&mut self, entries: Vec<ClipboardEntry>, keep: Option<i64>, cx: &mut Context<Self>) {
        use crate::card_layout::{for_entry, RowKey};
        // A session entry may be older than the appended DB page.
        if self.entries.last().zip(entries.first()).is_some_and(|(last, first)| Self::entry_less(last, first).is_gt()) {
            self.entries.extend(entries);
            self.entries.sort_by(Self::entry_less);
            self.recompute_filtered(cx);
            self.restore_selection(keep);
            cx.notify();
            return;
        }

        let from = self.filtered.len();
        for entry in entries {
            self.pinned_count += usize::from(entry.is_pinned);
            if !(self.pinned_collapsed && entry.is_pinned) {
                let height = for_entry(&entry, self.item_font_size, self.tag_font_size).height;
                self.row_positions.insert(entry.id, self.filtered.len());
                self.filtered.push(self.entries.len());
                self.list_rows.push(RowKey { id: entry.id, height });
                self.row_focus.insert(entry.id, cx.focus_handle());
                self.list_height += height;
            }
            self.entries.push(entry);
        }
        self.scroll.splice_focusable(from..from,
            self.list_rows[from..].iter().map(|row| self.row_focus.get(&row.id).cloned()));
        cx.notify();
    }

    /// Category client-filter over the server-provided rows.
    pub(crate) fn recompute_filtered(&mut self, cx: &mut Context<Self>) {
        let category = &self.category;
        let content_type = category.content_type();
        let mut pinned_count = 0;
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                pinned_count += usize::from(e.is_pinned);
                !(self.pinned_collapsed && e.is_pinned && !matches!(category, Category::Pinned))
            })
            .filter(|(_, e)| match category {
                Category::All | Category::Text | Category::RichText | Category::Image
                | Category::Url | Category::Code | Category::File | Category::Video => {
                    // Server already constrained the type for typed
                    // categories; the local check keeps event upserts honest.
                    match content_type.as_deref() {
                        Some(t) => e.content_type == t,
                        None => true,
                    }
                }
                Category::Pinned => e.is_pinned,
                Category::Tag(name) => e.tags.iter().any(|t| t == name),
            })
            .map(|(i, _)| i)
            .collect();
        self.pinned_count = pinned_count;
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }
        self.sync_list_rows(cx);
    }

    /// Changed key/height ranges lose their size cache; other known sizes
    /// survive as hints. Keep the top entry and its in-row offset stable.
    fn sync_list_rows(&mut self, cx: &mut Context<Self>) {
        use crate::card_layout::{for_entry, RowKey};
        let next: Vec<_> = self.filtered.iter().map(|&i| RowKey {
            id: self.entries[i].id,
            height: for_entry(&self.entries[i], self.item_font_size, self.tag_font_size).height,
        }).collect();
        if next == self.list_rows { return; }
        let anchor = self.scroll.logical_scroll_top();
        let old_top = self.list_rows.get(anchor.item_ix).copied();
        let prefix = self.list_rows.iter().zip(&next).take_while(|(a, b)| a == b).count();
        let suffix = self.list_rows[prefix..].iter().rev().zip(next[prefix..].iter().rev())
            .take_while(|(a, b)| a == b).count();
        for row in &next[prefix..next.len() - suffix] {
            self.row_focus.entry(row.id).or_insert_with(|| cx.focus_handle());
        }
        self.scroll.splice_focusable(prefix..self.list_rows.len() - suffix,
            next[prefix..next.len() - suffix].iter().map(|r| self.row_focus.get(&r.id).cloned()));
        // Seed unmeasured rows cheaply. No eager measurement or offscreen
        // thumbnail work; measured rows keep their previous size as a hint.
        self.list_height = next.iter().map(|row| row.height).sum();
        if !next.is_empty() && prefix == 0 && suffix == 0 {
            self.scroll.clone().with_uniform_item_height(px(self.list_height / next.len() as f32));
        }
        self.row_positions.clear();
        self.row_positions.extend(next.iter().enumerate().map(|(row, key)| (key.id, row)));
        if let Some(previous) = old_top {
            let ix = self.row_positions.get(&previous.id).copied()
                .unwrap_or(anchor.item_ix.min(next.len().saturating_sub(1)));
            let height = next.get(ix).map_or(67.0, |r| r.height);
            let offset = (f32::from(anchor.offset_in_item) * height / previous.height)
                .clamp(0.0, (height - 1.0).max(0.0));
            self.scroll.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(offset) });
        }
        self.row_focus.retain(|id, _| self.row_positions.contains_key(id));
        self.list_rows = next;
    }

    fn reveal_row(&self, row: usize) {
        // A far keyboard jump may target an unmeasured image row. Anchor it
        // directly instead of relying on an estimated cumulative height.
        if self.scroll.bounds_for_item(row).is_some() {
            self.scroll.scroll_to_reveal_item(row);
        } else {
            self.scroll.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
        }
    }

    fn load_more_near(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.selection_ready() && self.has_more && !self.loading && self.query.is_empty()
            && !matches!(self.category, Category::Pinned | Category::Tag(_))
            && row.saturating_add(5) >= self.filtered.len() {
            let offset = self.loaded_db_rows;
            self.loaded_db_rows = offset.saturating_add(self.page_size);
            let anchor = self.entries.iter().rfind(|entry| entry.id > 0).map(Self::history_key);
            self.history_anchor = anchor;
            if self.history_prefix_clean && offset > 1 && anchor.is_some() {
                self.loading = true;
                self.history_changed_during_load = false;
                self.request_epoch += 1;
                if self.ops_tx.send(OpRequest::LoadHistory {
                    limit: self.page_size.saturating_add(2), offset: offset - 1,
                    content_type: self.category.content_type(), anchor, epoch: self.request_epoch,
                }).is_err() {
                    self.loading = false;
                    self.loaded_db_rows = offset;
                    self.history_anchor = None;
                    self.has_more = false;
                    self.status_hint = Some("无法加载下一页，操作线程已停止。".into());
                }
            } else {
                self.request_list();
            }
            cx.notify();
        }
    }

    pub(crate) fn load_more_for_viewport(&mut self, cx: &mut Context<Self>) {
        let first = self.scroll.logical_scroll_top().item_ix;
        let visible_budget = (f32::from(self.scroll.viewport_bounds().size.height) / 67.0).ceil() as usize;
        self.load_more_near(first.saturating_add(visible_budget + 1), cx);
    }

    fn restore_selection(&mut self, keep_id: Option<i64>) {
        if let Some(id) = keep_id {
            if let Some(pos) = self.row_for_entry(id) {
                self.selected = pos;
                return;
            }
        }
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }

    }

    pub(crate) fn select_entry(&mut self, id: i64) -> bool {
        if !self.selection_ready() { return false; }
        let Some(row) = self.row_for_entry(id) else { return false; };
        self.selected = row; true
    }

    pub(crate) fn row_for_entry(&self, id: i64) -> Option<usize> {
        self.row_positions.get(&id).copied()
    }

    fn selected_entry(&self) -> Option<&ClipboardEntry> {
        if !self.selection_ready() { return None; }
        self.filtered.get(self.selected).map(|&i| &self.entries[i])
    }

    fn selected_entry_id(&self) -> Option<i64> {
        self.selected_entry().map(|e| e.id)
    }

    /// Replicate the repository ordering locally so event upserts land in
    /// the same position a reload would produce:
    /// pinned DESC, pinned_order DESC, timestamp DESC, id DESC.
    fn entry_less(a: &ClipboardEntry, b: &ClipboardEntry) -> std::cmp::Ordering {
        b.is_pinned
            .cmp(&a.is_pinned)
            .then_with(|| b.pinned_order.cmp(&a.pinned_order))
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| b.id.cmp(&a.id))
    }

    fn history_key(entry: &ClipboardEntry) -> (i32, i64, i64, i64) {
        (i32::from(entry.is_pinned), entry.pinned_order, entry.timestamp, entry.id)
    }

    fn upsert_entry(&mut self, entry: ClipboardEntry, cx: &mut Context<Self>) {
        let image_path = (entry.content_type == "image").then_some(entry.content.as_str());
        self.thumbnails.invalidate(entry.id, image_path, cx);
        if self.hover_entry_id == Some(entry.id) {
            self.hover_preview_ended(cx);
        }
        if entry.id > 0 {
            self.history_prefix_clean = false;
        }
        self.history_changed_during_load = true;
        let selected_id = self.selected_entry_id();
        // Server-owned result sets (search / tag filter) refresh wholesale.
        if !self.query.is_empty() {
            self.request_list();
            return;
        }
        // Search/tag lanes may contain only matches. Ignore live entries
        // outside the ordinary type lane before touching list geometry.
        let existing = self.entries.iter().position(|row| row.id == entry.id);
        let matches_category = match &self.category {
            Category::Pinned => entry.is_pinned,
            Category::Tag(tag) => entry.tags.contains(tag),
            category => category.content_type().is_none_or(|kind| entry.content_type == kind),
        };
        if let Some(pos) = existing {
            self.entries.remove(pos);
        } else if !matches_category {
            return;
        }
        if matches_category {
            if !self.entries_ordered {
                self.entries.sort_by(Self::entry_less);
                self.entries_ordered = true;
            }
            let pos = self.entries.partition_point(|existing| Self::entry_less(existing, &entry).is_lt());
            self.entries.insert(pos, entry);
        }
        self.recompute_filtered(cx);
        self.restore_selection(selected_id);
        if self.visible { cx.notify(); }
    }

    fn remove_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        self.stop_search();
        self.thumbnails.invalidate(id, None, cx);
        if self.hover_entry_id == Some(id) {
            self.hover_preview_ended(cx);
        }
        if id > 0 {
            self.history_prefix_clean = false;
        }
        self.history_changed_during_load = true;
        let selected_id = self.selected_entry_id();
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.remove(pos);
            self.recompute_filtered(cx);
            self.restore_selection(selected_id);
            if self.visible { cx.notify(); }
        }
        // Note: pinned mode auto-hide session entries may not be loaded;
        // a missing id is a no-op (Tauri behaves the same).
    }

    // ------------------------------------------------------------------
    // Op replies
    // ------------------------------------------------------------------

    pub fn handle_op_reply(&mut self, reply: OpReply, window: &mut Window, cx: &mut Context<Self>) {
        // Aux windows filter the replies they care about (settings
        // snapshots, saves, content fetches) from the same single bridge.
        self.forward_op_reply(&reply, cx);
        match reply {
            OpReply::TagEditLoaded { token, expected } => {
                let Overlay::TagEditorLoading { target, token: waiting } = self.overlay else { return; };
                if token != waiting { return; }
                self.overlay = Overlay::None;
                if !self.target_is_current(target) { cx.notify(); return; }
                match expected {
                    Ok(expected) => {
                        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("新标签名，回车应用")));
                        self.overlay = Overlay::TagEditor {
                            entry_id: target.id, tags: expected.tags().to_vec(), expected, input: input.clone(),
                        };
                        self.activate_for_input(cx);
                        input.focus_handle(cx).focus(window, cx);
                    }
                    Err(error) => self.status_hint = Some(format!("无法打开标签编辑器，{error}")),
                }
                cx.notify();
            }
            OpReply::GlobalTagEditLoaded { token, deleting: confirm_delete, expected } => {
                if self.global_tag_load != Some(token) { return; }
                self.global_tag_load = None;
                if token != self.overlay_token { return; }
                let Overlay::TagManager { input, editing, deleting } = &mut self.overlay else { return; };
                match expected {
                    Ok(expected) => {
                        if confirm_delete {
                            *deleting = Some(expected.name.clone());
                        } else {
                            *editing = Some(expected.name.clone());
                            input.update(cx, |state, cx| state.set_value(expected.name.clone(), window, cx));
                        }
                        self.global_tag_edit = Some(expected);
                    }
                    Err(error) => self.status_hint = Some(format!("读取全局标签失败，{error}")),
                }
                cx.notify();
            }
            OpReply::TagManaged { token, session_conflict, error } => {
                let matched = self.tag_save == Some(token);
                if matched { self.tag_save = None; }
                if matched && token == self.overlay_token {
                    if let Overlay::TagManager { input, editing, deleting } = &mut self.overlay {
                        self.global_tag_edit = None;
                        *editing = None;
                        *deleting = None;
                        if error.is_none() { input.update(cx, |s, cx| s.set_value("", window, cx)); }
                        self.status_hint = error.as_ref().map(|e| format!("标签操作失败，{e}"));
                        if session_conflict { self.status_hint = Some("数据库标签已更新，变更后的会话记录已保留".into()); }
                    }
                }
                if error.is_none() {
                    self.request_tags_info();
                    self.request_list();
                }
                cx.notify();
            }
            OpReply::PreferencesReset { error } => {
                self.status_hint = error.map(|e| format!("恢复设置未全部完成: {e}"));
                let _ = self.ops_tx.send(OpRequest::GetSettings);
                cx.notify();
            }
            OpReply::BackupDone { .. } | OpReply::Configured { .. } => { cx.notify(); }
            OpReply::History { mut entries, mut limit, mut offset, mut db_rows, epoch, error } => {
                // Drop replies that predate a newer request: they would wipe
                // event-driven upserts with an outdated page.
                if epoch != self.request_epoch {
                    return;
                }
                let reload = self.finish_load();
                if reload || !self.query.is_empty()
                    || self.history_changed_during_load
                {
                    self.request_list();
                    return;
                }
                if let Some(e) = error {
                    self.status_hint = Some(format!("加载失败: {e}"));
                    cx.notify();
                    return;
                }
                if offset == 0 && !self.accept_list(epoch) { return; }
                if offset > 0 {
                    if entries.first().map(Self::history_key) != self.history_anchor {
                        self.request_list();
                        return;
                    }
                    entries.remove(0);
                    db_rows -= 1;
                    limit -= 1;
                    offset += 1;
                }
                let pageable = !matches!(self.category, Category::Pinned | Category::Tag(_));
                self.has_more = pageable && db_rows as i32 >= limit;
                if self.has_more {
                    if let Some(last) = entries.iter().rposition(|entry| entry.id > 0) {
                        entries.remove(last);
                    }
                }
                let accepted = db_rows as i32 - i32::from(self.has_more);
                self.loaded_db_rows = offset.saturating_add(accepted);
                self.history_prefix_clean = pageable;
                let keep = if offset == 0 {
                    self.displayed_list.as_ref().and_then(|list| list.selected_id)
                } else {
                    self.selected_entry_id()
                };
                self.entries_ordered = true;
                if offset == 0 {
                    self.apply_entries(entries, keep, cx);
                } else {
                    self.append_history(entries, keep, cx);
                }
            }
            OpReply::SearchDone { entries, term, tag_only, epoch, error, incomplete } => {
                if epoch != self.request_epoch {
                    return; // stale
                }
                let cancelled = self.search_cancel.take().is_none_or(|c| c.load(std::sync::atomic::Ordering::Acquire));
                let reload = self.finish_load();
                if reload || self.history_changed_during_load { self.request_list(); return; }
                if cancelled { self.requested_list = None; return; }
                if let Some(e) = error {
                    self.status_hint = Some(format!("搜索失败: {e}"));
                    cx.notify();
                    return;
                }
                if term != self.query || tag_only != self.tag_only || !self.accept_list(epoch) {
                    return; // stale (category changed mid-flight)
                }
                let keep = self.displayed_list.as_ref().and_then(|list| list.selected_id);
                self.search_incomplete = incomplete;
                self.entries_ordered = false;
                self.apply_entries(entries, keep, cx);
            }
            OpReply::TagItemsDone { tag, entries, epoch, error } => {
                if epoch != self.request_epoch {
                    return; // stale
                }
                let reload = self.finish_load();
                if reload || self.history_changed_during_load { self.request_list(); return; }
                if let Some(e) = error {
                    self.status_hint = Some(format!("标签筛选失败: {e}"));
                    cx.notify();
                    return;
                }
                if !matches!(&self.category, Category::Tag(t) if *t == tag) || !self.query.is_empty()
                    || !self.accept_list(epoch)
                {
                    return; // stale
                }
                let keep = self.displayed_list.as_ref().and_then(|list| list.selected_id);
                self.entries_ordered = false;
                self.apply_entries(entries, keep, cx);
            }
            OpReply::ContentDone { .. } => {}
            OpReply::Relay(text) => {
                if !self.visible { self.desktop.notify("TieZ 剪贴板接力", &text); }
                self.extensions.relay_status = text.clone();
                self.status_hint = Some(text);
                cx.notify();
            }
            OpReply::Mqtt { generation, notify, .. } => {
                if notify && crate::mqtt::current(generation) && !self.desktop.quitting {
                    self.desktop.notify("TieZ 验证码", "已收到验证码，五分钟内可在面板点击粘贴。");
                }
            }
            OpReply::Assistant(response) => {
                let Overlay::Assistant(view) = &mut self.overlay else { return; };
                if response.token == view.token && view.stage.is_none() {
                    view.stage = Some(response.result);
                    cx.notify();
                }
            }
            OpReply::Copied { epoch, result } => {
                if self.visible && self.panel_epoch == epoch {
                    self.status_hint = Some(match result {
                        Ok(()) => "已复制到剪贴板".into(),
                        Err(e) => format!("复制失败：{e}"),
                    });
                    cx.notify();
                }
            }
            OpReply::TextEditLoaded { token, result } => {
                let Overlay::TextLoading { target, token: waiting } = self.overlay else { return; };
                if token != waiting { return; }
                self.overlay = Overlay::None;
                match result {
                    Ok(snapshot) if snapshot.entry.id == target.id && self.text_draft.is_none() => {
                        let input = cx.new(|cx| gpui_component::input::TextareaState::new(window, cx)
                            .default_value(snapshot.entry.content.clone()));
                        self.text_draft = Some(TextDraft {
                            expected: Arc::new(snapshot), input, request: None, error: None,
                        });
                        // Do not activate while exiting or if the list changed.
                        if self.target_is_current(target) { self.resume_text_edit(window, cx); }
                    }
                    Ok(_) => self.status_hint = Some("正文已变化，请重新选择。".into()),
                    Err(e) => self.status_hint = Some(format!("无法编辑正文：{e}")),
                }
                cx.notify();
            }
            OpReply::TextEditSaved { token, result } => {
                let Some(draft) = self.text_draft.as_mut().filter(|d| d.request == Some(token)) else { return; };
                draft.request = None;
                match result {
                    Ok(()) => {
                        self.text_draft = None;
                        if matches!(self.overlay, Overlay::TextEditor) { self.overlay = Overlay::None; }
                        if !self.desktop.quitting { self.request_list(); }
                    }
                    Err(error) => {
                        draft.error = Some(format!("保存失败，草稿仍在本次会话中。{error}"));
                    }
                }
                cx.notify();
            }
            OpReply::Opened { epoch, active, choosing, result } => {
                if choosing { self.file_picker_active = false; }
                if epoch != self.panel_epoch || !self.visible { return; }
                match result {
                    Err(error) => self.status_hint = Some(format!("打开失败：{error}")),
                    Ok(()) => {
                        self.status_hint = None;
                        // The original open action never explicitly hid a passive
                        // window. An activated editor may lose focus on launch.
                        if active {
                            cx.spawn(async move |this, cx| {
                                smol::Timer::after(std::time::Duration::from_millis(200)).await;
                                let _ = this.update(cx, |m, cx| {
                                    if m.panel_epoch == epoch && m.visible && !m.pinned_mode && !m.pasting
                                        && !m.settings_open && !m.desktop.open && !m.desktop.quitting && !m.file_picker_active
                                        && m.extensions.lane.is_none() && m.list_shortcuts_enabled()
                                        && !m.input.read(cx).is_composing()
                                        && win32::outside::foreground_changed(win32::HWND(m.shared.hwnd() as *mut _), m.editing_panel) {
                                        m.hide_without_restore(cx);
                                    }
                                });
                            }).detach();
                        }
                    }
                }
                cx.notify();
            }
            OpReply::PinDone { old_id, new_id, pinned: _, session_conflict, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("置顶失败: {e}"));
                    cx.notify();
                    return;
                }
                if session_conflict {
                    self.status_hint = Some(format!("会话条目已更改。已保存置顶条目 #{new_id}，会话条目已保留。"));
                    cx.notify();
                }
                // Session rows persist to a new positive ID: track it.
                if new_id != old_id && !session_conflict {
                    if let Some(row) = self.row_positions.remove(&old_id) { self.row_positions.insert(new_id, row); }
                    for row in &mut self.list_rows { if row.id == old_id { row.id = new_id; } }
                    if let Some(focus) = self.row_focus.remove(&old_id) { self.row_focus.insert(new_id, focus); }
                    if let Some(e) = self.entries.iter_mut().find(|e| e.id == old_id) {
                        e.id = new_id;
                    }
                    if let Overlay::TagEditor { entry_id, .. } = &mut self.overlay {
                        if *entry_id == old_id {
                            *entry_id = new_id;
                        }
                    }

                }
                self.request_list();
            }
            OpReply::TagsDone { token, old_id, new_id, tags: _, session_conflict, error } => {
                let matched = self.tag_save == Some(token);
                if matched { self.tag_save = None; }
                let active = matched && token == self.overlay_token && matches!(self.overlay, Overlay::TagEditor { .. });
                if let Some(e) = error {
                    if active {
                        self.status_hint = Some(format!("保存标签失败，{e}"));
                        self.overlay = Overlay::None;
                        self.request_list();
                        cx.notify();
                    }
                    return;
                }
                self.thumbnails.invalidate(old_id, None, cx);
                if new_id != old_id && !session_conflict {
                    if let Some(row) = self.row_positions.remove(&old_id) { self.row_positions.insert(new_id, row); }
                    for row in &mut self.list_rows { if row.id == old_id { row.id = new_id; } }
                    if let Some(focus) = self.row_focus.remove(&old_id) { self.row_focus.insert(new_id, focus); }
                    if let Some(e) = self.entries.iter_mut().find(|e| e.id == old_id) {
                        e.id = new_id;
                    }
                }
                if active {
                    self.overlay = Overlay::None;
                    self.status_hint = Some(if session_conflict {
                        format!("会话条目已更改。已保存标签到条目 #{new_id}，会话条目已保留。")
                    } else { "标签已保存".into() });
                }
                self.request_tags_info();
                self.request_list();
                cx.notify();
            }
            OpReply::ReorderDone { error } => {
                self.pin_reorder_pending = false;
                if let Some(e) = error {
                    self.status_hint = Some(format!("排序失败: {e}"));
                }
                // Reconcile from storage on both success and failure.
                self.request_list();
                cx.notify();
            }
            OpReply::DeleteLoaded { token, entry } => {
                let Overlay::ConfirmDelete { target, token: waiting, .. } = self.overlay else { return; };
                if token != waiting || !self.target_is_current(target) { return; }
                match entry {
                    Ok(snapshot) if snapshot.entry.id == target.id => {
                        self.overlay = Overlay::ConfirmDelete { target, token, snapshot: Some(Arc::new(snapshot)) };
                    }
                    _ => {
                        self.overlay = Overlay::None;
                        self.status_hint = Some("无法读取待删除条目，请刷新后重试。".into());
                    }
                }
                cx.notify();
            }
            OpReply::Deleted { id, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("删除失败: {e}"));
                } else {
                    self.remove_entry(id, cx);
                    self.status_hint = Some("已删除".into());
                }
                cx.notify();
            }
            OpReply::Cleared { error } => {
                self.overlay = Overlay::None;
                if let Some(e) = error {
                    self.status_hint = Some(format!("清空失败: {e}"));
                } else {
                    self.status_hint = Some("历史已清空（置顶/带标签条目保留）".into());
                }
                self.request_list();
                cx.notify();
            }
            OpReply::TagsInfoDone { counts, colors, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("读取标签失败: {e}"));
                } else {
                    self.tags_info = counts;
                    self.tag_colors = colors;
                }
                cx.notify();
            }
            OpReply::AppearanceSaved { error } => {
                // Panel hint only; values arrive via SettingsChanged snapshot.
                if let Some(e) = error {
                    self.status_hint = Some(format!("外观保存失败: {e}"));
                    cx.notify();
                }
                let _ = self.ops_tx.send(OpRequest::GetSettings);
            }
            OpReply::SettingSaved { key, value, error } => {
                self.desktop.setting_saved(&key, &value, &error);
                if let Some(e) = error {
                    self.status_hint = Some(format!("保存设置失败: {e}"));
                } else if key == "app.color_mode" {
                    // Optimistic apply; the SettingsChanged event re-syncs
                    // via the full snapshot.
                    self.color_mode = value.clone();
                    self.light = theme::prefers_light(&value, self.system_light);
                    self.apply_theme(window, cx);
                }
                // Also reconcile failed optimistic edits: failures emit no
                // SettingsChanged event from the repository.
                let _ = self.ops_tx.send(OpRequest::GetSettings);
                cx.notify();
            }
            OpReply::Settings(map) => {
                let transfer_was_enabled = self.extensions.transfer_enabled;
                self.apply_settings_snapshot(&map, window, cx);
                self.extensions.ingest(&map);
                if !self.extensions.emoji_enabled {
                    self.transfer_from_emoji = false;
                    if self.extensions.lane == Some(crate::extensions::Lane::Emoji) {
                        self.release_gallery(cx);
                        self.extensions.close();
                    }
                } else if self.extensions.lane == Some(crate::extensions::Lane::Emoji) {
                    // Only the ops worker resolves managed aliases. A closed
                    // gallery refreshes on entry, and EmojiRefresh never
                    // requests another settings snapshot.
                    self.post_ext(crate::extensions::Request::EmojiRefresh);
                }
                if transfer_was_enabled && !self.extensions.transfer_enabled && self.extensions.booted {
                    crate::extensions::queue_pulse(&self.ops_tx);
                }
                if !self.extensions.booted && !self.smoke_mode {
                    self.extensions.booted = true;
                    let _ = self.ops_tx.send(OpRequest::Ext(crate::extensions::Request::Boot));
                }
                cx.notify();
            }
            OpReply::Ext(reply) => {
                if reply.favorites.as_ref().is_some_and(|paths| paths != &self.extensions.favorites) {
                    self.release_gallery(cx);
                }
                let refresh = reply.refresh_settings;
                let (hint, reload) = self.extensions.apply(reply);
                if let Some(hint) = hint {
                    // A delayed tab-save/boot reply must not erase a paste error.
                    let paste_error = self.paste_status.is_some() && self.status_hint == self.paste_status;
                    let keep_error = self.status_hint.as_ref().is_some_and(|s| s.contains("失败"))
                        && hint != "已更新表情收藏";
                    if (!paste_error && !keep_error) || hint.contains("失败") {
                        self.status_hint = Some(hint);
                    }
                }
                if reload {
                    self.request_list();
                }
                if refresh { let _ = self.ops_tx.send(OpRequest::GetSettings); }
                if self.visible { cx.notify(); }
            }
            OpReply::ShutdownReady { .. } => {},
            OpReply::ShutdownCancelled { attempt } => {
                crate::desktop::dispatch(self, crate::desktop::UiEvent::CoreResumed { attempt }, window, cx);
            }
            OpReply::Injected { kind, error } => {
                self.status_hint = Some(match error {
                    None => format!("已注入 {kind} 条目"),
                    Some(e) => format!("注入失败: {e}"),
                });
                cx.notify();
            }
            OpReply::PasteDone { result } => {
                self.pasting = false;
                let dismissed = self.paste_cancelled.take()
                    .is_some_and(|cancelled| cancelled.load(std::sync::atomic::Ordering::Acquire));
                match result {
                    Ok(message) => {
                        if !dismissed && !self.pinned_mode && self.visible {
                            self.hide_panel(cx);
                            self.selected = 0;
                            self.scroll.scroll_to(ListOffset::default());
                        }
                        self.paste_status = Some(message);
                    }
                    Err(e) => {
                        if matches!(self.overlay, Overlay::Assistant(_)) { self.overlay = Overlay::None; }
                        self.status_hint = Some(format!("粘贴失败: {e}")); self.paste_status = self.status_hint.clone();
                    }
                }
                cx.notify();
            }
        }
    }

    /// Apply an appearance snapshot (from `OpReply::Settings`, which follows
    /// `Event::SettingsChanged`): theme id, color mode, compact preview gate
    /// and list font sizes. The gpui-component theme is global, so this also
    /// refreshes any open aux windows.
    fn apply_settings_snapshot(
        &mut self,
        map: &HashMap<String, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language_changed = crate::i18n::apply(map);
        // The native tray reads the active locale when it receives Preferences.
        self.desktop.apply_settings(map, language_changed);
        if language_changed {
            self.input.update(cx, |input, cx| input.set_placeholder(tr("搜索剪贴板…"), window, cx));
            if let Some(page) = &self.settings_page {
                page.update(cx, |page, cx| page.refresh_language(window, cx));
            }
            cx.notify();
        }
        self.options.apply(map);
        self.configure_docking(map, window, cx);
        self.icons.enable(map.get("app.show_source_app_icon").is_none_or(|v| v != "false"), cx);
        let collapsed = map.get("app.pinned_collapsed").is_some_and(|v| v == "true");
        if self.pinned_collapsed != collapsed {
            self.pinned_collapsed = collapsed;
            self.recompute_filtered(cx);
        }
        self.ai_enabled = map.get("ai_enabled").is_some_and(|v| v == "true");
        if !self.ai_enabled && matches!(&self.overlay, Overlay::Assistant(_)) { self.overlay = Overlay::None; }
        let old_theme = (self.theme_id.clone(), self.light, self.customization.clone());
        let old_fonts = (self.item_font_size, self.tag_font_size);
        let old_opacity = self.custom_background_opacity;
        if let Some(t) = map.get("app.theme") {
            // Keep the raw id: store-* themes stay selected (persistence
            // parity) and only render with the fallback palette.
            self.theme_id = t.clone();
        }
        if let Some(mode) = map.get("app.color_mode") {
            if matches!(mode.as_str(), "system" | "light" | "dark") && *mode != self.color_mode {
                self.color_mode = mode.clone();
            }
        }
        self.system_light = map.get(win32::material::SYSTEM_LIGHT).is_some_and(|v| v == "true");
        self.light = theme::prefers_light(&self.color_mode, self.system_light);
        self.surface.configure(map);
        if let Some(v) = map.get("app.compact_mode") {
            let compact = v == "true";
            if compact != self.compact_mode {
                self.compact_mode = compact;
                if !compact {
                    self.hover_preview_ended(cx);
                }
            }
        }
        if let Some(v) = map.get("app.clipboard_item_font_size").and_then(|v| v.parse::<i32>().ok()) {
            self.item_font_size = v.clamp(11, 18);
        }
        if let Some(v) = map.get("app.clipboard_tag_font_size").and_then(|v| v.parse::<i32>().ok()) {
            self.tag_font_size = v.clamp(8, 14);
        }
        if let Some(v) = map.get("app.custom_background") {
            self.custom_background = v.clone();
        }
        if let Some(v) = map
            .get("app.custom_background_opacity")
            .and_then(|v| v.parse::<i32>().ok())
        {
            self.custom_background_opacity = v.clamp(0, 100);
        }
        if let Some(raw) = map.get("app.theme_customization") {
            self.customization = theme::Customization::parse(raw);
        }
        if old_fonts != (self.item_font_size, self.tag_font_size) {
            self.sync_list_rows(cx);
        }
        self.refresh_background_image(cx);
        if old_theme.0 != self.theme_id || old_theme.1 != self.light || old_theme.2 != self.customization {
            self.apply_theme(window, cx);
        } else {
            self.apply_surface(window, cx);
        }
        if old_opacity != self.custom_background_opacity {
            self.refresh_preview_background(cx);
        }
    }

    fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        theme::apply(&self.theme_id, self.light, &self.customization, Some(window), cx);
        self.apply_surface(window, cx);
    }

    fn apply_surface(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.surface.apply(window, &self.theme_id, self.light);
        if let Some(page) = &self.settings_page {
            page.update(cx, |m, cx| {
                if m.material_status != self.surface.status {
                    m.material_status = self.surface.status;
                    cx.notify();
                }
            });
        }
    }

    /// Decode the custom background image when the current theme supports
    /// one and the path exists; otherwise drop it (safe fallback, same
    /// visible result as the old frontend's failed CSS background load).
    fn refresh_background_image(&mut self, cx: &mut Context<Self>) {
        let usable = theme::supports_custom_background(&self.theme_id)
            && !self.custom_background.is_empty();
        if !usable {
            if let Some(image) = self.bg_image.take() {
                cx.drop_image(image, None);
                self.refresh_preview_background(cx);
                cx.notify();
            }
            self.bg_path = None;
            return;
        }
        // Up to date or already decoding: nothing to do.
        if self.bg_path.as_deref() == Some(self.custom_background.as_str()) || self.bg_decoding {
            return;
        }
        self.bg_decoding = true;
        let path = self.custom_background.clone();
        cx.spawn(async move |this, cx| {
            let decode_path = path.clone();
            let decoded = cx.background_executor()
                .spawn(async move { crate::thumbnails::decode(&decode_path, None) }).await;
            let _ = this.update(cx, |this, cx| {
                this.bg_decoding = false;
                // Keep the newest request's result only.
                if this.custom_background == path && theme::supports_custom_background(&this.theme_id) {
                    this.bg_path = Some(path.clone());
                    if let Some(image) = this.bg_image.take() { cx.drop_image(image, None); }
                    this.bg_image = decoded;
                    this.refresh_preview_background(cx);
                    cx.notify();
                } else {
                    this.refresh_background_image(cx);
                }
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    fn input_is_composing(&self, window: &Window, cx: &Context<Self>) -> bool {
        if self.settings_open {
            return self.settings_page.as_ref()
                .is_some_and(|page| page.read(cx).input_is_composing(window, cx));
        }
        if matches!(self.overlay, Overlay::TextEditor) {
            return self.text_draft.as_ref().is_some_and(|draft| draft.input.read(cx).is_composing());
        }
        let input = match &self.overlay {
            Overlay::TagEditor { input, .. } | Overlay::TagManager { input, .. } => input,
            _ if self.extensions.lane.is_some() => {
                let Some((_, input)) = &self.extensions.editing else { return false; };
                input
            }
            _ => &self.input,
        }.read(cx);
        input.focus_handle(cx).is_focused(window) && input.is_composing()
    }

    pub fn on_select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        if !self.options.arrows || self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.move_selection(1, cx);
    }

    pub fn on_select_prev(&mut self, _: &SelectPrev, window: &mut Window, cx: &mut Context<Self>) {
        if !self.options.arrows || self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.move_selection(-1, cx);
    }

    pub fn on_page_prev(&mut self, _: &PagePrev, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.move_selection(-8, cx);
    }

    pub fn on_page_next(&mut self, _: &PageNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        self.move_selection(8, cx);
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        if !self.selection_ready() || self.filtered.is_empty() {
            return;
        }
        let len = self.filtered.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1) as usize;
        self.selected = next;
        self.reveal_row(next);
        self.load_more_near(next, cx);
        cx.notify();
    }

    /// Enter: overlay-aware primary action.
    pub fn on_paste_selected(&mut self, _: &PasteSelected, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.extensions.lane.is_some() {
            self.commit_extension_draft(window, cx);
            return;
        }
        match &self.overlay {
            Overlay::ConfirmDelete { target, token, .. } => self.confirm_delete(*target, *token, cx),
            Overlay::TagManager { input, editing, deleting } => {
                if self.tag_loading() || self.tag_saving() { return; }
                let token = self.overlay_token;
                let request = if let Some(name) = deleting {
                    let Some(expected) = self.global_tag_edit.clone().filter(|edit| edit.name == *name) else { return; };
                    OpRequest::DeleteTag { token, expected }
                } else {
                    let expected = self.global_tag_edit.clone().filter(|edit| editing.as_ref() == Some(&edit.name));
                    if editing.is_some() && expected.is_none() { return; }
                    OpRequest::ManageTag { token, expected, name: input.read(cx).value().to_string() }
                };
                self.tag_save = self.ops_tx.send(request).is_ok().then_some(token);
                if self.tag_save.is_none() { self.status_hint = Some("标签操作失败，操作线程已停止。".into()); }
                cx.notify();
            }
            Overlay::TagEditor { entry_id, expected, tags, input } => {
                let mut tags = tags.clone();
                let new_tag = input.read(cx).value().trim().to_string();
                if !new_tag.is_empty() && !tags.contains(&new_tag) {
                    tags.push(new_tag);
                }
                let entry_id = *entry_id;
                if self.tag_saving() { return; }
                let token = self.overlay_token;
                let request = OpRequest::SetTags { token, id: entry_id, expected: expected.clone(), tags };
                self.tag_save = self.ops_tx.send(request).is_ok().then_some(token);
                self.status_hint = Some(if self.tag_save.is_some() { "正在保存标签…" } else { "保存标签失败，操作线程已停止。" }.into());
                cx.notify();
            }
            Overlay::ConfirmClear => {
                let _ = self.ops_tx.send(OpRequest::ClearHistory);
                self.overlay = Overlay::None;
                self.status_hint = Some("正在清空历史…".into());
                cx.notify();
            }
            Overlay::TextEditor => cx.propagate(),
            Overlay::TextLoading { .. } | Overlay::TagEditorLoading { .. } | Overlay::Assistant(_) => {}
            Overlay::None => self.paste_selected(true, window, cx),
        }
    }

    /// Shift+Enter: plain-text paste of the selected entry (rich=false).
    pub fn on_paste_selected_plain(&mut self, _: &PasteSelectedPlain, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.extensions.lane.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::None) {
            self.paste_selected(false, window, cx);
        }
    }

    pub(crate) fn quick_paste(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held || !self.options.matches(event.keystroke.modifiers)
            || !self.list_shortcuts_enabled() || !self.visible || !self.selection_ready()
            || self.input_is_composing(window, cx) || self.pin_drag_source.is_some()
            || self.input.read(cx).value().as_ref() != self.query.as_str()
        { return; }
        let Some(row) = event.keystroke.key.parse::<usize>().ok().filter(|v| (1..=9).contains(v)) else { return; };
        let Some(&index) = self.filtered.get(row - 1) else { return; };
        let Some(target) = self.list_target(self.entries[index].id) else { return; };
        cx.stop_propagation();
        window.prevent_default();
        self.paste_target_entry(target, true, cx);
    }

    pub fn paste_selected(&mut self, rich: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.desktop.open || self.extensions.lane.is_some()
            || self.pin_drag_source.is_some() { return; }
        if self.input.read(cx).value().as_ref() != self.query.as_str() { return; }
        match &self.overlay {
            Overlay::None if self.action_menu.is_none() && !self.tools_open => {
                if let Some(target) = self.selected_entry_id().and_then(|id| self.list_target(id)) {
                    self.paste_target_entry(target, rich, cx);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn paste_target_entry(&mut self, action: ListTarget, rich: bool, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.desktop.open || self.extensions.lane.is_some()
            || self.pin_drag_source.is_some() || self.input.read(cx).value().as_ref() != self.query.as_str()
            || !self.target_is_current(action) { return; }
        let entry_id = action.id;
        let code_hint = self.row_for_entry(entry_id).and_then(|row| self.filtered.get(row))
            .and_then(|&i| self.entries.get(i)).is_some_and(ClipboardEntry::is_code_placeholder);
        self.submit_paste(cx, None, |destination| OpRequest::PasteEntry { entry_id, rich, code_hint, destination });
    }

    pub(crate) fn paste_emoji(
        &mut self, cx: &mut Context<Self>,
        request: impl FnOnce(tiez_core::services::clipboard_ops::PanelPaste) -> crate::extensions::EmojiRequest,
    ) {
        if self.extensions.lane != Some(crate::extensions::Lane::Emoji)
            || crate::extensions::shutdown::requested() { return; }
        self.submit_paste(cx, None, |destination| OpRequest::PasteEmoji(request(destination)));
    }

    pub(crate) fn submit_paste(
        &mut self, cx: &mut Context<Self>,
        hotkey: Option<(PasteTarget, u32)>,
        request: impl FnOnce(tiez_core::services::clipboard_ops::PanelPaste) -> OpRequest,
    ) {
        if (!self.visible && hotkey.is_none()) || self.desktop.quitting || self.desktop.open
            || self.file_picker_active || self.pasting || crate::extensions::shutdown::requested() { return; }
        if self.status_hint == self.paste_status {
            self.status_hint = None;
        }
        let panel = self.shared.hwnd();
        let sequence = hotkey.map(|(_, seq)| seq).unwrap_or_else(
            tiez_core::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number,
        );
        self.pasting = true;
        let target = if panel == 0 {
            Err("无法确认面板窗口，已取消粘贴。")
        } else if let Some((target, _)) = hotkey {
            target.is_foreground().then_some(target).ok_or("热键粘贴目标已切换。")
        } else if self.editing_panel {
            // Never turn a failed editing handoff into a new passive selection.
            match self.editing_target {
                Some(target) if win32::panel_is_foreground(win32::HWND(panel as *mut _))
                    && target.restore_from_owned_window(panel) => Ok(target),
                Some(_) => Err("无法把焦点交回原窗口。请点回目标窗口，再点击条目。"),
                None => Err("无法确认编辑前的目标窗口。请点回目标窗口，再点击条目。"),
            }
        } else {
            PasteTarget::capture().ok_or("无法找到可粘贴的前台应用。请点回目标窗口，再点击条目。")
        };
        let target = match target {
            Ok(target) => target,
            Err(message) => {
                self.pasting = false;
                self.status_hint = Some(message.into());
                self.paste_status = self.status_hint.clone();
                cx.notify();
                return;
            }
        };
        self.editing_panel = false;
        self.editing_target = None;
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let destination = tiez_core::services::clipboard_ops::PanelPaste::new(
            target, panel, sequence, cancelled.clone(),
        );
        let submitted = destination.validate_target().and_then(|()| {
            self.ops_tx.send(request(destination)).map_err(|_| "无法粘贴，操作线程已停止。".to_string())
        });
        if let Err(message) = submitted {
            self.pasting = false;
            self.status_hint = Some(message);
            self.paste_status = self.status_hint.clone();
            cx.notify();
            return;
        }
        self.paste_cancelled = Some(cancelled);
        self.paste_status = Some("正在粘贴…".into());
        cx.notify();
    }

    /// Esc: close overlay → clear query → hide.
    pub fn on_dismiss(&mut self, _: &DismissPanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.input_is_composing(window, cx) {
            cx.propagate();
            return;
        }
        if self.desktop.quitting { return; }
        if self.pin_drag_source.take().is_some() {
            cx.stop_active_drag(window); self.pin_drop_target = None; self.pin_drag_scroll = 0.0;
            cx.notify(); return;
        }
        if self.desktop.open {
            self.desktop.dismiss_confirmation();
            self.desktop.open = false;
            cx.notify();
            return;
        }
        if self.tools_open || self.action_menu.is_some() {
            self.tools_open = false; self.action_menu = None; cx.notify(); return;
        }
        if self.settings_open { self.settings_back(window, cx); return; }
        if self.extensions.lane == Some(crate::extensions::Lane::Transfer) {
            if self.extensions.editing.take().is_some() { cx.notify(); return; }
            if !self.transfer_from_emoji && self.extensions.chat_page.take().is_some() {
                cx.notify();
                return;
            }
        }
        if self.transfer_from_emoji && self.extensions.lane == Some(crate::extensions::Lane::Transfer) {
            self.extensions.close();
            self.toggle_lane(crate::extensions::Lane::Emoji, cx);
            return;
        }
        if self.extensions.lane.is_some() {
            self.release_gallery(cx);
            self.extensions.close();
            self.settings_open = self.extensions_from_settings;
            self.extensions_from_settings = false;
            cx.notify();
            return;
        }
        match &self.overlay {
            Overlay::None => {}
            _ => {
                self.overlay = Overlay::None;
                cx.notify();
                return;
            }
        }
        if !self.query.is_empty() {
            self.clear_search(window, cx);
            return;
        }
        if self.tag_only {
            self.tag_only = false;
            self.request_list();
            cx.notify();
            return;
        }
        self.hide_panel(cx);
    }

    pub fn on_toggle_theme(&mut self, _: &ToggleThemeAct, window: &mut Window, cx: &mut Context<Self>) {
        let next = if self.light { "dark" } else { "light" };
        // Write-back (TieZ setting), the SettingsChanged event confirms.
        let _ = self.ops_tx.send(OpRequest::SaveSetting {
            key: "app.color_mode".into(),
            value: next.into(),
        });
        self.color_mode = next.into();
        self.light = next == "light";
        self.apply_theme(window, cx);
        cx.notify();
    }

    /// Settings shares the existing shell and position; no new HWND or focus handoff.
    pub fn on_open_settings(&mut self, _: &OpenSettingsAct, window: &mut Window, cx: &mut Context<Self>) {
        if self.desktop.quitting { return; }
        self.hover_preview_ended(cx);
        self.tools_open = false;
        self.action_menu = None;
        self.overlay = Overlay::None;
        self.pin_drag_source = None;
        self.pin_drop_target = None;
        if self.settings_page.is_none() {
            let config = settings::SettingsConfig {
                material_status: self.surface.status,
                ops_tx: self.ops_tx.clone(), data_dir: self.data_dir.clone(),
                hotkey_label: self.hotkey_label.clone(), desktop_ui: self.desktop.event_sender(),
                writes_enabled: self.settings_writes_enabled.clone(),
            };
            self.settings_page = Some(cx.new(|cx| settings::SettingsModel::new(window, cx, config)));
        }
        self.release_gallery(cx);
        self.settings_open = true;
        cx.notify();
    }

    pub fn settings_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.settings_page.clone() {
            if page.update(cx, |m, cx| m.go_back(cx)) { return; }
        }
        self.settings_open = false;
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn on_toggle_pin_mode(&mut self, _: &TogglePinModeAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.pinned_mode = !self.pinned_mode;
        self.edge.reset();
        self.panel_epoch = win32::outside::watch(self.visible && !self.pinned_mode, self.desktop.event_sender());
        self.shared
            .pinned
            .store(self.pinned_mode, std::sync::atomic::Ordering::SeqCst);
        self.status_hint = Some(if self.pinned_mode {
            "钉住模式：粘贴后保持面板可见；点击搜索框可使用键盘".into()
        } else {
            "普通模式：单击条目直贴；点击搜索框可使用键盘".into()
        });
        cx.notify();
    }

    pub fn on_toggle_tag_only(&mut self, _: &ToggleTagOnlyAct, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        self.tag_only = !self.tag_only;
        if self.tag_only && !self.options.search { self.options.temporary_search = true; }
        self.selected = 0;
        self.request_list();
        cx.notify();
    }

    pub fn on_pin_selected(&mut self, _: &PinSelectedAct, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        let Some(entry) = self.selected_entry().cloned() else { return };
        let _ = self.ops_tx.send(OpRequest::Pin { id: entry.id, pinned: !entry.is_pinned });
        cx.notify();
    }

    pub fn on_delete_selected(&mut self, _: &DeleteSelectedAct, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        if let Some(target) = self.selected_entry_id().and_then(|id| self.list_target(id)) {
            self.open_delete_for(target, cx);
        }
    }

    pub(crate) fn open_delete_for(&mut self, target: ListTarget, cx: &mut Context<Self>) {
        if !self.target_is_current(target) { return; }
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        self.overlay = Overlay::ConfirmDelete { target, token, snapshot: None };
        if self.ops_tx.send(OpRequest::LoadDelete { id: target.id, token }).is_err() {
            self.overlay = Overlay::None;
            self.status_hint = Some("无法读取待删除条目，操作线程已停止。".into());
        }
        cx.notify();
    }

    pub(crate) fn confirm_delete(&mut self, target: ListTarget, token: u64, cx: &mut Context<Self>) {
        let Overlay::ConfirmDelete { target: active, token: current, snapshot: Some(expected) } = &self.overlay else { return; };
        if *active != target || *current != token { return; }
        if !self.target_is_current(target) || expected.entry.id != target.id {
            self.status_hint = Some("待删除条目已变更，请刷新后重新确认。".into());
        } else if self.ops_tx.send(OpRequest::DeleteConfirmed { expected: expected.clone() }).is_err() {
            self.status_hint = Some("无法删除条目，操作线程已停止。".into());
        }
        self.overlay = Overlay::None;
        cx.notify();
    }

    fn list_shortcuts_enabled(&self) -> bool {
        matches!(self.overlay, Overlay::None) && self.action_menu.is_none() && !self.tools_open
    }

    pub fn open_tag_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hover_preview_ended(cx);
        self.pin_drag_source = None;
        self.pin_drop_target = None;
        self.tools_open = false;
        self.action_menu = None;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("新建标签，或选择标签重命名")));
        self.overlay_token = self.overlay_token.wrapping_add(1);
        self.global_tag_edit = None;
        self.global_tag_load = None;
        self.overlay = Overlay::TagManager { input: input.clone(), editing: None, deleting: None };
        self.activate_for_input(cx);
        input.focus_handle(cx).focus(window, cx);
        let _ = self.ops_tx.send(OpRequest::TagsInfo);
        cx.notify();
    }

    pub(crate) fn tag_loading(&self) -> bool {
        self.global_tag_load == Some(self.overlay_token) && matches!(self.overlay, Overlay::TagManager { .. })
    }

    pub(crate) fn tag_saving(&self) -> bool {
        self.tag_save == Some(self.overlay_token)
            && matches!(self.overlay, Overlay::TagManager { .. } | Overlay::TagEditor { .. })
    }

    pub(crate) fn begin_global_tag_edit(&mut self, name: String, deleting: bool, cx: &mut Context<Self>) {
        if self.tag_saving() { return; }
        let Overlay::TagManager { editing, deleting: pending_delete, .. } = &mut self.overlay else { return; };
        *editing = None;
        *pending_delete = None;
        self.global_tag_edit = None;
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        self.global_tag_load = self.ops_tx.send(OpRequest::LoadGlobalTagEdit { name, deleting, token }).is_ok().then_some(token);
        if self.global_tag_load.is_none() { self.status_hint = Some("标签操作失败，操作线程已停止。".into()); }
        cx.notify();
    }

    pub fn on_tag_editor(&mut self, _: &TagEditorAct, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::TagEditor { .. } | Overlay::TagEditorLoading { .. }) {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        if !self.list_shortcuts_enabled() { return; }
        if let Some(target) = self.selected_entry_id().and_then(|id| self.list_target(id)) {
            self.open_tag_editor_for(target, window, cx);
        }
    }

    pub(crate) fn open_tag_editor_for(&mut self, target: ListTarget, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.target_is_current(target) { return; }
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        self.overlay = Overlay::TagEditorLoading { target, token };
        if self.ops_tx.send(OpRequest::LoadTagEdit { id: target.id, token }).is_err() {
            self.overlay = Overlay::None;
            self.status_hint = Some("标签操作失败，操作线程已停止。".into());
        }
        cx.notify();
    }

    pub fn toggle_entry_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        if let Overlay::TagEditor { entry_id, tags, .. } = &mut self.overlay {
            if let Some(pos) = tags.iter().position(|t| t == tag) {
                tags.remove(pos);
            } else {
                tags.push(tag.to_string());
            }
            let _ = entry_id;
            cx.notify();
        }
    }

    pub fn on_move_pinned(&mut self, up: bool, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        let Some(id) = self.selected_entry_id() else { return; };
        self.move_pinned_entry(id, up, cx);
    }

    pub(crate) fn move_pinned_entry(&mut self, id: i64, up: bool, cx: &mut Context<Self>) {
        if self.pin_reorder_pending || self.desktop.quitting { return; }
        let Some(entry) = self.row_for_entry(id).and_then(|row| self.filtered.get(row)).map(|&index| &self.entries[index]) else { return; };
        if !entry.is_pinned {
            self.status_hint = Some("仅置顶条目可排序（先按 Alt+P 置顶）".into());
            cx.notify();
            return;
        }
        // Pinned rows in current display order.
        let pinned_ids: Vec<i64> = self
            .entries
            .iter()
            .filter(|e| e.is_pinned)
            .map(|e| e.id)
            .collect();
        let Some(pos) = pinned_ids.iter().position(|&id| id == entry.id) else {
            return;
        };
        let swap_with = if up {
            pos.checked_sub(1)
        } else {
            if pos + 1 < pinned_ids.len() { Some(pos + 1) } else { None }
        };
        let Some(target) = swap_with else { return };
        let mut order = pinned_ids.clone();
        order.swap(pos, target);
        // Rank descending: first pinned gets the highest pinned_order.
        let n = order.len() as i64;
        let orders: Vec<(i64, i64)> = order
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, n - i as i64))
            .collect();
        self.pin_reorder_pending = self.ops_tx.send(OpRequest::ReorderPins { orders }).is_ok();
        self.status_hint = Some("正在更新置顶顺序…".into());
        cx.notify();
    }

    /// A dedicated content drag never enters native caption moving or pastes.
    pub fn start_pin_drag(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.desktop.quitting || self.pin_reorder_pending { return; }
        if !self.entries.iter().any(|e| e.id == id && e.is_pinned) { return; }
        self.pin_drag_epoch += 1;
        let epoch = self.pin_drag_epoch;
        self.pin_drag_source = Some(id);
        self.pin_drop_target = None;
        self.pin_drag_scroll = 0.0;
        self.hover_preview_ended(cx);
        if let Some(row) = self.filtered.iter().position(|&i| self.entries[i].id == id) { self.selected = row; }
        // Keep scrolling at a viewport edge even while the pointer is still.
        // Native list virtualization continues rendering only the new viewport.
        cx.spawn(async move |this, cx| {
            let mut released_at: Option<std::time::Instant> = None;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(20)).await;
                let keep = this.update_in(cx, |m, window, cx| {
                    if m.pin_drag_epoch != epoch { return false; }
                    if !win32::drag_input_held() {
                        m.pin_drag_scroll = 0.0;
                        // Give the ordinary mouse-up/drop dispatch time to run.
                        if released_at.get_or_insert_with(std::time::Instant::now).elapsed()
                            >= std::time::Duration::from_millis(80) {
                            cx.stop_active_drag(window);
                        }
                    } else { released_at = None; }
                    if !cx.has_active_drag() || !m.visible || m.desktop.quitting
                        || m.settings_open || m.desktop.open || m.extensions.lane.is_some()
                        || m.pin_drag_source != Some(id) {
                        if m.pin_drag_source == Some(id) { cx.stop_active_drag(window); }
                        m.pin_drag_source = None; m.pin_drop_target = None; m.pin_drag_scroll = 0.0;
                        m.pin_drag_pointer = None;
                        cx.notify(); return false;
                    }
                    if m.pin_drag_scroll != 0.0 {
                        m.scroll.scroll_by(px(m.pin_drag_scroll));
                        m.load_more_for_viewport(cx);
                        m.refresh_pin_drop_target(cx); cx.notify();
                    }
                    true
                }).unwrap_or(false);
                if !keep { break; }
            }
        }).detach();
        cx.notify();
    }

    pub fn pin_drag_edge(&mut self, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        self.pin_drag_pointer = Some(position);
        let bounds = self.scroll.viewport_bounds();
        self.pin_drag_scroll = if position.x < bounds.left() || position.x > bounds.right() { 0.0 }
            else if position.y < bounds.top() + px(28.) { -8.0 }
            else if position.y > bounds.bottom() - px(28.) { 8.0 } else { 0.0 };
        self.refresh_pin_drop_target(cx);
    }

    fn refresh_pin_drop_target(&mut self, cx: &mut Context<Self>) {
        let mut target = None;
        if let Some(position) = self.pin_drag_pointer {
            if self.scroll.viewport_bounds().contains(&position) {
                let first = self.scroll.logical_scroll_top().item_ix;
                for row in first..self.filtered.len().min(first.saturating_add(64)) {
                    let entry = &self.entries[self.filtered[row]];
                    if !entry.is_pinned || Some(entry.id) == self.pin_drag_source { continue; }
                    if let Some(bounds) = self.scroll.bounds_for_item(row) {
                        if bounds.contains(&position) {
                            target = Some((entry.id, position.y >= bounds.center().y)); break;
                        }
                    }
                }
            }
        }
        if self.pin_drop_target != target { self.pin_drop_target = target; cx.notify(); }
    }

    pub fn drop_pinned(&mut self, source: i64, target: i64, after: bool, cx: &mut Context<Self>) {
        self.pin_drag_source = None; self.pin_drop_target = None; self.pin_drag_scroll = 0.0;
        if self.desktop.quitting || self.pin_reorder_pending || source == target { cx.notify(); return; }
        let mut order: Vec<i64> = self.entries.iter().filter(|e| e.is_pinned).map(|e| e.id).collect();
        if !order.contains(&source) || !order.contains(&target) { cx.notify(); return; }
        let old = order.clone();
        order.retain(|id| *id != source);
        let target_ix = order.iter().position(|id| *id == target).unwrap();
        order.insert(target_ix + usize::from(after), source);
        if old == order { cx.notify(); return; }
        let n = order.len() as i64;
        let orders = order.into_iter().enumerate().map(|(i, id)| (id, n - i as i64)).collect();
        self.pin_reorder_pending = self.ops_tx.send(OpRequest::ReorderPins { orders }).is_ok();
        self.status_hint = Some("正在更新置顶顺序…".into());
        cx.notify();
    }

    pub fn on_move_pinned_up(&mut self, _: &MovePinnedUpAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.on_move_pinned(true, cx);
    }

    pub fn on_move_pinned_down(&mut self, _: &MovePinnedDownAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.on_move_pinned(false, cx);
    }

    pub(crate) fn copy_or_edit(&mut self, target: ListTarget, edit: bool, cx: &mut Context<Self>) {
        if !self.take_menu_target(target) || !self.visible || self.desktop.quitting || self.pasting { return; }
        self.hover_preview_ended(cx);
        let request = if edit {
            if self.text_draft.is_some() {
                self.status_hint = Some("已保留编辑草稿，请先继续或放弃该草稿。".into());
                cx.notify();
                return;
            }
            self.overlay_token = self.overlay_token.wrapping_add(1);
            let token = self.overlay_token;
            self.overlay = Overlay::TextLoading { target, token };
            OpRequest::LoadTextEdit { id: target.id, token }
        } else {
            OpRequest::CopyEntry { id: target.id, epoch: self.panel_epoch }
        };
        if self.ops_tx.send(request).is_err() {
            self.overlay = Overlay::None;
            self.status_hint = Some("操作失败，工作线程已停止。".into());
        }
        cx.notify();
    }

    pub(crate) fn resume_text_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.desktop.open || self.settings_open
            || self.extensions.lane.is_some() || !self.list_shortcuts_enabled() { return; }
        let Some(draft) = &self.text_draft else { return; };
        let input = draft.input.clone();
        self.overlay = Overlay::TextEditor;
        self.activate_for_input(cx);
        input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn save_text_edit(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || !matches!(self.overlay, Overlay::TextEditor) { return; }
        let Some(draft) = self.text_draft.as_mut() else { return; };
        if draft.request.is_some() || draft.input.read(cx).is_composing() { return; }
        let text = draft.input.read(cx).value().to_string();
        self.save_sequence = self.save_sequence.wrapping_add(1);
        let token = self.save_sequence;
        draft.request = self.ops_tx.send(OpRequest::SaveTextEdit {
            expected: draft.expected.clone(), text, token,
        }).is_ok().then_some(token);
        draft.error = draft.request.is_none().then(|| "操作线程已停止，正文保存失败。".into());
        cx.notify();
    }

    pub(crate) fn open_assistant(&mut self, target: ListTarget, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.pasting || !self.ai_enabled
            || !self.take_menu_target(target) { return; }
        self.hover_preview_ended(cx);
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        let id = target.id;
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = crate::assistant::Job { token, id, cancelled: cancelled.clone(), send: None };
        let stage = self.ops_tx.send(OpRequest::Assistant(job)).err()
            .map(|_| Err("无法读取原条目，后台服务已停止。".into()));
        self.overlay = Overlay::Assistant(crate::assistant::View { token, id, cancelled, stage });
        cx.notify();
    }

    pub(crate) fn send_assistant(&mut self, shown: u64, index: usize, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || !self.ai_enabled { return; }
        let Overlay::Assistant(view) = &mut self.overlay else { return; };
        if view.token != shown { return; }
        let Some(Ok(crate::assistant::Stage::Prepared { origin, choices })) = &view.stage else { return; };
        let Some(choice) = choices.get(index) else { return; };
        self.overlay_token = self.overlay_token.wrapping_add(1);
        view.token = self.overlay_token;
        let job = crate::assistant::Job {
            token: view.token, id: view.id, cancelled: view.cancelled.clone(),
            send: Some((origin.clone(), choice.clone())),
        };
        view.stage = self.ops_tx.send(OpRequest::Assistant(job)).err()
            .map(|_| Err("AI 后台服务已停止。".into()));
        cx.notify();
    }

    pub(crate) fn use_answer(&mut self, token: u64, paste: bool, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.pasting { return; }
        let Overlay::Assistant(view) = &self.overlay else { return; };
        if view.token != token { return; }
        let Some(Ok(crate::assistant::Stage::Finished(output))) = &view.stage else { return; };
        let output = output.clone();
        if paste {
            self.submit_paste(cx, None, |destination| OpRequest::PasteAnswer { output, destination });
            if !self.pasting { self.overlay = Overlay::None; }
        } else {
            let sequence = tiez_core::infrastructure::windows_api::win_clipboard::get_clipboard_sequence_number();
            self.overlay = Overlay::None;
            if self.ops_tx.send(OpRequest::CopyAnswer { output, epoch: self.panel_epoch, sequence }).is_err() {
                self.status_hint = Some("复制失败，后台服务已停止。".into());
            }
        }
        cx.notify();
    }

    pub fn on_open_default(&mut self, _: &OpenDefaultAct, _w: &mut Window, cx: &mut Context<Self>) {
        if !self.list_shortcuts_enabled() { return; }
        let Some(target) = self.selected_entry_id().and_then(|id| self.list_target(id)) else { return; };
        self.open_default_for(target, cx);
    }

    pub(crate) fn open_default_for(&mut self, target: ListTarget, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.iter().find(|entry| entry.id == target.id) else { return; };
        let mode = if self.options.choose_app(entry) { crate::ops::OpenMode::Choose }
            else { crate::ops::OpenMode::System };
        self.open_file_for(target, mode, cx);
    }

    pub(crate) fn open_file_for(&mut self, target: ListTarget, mode: crate::ops::OpenMode, cx: &mut Context<Self>) {
        if !self.visible || self.desktop.quitting || self.desktop.open || self.pasting
            || self.file_picker_active || self.settings_open || self.extensions.lane.is_some()
            || self.pin_drag_source.is_some() || !self.target_is_current(target)
            || self.input.read(cx).value().as_ref() != self.query.as_str() { return; }
        self.hover_preview_ended(cx);
        let active = win32::panel_is_foreground(win32::HWND(self.shared.hwnd() as *mut _));
        if self.ops_tx.send(OpRequest::OpenDefault { id: target.id, epoch: self.panel_epoch, active, mode }).is_err() {
            self.status_hint = Some("打开失败，操作线程已停止。".into());
        } else if mode == crate::ops::OpenMode::Choose {
            self.file_picker_active = true;
        }
        cx.notify();
    }

    pub fn on_request_clear_history(&mut self, _: &RequestClearHistoryAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.tools_open = false; self.action_menu = None;
        self.pin_drag_source = None; self.pin_drop_target = None;
        self.hover_preview_ended(cx);
        self.overlay = Overlay::ConfirmClear;
        cx.notify();
    }

    pub(crate) fn release_gallery(&mut self, cx: &mut Context<Self>) {
        self.extensions.previews.clear(cx);
        self.extensions.remove_target = None;
    }

    pub fn toggle_lane(&mut self, lane: crate::extensions::Lane, cx: &mut Context<Self>) {
        if self.desktop.quitting || self.desktop.open { return; }
        self.tools_open = false;
        self.action_menu = None;
        self.hover_preview_ended(cx);
        self.transfer_from_emoji = self.extensions.lane == Some(crate::extensions::Lane::Emoji)
            && lane == crate::extensions::Lane::Transfer;
        if lane == crate::extensions::Lane::Emoji && !self.extensions.emoji_enabled { return; }
        self.release_gallery(cx);
        if self.extensions.lane == Some(lane) {
            self.extensions.close();
        } else {
            self.extensions.open(lane);
            if lane == crate::extensions::Lane::Transfer {
                if self.transfer_from_emoji { self.extensions.chat_page = Some(0); }
                self.post_ext(crate::extensions::Request::TransferRefresh);
            }
            if lane == crate::extensions::Lane::Emoji {
                self.extensions.remove_target = None;
                self.post_ext(crate::extensions::Request::EmojiRefresh);
            }
            self.overlay = Overlay::None;
        }
        self.status_hint = None;
        cx.notify();
    }

    pub fn post_ext(&mut self, request: crate::extensions::Request) {
        if self.desktop.quitting || crate::extensions::shutdown::requested() { return; }
        let _ = self.ops_tx.send(OpRequest::Ext(request));
    }

    pub fn save_flag(&mut self, key: &str, value: bool, cx: &mut Context<Self>) {
        self.post_ext(crate::extensions::Request::Save {
            key: key.to_string(),
            value: if value { "true" } else { "false" }.into(),
        });
        cx.notify();
    }

    pub fn toggle_sync_pref(&mut self, which: &str, cx: &mut Context<Self>) {
        match which {
            "text" => self.extensions.sync_text = !self.extensions.sync_text,
            "image" => self.extensions.sync_image = !self.extensions.sync_image,
            "file" => self.extensions.sync_file = !self.extensions.sync_file,
            "emoji" => self.extensions.sync_emoji = !self.extensions.sync_emoji,
            _ => return,
        }
        let value = self.extensions.content_prefs_json();
        self.post_ext(crate::extensions::Request::Save {
            key: "cloud_sync_content_prefs".into(),
            value,
        });
        cx.notify();
    }

    pub fn toggle_transfer(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let port = self.extensions.transfer_port.parse().unwrap_or(12345);
        self.post_ext(crate::extensions::Request::TransferToggle { enabled, port });
        cx.notify();
    }

    pub(crate) fn choose_transfer_path(&mut self, folder: bool, cx: &mut Context<Self>) {
        use crate::extensions::{Field, Lane};
        if self.file_picker_active || self.desktop.quitting || self.extensions.editing.is_some()
            || self.extensions.lane != Some(Lane::Transfer) { return; }
        self.activate_for_input(cx);
        self.file_picker_active = true;
        let epoch = self.panel_epoch;
        let chat = self.extensions.chat_page;
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !folder, directories: folder, multiple: false,
            prompt: Some(if folder { tr("选择接收目录") } else { tr("选择共享文件") }.into()),
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |m, window, cx| {
                m.file_picker_active = false;
                if m.desktop.quitting || !m.visible || m.settings_open || m.desktop.open || m.panel_epoch != epoch
                    || m.extensions.lane != Some(Lane::Transfer) || m.extensions.chat_page != chat
                    || m.extensions.editing.is_some() { return; }
                match result {
                    Ok(Ok(Some(paths))) if paths.len() == 1 && paths[0].to_str().is_some() => {
                        let field = if folder { Field::TransferPath } else { Field::TransferFile };
                        m.edit_extension(field, paths[0].display().to_string(), false, window, cx);
                        m.status_hint = Some(tr("请核对路径，按 Enter 确认。").into());
                    }
                    Ok(Ok(None)) => {}
                    _ => m.status_hint = Some(tiez_core::error::AppError::IO("未能选择有效路径，请重新选择。".into()).to_string()),
                }
                cx.notify();
            });
        }).detach();
    }

    pub fn set_emoji_tab(&mut self, tab: &str, cx: &mut Context<Self>) {
        self.extensions.remove_target = None;
        self.extensions.emoji_tab = tab.to_string();
        if tab == "favorites" {
            self.post_ext(crate::extensions::Request::EmojiRefresh);
        } else {
            self.release_gallery(cx);
        }
        self.post_ext(crate::extensions::Request::Save {
            key: crate::extensions::emoji_tab_key().into(),
            value: tab.to_string(),
        });
        cx.notify();
    }

    pub fn begin_field(&mut self, field: crate::extensions::Field, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.extensions.field_value(field);
        let masked = matches!(
            field,
            crate::extensions::Field::WebdavPassword | crate::extensions::Field::RelayKey
        );
        self.edit_extension(field, value, masked, window, cx);
    }

    fn edit_extension(&mut self, field: crate::extensions::Field, value: String, masked: bool,
        window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx)
            .placeholder(if masked { tr("输入新值，留空不更改") } else { tr("扩展输入，Enter 保存") })
            .masked(masked).default_value(value));
        let focus = input.focus_handle(cx);
        self.extensions.editing = Some((field, input));
        self.activate_for_input(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    pub fn commit_extension_draft(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, input)) = &self.extensions.editing else {
            return;
        };
        if input.read(cx).is_composing() { return; }
        let field = *field;
        let value = input.read(cx).value().to_string();
        self.extensions.editing = None;
        if matches!(
            field,
            crate::extensions::Field::TransferChat
                | crate::extensions::Field::TransferFile
                | crate::extensions::Field::WebdavPassword
                | crate::extensions::Field::RelayKey
        ) && value.trim().is_empty()
        {
            self.status_hint = Some("内容为空，未提交".into());
            cx.notify();
            return;
        }
        match field {
            crate::extensions::Field::WebdavPassword => {
                self.post_ext(crate::extensions::Request::WebdavPassword(value.into()));
            }
            crate::extensions::Field::TransferChat => {
                self.post_ext(crate::extensions::Request::TransferSend { text: value });
            }
            crate::extensions::Field::TransferFile => {
                self.post_ext(crate::extensions::Request::TransferShare { path: value });
            }
            crate::extensions::Field::RelayKey => {
                self.post_ext(crate::extensions::Request::RelayStore { value: value.into() });
            }
            other => {
                if let Some(key) = other.setting_key() {
                    self.post_ext(crate::extensions::Request::Save { key: key.to_string(), value });
                }
            }
        }
        cx.notify();
    }

    pub fn prefill_dropped_path(
        &mut self,
        field: crate::extensions::Field,
        paths: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = paths.0.first() else {
            return;
        };
        let text = path.display().to_string();
        self.edit_extension(field, text, false, window, cx);
        self.status_hint = Some("已填入路径，按 Enter 才会读取或发送".into());
        cx.notify();
    }

    pub fn cancel_extension_draft(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.editing = None;
        cx.notify();
    }

    pub fn recognize_image(&mut self, id: i64, force: bool, cx: &mut Context<Self>) {
        if self.extensions.ocr.loading || self.desktop.quitting
            || crate::extensions::shutdown::requested()
        {
            if self.extensions.ocr.loading {
                self.status_hint = Some("图片识别正在处理，请等当前识别完成。".into());
                cx.notify();
            }
            return;
        }
        self.extensions.ocr.loading = true;
        self.extensions.ocr.entry_id = id;
        self.extensions.ocr.error = None;
        self.release_gallery(cx);
        self.extensions.lane = Some(crate::extensions::Lane::Ocr);
        self.overlay = Overlay::None;
        self.post_ext(crate::extensions::Request::Ocr { id, force });
        self.status_hint = Some("正在本地识别…".into());
        cx.notify();
    }

    pub fn recognize_selected(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_entry_id() else {
            self.status_hint = Some("请选择图片".into());
            cx.notify();
            return;
        };
        self.recognize_entry(id, cx);
    }

    pub(crate) fn recognize_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(entry) = self.row_for_entry(id).and_then(|row| self.filtered.get(row)).map(|&index| &self.entries[index]) else { return; };
        if entry.content_type != "image" {
            self.status_hint = Some("请选择图片".into());
            cx.notify();
            return;
        }
        let id = entry.id;
        self.recognize_image(id, false, cx);
    }

    pub fn set_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if self.category == category {
            return;
        }
        self.category = category;
        self.selected = 0;
        self.loaded_db_rows = self.page_size;
        self.request_list();
        cx.notify();
    }

    pub fn list_content_height(&self) -> f32 {
        self.list_height
    }

    // ------------------------------------------------------------------
    // Panel lifecycle
    // ------------------------------------------------------------------

    pub fn show_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options.temporary_search = false;
        // WM_SETTINGCHANGE normally refreshes the cached preference. If the
        // integration is unavailable, reconcile via ops without delaying show.
        if self.color_mode == "system" && !self.desktop.can_start_hidden() {
            let _ = self.ops_tx.send(OpRequest::GetSettings);
        }
        let hwnd = self.shared.hwnd();
        if hwnd == 0 {
            return;
        }
        self.invalidate_list_actions();
        if !self.visible {
            self.thumbnails.on_summon(cx);
        }
        let restored = self.edge.restore(win32::HWND(hwnd as *mut _), self.width as i32, self.height as i32);
        self.edge.reset();
        if !restored && !win32::show_panel_near_cursor(
            win32::HWND(hwnd as *mut _), self.width as i32, self.height as i32, false,
        ) {
            self.status_hint = Some("无法显示剪贴板面板，请重试唤出。".into());
            cx.notify();
            return;
        }
        // SetWindowPos updates the platform size and swap chain synchronously.
        // GPUI's resize callback cannot reborrow the App during this update.
        window.bounds_changed(cx);
        self.visible = true;
        self.last_outside = None;
        self.panel_epoch = win32::outside::watch(!self.pinned_mode && !self.desktop.quitting, self.desktop.event_sender());
        // Fresh summon: reset the previous search (TieZ keeps the query only
        // while the panel stays open).
        if !self.query.is_empty() {
            self.clear_search(window, cx);
        } else if !self.loading && self.entries.is_empty() && !self.history_prefix_clean {
            self.request_list();
        }
        // Fresh summon: any stale compact preview goes away.
        self.hover_preview_ended(cx);
        cx.notify();
    }

    pub(crate) fn tray_toggle(&mut self,
        target: Option<tiez_core::infrastructure::windows_api::window_tracker::TrayFocus>,
        down: Option<win32::outside::Press>, up: win32::outside::Press,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        if self.visible {
            self.hide_without_restore(cx);
        } else if !self.last_outside.take().zip(down).is_some_and(|(raw, start)| raw.matches_tray(start, up)) {
            // Fallback for Explorer restarts where the icon rectangle was unavailable.
            if let Some(target) = target { target.restore(None); }
            self.show_panel(window, cx);
        }
    }

    fn hide_without_restore(&mut self, cx: &mut Context<Self>) {
        self.editing_target = None;
        self.hide_panel(cx);
    }

    pub fn hide_panel(&mut self, cx: &mut Context<Self>) {
        self.edge.reset();
        self.desktop.dismiss_confirmation();
        self.invalidate_list_actions();
        if !self.desktop.can_hide_panel() && !self.desktop.quitting {
            self.status_hint = Some("托盘和全局热键均不可用，面板将保持可见；可从桌面设置退出".into());
            cx.notify();
            return;
        }
        let hwnd = self.shared.hwnd();
        if hwnd == 0 {
            return;
        }
        if let Some(cancelled) = &self.paste_cancelled {
            cancelled.store(true, std::sync::atomic::Ordering::Release);
        }
        self.panel_epoch = win32::outside::watch(false, self.desktop.event_sender());
        self.stop_search();
        if let Some(page) = &self.settings_page {
            page.update(cx, |m, cx| m.cancel_recording(cx));
        }
        self.tools_open = false;
        self.overlay = Overlay::None;
        self.extensions.editing = None;
        self.extensions.remove_target = None;
        let editing_target = self.editing_target.take();
        self.editing_panel = false;
        self.shared.focused.store(false, std::sync::atomic::Ordering::SeqCst);
        self.visible = false;
        #[cfg(windows)]
        {
            if let Some(target) = editing_target { target.restore_from_owned_window(hwnd); }
            win32::hide_panel_window(win32::HWND(hwnd as *mut _));
        }
        self.thumbnails.cancel_outside(|_| false);
        self.release_gallery(cx);
        self.hover_preview_ended(cx);
        cx.notify();
    }

    /// Explicit editing temporarily takes focus for keyboard/IME input.
    pub fn activate_for_input(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if !self.pasting {
            let hwnd = self.shared.hwnd();
            if hwnd != 0 {
                let panel = win32::HWND(hwnd as *mut _);
                if !win32::panel_is_foreground(panel) {
                    self.editing_target = PasteTarget::capture();
                }
                self.editing_panel = win32::activate_panel(panel);
                if !self.editing_panel {
                    self.editing_target = None;
                    self.status_hint = Some("无法激活面板输入框。请再次点击输入框。".into());
                    cx.notify();
                }
            }
        }
        let _ = cx;
    }

    // ------------------------------------------------------------------
    // Thumbnails (lazy, background decode)
    // ------------------------------------------------------------------

    pub(crate) fn check_thumbnail_visibility(&self, window: &Window, cx: &mut Context<Self>) {
        if !self.thumbnails.has_pending() { return; }
        cx.defer_in(window, |model, _, _| {
            let viewport = model.scroll.viewport_bounds();
            model.thumbnails.cancel_outside(|id| {
                if !model.visible || model.settings_open || model.desktop.open || model.desktop.quitting
                    || model.extensions.lane.is_some() { return false; }
                model.row_positions.get(&id).and_then(|&row| model.scroll.bounds_for_item(row))
                    .is_some_and(|bounds| bounds.intersects(&viewport))
            });
        });
    }

    pub(crate) fn thumbnail(&mut self, entry_index: usize, window: &Window, cx: &mut Context<Self>)
        -> Option<Option<Arc<gpui::RenderImage>>>
    {
        let entry = &self.entries[entry_index];
        if entry.content.is_empty() || entry.content.starts_with("data:")
            || entry.has_legacy_sync_image_path()
        {
            return Some(None);
        }
        let id = entry.id;
        let scale = window.scale_factor();
        let viewport = window.viewport_size();
        // Round width up so normal live resizing reuses the same image.
        let width = ((f32::from(viewport.width) * scale).ceil() as u32).max(1).next_power_of_two();
        let height = (crate::card_layout::IMAGE_HEIGHT * scale).ceil().max(1.0) as u32;
        if let Some(result) = self.thumbnails.get(id, &entry.content, width, height) {
            return Some(result);
        }
        let key = crate::thumbnails::Key { path: entry.content.clone(), width, height, external: entry.is_external };
        let public_id = (entry.id > 0 && entry.is_external && !tiez_core::database::has_sensitive_tag(&entry.tags))
            .then_some(entry.id);
        if self.visible {
            let cancelled = self.thumbnails.begin(id, &key)?;
            let executor = cx.background_executor().clone();
            let ops = self.ops_tx.clone();
            cx.spawn(async move |this, cx| {
                let decoded = crate::thumbnails::load_card(key, public_id, cancelled, ops, executor).await;
                let _ = this.update(cx, |this, cx| {
                    this.thumbnails.finish(id, decoded, cx);
                    if this.visible { cx.notify(); }
                });
            }).detach();
        }
        None
    }

    /// Decoded custom background image for the window backdrop, if any.
    pub(crate) fn background_image(&self) -> Option<Arc<gpui::RenderImage>> {
        self.bg_image.clone()
    }

    /// Custom background opacity as a 0..1 paint factor (0..=100 setting).
    pub(crate) fn background_opacity(&self) -> f32 {
        (self.custom_background_opacity as f32 / 100.0).clamp(0.0, 1.0)
    }

    // ------------------------------------------------------------------
    // Aux windows (settings center / compact preview) — stage 3B wiring
    // ------------------------------------------------------------------

    /// One shared bridge loop fans op replies out to the aux windows; each
    /// model filters for the variants it owns.
    fn forward_op_reply(&mut self, reply: &OpReply, cx: &mut Context<Self>) {
        if let Some(page) = self.settings_page.clone() {
            page.update(cx, |m, cx| m.on_op_reply(reply, cx));
        }
        if let Some(handle) = self.preview_window.clone() {
            if handle.update(cx, |m, _w, cx| m.on_op_reply(reply, cx)).is_err() {
                self.preview_window = None;
            }
        }
    }

    fn refresh_preview_background(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.preview_window.clone() {
            let image = self.background_image();
            let opacity = self.background_opacity();
            let _ = handle.update(cx, |m, _, cx| m.update_background(image, opacity, cx));
        }
    }

    /// Hover entered a card: start the 1s compact-preview timer (old
    /// frontend parity). No-op unless compact mode is on and the panel is
    /// visible.
    pub fn hover_preview_started(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.desktop.quitting || self.desktop.open || self.extensions.lane.is_some() || self.pin_drag_source.is_some() || !self.compact_mode || !self.visible {
            return;
        }
        let Some(entry) = self
            .filtered
            .get(row)
            .and_then(|&i| self.entries.get(i))
            .cloned()
        else {
            return;
        };
        if tiez_core::database::has_sensitive_tag(&entry.tags) {
            self.hover_preview_ended(cx);
            return;
        }
        self.hover_epoch += 1;
        let epoch = self.hover_epoch;
        self.hover_entry_id = Some(entry.id);
        let delay = std::time::Duration::from_millis(1000);
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.hover_epoch == epoch && this.compact_mode && this.visible {
                    if let Some(handle) = this.preview_window.clone() {
                        let bg = this.background_image();
                        let opacity = this.background_opacity();
                        let _ = handle.update(cx, |p, window, cx| {
                            p.show_entry(entry, bg, opacity, window, cx)
                        });
                    } else {
                        this.preview_pending = Some((epoch, entry));
                        this.ensure_preview_window(cx);
                    }
                }
            });
        }));
    }

    /// Hover left / panel hidden / compact mode off: cancel pending timers
    /// and hide the popup.
    pub fn hover_preview_ended(&mut self, cx: &mut Context<Self>) {
        self.hover_epoch += 1;
        self.hover_entry_id = None;
        self.hover_task = None;
        self.preview_pending = None;
        if let Some(handle) = self.preview_window.clone() {
            let _ = handle.update(cx, |p, _w, cx| p.hide(cx));
        }
    }

    /// Close the auxiliary producers before enqueueing the FIFO write barrier.
    /// The shared flag also covers dialogs/window opens already in flight.
    pub fn set_aux_quitting(&mut self, quitting: bool, cx: &mut Context<Self>) {
        self.settings_writes_enabled.store(!quitting, std::sync::atomic::Ordering::SeqCst);
        if quitting {
            if let Some(page) = &self.settings_page {
                page.update(cx, |m, cx| m.cancel_recording(cx));
            }
            self.panel_epoch = win32::outside::watch(false, self.desktop.event_sender());
            self.thumbnails.cancel_outside(|_| false);
            self.release_gallery(cx);
            self.hover_preview_ended(cx);
            if matches!(self.overlay, Overlay::TextEditor) { self.overlay = Overlay::None; }
            self.settings_open = false;
            self.tools_open = false;
            self.action_menu = None;
        }
    }

    /// Lazily open the click-through preview popup once; reused afterwards.
    fn ensure_preview_window(&mut self, cx: &mut Context<Self>) {
        if self.preview_window.is_some() || self.preview_opening {
            return;
        }
        self.preview_opening = true;
        let ops_tx = self.ops_tx.clone();
        let panel_hwnd = self.shared.hwnd();
        cx.spawn(async move |this, cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui::Point::default(),
                    size: size(px(360.), px(280.)),
                })),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                ..WindowOptions::default()
            };
            let opened = cx
                .open_window(options, move |window, cx| {
                    cx.new(|cx| preview::PreviewModel::new(window, cx, ops_tx, panel_hwnd))
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                m.preview_opening = false;
                match opened {
                    Ok(handle) => {
                        m.preview_window = Some(handle.clone());
                        // Flush an entry that arrived while opening.
                        if let Some((epoch, entry)) = m.preview_pending.take() {
                            if m.hover_epoch == epoch && m.compact_mode && m.visible {
                                let bg = m.background_image();
                                let opacity = m.background_opacity();
                                let _ = handle.update(cx, |p, window, cx| {
                                    p.show_entry(entry, bg, opacity, window, cx)
                                });
                            }
                        }
                    }
                    Err(e) => log::error!("open preview window failed: {e}"),
                }
            });
        })
        .detach();
    }
}

pub(crate) fn hwnd_of(window: &Window) -> Option<isize> {
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        raw_window_handle::RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr() as isize),
        _ => None,
    }
}

impl Focusable for PanelModel {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PanelModel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::render_panel(self, window, cx)
    }
}
