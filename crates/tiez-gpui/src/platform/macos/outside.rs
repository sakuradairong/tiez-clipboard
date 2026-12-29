use super::HWND;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask};
use std::ptr::NonNull;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button { Left, Right, Middle }

#[derive(Clone, Copy, Debug)]
pub struct Press {
    pub time: u32,
    pub button: Button,
    pub x: i32,
    pub y: i32,
}

impl Press {
    pub fn matches_tray(self, down: Self, up: Self) -> bool {
        self.button == Button::Left
            && down.button == Button::Left
            && up.button == Button::Left
            && down.time == self.time
            && up.time.wrapping_sub(down.time) < 10_000
            && self.x == down.x
            && self.y == down.y
            && down.x.abs_diff(up.x) <= 8
            && down.y.abs_diff(up.y) <= 8
    }
}

static EPOCH: AtomicU32 = AtomicU32::new(0);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static MONITOR: Mutex<usize> = Mutex::new(0);

pub fn watch(visible: bool, ui: smol::channel::Sender<crate::UiMsg>) -> u32 {
    let epoch = EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1).max(1);
    VISIBLE.store(visible, Ordering::Release);
    if !visible {
        if let Ok(mut slot) = MONITOR.lock() {
            if *slot != 0 {
                let monitor = unsafe { Retained::<AnyObject>::retain(*slot as *mut AnyObject) };
                if let Some(monitor) = monitor {
                    unsafe { NSEvent::removeMonitor(&monitor); }
                }
                *slot = 0;
            }
        }
        return epoch;
    }
    if MONITOR.lock().ok().is_some_and(|slot| *slot != 0) {
        return epoch;
    }
    let sender = ui.clone();
    let block = RcBlock::new(move |event: NonNull<NSEvent>| {
        if !VISIBLE.load(Ordering::Acquire) { return; }
        let event = unsafe { event.as_ref() };
        let Some((x, y)) = crate::win32::cursor_point() else { return; };
        let button = match event.r#type() {
            objc2_app_kit::NSEventType::RightMouseDown => Button::Right,
            objc2_app_kit::NSEventType::OtherMouseDown => Button::Middle,
            _ => Button::Left,
        };
        let press = Press {
            time: (event.timestamp() * 1000.0) as u32,
            button, x, y,
        };
        let _ = sender.try_send(crate::UiMsg::Win(crate::WinEvent::MousePress {
            epoch: EPOCH.load(Ordering::Acquire),
            press,
        }));
    });
    let mask = NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
    if let Some(monitor) = unsafe { NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &block) } {
        if let Ok(mut slot) = MONITOR.lock() { *slot = Retained::into_raw(monitor) as usize; }
    } else {
        let _ = ui.try_send(crate::UiMsg::Win(crate::WinEvent::MouseUnavailable { epoch }));
    }
    epoch
}

pub fn foreground_changed(hwnd: HWND, editing: bool) -> bool {
    !editing && !crate::win32::panel_is_foreground(hwnd)
}

pub fn external(hwnd: HWND, x: i32, y: i32, editing: bool) -> bool {
    if editing { return false; }
    let Some((left, top, width, height)) = crate::win32::window_rect(hwnd) else { return true; };
    x < left || y < top || x >= left + width || y >= top + height
}

pub fn taskbar_at(_x: i32, _y: i32) -> bool { false }
