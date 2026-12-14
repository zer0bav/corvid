//! Corvid look: opaque surfaces, square corners, one accent colour.
//!
//! # Tokens
//!
//! The colour constants below are *tokens*. Their values are the dark palette,
//! which is the default, and every page paints them through [`c`] / [`ca`].
//! Those resolve a token against the active [`Mode`] and [`Accent`] at paint
//! time, so switching to the light palette or another accent needs no change at
//! the call sites. Token values are therefore unique: two tokens with the same
//! value could not be told apart when resolving.
//!
//! Type, spacing, radius and height tokens live here too; `ui.rs` builds the
//! shared widgets from them.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{px, rgb, App, Hsla};
use serde::{Deserialize, Serialize};

// ---- Colour tokens (dark values) -------------------------------------------

pub const BG: u32 = 0x0d0e11;
pub const BG_1: u32 = 0x131519;
pub const BG_2: u32 = 0x1a1d23;
pub const BG_3: u32 = 0x23272f;
/// Hover fill on a `BG_3` control.
pub const BG_4: u32 = 0x2e333e;
/// Pressed fill on a `BG_3` control, and the scrollbar thumb on hover.
pub const BG_5: u32 = 0x343a46;
pub const LINE: u32 = 0x272b34;
/// A softer divider used between rows inside a panel and between table rows.
pub const LINE_SOFT: u32 = 0x1c1f26;
pub const FG: u32 = 0xdfe2e8;
/// Secondary text that still reads as content (sidebar items, list titles).
pub const FG_SOFT: u32 = 0xb4b9c4;
pub const FG_DIM: u32 = 0x9aa0ac;
/// Quietest text; still ≥ 4.5:1 on `BG`, `BG_1` and `BG_2`.
pub const FG_FAINT: u32 = 0x7f8594;
/// The accent. Resolves to the chosen [`Accent`].
pub const ACCENT: u32 = 0xe8a33d;
pub const ACCENT_HOVER: u32 = 0xf0b456;
pub const ACCENT_ACTIVE: u32 = 0xd4922e;
/// Text drawn on an accent fill.
pub const ACCENT_FG: u32 = 0x14110a;
/// Text selection inside inputs and editors. Row / item selection uses
/// [`selection`] instead.
pub const SEL: u32 = 0x262f40;
pub const OK: u32 = 0x5fbf77;
pub const REDIR: u32 = 0x5aa9e6;
/// Warnings: a yellow, distinct from the amber accent.
pub const WARN: u32 = 0xe2c541;
pub const ERR: u32 = 0xe5534b;
/// POST and other "writes".
pub const ORANGE: u32 = 0xef8a4b;
/// AI features.
pub const VIOLET: u32 = 0xa78bfa;
pub const CYAN: u32 = 0x4fc3c9;
pub const PINK: u32 = 0xe879a8;

// ---- Type, spacing, radius and height tokens -------------------------------

/// UI font: the platform's system UI face.
pub const FONT_UI: &str = ".SystemUIFont";
/// Base text size in px. gpui's rem is set to this, so `text_xs()`,
/// `px_3()` and friends scale with it; the tokens below are the same scale in
/// px for explicit sizing.
pub const TEXT_BASE: f32 = 13.;
pub const TEXT_XS: f32 = TEXT_BASE * 0.75;
pub const TEXT_SM: f32 = TEXT_BASE * 0.875;
pub const TEXT_MONO: f32 = 12.;
pub const TEXT_LG: f32 = TEXT_BASE * 1.125;
pub const TEXT_XL: f32 = TEXT_BASE * 1.25;
/// Spacing scale in px (`SP_n` equals gpui's `p_n()` at the base size).
pub const SP_1: f32 = TEXT_BASE * 0.25;
pub const SP_2: f32 = TEXT_BASE * 0.5;
pub const SP_3: f32 = TEXT_BASE * 0.75;
pub const SP_4: f32 = TEXT_BASE;
/// Corners are square everywhere.
pub const RADIUS: f32 = 0.;
/// Fixed heights, in px.
pub const H_TOOLBAR: f32 = 40.;
pub const H_SECTION: f32 = 30.;
pub const H_PANEL_HEAD: f32 = 34.;
pub const H_ROW: f32 = 36.;
pub const H_CONTROL: f32 = 26.;

// ---- Mode and accent --------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Accent {
    #[default]
    Amber,
    Blue,
    Violet,
    Green,
    Rose,
}

