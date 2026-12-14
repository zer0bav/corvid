//! Shared building blocks for pages: the Corvid design system.
//!
//! Surfaces are opaque and corners square; colour comes from tinted badges,
//! icons and a single amber accent.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, c, ca};
use crate::ui_state;

/// A page toolbar row.
pub fn toolbar() -> Div {
    h_flex()
        .h(px(theme::H_TOOLBAR))
        .px(px(theme::SP_3))
        .gap(px(theme::SP_2))
        .items_center()
        .flex_shrink_0()
        .bg(c(theme::BG_1))
        .border_b_1()
        .border_color(c(theme::LINE))
}

/// A section title used above a block: small, upper-case, quiet.
pub fn section(title: impl Into<SharedString>) -> Div {
    let title: SharedString = title.into();
    h_flex()
        .h(px(theme::H_SECTION))
        .px(px(theme::SP_3))
        .gap(px(theme::SP_2))
        .flex_shrink_0()
        .items_center()
        .bg(c(theme::BG_1))
        .border_b_1()
        .border_color(c(theme::LINE))
        .child(div().w(px(3.)).h(px(10.)).bg(c(theme::ACCENT)))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(theme::FG_DIM))
                .child(title.to_uppercase()),
        )
}

/// A section title with content on the right (counts, buttons).
pub fn section_with(title: impl Into<SharedString>, right: impl IntoElement) -> Div {
    section(title).child(div().flex_1()).child(right)
}

/// A dim caption.
pub fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(theme::TEXT_XS))
        .text_color(c(theme::FG_DIM))
        .child(text.into())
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
        .text_size(px(theme::TEXT_XS))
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
        .text_size(px(theme::TEXT_XS))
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
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(c(theme::ERR))
                        .child(m),
                ),
        )
    })
}

/// Fill the remaining space with a code editor.
pub fn editor(state: &Entity<EditorState>, readonly: bool) -> impl IntoElement {
    v_flex().flex_1().min_h_0().child(
        Editor::new(state)
            .h_full()
            .bordered(false)
            .readonly(readonly),
    )
}

/// A full-height column that stretches.
pub fn column() -> Div {
    v_flex().size_full().min_h_0()
}

/// An empty state: icon, title and an optional hint, centred.
pub fn empty_state(
    name: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
) -> Div {
    let hint: SharedString = hint.into();
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(theme::SP_3))
        .p(px(theme::SP_4 * 1.5))
        .child(icon_box(name, theme::FG_DIM, 52.))
        .child(
            div()
                .text_size(px(theme::TEXT_LG))
                .text_color(c(theme::FG))
                .font_weight(FontWeight::MEDIUM)
                .child(title.into()),
        )
        .when(!hint.is_empty(), |el| {
            el.child(
                div()
                    .max_w(px(380.))
                    .text_size(px(theme::TEXT_SM))
                    .text_center()
                    .text_color(c(theme::FG_FAINT))
                    .child(hint),
            )
        })
}

/// A short empty-state message centred in the available space.
pub fn empty(msg: impl Into<SharedString>) -> Div {
    empty_state(IconName::Inbox, msg, "")
}

/// A metric card: label, big value, optional sub-line, accent icon.
pub fn stat_card(
    name: IconName,
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    sub: impl Into<SharedString>,
    color: u32,
) -> Div {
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
                        .child(
                            div()
                                .text_xs()
                                .text_color(c(theme::FG_DIM))
                                .child(label.into()),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_XL))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(theme::FG))
                                .child(value.into()),
                        )
                        .when(!sub.is_empty(), |el| {
                            el.child(div().text_xs().text_color(c(theme::FG_FAINT)).child(sub))
                        }),
                ),
        )
}

/// A thin proportional meter, `frac` in 0..=1.
pub fn meter(frac: f32, color: u32) -> Div {
    div().flex_1().h(px(6.)).bg(c(theme::BG_3)).child(
        div()
            .h_full()
            .w(relative(frac.clamp(0.0, 1.0)))
            .bg(c(color)),
    )
}

/// A little bar chart of recent values (oldest first).
pub fn sparkline(values: &[u32], color: u32, height: f32) -> Div {
    let max = values.iter().copied().max().unwrap_or(0).max(1) as f32;
    h_flex()
        .h(px(height))
        .items_end()
        .gap(px(2.))
        .children(values.iter().map(|&v| {
            let frac = v as f32 / max;
            div().flex_1().h(relative(frac.max(0.04))).bg(if v == 0 {
                c(theme::BG_3)
            } else {
                c(color)
            })
        }))
}

