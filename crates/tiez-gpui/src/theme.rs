//! Common theme registry: the seven built-in TieZ themes, their labels and
//! GPUI palettes, plus the single `apply` entry point every window uses.
//!
//! Palette sources: `src/styles/themes/*.css` of the Tauri frontend (light +
//! `dark-mode` blocks). Translucent CSS colors are flattened to opaque values
//! (GPUI windows are opaque here; native material/blur is out of 3B scope).
//! IDs and the default match the old frontend's `src/shared/config/themes.ts`
//! and `tiez_core::services::settings::validate_appearance_theme`.

use gpui::{App, Hsla, Window, px, rgb};
use gpui_component::{Theme, ThemeMode};

#[cfg(windows)]
use crate::win32;

/// One theme in the registry. `supports_surface_opacity` mirrors the old
/// `ThemeDefinition` flag (mica / acrylic / sakura).
pub struct ThemeMeta {
    pub id: &'static str,
    pub label: &'static str,
    pub supports_surface_opacity: bool,
}

/// Order matches the old frontend's `THEMES` array.
pub const THEMES: [ThemeMeta; 7] = [
    ThemeMeta { id: "minimal", label: "极简", supports_surface_opacity: false },
    ThemeMeta { id: "retro", label: "3D复古", supports_surface_opacity: false },
    ThemeMeta { id: "sticky-note", label: "便利贴", supports_surface_opacity: false },
    ThemeMeta { id: "mica", label: "云母", supports_surface_opacity: true },
    ThemeMeta { id: "acrylic", label: "毛玻璃", supports_surface_opacity: true },
    ThemeMeta { id: "paper", label: "纸质书感", supports_surface_opacity: false },
    ThemeMeta { id: "sakura", label: "樱花", supports_surface_opacity: true },
];

pub const DEFAULT_THEME: &str = "mica";

pub fn find(theme_id: &str) -> Option<&'static ThemeMeta> {
    THEMES.iter().find(|t| t.id == theme_id)
}

/// Resolve a raw setting value to a built-in palette id. `store-*` ids (and
/// anything unknown) render with the default palette — the GPUI host cannot
/// consume the store CSS cache (it lives in the Tauri webview's
/// localStorage), so missing store resources fall back safely.
pub fn normalize(theme_id: &str) -> &'static str {
    find(theme_id).map(|t| t.id).unwrap_or(DEFAULT_THEME)
}

/// `store-` theme id from the theme store (same contract as `isStoreTheme`).
pub fn is_store_theme(theme_id: &str) -> bool {
    theme_id.starts_with("store-") && theme_id.len() > 6
}

/// Custom window background is a mica/acrylic/sakura feature (old
/// `supportsCustomBackground`; store themes never support it).
pub fn supports_custom_background(theme_id: &str) -> bool {
    find(theme_id).is_some_and(|t| t.supports_surface_opacity)
}

pub fn supports_surface_opacity(theme_id: &str) -> bool {
    find(theme_id).is_some_and(|t| t.supports_surface_opacity)
}

/// `app.theme_customization`: optional accent color (#rrggbb) and corner
/// radius (0..=24), JSON-encoded. Mirrors `ThemeCustomization` /
/// `normalizeCustomization` in `src/shared/lib/appearance.ts`; unknown or
/// invalid fields become `None` (no override).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Customization {
    pub accent_hex: Option<u32>,
    pub corner_radius: Option<f32>,
}

impl Customization {
    pub fn parse(raw: &str) -> Self {
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(value) => Self::from_value(&value),
            Err(_) => Self::default(),
        }
    }

    /// From an embedded JSON value (appearance preset profiles carry the
    /// customization as an object, not a string).
    pub fn from_value(value: &serde_json::Value) -> Self {
        let Some(object) = value.as_object() else {
            return Self::default();
        };
        let accent_hex = object.get("accentColor").and_then(|v| v.as_str()).and_then(|hex| {
            let bytes = hex.as_bytes();
            if hex.len() == 7
                && hex.starts_with('#')
                && bytes[1..].iter().all(u8::is_ascii_hexdigit)
            {
                u32::from_str_radix(&hex[1..], 16).ok()
            } else {
                None
            }
        });
        let corner_radius = object
            .get("cornerRadius")
            .and_then(|v| v.as_f64())
            .filter(|n| (0.0..=24.0).contains(n))
            .map(|n| n as f32);
        Self {
            accent_hex,
            corner_radius,
        }
    }

    /// JSON for `app.theme_customization`. `None` fields serialize as
    /// `null` like the old frontend does.
    pub fn to_json(&self) -> String {
        let accent = match self.accent_hex {
            Some(hex) => serde_json::Value::String(format!("#{hex:06x}")),
            None => serde_json::Value::Null,
        };
        let radius = match self.corner_radius {
            Some(r) => serde_json::json!(r),
            None => serde_json::Value::Null,
        };
        serde_json::json!({ "accentColor": accent, "cornerRadius": radius }).to_string()
    }
}

