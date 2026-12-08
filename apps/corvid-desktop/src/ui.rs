//! Shared building blocks for pages: the Corvid design system.
//!
//! Surfaces are opaque and corners square; colour comes from tinted badges,
//! icons and a single amber accent.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{h_flex, v_flex, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, c, ca};

/// A page toolbar row.
pub fn toolbar() -> Div {
    h_flex().h(px(42.)).px_3().gap_2().items_center().flex_shrink_0().bg(c(theme::BG_1)).border_b_1().border_color(c(theme::LINE))
}

/// A section title used above a block: small, upper-case, quiet.
pub fn section(title: impl Into<SharedString>) -> Div {
    let title: SharedString = title.into();
    h_flex()
        .h(px(30.))
        .px_3()
        .gap_2()
        .flex_shrink_0()
        .items_center()
        .bg(c(theme::BG_1))
        .border_b_1()
        .border_color(c(theme::LINE))
        .child(div().w(px(3.)).h(px(10.)).bg(c(theme::ACCENT)))
        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG_DIM)).child(title.to_uppercase()))
}

/// A section title with content on the right (counts, buttons).
pub fn section_with(title: impl Into<SharedString>, right: impl IntoElement) -> Div {
    section(title).child(div().flex_1()).child(right)
}

/// A dim caption.
pub fn caption(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(c(theme::FG_DIM)).child(text.into())
}

/// An icon at `size` px in `color`.
pub fn icon(name: IconName, size: f32, color: u32) -> Icon {
    Icon::new(name).size(px(size)).text_color(c(color))
}

/// A tinted pill tag.
pub fn tag(text: impl Into<SharedString>, color: Hsla) -> Div {
    let mut fill = color;
    fill.a = 0.12;
    let mut edge = color;
    edge.a = 0.35;
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .bg(fill)
        .border_1()
        .border_color(edge)
        .child(text.into())
}

/// An HTTP method badge, coloured by verb.
pub fn method_badge(method: &str) -> Div {
    let col = theme::method_color(method);
    div()
        .flex_shrink_0()
        .w(px(58.))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(c(col))
        .child(SharedString::from(method.to_ascii_uppercase()))
}

/// An HTTP status badge (or a dash when there is no response).
pub fn status_badge(code: Option<i64>) -> Div {
    let col = theme::status_color(code);
    match code {
        Some(code) => tag(code.to_string(), col),
        None => div().text_xs().text_color(c(theme::FG_FAINT)).child("—"),
    }
}

/// A keyboard key hint, e.g. `kbd("Ctrl K")`.
pub fn kbd(keys: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .px(px(5.))
        .text_xs()
        .text_color(c(theme::FG_DIM))
        .bg(c(theme::BG_2))
        .border_1()
        .border_color(c(theme::LINE))
        .border_b_2()
        .child(keys.into())
}

/// A square tinted box holding an icon: used in headers, cards and empty states.
pub fn icon_box(name: IconName, color: u32, size: f32) -> Div {
    div()
        .flex_shrink_0()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .bg(ca(color, 0.12))
        .border_1()
        .border_color(ca(color, 0.3))
        .child(icon(name, size * 0.5, color))
}

/// An error banner (hidden when `msg` is None).
pub fn error_banner(msg: &Option<SharedString>) -> impl IntoElement {
    div().when_some(msg.clone(), |el, m| {
        el.child(
            h_flex()
                .px_3()
                .py(px(6.))
                .gap_2()
                .items_center()
                .bg(ca(theme::ERR, 0.08))
                .border_l_2()
                .border_b_1()
                .border_color(c(theme::ERR))
                .child(icon(IconName::TriangleAlert, 14., theme::ERR))
                .child(div().flex_1().min_w_0().text_sm().text_color(c(theme::ERR)).child(m)),
        )
    })
}

/// Fill the remaining space with a code editor.
pub fn editor(state: &Entity<EditorState>, readonly: bool) -> impl IntoElement {
    v_flex().flex_1().min_h_0().child(Editor::new(state).h_full().bordered(false).readonly(readonly))
}