/// Build a read-only code editor with a language hint.
pub fn code_editor(window: &mut Window, cx: &mut App, language: &str) -> Entity<EditorState> {
    let lang = language.to_string();
    cx.new(|cx| {
        let mut s = EditorState::new(window, cx)
            .line_number(true)
            .soft_wrap(true)
            .searchable(true);
        if !lang.is_empty() {
            s = s.language(&lang);
        }
        s
    })
}

/// A bordered card with an icon + title header; children go below.
pub fn panel(name: IconName, title: impl Into<SharedString>, right: impl IntoElement) -> Div {
    let title: SharedString = title.into();
    v_flex()
        .min_w_0()
        .bg(c(theme::BG_1))
        .border_1()
        .border_color(c(theme::LINE))
        .child(
            h_flex()
                .h(px(theme::H_PANEL_HEAD))
                .px(px(theme::SP_3))
                .gap(px(theme::SP_2))
                .items_center()
                .flex_shrink_0()
                .border_b_1()
                .border_color(c(theme::LINE_SOFT))
                .child(icon(name, 14., theme::FG_DIM))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c(theme::FG))
                        .child(title),
                )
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
pub fn bar_row(
    label: impl Into<SharedString>,
    count: i64,
    max: i64,
    total: i64,
    color: u32,
    label_color: u32,
) -> Div {
    let frac = if max > 0 {
        count as f32 / max as f32
    } else {
        0.0
    };
    let pct = if total > 0 {
        count as f64 * 100.0 / total as f64
    } else {
        0.0
    };
    h_flex()
        .gap_3()
        .items_center()
        .h(px(24.))
        .child(
            div()
                .w(px(150.))
                .min_w(px(40.))
                .flex_shrink(1.)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_sm()
                .text_color(c(label_color))
                .child(label.into()),
        )
        .child(meter(frac.max(0.015), color))
        .child(
            div()
                .w(px(44.))
                .flex_shrink_0()
                .text_right()
                .text_sm()
                .text_color(c(theme::FG))
                .child(count.to_string()),
        )
        .child(
            div()
                .w(px(44.))
                .flex_shrink_0()
                .text_right()
                .text_xs()
                .text_color(c(theme::FG_FAINT))
                .child(format!("{pct:.0}%")),
        )
}

/// A stable colour for a free-form label (reporter, source, tag).
pub fn hue_for(label: &str) -> u32 {
    const HUES: [u32; 6] = [
        theme::ACCENT,
        theme::CYAN,
        theme::VIOLET,
        theme::PINK,
        theme::OK,
        theme::REDIR,
    ];
    let h = label
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    HUES[h as usize % HUES.len()]
}

/// "just now", "5m ago", "3h ago", "2d ago" for an RFC 3339 stamp.
pub fn time_ago(rfc: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(rfc) else {
        return String::new();
    };
    let secs = (chrono::Utc::now() - t.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        s if s < 45 => "just now".into(),
        s if s < 3600 => format!("{}m ago", (s + 30) / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// A small clickable filter chip.
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .h(px(theme::H_CONTROL - 4.))
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .cursor_pointer()
        .border_1()
        .border_color(if active {
            ca(theme::ACCENT, 0.6)
        } else {
            c(theme::LINE)
        })
        .bg(if active {
            ca(theme::ACCENT, 0.12)
        } else {
            c(theme::BG_2)
        })
        .text_color(c(if active { theme::ACCENT } else { theme::FG_DIM }))
        .hover(|s| s.text_color(c(theme::FG)))
        .child(label.into())
}

/// An on/off toggle chip with an icon and a status dot.
pub fn switch_chip(
    id: impl Into<ElementId>,
    name: IconName,
    label: impl Into<SharedString>,
    on: bool,
    color: u32,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(px(theme::H_CONTROL))
        .px_2()
        .gap(px(theme::SP_1 * 1.5))
        .items_center()
        .cursor_pointer()
        .border_1()
        .border_color(if on { ca(color, 0.55) } else { c(theme::LINE) })
        .bg(if on { ca(color, 0.12) } else { c(theme::BG_2) })
        .hover(|s| s.border_color(ca(color, 0.8)))
        .child(icon(name, 12., if on { color } else { theme::FG_FAINT }))
        .child(
            div()
                .text_xs()
                .text_color(c(if on { theme::FG } else { theme::FG_DIM }))
                .child(label.into()),
        )
        .child(
            div()
                .size(px(6.))
                .bg(c(if on { color } else { theme::BG_3 })),
        )
}

/// A selectable row for a page's left-hand list: accent edge when active,
/// icon, title and an optional sub-line. Callers add `.on_click(..)` and any
/// trailing children (badges, delete buttons).
pub fn list_row(
    id: impl Into<ElementId>,
    name: IconName,
    title: impl Into<SharedString>,
    sub: Option<SharedString>,
    active: bool,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .min_h(px(theme::H_ROW))
        .pl(px(theme::SP_3))
        .pr_1()
        .py_1()
        .gap_2()
        .items_center()
        .cursor_pointer()
        .border_l_2()
        .border_color(if active {
            c(theme::ACCENT)
        } else {
            gpui_kit::transparent_black()
        })
        .when(active, |e| e.bg(theme::selection()))
        .when(!active, |e| e.hover(|e| e.bg(c(theme::BG_2))))
        .child(icon(
            name,
            13.,
            if active { theme::ACCENT } else { theme::FG_DIM },
        ))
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
                        .text_color(c(if active { theme::FG } else { theme::FG_SOFT }))
                        .child(title.into()),
                )
                .when_some(sub, |el, s| {
                    el.child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(s),
                    )
                }),
        )
}

