//! Panel state model: history entries, search/tag/category filtering,
//! selection, write operations, overlays, theme, pinned mode, and the panel
//! lifecycle. All storage access flows through `ops::OpRequest` replies and
//! `tiez_core::Event`s — the UI thread never touches the database directly.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{
    actions, App, AppContext, Context, Entity, Focusable, ScrollStrategy,
    UniformListScrollHandle, Window, prelude::*,
};
use gpui_component::{Theme, ThemeMode, input::InputState};

use crate::host::HostShared;
use crate::ops::{OpReply, OpRequest};
use crate::ui;
use crate::win32;
use crate::{UiMsg, WinEvent};

use tiez_core::domain::models::ClipboardEntry;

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
        OpenDetailAct,
        RequestClearHistoryAct,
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
        KeyBinding::new("alt-shift-n", TogglePinModeAct, None),
        KeyBinding::new("alt-shift-N", TogglePinModeAct, None),
        KeyBinding::new("alt-shift-l", ToggleTagOnlyAct, None),
        KeyBinding::new("alt-shift-L", ToggleTagOnlyAct, None),
        KeyBinding::new("alt-p", PinSelectedAct, None),
        KeyBinding::new("alt-x", DeleteSelectedAct, None),
        KeyBinding::new("alt-g", TagEditorAct, None),
        KeyBinding::new("alt-d", OpenDetailAct, None),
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
            Category::Url => "链接",
            Category::Code => "代码",
            Category::File => "文件",
            Category::Video => "视频",
            Category::Pinned => "置顶",
            Category::Tag(_) => "标签",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Overlay {
    None,
    /// Full-text / full-image preview for one entry.
    Detail { entry_id: i64, loading: bool, text: String },
    /// Tag editor for one entry: toggled existing tags + a free-input field.
    TagEditor { entry_id: i64, tags: Vec<String>, input: Entity<InputState> },
    /// Clear-history confirmation (Enter = confirm, Esc = cancel).
    ConfirmClear,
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
    pub pinned: bool,
    pub hotkey_label: String,
    pub data_dir: String,
    pub width: f32,
    pub height: f32,
    pub smoke: bool,
}

pub struct PanelModel {
    pub entries: Vec<ClipboardEntry>,
    pub filtered: Vec<usize>,
    pub query: String,
    pub tag_only: bool,
    pub category: Category,
    pub selected: usize,
    pub input: Entity<InputState>,
    pub scroll: UniformListScrollHandle,
    pub overlay: Overlay,
    pub tags_info: HashMap<String, i32>,
    pub tag_colors: HashMap<String, String>,
    pub shared: Arc<HostShared>,
    pub visible: bool,
    pub pinned_mode: bool,
    /// A `PasteEntry` op is in flight: blur-hide is deferred (see the
    /// activation observer) and re-pastes are single-flighted.
    pub pasting: bool,
    pub light: bool,
    pub hotkey_label: String,
    pub data_dir: String,
    pub paste_status: Option<String>,
    pub status_hint: Option<String>,
    pub width: f32,
    pub height: f32,
    pub page_size: i32,
    pub loaded_db_rows: i32,
    pub has_more: bool,
    pub loading: bool,
    /// A load was requested while one was in flight: re-request on reply.
    pending_reload: bool,
    /// Monotonic request counter; replies carry it and stale ones are dropped
    /// so an old page can never wipe newer event-driven upserts.
    pub request_epoch: u64,
    pub counters: EventCounters,
    pub ops_tx: std::sync::mpsc::Sender<OpRequest>,
    pub extensions: crate::extensions::Hub,
    pub smoke_mode: bool,
    thumbnails: HashMap<i64, Arc<gpui::RenderImage>>,
    pending_thumbnails: HashSet<i64>,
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
        shared.set_hwnd(panel_hwnd as usize);
        shared.pinned.store(config.pinned, std::sync::atomic::Ordering::SeqCst);