/// A full-height column that stretches.
pub fn column() -> Div {
    v_flex().size_full().min_h_0()
}

/// An empty state: icon, title and an optional hint, centred.
pub fn empty_state(name: IconName, title: impl Into<SharedString>, hint: impl Into<SharedString>) -> Div {
    let hint: SharedString = hint.into();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(icon_box(name, theme::FG_DIM, 52.))
        .child(div().text_color(c(theme::FG)).font_weight(FontWeight::MEDIUM).child(title.into()))
        .when(!hint.is_empty(), |el| el.child(div().max_w(px(360.)).text_sm().text_center().text_color(c(theme::FG_FAINT)).child(hint)))
}

/// A short empty-state message centred in the available space.
pub fn empty(msg: impl Into<SharedString>) -> Div {
    empty_state(IconName::Inbox, msg, "")
}

/// A metric card: label, big value, optional sub-line, accent icon.
pub fn stat_card(name: IconName, label: impl Into<SharedString>, value: impl Into<SharedString>, sub: impl Into<SharedString>, color: u32) -> Div {
    let sub: SharedString = sub.into();
    v_flex()
        .flex_1()
        .min_w(px(170.))
        .bg(c(theme::BG_1))
        .border_1()
        .border_color(c(theme::LINE))
        .child(div().h(px(2.)).bg(c(color)))
        .child(
            h_flex()
                .gap_3()
                .px_4()
                .py_3()
                .items_center()
                .child(icon_box(name, color, 36.))
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().text_xs().text_color(c(theme::FG_DIM)).child(label.into()))
                        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG)).child(value.into()))
                        .when(!sub.is_empty(), |el| el.child(div().text_xs().text_color(c(theme::FG_FAINT)).child(sub))),
                ),
        )
}

/// A thin proportional meter, `frac` in 0..=1.
pub fn meter(frac: f32, color: u32) -> Div {
    div().flex_1().h(px(6.)).bg(c(theme::BG_3)).child(div().h_full().w(relative(frac.clamp(0.0, 1.0))).bg(c(color)))
}

/// A little bar chart of recent values (oldest first).
pub fn sparkline(values: &[u32], color: u32, height: f32) -> Div {
    let max = values.iter().copied().max().unwrap_or(0).max(1) as f32;
    h_flex().h(px(height)).items_end().gap(px(2.)).children(values.iter().map(|&v| {
        let frac = v as f32 / max;
        div().flex_1().h(relative(frac.max(0.04))).bg(if v == 0 { c(theme::BG_3) } else { c(color) })
    }))
}

/// Build a read-only code editor with a language hint.
pub fn code_editor(window: &mut Window, cx: &mut App, language: &str) -> Entity<EditorState> {
    let lang = language.to_string();
    cx.new(|cx| {
        let mut s = EditorState::new(window, cx).line_number(true).soft_wrap(true).searchable(true);
        if !lang.is_empty() {
            s = s.language(&lang);
        }
        s
    })
}

/// A bordered card with an icon + title header; children go below.
pub fn panel(name: IconName, title: impl Into<SharedString>, right: impl IntoElement) -> Div {
    let title: SharedString = title.into();
    v_flex().min_w_0().bg(c(theme::BG_1)).border_1().border_color(c(theme::LINE)).child(
        h_flex()
            .h(px(34.))
            .px_3()
            .gap_2()
            .items_center()
            .flex_shrink_0()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .child(icon(name, 14., theme::FG_DIM))
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG)).child(title))
            .child(div().flex_1())
            .child(right),
    )
}

/// Human-readable byte count: `512 B`, `1.4 KB`, `3.2 MB`.
pub fn human_bytes(n: i64) -> String {
    let n = n.max(0) as f64;
    match n {
        n if n < 1024.0 => format!("{n:.0} B"),
        n if n < 1024.0 * 1024.0 => format!("{:.1} KB", n / 1024.0),
        n if n < 1024.0 * 1024.0 * 1024.0 => format!("{:.1} MB", n / 1024.0 / 1024.0),
        n => format!("{:.2} GB", n / 1024.0 / 1024.0 / 1024.0),
    }
}