/// A single palette color: hex + alpha (CSS rgba flattened to one value).
#[derive(Clone, Copy)]
struct C {
    hex: u32,
    a: f32,
}

const fn c(hex: u32) -> C {
    C { hex, a: 1.0 }
}

const fn ca(hex: u32, a: f32) -> C {
    C { hex, a }
}

impl C {
    fn hsla(self) -> Hsla {
        let color: Hsla = rgb(self.hex).into();
        color.opacity(self.a)
    }
}

/// GPUI palette override for one theme in one mode. Only the tokens the
/// stage-2 UI (and these aux windows) consume are overridden; everything
/// else stays on gpui-component's registered light/dark theme.
struct Palette {
    window: C,
    panel: C,
    input: C,
    element: C,
    fg: C,
    fg_secondary: C,
    fg_muted: C,
    accent: C,
    line_strong: C,
}

/// Built-in theme kinds: makes the palette match exhaustive regardless of
/// the runtime string (unknown ids resolve to Mica).
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Minimal,
    Retro,
    StickyNote,
    Mica,
    Acrylic,
    Paper,
    Sakura,
}

fn kind(theme_id: &str) -> Kind {
    match theme_id {
        "minimal" => Kind::Minimal,
        "retro" => Kind::Retro,
        "sticky-note" => Kind::StickyNote,
        "acrylic" => Kind::Acrylic,
        "paper" => Kind::Paper,
        "sakura" => Kind::Sakura,
        _ => Kind::Mica,
    }
}

/// Light/dark palettes per theme, transcribed from the old theme CSS.
/// Unknown ids (and `store-*`) fall back to the mica palette.
fn palette(theme_id: &str, light: bool) -> Palette {
    match (kind(theme_id), light) {
        (Kind::Minimal, true) => Palette {
            window: c(0xffffff),
            panel: c(0xf8fafc),
            input: c(0xf1f5f9),
            element: c(0xffffff),
            fg: c(0x0f172a),
            fg_secondary: c(0x475569),
            fg_muted: c(0x64748b),
            accent: c(0x2563eb),
            line_strong: ca(0x0f172a, 0.18),
        },
        (Kind::Minimal, false) => Palette {
            window: c(0x12151b),
            panel: c(0x171b23),
            input: c(0x1b2029),
            element: c(0x161a22),
            fg: c(0xf8fafc),
            fg_secondary: c(0x94a3b8),
            fg_muted: c(0x94a3b8),
            accent: c(0x7b9bd1),
            line_strong: ca(0xffffff, 0.18),
        },
        (Kind::Retro, true) => Palette {
            window: c(0xe8e8e8),
            panel: c(0xf3f3f3),
            input: c(0xffffff),
            element: c(0xf3f3f3),
            fg: c(0x373737),
            fg_secondary: c(0x707070),
            fg_muted: c(0x737373),
            accent: c(0x487bdb),
            // CSS uses solid #373737 lines; soften for flat GPUI rendering.
            line_strong: ca(0x1f1f1f, 0.9),
        },
        (Kind::Retro, false) => Palette {
            window: c(0x1f1f1f),
            panel: c(0x262626),
            input: c(0x202020),
            element: c(0x2c2c2c),
            fg: c(0xededed),
            fg_secondary: c(0xa0a0a0),
            fg_muted: c(0x737373),
            accent: c(0x487bdb),
            line_strong: c(0x000000),
        },
        (Kind::StickyNote, true) => Palette {
            window: c(0xfff8c9),
            panel: c(0xfff9cf),
            input: ca(0xffffff, 0.74),
            element: c(0xfffde7),
            fg: c(0x5d4037),
            fg_secondary: c(0x7a5c50),
            fg_muted: c(0x957364),
            accent: c(0xf0a70b),
            line_strong: ca(0x7a5c50, 0.28),
        },
        (Kind::StickyNote, false) => Palette {
            window: c(0x2d2d31),
            panel: c(0x2f2f33),
            input: ca(0xffffff, 0.08),
            element: c(0x3a3a3c),
            fg: c(0xf2eee3),
            fg_secondary: c(0xd0c7b5),
            fg_muted: c(0xa79d90),
            accent: c(0xffd44d),
            line_strong: ca(0xffffff, 0.2),
        },
        (Kind::Mica, true) => Palette {
            window: c(0xf8f8f8),
            panel: ca(0xffffff, 0.48),
            input: ca(0xffffff, 0.74),
            element: ca(0xffffff, 0.62),
            fg: c(0x1a2435),
            fg_secondary: c(0x607188),
            fg_muted: c(0x657188),
            accent: c(0x4f7dff),
            line_strong: ca(0x283854, 0.2),
        },
        (Kind::Mica, false) => Palette {
            window: c(0x111419), panel: c(0x181c22), input: c(0x1d222a),
            element: c(0x181d24), fg: c(0xe8edf4), fg_secondary: c(0xb6c1cf),
            fg_muted: c(0x95a3b5), accent: c(0x7b9bd1),
            line_strong: ca(0xb9c6d8, 0.18),
        },
        (Kind::Acrylic, true) => Palette {
            window: c(0xfcfcfc),
            panel: ca(0xffffff, 0.34),
            input: ca(0xffffff, 0.52),
            element: ca(0xffffff, 0.26),
            fg: c(0x162234),
            fg_secondary: c(0x607188),
            fg_muted: c(0x657188),
            accent: c(0x4f7dff),
            // CSS glass edges are white-on-translucent; darken for contrast
            // on the opaque GPUI surface.
            line_strong: ca(0x162234, 0.2),
        },
        (Kind::Acrylic, false) => Palette {
            window: c(0x141414),
            panel: c(0x1c1c1c),
            input: ca(0xffffff, 0.12),
            element: c(0x2d2d2d),
            fg: c(0xe8e8e8),
            fg_secondary: c(0xb2b2b2),
            fg_muted: c(0x8f8f8f),
            accent: c(0x4f7dff),
            line_strong: ca(0xffffff, 0.2),
        },
        (Kind::Paper, true) => Palette {
            window: c(0xfdf6e3),
            panel: c(0xfffdf7),
            input: c(0xffffff),
            element: c(0xf9f3e4),
            fg: c(0x3c3836),
            fg_secondary: c(0x7c6f64),
            fg_muted: c(0x7c6f64),
            accent: c(0x8b5a2b),
            line_strong: ca(0x8b5a2b, 0.25),
        },
        (Kind::Paper, false) => Palette {
            window: c(0x32302f),
            panel: c(0x32302f),
            input: c(0x1d2021),
            element: c(0x3c3836),
            fg: c(0xebdbb2),
            fg_secondary: c(0xa89984),
            fg_muted: c(0x928374),
            accent: c(0xd79921),
            line_strong: ca(0xd5c4a1, 0.25),
        },
        (Kind::Sakura, true) => Palette {
            window: c(0xfffcfd),
            panel: ca(0xfff5f8, 0.45),
            input: ca(0xffffff, 0.6),
            element: ca(0xffebf0, 0.5),
            fg: c(0x4a343a),
            fg_secondary: c(0x946c78),
            fg_muted: c(0x8c6472),
            accent: c(0xff85a1),
            line_strong: ca(0xff85a1, 0.3),
        },
        (Kind::Sakura, false) => Palette {
            window: c(0x1e161a),
            panel: c(0x281c21),
            input: ca(0xffffff, 0.06),
            element: c(0x37262c),
            fg: c(0xeddce2),
            fg_secondary: c(0xb89aa4),
            fg_muted: c(0x8a6e78),
            accent: c(0xe87088),
            line_strong: ca(0xffffff, 0.22),
        },
    }
}

