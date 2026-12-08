//! Corvid look: dark, opaque surfaces, square corners, amber accent.

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{px, rgb, App, Hsla};

pub const BG: u32 = 0x0d0e11;
pub const BG_1: u32 = 0x131519;
pub const BG_2: u32 = 0x1a1d23;
pub const BG_3: u32 = 0x23272f;
pub const LINE: u32 = 0x272b34;
/// A softer divider used between rows inside a panel.
pub const LINE_SOFT: u32 = 0x1c1f26;
pub const FG: u32 = 0xdfe2e8;
pub const FG_DIM: u32 = 0x8d93a0;
pub const FG_FAINT: u32 = 0x5a606d;
pub const ACCENT: u32 = 0xe8a33d;
pub const ACCENT_FG: u32 = 0x14110a;
pub const SEL: u32 = 0x262f40;
pub const OK: u32 = 0x5fbf77;
pub const REDIR: u32 = 0x5aa9e6;
pub const WARN: u32 = 0xe8a33d;
pub const ERR: u32 = 0xe5534b;
/// AI features.
pub const VIOLET: u32 = 0xa78bfa;
pub const CYAN: u32 = 0x4fc3c9;
pub const PINK: u32 = 0xe879a8;

pub fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// `hex` at `alpha` (0..1): tinted fills for badges and highlights. Still opaque
/// surfaces underneath; this only tints.
pub fn ca(hex: u32, alpha: f32) -> Hsla {
    let mut h: Hsla = rgb(hex).into();
    h.a = alpha;
    h
}

/// Colour for an HTTP method.
pub fn method_color(method: &str) -> u32 {
    match method.to_ascii_uppercase().as_str() {
        "GET" => OK,
        "POST" => ACCENT,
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

pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let t = Theme::global_mut(cx);
    t.radius = px(0.);
    t.radius_lg = px(0.);
    t.window_radius = px(0.);
    t.shadow = false;
    t.font_size = px(13.);
    t.mono_font_size = px(12.);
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
    k.primary_hover = c(0xf0b456);
    k.primary_active = c(0xd4922e);
    k.primary_foreground = c(ACCENT_FG);
    k.button_primary = c(ACCENT);
    k.button_primary_hover = c(0xf0b456);
    k.button_primary_active = c(0xd4922e);
    k.button_primary_foreground = c(ACCENT_FG);
    k.secondary = c(BG_3);
    k.secondary_hover = c(0x2e333e);
    k.secondary_active = c(0x343a46);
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
    k.table_active = c(SEL);
    k.table_active_border = c(SEL);
    k.table_even = c(BG);
    k.table_row_border = c(0x1a1d23);
    k.list = c(BG);
    k.list_hover = c(BG_2);
    k.list_active = c(SEL);
    k.list_active_border = c(SEL);
    k.list_head = c(BG_2);
    k.scrollbar = c(BG);
    k.scrollbar_thumb = c(BG_3);
    k.scrollbar_thumb_hover = c(0x343a46);
    k.danger = c(ERR);
    k.warning = c(WARN);
    k.success = c(OK);
    k.info = c(REDIR);
    k.link = c(ACCENT);
    k.window_border = c(LINE);
}