// ---- Interaction helpers shared by every page ------------------------------

/// An icon-only button with a tooltip. Put the shortcut, if any, in `hint`
/// (e.g. `Some("Ctrl R")`); it is shown in the tooltip.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: IconName,
    tooltip: &str,
    hint: Option<&str>,
) -> Button {
    let tip = match hint {
        Some(k) => format!("{tooltip}  ({k})"),
        None => tooltip.to_string(),
    };
    Button::new(id).icon(name).ghost().small().tooltip(tip)
}

/// A plain-text tooltip builder for `.tooltip(..)` on any stateful element.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
}

/// Ask before a destructive action. Shows a modal with the `message`, a Cancel
/// button and a red `confirm_label` button; `on_confirm` runs on the calling
/// view only when the user confirms. Esc or Cancel does nothing.
///
/// ```ignore
/// ui::confirm(window, cx, "Delete scope?", "This cannot be undone.", "Delete", move |this, _, cx| this.delete(id, cx));
/// ```
pub fn confirm<T: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    confirm_label: impl Into<SharedString>,
    on_confirm: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    let view = cx.entity().downgrade();
    let title: SharedString = title.into();
    let message: SharedString = message.into();
    let label: SharedString = confirm_label.into();
    let on_confirm = Rc::new(on_confirm);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let view = view.clone();
        let on_confirm = on_confirm.clone();
        alert
            .confirm()
            .title(title.clone())
            .description(message.clone())
            .ok_text(label.clone())
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .on_ok(move |_, window, cx| {
                let on_confirm = on_confirm.clone();
                let _ = view.update(cx, |this, cx| on_confirm(this, window, cx));
                true
            })
    });
}

/// A page split: a side panel of `side_px` (left) and the main area. When
/// `resizable`, the divider can be dragged and the width is remembered under
/// `id` across restarts.
pub fn page_split(
    id: &'static str,
    side_px: f32,
    resizable: bool,
    side: impl IntoElement,
    main: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let side = v_flex()
        .size_full()
        .min_h_0()
        .bg(c(theme::BG_1))
        .border_r_1()
        .border_color(c(theme::LINE))
        .child(side);
    let main = v_flex().size_full().min_w_0().min_h_0().child(main);
    if !resizable {
        return h_flex()
            .size_full()
            .items_stretch()
            .child(div().w(px(side_px)).h_full().flex_shrink_0().child(side))
            .child(div().flex_1().min_w_0().h_full().child(main))
            .into_any_element();
    }
    let width = ui_state::split(cx, id, side_px);
    h_resizable(id)
        .on_resize(move |state, _, cx| {
            let Some(w) = state.read(cx).sizes().first().copied() else {
                return;
            };
            let w = f32::from(w);
            ui_state::update(cx, |s| {
                s.splits.insert(id.to_string(), w.round());
            });
        })
        .child(
            resizable_panel()
                .size(px(width))
                .size_range(px(160.)..px(900.))
                .child(side),
        )
        .child(resizable_panel().child(main))
        .into_any_element()
}

/// A search box for a list or page. The owner re-renders as the text changes.
pub fn search_input<T: 'static>(
    placeholder: &str,
    window: &mut Window,
    cx: &mut Context<T>,
) -> (Entity<InputState>, Subscription) {
    let placeholder = placeholder.to_string();
    let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    let sub = cx.subscribe(&state, |_, _, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::Change) {
            cx.notify();
        }
    });
    (state, sub)
}

/// Whether every whitespace-separated term of `query` occurs (case-insensitively)
/// in one of `fields`. An empty query matches everything.
pub fn matches_query(query: &str, fields: &[&str]) -> bool {
    let fields: Vec<String> = fields.iter().map(|f| f.to_lowercase()).collect();
    query.split_whitespace().all(|term| {
        let term = term.to_lowercase();
        fields.iter().any(|f| f.contains(&term))
    })
}