        let mode = if config.light { ThemeMode::Light } else { ThemeMode::Dark };
        Theme::change(mode, Some(window), cx);

        // The search box drives live filtering (IME-safe via gpui platform
        // input handler; see stage-1 PoC report).
        let input_sub =
            cx.subscribe(&input, |this, _, ev: &gpui_component::input::InputEvent, cx| {
                if let gpui_component::input::InputEvent::Change = ev {
                    this.on_query_changed(cx);
                }
            });
        // Separate from the search box: its Change event must not filter history.
        let extension_draft = cx.new(|cx| {
            InputState::new(window, cx).placeholder("扩展输入，Enter 保存")
        });
        let extensions = crate::extensions::Hub::new(extension_draft);

        // Auto-hide when the panel loses activation (activate mode only; in
        // no-activate mode the window never becomes active in the first
        // place) — but never during an in-flight paste: hiding mid-focus-
        // handoff makes Windows reassign the foreground away from the paste
        // target and aborts the paste. The core's hide_window_after_paste
        // hides the panel after the keystroke instead.
        let activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.shared.focused.store(true, std::sync::atomic::Ordering::SeqCst);
            } else if this.visible && !this.pinned_mode && !this.pasting {
                this.hide_panel(cx);
            }
        });

        let mut this = Self {
            entries: Vec::new(),
            filtered: Vec::new(),
            query: String::new(),
            tag_only: false,
            category: Category::All,
            selected: 0,
            input,
            scroll: UniformListScrollHandle::new(),
            overlay: Overlay::None,
            tags_info: HashMap::new(),
            tag_colors: HashMap::new(),
            shared,
            visible: false,
            pinned_mode: config.pinned,
            pasting: false,
            light: config.light,
            hotkey_label: config.hotkey_label,
            data_dir: config.data_dir,
            paste_status: None,
            status_hint: None,
            width: config.width,
            height: config.height,
            page_size: 100,
            loaded_db_rows: 0,
            has_more: false,
            loading: false,
            pending_reload: false,
            request_epoch: 0,
            counters: EventCounters::default(),
            ops_tx,
            extensions,
            smoke_mode: config.smoke,
            thumbnails: HashMap::new(),
            pending_thumbnails: HashSet::new(),
            _activation_sub: Some(activation_sub),
            _input_sub: Some(input_sub),
        };
        this.request_tags_info();
        this.request_list();
        let _ = this.ops_tx.send(OpRequest::GetSettings);

        // Position at the cursor and show on startup.
        cx.defer_in(window, move |this, window, cx| {
            this.show_panel(window, cx);
        });
        this
    }

    pub fn request_tags_info(&mut self) {
        let _ = self.ops_tx.send(OpRequest::TagsInfo);
    }

    // ------------------------------------------------------------------
    // Win32/UI message entry
    // ------------------------------------------------------------------

    pub fn handle_ui_msg(&mut self, msg: UiMsg, window: &mut Window, cx: &mut Context<Self>) {
        match msg {
            UiMsg::Core(event) => self.handle_core_event(event, window, cx),
            UiMsg::Win(event) => self.handle_win_event(event, window, cx),
            UiMsg::Op(reply) => self.handle_op_reply(reply, window, cx),
        }
    }

    fn handle_core_event(&mut self, event: tiez_core::Event, window: &mut Window, cx: &mut Context<Self>) {
        use tiez_core::Event as E;
        match event {
            E::ClipboardUpdated(entry) => {
                self.counters.clipboard_updated += 1;
                self.upsert_entry(entry, cx);
            }
            E::ClipboardRemoved(id) => {
                self.counters.clipboard_removed += 1;
                self.remove_entry(id, cx);
            }
            E::ClipboardChanged => {
                self.counters.clipboard_changed += 1;
                // Broader change (dedup, pin reorder, sync): refresh view.
                self.request_list();
            }
            E::SettingsChanged { appearance } => {
                if appearance {
                    self.counters.settings_appearance += 1;
                }
                // Extensions keep cloud, transfer, and emoji keys. Reading does not write.
                let _ = self.ops_tx.send(OpRequest::GetSettings);
            }
            E::QueueFinished => {
                self.counters.queue_finished = true;
                self.paste_status = Some("粘贴队列完成".into());
            }
            E::QueueItemPasted(id) => {
                self.counters.queue_item_pasted = Some(id);
            }
            E::PlaySound(_) => {}
            E::SyncRequested => {
                // Remote apply publishes this too. The guard stays set until the
                // UI applies the sync reply, which is queued after those events.
                if !crate::extensions::cloud_apply_active() {
                    crate::extensions::request_cloud_soon();
                    if self.extensions.booted {
                        let _ = self.ops_tx.send(OpRequest::Ext(crate::extensions::Request::Pulse));
                    }
                }
            }
        }
        let _ = window;
    }

    fn handle_win_event(&mut self, event: WinEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            WinEvent::HotkeyToggle => {
                if self.visible {
                    self.hide_panel(cx);
                } else {
                    self.show_panel(window, cx);
                }
            }
            WinEvent::HotkeyReady { label, ok } => {
                self.status_hint = Some(if ok {
                    format!("热键已注册: {label}")
                } else {
                    "全局热键注册失败（可能被生产版 TieZ 占用）".into()
                });
                self.hotkey_label = label;
            }
            WinEvent::PanelHidden => {
                // Core-initiated hide (paste flow): mirror the state so the
                // next hotkey toggle shows instead of hides.
                self.visible = false;
                self.pasting = false;
                cx.notify();
            }
            WinEvent::ResetNav => {
                // TieZ clears navigation state after paste.
                self.selected = 0;
                self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
    }

    // ------------------------------------------------------------------
    // List state
    // ------------------------------------------------------------------

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        self.query = self.input.read(cx).value().to_string();
        self.selected = 0;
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
    fn finish_load(&mut self) {
        self.loading = false;
        if self.pending_reload {
            self.pending_reload = false;
            self.request_list();
        }
    }

    /// Request the view's data source from the ops worker.
    pub fn request_list(&mut self) {
        if self.loading {
            self.pending_reload = true;
            return;
        }
        self.loading = true;
        self.request_epoch += 1;
        let epoch = self.request_epoch;
        let req = if !self.query.is_empty() {
            OpRequest::Search {
                term: self.query.clone(),
                limit: 500,
                tag_only: self.tag_only,
                epoch,
            }
        } else if let Category::Tag(tag) = &self.category {
            OpRequest::TagItems { tag: tag.clone(), epoch }
        } else if self.category == Category::Pinned {
            // Pinned rows are few; load a generous prefix and filter locally.
            OpRequest::LoadHistory { limit: 1000, offset: 0, content_type: None, epoch }
        } else {
            OpRequest::LoadHistory {
                limit: self.loaded_db_rows.max(self.page_size),
                offset: 0,
                content_type: self.category.content_type(),
                epoch,
            }
        };
        let _ = self.ops_tx.send(req);
    }

    fn apply_entries(&mut self, entries: Vec<ClipboardEntry>, keep_id: Option<i64>, cx: &mut Context<Self>) {
        self.entries = entries;
        self.recompute_filtered();
        self.restore_selection(keep_id);
        cx.notify();
    }

    /// Category client-filter over the server-provided rows.
    fn recompute_filtered(&mut self) {
        let category = self.category.clone();
        self.filtered = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| match &category {
                Category::All | Category::Text | Category::RichText | Category::Image
                | Category::Url | Category::Code | Category::File | Category::Video => {
                    // Server already constrained the type for typed
                    // categories; the local check keeps event upserts honest.
                    match category.content_type() {
                        Some(t) => e.content_type == t,
                        None => true,
                    }
                }
                Category::Pinned => e.is_pinned,
                Category::Tag(name) => e.tags.iter().any(|t| t == name),
            })
            .map(|(i, _)| i)
            .collect();
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }
    }

    fn restore_selection(&mut self, keep_id: Option<i64>) {
        if let Some(id) = keep_id {
            if let Some(pos) = self.filtered.iter().position(|&i| self.entries[i].id == id) {
                self.selected = pos;
                self.scroll.scroll_to_item(pos, ScrollStrategy::Nearest);
                return;
            }
        }
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len().saturating_sub(1);
        }
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
    }

    fn selected_entry(&self) -> Option<&ClipboardEntry> {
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

    fn upsert_entry(&mut self, entry: ClipboardEntry, cx: &mut Context<Self>) {
        // Server-owned result sets (search / tag filter) refresh wholesale.
        if !self.query.is_empty() {
            self.request_list();
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.id == entry.id) {
            self.entries[pos] = entry.clone();
        } else {
            self.entries.push(entry);
        }
        self.entries.sort_by(Self::entry_less);
        self.recompute_filtered();
        cx.notify();
    }

    fn remove_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.entries.iter().any(|e| e.id == id) {
            self.entries.retain(|e| e.id != id);
            self.recompute_filtered();
            cx.notify();
        }
        // Note: pinned mode auto-hide session entries may not be loaded;
        // a missing id is a no-op (Tauri behaves the same).
    }

    // ------------------------------------------------------------------
    // Op replies
    // ------------------------------------------------------------------

    pub fn handle_op_reply(&mut self, reply: OpReply, window: &mut Window, cx: &mut Context<Self>) {
        match reply {
            OpReply::History { entries, limit, offset: _, content_type: _, db_rows, epoch, error } => {
                // Drop replies that predate a newer request: they would wipe
                // event-driven upserts with an outdated page.
                if epoch != self.request_epoch {
                    return;
                }
                self.finish_load();
                if let Some(e) = error {
                    self.status_hint = Some(format!("加载失败: {e}"));
                    cx.notify();
                    return;
                }
                self.loaded_db_rows = if db_rows as i32 >= limit { limit } else { db_rows as i32 };
                self.has_more = db_rows as i32 >= limit;
                let keep = self.selected_entry_id();
                self.apply_entries(entries, keep, cx);
            }
            OpReply::SearchDone { entries, term, tag_only, epoch, error } => {
                if epoch != self.request_epoch {
                    return; // stale
                }
                self.finish_load();
                if let Some(e) = error {
                    self.status_hint = Some(format!("搜索失败: {e}"));
                    cx.notify();
                    return;
                }
                if term != self.query || tag_only != self.tag_only {
                    return; // stale (category changed mid-flight)
                }
                let keep = self.selected_entry_id();
                self.apply_entries(entries, keep, cx);
            }
            OpReply::TagItemsDone { tag, entries, epoch, error } => {
                if epoch != self.request_epoch {
                    return; // stale
                }
                self.finish_load();
                if let Some(e) = error {
                    self.status_hint = Some(format!("标签筛选失败: {e}"));
                    cx.notify();
                    return;
                }
                if !matches!(&self.category, Category::Tag(t) if *t == tag) || !self.query.is_empty() {
                    return; // stale
                }
                let keep = self.selected_entry_id();
                self.apply_entries(entries, keep, cx);
            }
            OpReply::ContentDone { id, text, error } => {
                if let Overlay::Detail { entry_id, .. } = &self.overlay {
                    if *entry_id == id {
                        let text = if let Some(e) = error {
                            format!("读取全文失败: {e}")
                        } else {
                            text
                        };
                        self.overlay = Overlay::Detail { entry_id: id, loading: false, text };
                        cx.notify();
                    }
                }
            }
            OpReply::PinDone { old_id, new_id, pinned: _, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("置顶失败: {e}"));
                    cx.notify();
                    return;
                }
                // Session rows persist to a new positive ID: track it.
                if new_id != old_id {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.id == old_id) {
                        e.id = new_id;
                    }
                    if let Overlay::TagEditor { entry_id, .. } = &mut self.overlay {
                        if *entry_id == old_id {
                            *entry_id = new_id;
                        }
                    }
                    if let Overlay::Detail { entry_id, .. } = &mut self.overlay {
                        if *entry_id == old_id {
                            *entry_id = new_id;
                        }
                    }
                }
                self.request_list();
            }
            OpReply::TagsDone { old_id, new_id, tags: _, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("保存标签失败: {e}"));
                    cx.notify();
                    return;
                }
                if new_id != old_id {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.id == old_id) {
                        e.id = new_id;
                    }
                }
                if let Overlay::TagEditor { entry_id, .. } = &mut self.overlay {
                    if *entry_id == old_id {
                        *entry_id = new_id;
                    }
                }
                self.overlay = Overlay::None;
                self.request_tags_info();
                self.request_list();
                self.status_hint = Some("标签已保存".into());
            }
            OpReply::ReorderDone { error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("排序失败: {e}"));
                }
                // update_pinned_order publishes ClipboardChanged → reload.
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
            OpReply::SettingSaved { key, value, error } => {
                if let Some(e) = error {
                    self.status_hint = Some(format!("保存设置失败: {e}"));
                } else if key == "app.color_mode" {
                    // Event loop will confirm via SettingsChanged; apply now.
                    self.apply_color_mode(&value, window, cx);
                }
                cx.notify();
            }
            OpReply::Settings(map) => {
                if let Some(mode) = map.get("app.color_mode") {
                    self.apply_color_mode(mode, window, cx);
                }
                self.extensions.ingest(&map);
                if !self.extensions.booted && !self.smoke_mode {
                    self.extensions.booted = true;
                    let _ = self.ops_tx.send(OpRequest::Ext(crate::extensions::Request::Boot));
                }
                cx.notify();
            }
            OpReply::Ext(reply) => {
                let (hint, reload) = self.extensions.apply(reply);
                if let Some(hint) = hint {
                    self.status_hint = Some(hint);
                }
                if reload {
                    self.request_list();
                }
                cx.notify();
            }
            OpReply::Injected { kind, error } => {
                self.status_hint = Some(match error {
                    None => format!("已注入 {kind} 条目"),
                    Some(e) => format!("注入失败: {e}"),
                });
                cx.notify();
            }
            OpReply::PasteDone { entry_id, rich, error } => {
                self.pasting = false;
                match error {
                    None => {
                        self.paste_status = Some(if rich {
                            format!("已粘贴富文本条目 #{entry_id}")
                        } else {
                            format!("已粘贴纯文本条目 #{entry_id}")
                        });
                    }
                    Some(e) => self.paste_status = Some(format!("粘贴失败: {e}")),
                }
                cx.notify();
            }
        }
    }

    fn apply_color_mode(&mut self, mode: &str, window: &mut Window, cx: &mut Context<Self>) {
        let want_light = match mode {
            "light" => true,
            "dark" => false,
            _ => return, // "system" handled at startup only
        };
        if want_light != self.light {
            self.light = want_light;
            let m = if want_light { ThemeMode::Light } else { ThemeMode::Dark };
            Theme::change(m, Some(window), cx);
            cx.notify();
        }
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    pub fn on_select_next(&mut self, _: &SelectNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, cx);
    }

    pub fn on_select_prev(&mut self, _: &SelectPrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, cx);
    }

    pub fn on_page_prev(&mut self, _: &PagePrev, _w: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-8, cx);
    }

    pub fn on_page_next(&mut self, _: &PageNext, _w: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(8, cx);
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.filtered.is_empty() {
            return;
        }
        let len = self.filtered.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1) as usize;
        self.selected = next;
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        // Incremental loading: extend the window when nearing the bottom.
        if self.has_more
            && !self.loading
            && self.query.is_empty()
            && !matches!(self.category, Category::Pinned | Category::Tag(_))
            && next + 5 >= self.filtered.len()
        {
            self.loaded_db_rows += self.page_size;
            self.request_list();
        }
        cx.notify();
    }

    /// Enter: overlay-aware primary action.
    pub fn on_paste_selected(&mut self, _: &PasteSelected, window: &mut Window, cx: &mut Context<Self>) {
        if self.extensions.lane.is_some() {
            self.commit_extension_draft(window, cx);
            return;
        }
        match &self.overlay {
            Overlay::TagEditor { entry_id, tags, input } => {
                let mut tags = tags.clone();
                let new_tag = input.read(cx).value().trim().to_string();
                if !new_tag.is_empty() && !tags.contains(&new_tag) {
                    tags.push(new_tag);
                }
                let entry_id = *entry_id;
                let _ = self.ops_tx.send(OpRequest::SetTags { id: entry_id, tags });
                self.status_hint = Some("正在保存标签…".into());
                cx.notify();
            }
            Overlay::ConfirmClear => {
                let _ = self.ops_tx.send(OpRequest::ClearHistory);
                self.status_hint = Some("正在清空历史…".into());
                cx.notify();
            }
            Overlay::Detail { .. } | Overlay::None => self.paste_selected(true, window, cx),
        }
    }

    /// Shift+Enter: plain-text paste of the selected entry (rich=false).
    pub fn on_paste_selected_plain(&mut self, _: &PasteSelectedPlain, window: &mut Window, cx: &mut Context<Self>) {
        if self.extensions.lane.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::None) {
            self.paste_selected(false, window, cx);
        }
    }

    pub fn paste_selected(&mut self, rich: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        // Single-flight: ignore re-trigger while a paste is in flight.
        if self.pasting {
            return;
        }
        self.pasting = true;
        self.paste_status = Some("正在粘贴…".into());
        let _ = self.ops_tx.send(OpRequest::PasteEntry { entry, rich });
        cx.notify();
    }

    /// Esc: close overlay → clear query → hide.
    pub fn on_dismiss(&mut self, _: &DismissPanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.extensions.lane.is_some() {
            self.extensions.close();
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
            self.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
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
        self.apply_color_mode(next, window, cx);
    }

    pub fn on_toggle_pin_mode(&mut self, _: &TogglePinModeAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.pinned_mode = !self.pinned_mode;
        self.shared
            .pinned
            .store(self.pinned_mode, std::sync::atomic::Ordering::SeqCst);
        #[cfg(windows)]
        if self.visible {
            win32::set_noactivate(win32::HWND(self.shared.hwnd() as *mut _), self.pinned_mode);
        }
        self.status_hint = Some(if self.pinned_mode {
            "钉住模式：呼出不抢焦点、不失焦隐藏；点击搜索框可临时激活输入".into()
        } else {
            "激活模式：呼出即聚焦，失焦自动隐藏".into()
        });
        cx.notify();
    }

    pub fn on_toggle_tag_only(&mut self, _: &ToggleTagOnlyAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.tag_only = !self.tag_only;
        self.selected = 0;
        self.request_list();
        cx.notify();
    }

    pub fn on_pin_selected(&mut self, _: &PinSelectedAct, _w: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry().cloned() else { return };
        let _ = self.ops_tx.send(OpRequest::Pin { id: entry.id, pinned: !entry.is_pinned });
        cx.notify();
    }

    pub fn on_delete_selected(&mut self, _: &DeleteSelectedAct, _w: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_entry_id() {
            let _ = self.ops_tx.send(OpRequest::Delete { id });
        }
        cx.notify();
    }

    pub fn on_tag_editor(&mut self, _: &TagEditorAct, window: &mut Window, cx: &mut Context<Self>) {
        if let Overlay::TagEditor { .. } = &self.overlay {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else { return };
        let editor_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("新标签名，回车应用 / new tag…")
        });
        self.overlay = Overlay::TagEditor {
            entry_id: entry.id,
            tags: entry.tags.clone(),
            input: editor_input.clone(),
        };
        editor_input.focus_handle(cx).focus(window, cx);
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
        let Some(entry) = self.selected_entry().cloned() else { return };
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
        let _ = self.ops_tx.send(OpRequest::ReorderPins { orders });
        self.status_hint = Some("正在更新置顶顺序…".into());
        cx.notify();
    }

    pub fn on_move_pinned_up(&mut self, _: &MovePinnedUpAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.on_move_pinned(true, cx);
    }

    pub fn on_move_pinned_down(&mut self, _: &MovePinnedDownAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.on_move_pinned(false, cx);
    }

    pub fn on_open_detail(&mut self, _: &OpenDetailAct, _w: &mut Window, cx: &mut Context<Self>) {
        if let Overlay::Detail { .. } = &self.overlay {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else { return };
        self.overlay = Overlay::Detail { entry_id: entry.id, loading: true, text: String::new() };
        if entry.content_type != "image" {
            let _ = self.ops_tx.send(OpRequest::Content { id: entry.id });
        }
        cx.notify();
    }

    pub fn on_request_clear_history(&mut self, _: &RequestClearHistoryAct, _w: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::ConfirmClear;
        cx.notify();
    }

    pub fn toggle_lane(&mut self, lane: crate::extensions::Lane, cx: &mut Context<Self>) {
        if self.extensions.lane == Some(lane) {
            self.extensions.close();
        } else {
            self.extensions.open(lane);
            self.overlay = Overlay::None;
        }
        self.status_hint = None;
        cx.notify();
    }

    pub fn post_ext(&mut self, request: crate::extensions::Request) {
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
        self.extensions.transfer.enabled = enabled;
        self.post_ext(crate::extensions::Request::TransferToggle { enabled, port });
        cx.notify();
    }

    pub fn set_emoji_tab(&mut self, tab: &str, cx: &mut Context<Self>) {
        self.extensions.emoji_tab = tab.to_string();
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
        self.extensions.editing = Some(field);
        self.extensions.draft.update(cx, |input, cx| {
            input.set_masked(masked, window, cx);
            input.set_value(value, window, cx);
        });
        self.extensions.draft.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn commit_extension_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.extensions.editing else {
            return;
        };
        let value = self.extensions.draft.read(cx).value().to_string();
        self.extensions.editing = None;
        self.extensions.draft.update(cx, |input, cx| {
            input.set_masked(false, window, cx);
            input.set_value("", window, cx);
        });
        if matches!(
            field,
            crate::extensions::Field::TransferChat
                | crate::extensions::Field::TransferFile
                | crate::extensions::Field::EmojiPath
                | crate::extensions::Field::RelayKey
        ) && value.trim().is_empty()
        {
            self.status_hint = Some("内容为空，未提交".into());
            cx.notify();
            return;
        }
        match field {
            crate::extensions::Field::TransferChat => {
                self.post_ext(crate::extensions::Request::TransferSend { text: value });
            }
            crate::extensions::Field::TransferFile => {
                self.post_ext(crate::extensions::Request::TransferShare { path: value });
            }
            crate::extensions::Field::EmojiPath => {
                self.post_ext(crate::extensions::Request::EmojiAdd { path: value });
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
        self.extensions.editing = Some(field);
        self.extensions.draft.update(cx, |input, cx| {
            input.set_masked(false, window, cx);
            input.set_value(text, window, cx);
        });
        self.extensions.draft.focus_handle(cx).focus(window, cx);
        self.status_hint = Some("已填入路径，按 Enter 才会读取或发送".into());
        cx.notify();
    }

    pub fn cancel_extension_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.editing = None;
        self.extensions.draft.update(cx, |input, cx| {
            input.set_masked(false, window, cx);
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    pub fn recognize_image(&mut self, id: i64, force: bool, cx: &mut Context<Self>) {
        self.extensions.ocr.loading = true;
        self.extensions.ocr.entry_id = id;
        self.extensions.ocr.error = None;
        self.extensions.lane = Some(crate::extensions::Lane::Ocr);
        self.overlay = Overlay::None;
        self.post_ext(crate::extensions::Request::Ocr { id, force });
        self.status_hint = Some("正在本地识别…".into());
        cx.notify();
    }

    pub fn recognize_selected(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            self.status_hint = Some("请选择图片".into());
            cx.notify();
            return;
        };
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

    // ------------------------------------------------------------------
    // Panel lifecycle
    // ------------------------------------------------------------------

    pub fn show_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = self.shared.hwnd();
        if hwnd == 0 {
            return;
        }
        #[cfg(windows)]
        win32::show_panel_near_cursor(
            win32::HWND(hwnd as *mut _),
            self.width as i32,
            self.height as i32,
            !self.pinned_mode,
        );
        self.visible = true;
        // Fresh summon: reset the previous search (TieZ keeps the query only
        // while the panel stays open).
        if !self.query.is_empty() {
            self.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if !self.pinned_mode {
            // A single SetForegroundWindow can be denied when our process
            // does not own the foreground (e.g. summoned while another app's
            // window holds it); retry until the panel actually owns it, or
            // keyboard input would go to whatever window does.
            #[cfg(windows)]
            win32::ensure_panel_foreground(win32::HWND(hwnd as *mut _), 10);
            self.input.focus_handle(cx).focus(window, cx);
        }
        self.request_list();
        cx.notify();
    }

    pub fn hide_panel(&mut self, cx: &mut Context<Self>) {
        let hwnd = self.shared.hwnd();
        if hwnd == 0 {
            return;
        }
        #[cfg(windows)]
        win32::hide_panel_window(win32::HWND(hwnd as *mut _));
        self.shared.focused.store(false, std::sync::atomic::Ordering::SeqCst);
        self.visible = false;
        cx.notify();
    }

    /// Pinned mode: clicking the search box temporarily activates the panel
    /// so keyboard/IME input can reach it (single-focus model limitation).
    pub fn activate_for_input(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if self.pinned_mode {
            let hwnd = self.shared.hwnd();
            if hwnd != 0 {
                win32::activate_panel(win32::HWND(hwnd as *mut _));
            }
        }
        let _ = cx;
    }

    pub fn status_line(&self) -> String {
        if let Some(s) = &self.paste_status {
            return s.clone();
        }
        let search_mode = if self.tag_only { "仅标签" } else { "全部字段" };
        format!(
            "{}/{} · {} · 热键 {}",
            self.selected + 1,
            self.filtered.len(),
            search_mode,
            self.hotkey_label
        )
    }

    // ------------------------------------------------------------------
    // Thumbnails (lazy, background decode)
    // ------------------------------------------------------------------

    pub fn ensure_thumbnail(&mut self, entry_index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(entry_index) else { return };
        if entry.content_type != "image"
            || self.thumbnails.contains_key(&entry.id)
            || self.pending_thumbnails.contains(&entry.id)
        {
            return;
        }
        let path = entry.content.clone();
        if std::path::Path::new(&path).is_file() {
            self.pending_thumbnails.insert(entry.id);
            let id = entry.id;
            cx.spawn(async move |this, cx| {
                let decoded = ui::decode_thumbnail(&path);
                let _ = this.update(cx, |this, cx| {
                    this.pending_thumbnails.remove(&id);
                    if let Some(img) = decoded {
                        this.thumbnails.insert(id, img);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(crate) fn thumbnail(&self, id: i64) -> Option<&Arc<gpui::RenderImage>> {
        self.thumbnails.get(&id)
    }
}

fn hwnd_of(window: &Window) -> Option<isize> {
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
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
