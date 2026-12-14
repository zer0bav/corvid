//! Shared AI affordances: the violet "sparkle" button every AI action uses, the
//! actions that open the AI drawer from anywhere, the drawer's resizable split,
//! and a small global with whether a model endpoint is usable.

use std::sync::atomic::{AtomicU64, Ordering};

use corvid_service::ai::AiConfig;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, c, ca};
use crate::ui;
use crate::ui_state;

actions!(corvid_desktop, [ToggleAiDrawer]);

/// What a one-click AI action asks about an attached request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    Explain,
    FindVulns,
    SuggestPayloads,
}

impl AskKind {
    pub const ALL: [AskKind; 3] = [
        AskKind::Explain,
        AskKind::FindVulns,
        AskKind::SuggestPayloads,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AskKind::Explain => "Explain",
            AskKind::FindVulns => "Find vulns",
            AskKind::SuggestPayloads => "Suggest payloads",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            AskKind::Explain => "Open the AI panel and explain what this request does",
            AskKind::FindVulns => "Open the AI panel and look for likely vulnerabilities",
            AskKind::SuggestPayloads => "Open the AI panel and suggest test payloads",
        }
    }

    /// The prefilled prompt; the request goes along as an attachment.
    pub fn prompt(self) -> &'static str {
        match self {
            AskKind::Explain => "Explain what this HTTP exchange does: the endpoint's purpose, the parameters and what they control, authentication, and anything unusual in the response.",
            AskKind::FindVulns => "Analyze this HTTP exchange for security vulnerabilities. List the most likely issues (with the OWASP class), the evidence in the request/response, and how to confirm each. Be concise.",
            AskKind::SuggestPayloads => "Suggest concrete test payloads for this request. For each: the parameter or location to inject, the payload, what it probes, and what a positive result looks like. Be concise.",
        }
    }
}

/// Ask the AI drawer about a request: a stored one (`request_id`) or raw text
/// (`raw`) when the viewer has no id. Handled by `CorvidApp` at the root.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = corvid_desktop, no_json)]
pub struct AskAi {
    pub request_id: Option<i64>,
    pub raw: Option<String>,
    /// Shown on the attachment chip, e.g. "#1234 GET /api/x".
    pub label: String,
    pub kind: AskKind,
}

/// Show a toast from a page that has no direct handle on the app shell.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = corvid_desktop, no_json)]
pub struct AiNotify {
    pub text: String,
    pub error: bool,
}

/// Whether `cfg` can make model calls (enabled, and a key where one is needed).
pub fn is_ready(cfg: &AiConfig) -> bool {
    cfg.enabled && (!cfg.api_key.trim().is_empty() || !cfg.needs_key())
}

/// The last known AI endpoint state, for pages that only show AI buttons.
#[derive(Default)]
struct AiStatus {
    ready: bool,
}

impl Global for AiStatus {}

/// Record the endpoint state (called whenever a config is loaded or saved).
pub fn set_status(cfg: &AiConfig, cx: &mut App) {
    cx.set_global(AiStatus {
        ready: is_ready(cfg),
    });
}

/// Whether AI buttons should be enabled.
pub fn ready(cx: &App) -> bool {
    cx.try_global::<AiStatus>().is_some_and(|s| s.ready)
}

/// The tooltip for an AI button that is disabled because no model is set up.
pub const NOT_CONFIGURED: &str =
    "Set up and enable a model endpoint on the AI Assistant page first";

/// Bumped when the MCP server list changes, so every chat rebuilds its tool catalogue.
static TOOLS_GEN: AtomicU64 = AtomicU64::new(0);

pub fn tools_changed() {
    TOOLS_GEN.fetch_add(1, Ordering::Relaxed);
}

pub fn tools_generation() -> u64 {
    TOOLS_GEN.load(Ordering::Relaxed)
}

/// The one AI button style: violet edge and tint with a sparkle. Callers add
/// `.on_click(..)` (only when `enabled`) and a tooltip.
pub fn ai_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    h_flex()
        .id(id)
        .h(px(theme::H_CONTROL))
        .px_2()
        .gap(px(5.))
        .flex_shrink_0()
        .items_center()
        .border_1()
        .border_color(ca(theme::VIOLET, if enabled { 0.55 } else { 0.22 }))
        .bg(ca(theme::VIOLET, if enabled { 0.10 } else { 0.03 }))
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(ca(theme::VIOLET, 0.2)).border_color(c(theme::VIOLET)))
        })
        .child(ui::icon(
            IconName::Sparkles,
            12.,
            if enabled {
                theme::VIOLET
            } else {
                theme::FG_FAINT
            },
        ))
        .child(
            div()
                .text_xs()
                .whitespace_nowrap()
                .text_color(c(if enabled { theme::FG } else { theme::FG_FAINT }))
                .child(label),
        )
}

/// Split id (and `ui_state` key) of the drawer's width.
pub const DRAWER_ID: &str = "ai-drawer";
const DRAWER_DEFAULT: f32 = 420.;

/// The page content with the AI drawer on the right when `drawer` is given.
/// The divider can be dragged; the width is remembered across restarts.
pub fn drawer_split(main: AnyElement, drawer: Option<AnyElement>, cx: &App) -> AnyElement {
    let width = ui_state::split(cx, DRAWER_ID, DRAWER_DEFAULT);
    h_resizable(DRAWER_ID)
        .on_resize(|state, _, cx| {
            let Some(w) = state.read(cx).sizes().get(1).copied() else {
                return;
            };
            let w = f32::from(w).round();
            ui_state::update(cx, |s| {
                s.splits.insert(DRAWER_ID.to_string(), w);
            });
        })
        .child(resizable_panel().child(div().size_full().min_w_0().child(main)))
        .when_some(drawer, |g, d| {
            g.child(
                resizable_panel()
                    .size(px(width))
                    .size_range(px(300.)..px(960.))
                    .fixed()
                    .child(
                        div()
                            .size_full()
                            .min_w_0()
                            .bg(c(theme::BG))
                            .border_l_1()
                            .border_color(c(theme::LINE))
                            .child(d),
                    ),
            )
        })
        .into_any_element()
}

/// A short label for a raw HTTP request: "GET /api/x".
pub fn raw_label(raw: &[u8]) -> String {
    let line = raw.split(|b| *b == b'\n').next().unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return String::new();
    };
    let mut target = target.to_string();
    if target.len() > 80 {
        let mut cut = 80;
        while !target.is_char_boundary(cut) {
            cut -= 1;
        }
        target.truncate(cut);
        target.push('…');
    }
    format!("{method} {target}")
}

/// 12345 -> "12.3k".
pub fn compact_num(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        n if n >= 10_000 => format!("{}k", n / 1000),
        n if n >= 1000 => format!("{:.1}k", n as f64 / 1000.0),
        n => n.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{compact_num, raw_label};

    #[test]
    fn labels() {
        assert_eq!(
            raw_label(b"GET /api/x?y=1 HTTP/1.1\r\nHost: a\r\n\r\n"),
            "GET /api/x?y=1"
        );
        assert_eq!(raw_label(b""), "");
        assert_eq!(compact_num(999), "999");
        assert_eq!(compact_num(1234), "1.2k");
        assert_eq!(compact_num(45_000), "45k");
    }
}
