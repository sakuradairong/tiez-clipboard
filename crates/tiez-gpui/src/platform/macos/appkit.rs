//! AppKit helpers. Never replace GPUI's NSWindowDelegate.
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSEvent, NSPanel, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior,
    NSFloatingWindowLevel, NSPopUpMenuWindowLevel,
};
use objc2_foundation::{NSPoint, NSRect};

use super::HWND;

pub fn window(hwnd: HWND) -> Option<Retained<NSWindow>> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        let view = &*(hwnd.0 as *const NSView);
        view.window()
    }
}

pub fn primary_height() -> f64 {
    let Some(mtm) = MainThreadMarker::new() else { return 900. };
    NSScreen::screens(mtm)
        .firstObject()
        .map(|screen| screen.frame().size.height)
        .unwrap_or(900.)
}

pub fn to_top_left(x: f64, y_bottom: f64, height: f64) -> (i32, i32) {
    let top = primary_height() - y_bottom - height;
    (x.round() as i32, top.round() as i32)
}

pub fn to_appkit_origin(x: i32, y_top: i32, height: i32) -> NSPoint {
    NSPoint {
        x: f64::from(x),
        y: primary_height() - f64::from(y_top) - f64::from(height),
    }
}

pub fn cursor_top_left() -> Option<(i32, i32)> {
    let point = NSEvent::mouseLocation();
    Some(to_top_left(point.x, point.y, 0.))
}

pub fn screen_work_areas() -> Vec<(usize, (i32, i32, i32, i32))> {
    let Some(mtm) = MainThreadMarker::new() else { return Vec::new(); };
    NSScreen::screens(mtm)
        .iter()
        .enumerate()
        .map(|(index, screen)| {
            let frame = screen.visibleFrame();
            let (left, top) = to_top_left(frame.origin.x, frame.origin.y, frame.size.height);
            (
                index + 1,
                (
                    left,
                    top,
                    left + frame.size.width.round() as i32,
                    top + frame.size.height.round() as i32,
                ),
            )
        })
        .collect()
}

pub fn monitor_at(x: i32, y: i32) -> Option<(usize, (i32, i32, i32, i32))> {
    screen_work_areas().into_iter().find(|(_, (l, t, r, b))| {
        x >= *l && x < *r && y >= *t && y < *b
    }).or_else(|| screen_work_areas().into_iter().next())
}

pub fn configure_panel(window: &NSWindow) {
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    window.setLevel(NSPopUpMenuWindowLevel.max(NSFloatingWindowLevel));
    if let Some(panel) = window.downcast_ref::<NSPanel>() {
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
    }
}

pub fn prefers_light() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return true; };
    let appearance = NSApplication::sharedApplication(mtm).effectiveAppearance();
    let name = appearance.name();
    !name.to_string().to_ascii_lowercase().contains("dark")
}

pub fn frame_top_left(window: &NSWindow) -> (i32, i32, i32, i32) {
    let frame: NSRect = window.frame();
    let (x, y) = to_top_left(frame.origin.x, frame.origin.y, frame.size.height);
    (x, y, frame.size.width.round() as i32, frame.size.height.round() as i32)
}
