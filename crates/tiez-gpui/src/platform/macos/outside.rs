use super::HWND;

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

pub fn watch(_visible: bool, _ui: smol::channel::Sender<crate::UiMsg>) -> u32 { 0 }
pub fn foreground_changed(_hwnd: HWND, _editing: bool) -> bool { false }
pub fn external(_hwnd: HWND, _x: i32, _y: i32, _editing: bool) -> bool { false }
pub fn taskbar_at(_x: i32, _y: i32) -> bool { false }