impl Accent {
    pub const ALL: [Accent; 5] = [
        Accent::Amber,
        Accent::Blue,
        Accent::Violet,
        Accent::Green,
        Accent::Rose,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Accent::Amber => "Amber",
            Accent::Blue => "Blue",
            Accent::Violet => "Violet",
            Accent::Green => "Green",
            Accent::Rose => "Rose",
        }
    }

    /// The accent's value in `mode` (darker on the light palette for contrast).
    pub fn value(self, mode: Mode) -> u32 {
        match (self, mode) {
            (Accent::Amber, Mode::Dark) => ACCENT,
            (Accent::Amber, Mode::Light) => 0xb36b00,
            (Accent::Blue, Mode::Dark) => 0x5b9cf0,
            (Accent::Blue, Mode::Light) => 0x1f63c6,
            (Accent::Violet, Mode::Dark) => 0xa48cf5,
            (Accent::Violet, Mode::Light) => 0x6a48d0,
            (Accent::Green, Mode::Dark) => 0x4fbf86,
            (Accent::Green, Mode::Light) => 0x1d7f4c,
            (Accent::Rose, Mode::Dark) => 0xec6f91,
            (Accent::Rose, Mode::Light) => 0xc0345e,
        }
    }

    fn to_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(v: u8) -> Accent {
        Accent::ALL.get(v as usize).copied().unwrap_or_default()
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);
static ACCENT_CHOICE: AtomicU8 = AtomicU8::new(0);

pub fn mode() -> Mode {
    if MODE.load(Ordering::Relaxed) == 1 {
        Mode::Light
    } else {
        Mode::Dark
    }
}

pub fn accent() -> Accent {
    Accent::from_u8(ACCENT_CHOICE.load(Ordering::Relaxed))
}

/// The light palette for each dark token. Tokens not listed keep their value.
fn light(hex: u32) -> u32 {
    match hex {
        BG => 0xffffff,
        BG_1 => 0xf5f6f8,
        BG_2 => 0xeceef1,
        BG_3 => 0xe1e4e9,
        BG_4 => 0xd6dae0,
        BG_5 => 0xcbd0d8,
        LINE => 0xd5d9e0,
        LINE_SOFT => 0xe6e8ec,
        FG => 0x1b1e24,
        FG_SOFT => 0x2f3440,
        FG_DIM => 0x4a5060,
        FG_FAINT => 0x5f6575,
        ACCENT_FG => 0xffffff,
        SEL => 0xc9dcf5,
        OK => 0x22803c,
        REDIR => 0x1f6bbd,
        WARN => 0x8a6d00,
        ERR => 0xc8332b,
        ORANGE => 0xb8561a,
        VIOLET => 0x6a4fd0,
        CYAN => 0x16808a,
        PINK => 0xb43f78,
        other => other,
    }
}

/// Resolve a token to the colour it paints with right now.
pub fn resolve(hex: u32) -> u32 {
    let mode = mode();
    match hex {
        ACCENT => accent().value(mode),
        ACCENT_HOVER | ACCENT_ACTIVE => hex,
        _ if mode == Mode::Light => light(hex),
        _ => hex,
    }
}

pub fn c(hex: u32) -> Hsla {
    let mut h: Hsla = rgb(resolve(hex)).into();
    // Hover / pressed accents follow the chosen accent.
    if hex == ACCENT_HOVER || hex == ACCENT_ACTIVE {
        h = rgb(accent().value(mode())).into();
        let delta = if hex == ACCENT_HOVER { 0.06 } else { -0.06 };
        let delta = if mode() == Mode::Light { -delta } else { delta };
        h.l = (h.l + delta).clamp(0.0, 1.0);
    }
    h
}

/// `hex` at `alpha` (0..1): tinted fills for badges and highlights. Still opaque
/// surfaces underneath; this only tints.
pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h = c(hex);
    h.a = alpha;
    h
}

/// The one row/item selection fill: tables, lists, sidebar, list rows.
pub fn selection() -> Hsla {
    ca(ACCENT, 0.12)
}

/// The dimming layer behind modal overlays.
pub fn scrim() -> Hsla {
    gpui_kit::hsla(0., 0., 0., if mode() == Mode::Light { 0.3 } else { 0.6 })
}

/// Colour for an HTTP method.
pub fn method_color(method: &str) -> u32 {
    match method.to_ascii_uppercase().as_str() {
        "GET" => OK,
        "POST" => ORANGE,
        "PUT" => REDIR,
        "PATCH" => VIOLET,
        "DELETE" => ERR,
        "OPTIONS" | "HEAD" => CYAN,
        _ => FG_DIM,
    }
}

/// Colour for an HTTP status code.
pub fn status_color(code: Option<i64>) -> Hsla {
    c(match code {
        None => FG_FAINT,
        Some(c) if c >= 500 => ERR,
        Some(c) if c >= 400 => WARN,
        Some(c) if c >= 300 => REDIR,
        Some(c) if c >= 200 => OK,
        Some(_) => FG_DIM,
    })
}