/// The id `delta` steps away from `current` in `ids` (↑/↓ in a list),
/// clamped at the ends; the first id when nothing is selected.
pub fn step_id<T: Copy + PartialEq>(ids: &[T], current: Option<T>, delta: i32) -> Option<T> {
    let pos = current.and_then(|c| ids.iter().position(|i| *i == c));
    let next = match pos {
        None => 0,
        Some(p) => (p as i64 + delta as i64).clamp(0, ids.len() as i64 - 1) as usize,
    };
    ids.get(next).copied()
}

/// The toolbar above a page's side list: a search box (showing `count`) and,
/// optionally, a New button. `/` focuses the search box on pages that wire it.
pub fn list_toolbar(
    search: &Entity<InputState>,
    count: impl Into<SharedString>,
    new_button: Option<Button>,
) -> Div {
    let count: SharedString = count.into();
    toolbar()
        .child(
            div().flex_1().min_w_0().child(
                Input::new(search)
                    .small()
                    .prefix(icon(IconName::Search, 12., theme::FG_FAINT))
                    .suffix(div().text_xs().text_color(c(theme::FG_FAINT)).child(count))
                    .cleanable(true),
            ),
        )
        .when_some(new_button, |el, b| el.child(b))
}

/// The standard "New" button for [`list_toolbar`].
pub fn new_button(id: impl Into<ElementId>, tooltip: &str) -> Button {
    Button::new(id)
        .icon(IconName::Plus)
        .small()
        .tooltip(tooltip.to_string())
}

/// Focus a search/filter input (for `/`).
pub fn focus_input(state: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    state.update(cx, |s, cx| s.focus(window, cx));
}

// ---- "Send to" for any request ---------------------------------------------

/// Where a request is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendDest {
    Replay,
    Automate,
    Comparer,
    ComparerResponse,
    Decoder,
    CopyCurl,
    CopyRaw,
    AnalyzeAi,
}

/// Send history request `id` somewhere. Dispatched from any page (menus,
/// buttons, `window.dispatch_action`) and handled by `CorvidApp` at the root.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = corvid_desktop, no_json)]
pub struct SendRequest {
    pub id: i64,
    pub dest: SendDest,
}

/// The shared right-click "send to" menu for history request `id`: Replay,
/// Automate, Comparer, Decoder, Analyze with AI, Copy as cURL, Copy raw.
/// Use it from a `TableDelegate::context_menu` or any context menu.
pub fn request_menu(menu: PopupMenu, id: i64) -> PopupMenu {
    let send = |dest| Box::new(SendRequest { id, dest });
    menu.menu_with_icon(
        "Send to Replay   Ctrl+R",
        IconName::Repeat,
        send(SendDest::Replay),
    )
    .menu_with_icon(
        "Send to Automate   Ctrl+M",
        IconName::Zap,
        send(SendDest::Automate),
    )
    .menu_with_icon(
        "Send request to Comparer   Ctrl+Shift+C",
        IconName::GitCompare,
        send(SendDest::Comparer),
    )
    .menu_with_icon(
        "Send response to Comparer",
        IconName::GitCompare,
        send(SendDest::ComparerResponse),
    )
    .menu_with_icon(
        "Send to Decoder   Ctrl+Shift+D",
        IconName::Binary,
        send(SendDest::Decoder),
    )
    .separator()
    .menu_with_icon(
        "Analyze with AI",
        IconName::Sparkles,
        send(SendDest::AnalyzeAi),
    )
    .separator()
    .menu_with_icon(
        "Copy as cURL   Ctrl+Shift+X",
        IconName::Copy,
        send(SendDest::CopyCurl),
    )
    .menu_with_icon("Copy raw", IconName::Copy, send(SendDest::CopyRaw))
}

#[cfg(test)]
mod tests {
    // Not a glob: `gpui_kit::*` exports its own `test` attribute.
    use super::{human_bytes, matches_query, step_id};

    #[test]
    fn query_matching() {
        assert!(matches_query("", &["anything"]));
        assert!(matches_query(
            "API prod",
            &["api.example.com", "Production"]
        ));
        assert!(!matches_query(
            "api staging",
            &["api.example.com", "Production"]
        ));
    }

    #[test]
    fn stepping() {
        let ids = [3, 5, 9];
        assert_eq!(step_id(&ids, None, 1), Some(3));
        assert_eq!(step_id(&ids, Some(5), 1), Some(9));
        assert_eq!(step_id(&ids, Some(9), 1), Some(9));
        assert_eq!(step_id(&ids, Some(3), -1), Some(3));
        assert_eq!(step_id::<i64>(&[], None, 1), None);
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
    }
}