/// A labelled horizontal bar: label, proportional fill, count and share.
pub fn bar_row(label: impl Into<SharedString>, count: i64, max: i64, total: i64, color: u32, label_color: u32) -> Div {
    let frac = if max > 0 { count as f32 / max as f32 } else { 0.0 };
    let pct = if total > 0 { count as f64 * 100.0 / total as f64 } else { 0.0 };
    h_flex()
        .gap_3()
        .items_center()
        .h(px(24.))
        .child(
            div()
                .w(px(150.))
                .flex_shrink_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_sm()
                .text_color(c(label_color))
                .child(label.into()),
        )
        .child(meter(frac.max(0.015), color))
        .child(div().w(px(44.)).flex_shrink_0().text_right().text_sm().text_color(c(theme::FG)).child(count.to_string()))
        .child(div().w(px(44.)).flex_shrink_0().text_right().text_xs().text_color(c(theme::FG_FAINT)).child(format!("{pct:.0}%")))
}

/// A stable colour for a free-form label (reporter, source, tag).
pub fn hue_for(label: &str) -> u32 {
    const HUES: [u32; 6] = [theme::ACCENT, theme::CYAN, theme::VIOLET, theme::PINK, theme::OK, theme::REDIR];
    let h = label.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    HUES[h as usize % HUES.len()]
}

/// "just now", "5m ago", "3h ago", "2d ago" for an RFC 3339 stamp.
pub fn time_ago(rfc: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(rfc) else { return String::new() };
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds().max(0);
    match secs {
        s if s < 45 => "just now".into(),
        s if s < 3600 => format!("{}m ago", (s + 30) / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// A small clickable filter chip.
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .h(px(22.))
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .cursor_pointer()
        .border_1()
        .border_color(if active { ca(theme::ACCENT, 0.6) } else { c(theme::LINE) })
        .bg(if active { ca(theme::ACCENT, 0.12) } else { c(theme::BG_2) })
        .text_color(c(if active { theme::ACCENT } else { theme::FG_DIM }))
        .hover(|s| s.text_color(c(theme::FG)))
        .child(label.into())
}

/// An on/off toggle chip with an icon and a status dot.
pub fn switch_chip(id: impl Into<ElementId>, name: IconName, label: impl Into<SharedString>, on: bool, color: u32) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(26.))
        .px_2()
        .gap(px(6.))
        .items_center()
        .cursor_pointer()
        .border_1()
        .border_color(if on { ca(color, 0.55) } else { c(theme::LINE) })
        .bg(if on { ca(color, 0.12) } else { c(theme::BG_2) })
        .hover(|s| s.border_color(ca(color, 0.8)))
        .child(icon(name, 12., if on { color } else { theme::FG_FAINT }))
        .child(div().text_xs().text_color(c(if on { theme::FG } else { theme::FG_DIM })).child(label.into()))
        .child(div().size(px(6.)).bg(c(if on { color } else { theme::BG_3 })))
}

/// A selectable row for a page's left-hand list: accent edge when active,
/// icon, title and an optional sub-line. Callers add `.on_click(..)` and any
/// trailing children (badges, delete buttons).
pub fn list_row(id: impl Into<ElementId>, name: IconName, title: impl Into<SharedString>, sub: Option<SharedString>, active: bool) -> Stateful<Div> {
    h_flex()
        .id(id)
        .min_h(px(36.))
        .pl_3()
        .pr_1()
        .py_1()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .border_l_2()
        .border_color(if active { c(theme::ACCENT) } else { gpui_kit::transparent_black() })
        .when(active, |e| e.bg(ca(theme::ACCENT, 0.10)))
        .hover(|e| e.bg(c(theme::BG_2)))
        .child(icon(name, 13., if active { theme::ACCENT } else { theme::FG_DIM }))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_sm()
                        .text_color(c(if active { theme::FG } else { theme::FG_DIM }))
                        .child(title.into()),
                )
                .when_some(sub, |el, s| el.child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().text_xs().text_color(c(theme::FG_FAINT)).child(s))),
        )
}