/// Switch palette and accent, then repaint every window.
pub fn set(mode: Mode, accent: Accent, cx: &mut App) {
    MODE.store(if mode == Mode::Light { 1 } else { 0 }, Ordering::Relaxed);
    ACCENT_CHOICE.store(accent.to_u8(), Ordering::Relaxed);
    apply(cx);
}

/// Push the active palette into the component library's theme.
pub fn apply(cx: &mut App) {
    let light = mode() == Mode::Light;
    Theme::change(
        if light {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        },
        None,
        cx,
    );
    let t = Theme::global_mut(cx);
    t.radius = px(RADIUS);
    t.radius_lg = px(RADIUS);
    t.window_radius = px(RADIUS);
    t.shadow = false;
    t.font_family = FONT_UI.into();
    t.font_size = px(TEXT_BASE);
    t.mono_font_size = px(TEXT_MONO);
    let k = &mut t.colors;
    k.background = c(BG);
    k.foreground = c(FG);
    k.border = c(LINE);
    k.input = c(LINE);
    k.ring = c(ACCENT);
    k.caret = c(ACCENT);
    k.selection = c(SEL);
    k.muted = c(BG_2);
    k.muted_foreground = c(FG_DIM);
    k.accent = c(BG_3);
    k.accent_foreground = c(FG);
    k.primary = c(ACCENT);
    k.primary_hover = c(ACCENT_HOVER);
    k.primary_active = c(ACCENT_ACTIVE);
    k.primary_foreground = c(ACCENT_FG);
    k.button_primary = c(ACCENT);
    k.button_primary_hover = c(ACCENT_HOVER);
    k.button_primary_active = c(ACCENT_ACTIVE);
    k.button_primary_foreground = c(ACCENT_FG);
    k.secondary = c(BG_3);
    k.secondary_hover = c(BG_4);
    k.secondary_active = c(BG_5);
    k.secondary_foreground = c(FG);
    k.popover = c(BG_1);
    k.popover_foreground = c(FG);
    k.sidebar = c(BG_1);
    k.sidebar_border = c(LINE);
    k.sidebar_foreground = c(FG);
    k.sidebar_accent = c(BG_2);
    k.sidebar_accent_foreground = c(FG);
    k.sidebar_primary = c(ACCENT);
    k.sidebar_primary_foreground = c(ACCENT_FG);
    k.title_bar = c(BG_1);
    k.title_bar_border = c(LINE);
    k.status_bar = c(BG_1);
    k.status_bar_border = c(LINE);
    k.tab_bar = c(BG_1);
    k.tab = c(BG_1);
    k.tab_active = c(BG);
    k.tab_foreground = c(FG_DIM);
    k.tab_active_foreground = c(FG);
    k.table = c(BG);
    k.table_head = c(BG_2);
    k.table_head_foreground = c(FG_DIM);
    k.table_hover = c(BG_2);
    k.table_active = selection();
    k.table_active_border = ca(ACCENT, 0.5);
    k.table_even = c(BG);
    k.table_row_border = c(LINE_SOFT);
    k.list = c(BG);
    k.list_hover = c(BG_2);
    k.list_active = selection();
    k.list_active_border = ca(ACCENT, 0.5);
    k.list_head = c(BG_2);
    k.scrollbar = c(BG);
    k.scrollbar_thumb = c(BG_3);
    k.scrollbar_thumb_hover = c(BG_5);
    k.danger = c(ERR);
    k.warning = c(WARN);
    k.success = c(OK);
    k.info = c(REDIR);
    k.link = c(ACCENT);
    k.window_border = c(LINE);
    Theme::sync_base(cx);
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lum(hex: u32) -> f64 {
        let ch = |v: u32| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch((hex >> 16) & 255) + 0.7152 * ch((hex >> 8) & 255) + 0.0722 * ch(hex & 255)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn faint_text_is_readable() {
        for bg in [BG, BG_1, BG_2] {
            assert!(contrast(FG_FAINT, bg) >= 4.5, "dark {bg:06x}");
            assert!(
                contrast(light(FG_FAINT), light(bg)) >= 4.5,
                "light {bg:06x}"
            );
        }
    }

    #[test]
    fn tokens_are_distinct() {
        let all = [
            BG,
            BG_1,
            BG_2,
            BG_3,
            BG_4,
            BG_5,
            LINE,
            LINE_SOFT,
            FG,
            FG_SOFT,
            FG_DIM,
            FG_FAINT,
            ACCENT,
            ACCENT_HOVER,
            ACCENT_ACTIVE,
            ACCENT_FG,
            SEL,
            OK,
            REDIR,
            WARN,
            ERR,
            ORANGE,
            VIOLET,
            CYAN,
            PINK,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b, "duplicate token {a:06x}");
            }
        }
    }
}