/// Resolve `app.color_mode` ("system" | "light" | "dark") to light/dark.
/// "system" reads the OS preference at call time (startup and mode changes).
pub fn prefers_light(color_mode: &str) -> bool {
    match color_mode {
        "light" => true,
        "dark" => false,
        _ => {
            #[cfg(windows)]
            {
                win32::system_prefers_light()
            }
            #[cfg(not(windows))]
            {
                true
            }
        }
    }
}

/// Apply theme id + color mode + user customization to the global
/// gpui-component theme. Safe to call repeatedly (mode is only reloaded when
/// it actually changes) and from any window — the global theme refresh
/// covers every open window.
pub fn apply(
    theme_id: &str,
    color_mode: &str,
    customization: &Customization,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let theme_id = normalize(theme_id);
    let light = prefers_light(color_mode);
    let mode = if light { ThemeMode::Light } else { ThemeMode::Dark };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, window, cx);
    } else if let Some(window) = window {
        window.refresh();
    }
    let p = palette(theme_id, light);
    Theme::update(cx, |t| {
        t.colors.background = p.window.hsla();
        t.colors.foreground = p.fg.hsla();
        t.colors.border = p.line_strong.hsla();
        t.colors.input = p.input.hsla();
        t.colors.secondary = p.element.hsla();
        // An opaque hover surface remains visible in both color modes.
        t.colors.secondary_hover = p.element.hsla().blend(if light { gpui::black().opacity(0.05) } else { gpui::white().opacity(0.06) });
        t.colors.secondary_foreground = p.fg_secondary.hsla();
        t.colors.muted_foreground = p.fg_muted.hsla();
        t.colors.accent = p.accent.hsla();
        t.colors.popover = p.panel.hsla();
        t.colors.popover_foreground = p.fg.hsla();
        t.colors.ring = p.accent.hsla();
        t.colors.selection = p.accent.hsla().opacity(0.22);
        // User customization wins over the palette (old inline-token
        // behavior): accent color and general corner radius.
        if let Some(hex) = customization.accent_hex {
            t.colors.accent = rgb(hex).into();
            t.colors.ring = rgb(hex).into();
            t.colors.selection = Hsla::from(rgb(hex)).opacity(0.22);
        }
        if let Some(radius) = customization.corner_radius {
            t.radius = px(radius);
        }
    });
}
