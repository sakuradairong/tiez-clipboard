//! Dock by hiding the existing passive panel. Never position a partially
//! visible swap chain outside the work area or on an adjacent monitor.
use super::*;
use std::time::{Duration, Instant};
use tiez_core::services::clipboard_ops::ParkedText;
#[cfg(windows)]
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONULL},
    UI::WindowsAndMessaging::GetCursorPos,
};
#[cfg(not(windows))]
#[derive(Clone, Copy, Default)]
struct POINT { x: i32, y: i32 }
#[cfg(not(windows))]
type HMONITOR = usize;

type Rect = (i32, i32, i32, i32);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side { Top, Left, Right }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Position {
    area: Rect,
    panel: Rect,
    side: Side,
}

fn monitor(point: POINT) -> Option<(HMONITOR, Rect)> {
    #[cfg(target_os = "macos")]
    {
        return crate::win32::monitor_at(point.x, point.y);
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = point;
        return None;
    }
    #[cfg(windows)]
    {
    let handle = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if handle.0.is_null() || !unsafe { GetMonitorInfoW(handle, &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcWork;
    (r.right > r.left && r.bottom > r.top).then_some((handle, (r.left, r.top, r.right, r.bottom)))
    }
}

fn center((l, t, r, b): Rect) -> POINT {
    POINT { x: l.midpoint(r), y: t.midpoint(b) }
}

fn cursor_pos(point: &mut POINT) -> Result<(), ()> {
    #[cfg(windows)]
    {
        unsafe { GetCursorPos(point) }.map_err(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        let (x, y) = crate::win32::cursor_point().ok_or(())?;
        point.x = x;
        point.y = y;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = point;
        Err(())
    }
}

impl Position {
    fn new(panel: Rect) -> Option<Self> {
        let (l, t, r, b) = panel;
        let (_, area @ (left, top, right, bottom)) = monitor(center(panel))?;
        // A straddling or off-screen panel has no unambiguous edge.
        if l < left || t < top || r > right || b > bottom || r <= l || b <= t { return None; }
        let side = if t - top <= 5 { Side::Top }
            else if l - left <= 5 { Side::Left }
            else if right - r <= 5 { Side::Right }
            else { return None; };
        Some(Self { area, panel, side })
    }

    fn hovered(self, p: POINT) -> bool {
        let (l, t, r, b) = self.panel;
        let (left, top, right, _) = self.area;
        let hit = match self.side {
            Side::Top => (top..top + 4).contains(&p.y) && (l..r).contains(&p.x),
            Side::Left => (left..left + 4).contains(&p.x) && (t..b).contains(&p.y),
            Side::Right => (right - 4..right).contains(&p.x) && (t..b).contains(&p.y),
        };
        hit && monitor(p).is_some_and(|(_, area)| area == self.area)
    }
}

#[derive(Default)]
pub(super) struct Docking {
    task: Option<gpui::Task<()>>,
    digits: bool,
    position: Option<Position>,
    entered: Option<Position>,
    since: Option<Instant>,
    ticket: u64,
    armed: Option<Instant>,
    rows: Vec<Option<(ListTarget, ParkedText)>>,
}

const MAX_ARMED: Duration = Duration::from_secs(300);

impl Docking {
    pub(super) fn disarm(&mut self) {
        self.rows.clear();
        if self.armed.take().is_some() {
            win32::hotkeys::edge_keys(self.ticket, "", 0);
            self.ticket = self.ticket.wrapping_add(1);
        }
    }

    pub(super) fn parked(&self) -> bool { self.position.is_some() }

    pub(super) fn reset(&mut self) {
        self.disarm();
        self.entered = None;
        self.position = None;
        self.since = None;
    }

    pub(super) fn restore(&self, hwnd: win32::HWND, width: i32, height: i32) -> bool {
        let Some(position) = self.position else { return false; };
        let Some((handle, area)) = monitor(center(position.panel)) else { return false; };
        let (left, top, right, bottom) = area;
        if position.area != area { return false; }
        let (w, h) = win32::logical_size_on_monitor(hwnd, handle, width, height);
        if w > right - left || h > bottom - top { return false; }
        let x = match position.side {
            Side::Left => left,
            Side::Right => right - w,
            Side::Top => position.panel.0.clamp(left, right - w),
        };
        let y = if position.side == Side::Top { top } else { position.panel.1.clamp(top, bottom - h) };
        win32::show_panel_at(hwnd, x, y, w, h, false)
    }
}

impl Drop for Docking {
    fn drop(&mut self) { self.disarm(); }
}

impl PanelModel {
    pub(super) fn configure_docking(
        &mut self, map: &HashMap<String, String>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let enabled = |k| map.get(k).is_some_and(|v| v == "true");
        self.edge.digits = enabled("app.gpui_parked_digits")
            && matches!(self.options.quick.as_str(), "ctrl" | "alt");
        if !self.edge.digits { self.edge.disarm(); }
        if !enabled("app.edge_docking") {
            self.edge.task = None;
            if self.edge.parked() && !self.desktop.quitting { self.show_panel(window, cx); }
            self.edge.reset();
        } else if self.edge.task.is_none() {
            self.edge.task = Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                if this.update_in(cx, |m, window, cx| m.dock_tick(window, cx)).is_err() { break; }
            }));
        }
    }

    fn digit_row(&self, row: usize) -> Option<(ListTarget, ParkedText)> {
        if !self.edge.digits || self.loading || self.pending_reload || !self.selection_ready()
            || self.search_incomplete || self.pin_reorder_pending { return None; }
        let item = self.entries.get(*self.filtered.get(row)?)?;
        Some((self.list_target(item.id)?, ParkedText::from_panel(item)?))
    }

    pub(super) fn edge_item(&self, ticket: u64, row: usize) -> Option<ParkedText> {
        if self.visible || !self.pinned_mode || !self.edge.parked() || self.edge.ticket != ticket
            || self.edge.armed?.elapsed() >= MAX_ARMED || crate::extensions::shutdown::requested()
        { return None; }
        let expected = self.edge.rows.get(row)?.as_ref()?;
        let current = self.digit_row(row)?;
        (expected == &current).then_some(current.1)
    }

    fn dock_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pinned_mode || self.desktop.quitting || crate::extensions::shutdown::requested() {
            self.edge.reset();
            return;
        }
        if self.edge.armed.is_some_and(|time| time.elapsed() >= MAX_ARMED) { self.edge.disarm(); }
        if !self.visible && !self.edge.parked() { return; }
        let hwnd = win32::HWND(self.shared.hwnd() as *mut _);
        let mut p = POINT::default();
        if hwnd.is_invalid() || self.pasting || self.settings_open || self.desktop.open
            || self.extensions.lane.is_some() || self.editing_panel || self.editing_target.is_some()
            || self.pin_drag_source.is_some() || self.file_picker_active || !self.list_shortcuts_enabled()
            || cx.has_active_drag() || win32::drag_input_held() || self.input_is_composing(window, cx)
            || self.input.read(cx).is_composing() || win32::panel_is_foreground(hwnd)
            || cursor_pos(&mut p).is_err()
        {
            self.edge.since = None;
            self.edge.disarm();
            return;
        }
        if let Some(position) = self.edge.position {
            if !monitor(center(position.panel)).is_some_and(|(_, area)| area == position.area) {
                self.edge.reset();
            } else if !position.hovered(p) {
                self.edge.since = None;
            } else if self.edge.since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(180) {
                self.show_panel(window, cx);
            }
            return;
        }
        let Some(position) = win32::window_rect(hwnd).and_then(Position::new) else {
            self.edge.reset();
            return;
        };
        let (l, t, r, b) = position.panel;
        if (l..r).contains(&p.x) && (t..b).contains(&p.y) {
            self.edge.entered = Some(position);
            self.edge.since = None;
        } else if self.edge.entered != Some(position) || position.hovered(p)
            || !self.desktop.can_hide_panel() || !win32::outside::external(hwnd, p.x, p.y, false)
        {
            self.edge.since = None;
        } else if self.edge.since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(350) {
            let ready = self.edge.digits && self.input.read(cx).value().as_ref() == self.query.as_str();
            self.hide_panel(cx);
            if self.visible { return; }
            self.edge.position = Some(position);
            if ready {
                self.edge.rows = (0..9).map(|row| self.digit_row(row)).collect();
                let mut mask = 0;
                for (row, item) in self.edge.rows.iter().enumerate() {
                    if item.is_some() { mask |= 1 << row; }
                }
                if mask != 0 {
                    self.edge.armed = Some(Instant::now());
                    win32::hotkeys::edge_keys(self.edge.ticket, &self.options.quick, mask);
                }
            }
        }
    }
}
