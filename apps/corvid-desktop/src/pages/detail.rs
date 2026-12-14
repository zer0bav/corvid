//! A tabbed request/response viewer: Raw · Pretty · Headers · Params · Cookies · Hex.

use corvid_core::http;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ai_ui::{self, AskAi, AskKind};
use crate::theme::{self, c};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Raw,
    Pretty,
    Headers,
    Params,
    Cookies,
    Hex,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::Raw => "Raw",
            Tab::Pretty => "Pretty",
            Tab::Headers => "Headers",
            Tab::Params => "Params",
            Tab::Cookies => "Cookies",
            Tab::Hex => "Hex",
        }
    }
    const ALL: [Tab; 6] = [
        Tab::Raw,
        Tab::Pretty,
        Tab::Headers,
        Tab::Params,
        Tab::Cookies,
        Tab::Hex,
    ];
}

/// A view over one HTTP message (request or response) with switchable renderings.
pub struct MessageDetail {
    is_request: bool,
    raw: Vec<u8>,
    tab: Tab,
    editor: Entity<EditorState>,
    dirty: bool,
    /// The stored request this message belongs to, when known (for the AI actions).
    request_id: Option<i64>,
}

impl MessageDetail {
    pub fn new(is_request: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
        });
        MessageDetail {
            is_request,
            raw: Vec::new(),
            tab: Tab::Raw,
            editor,
            dirty: false,
            request_id: None,
        }
    }

    /// Replace the message bytes; the current tab re-renders on the next frame.
    pub fn set_raw(&mut self, raw: Vec<u8>, cx: &mut Context<Self>) {
        self.raw = raw;
        self.request_id = None;
        self.dirty = true;
        cx.notify();
    }

    /// Like [`set_raw`](Self::set_raw), for a message of stored request `id`.
    pub fn set_message(&mut self, raw: Vec<u8>, id: Option<i64>, cx: &mut Context<Self>) {
        self.set_raw(raw, cx);
        self.request_id = id;
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.set_raw(Vec::new(), cx);
    }

    fn compute(&self) -> String {
        if self.raw.is_empty() {
            return String::new();
        }
        let head = http::parse_head(&self.raw);
        match self.tab {
            Tab::Raw => http::display_text(&self.raw, http::MAX_DISPLAY_BODY).0,
            Tab::Pretty => {
                let ct = head.as_ref().and_then(|h| h.header("content-type"));
                let body = http::decoded_body(&self.raw);
                if body.is_empty() {
                    // No body: fall back to the head.
                    headers_text(head.as_ref())
                } else if http::is_binary_body(ct, &body) {
                    format!("[binary body, {} bytes: see the Hex tab]", body.len())
                } else if body.len() > http::MAX_DISPLAY_BODY {
                    // Pretty-printing and laying out megabytes would block the UI thread.
                    let cut = &body[..http::MAX_DISPLAY_BODY];
                    format!(
                        "{}\n\n[… {} more bytes not shown]",
                        String::from_utf8_lossy(cut),
                        body.len() - cut.len()
                    )
                } else {
                    // Pretty-printed JSON can be several times the input.
                    http::cap_text(http::pretty_body(ct, &body).0, http::MAX_DISPLAY_BODY)
                }
            }
            Tab::Headers => headers_text(head.as_ref()),
            Tab::Params => params_text(head.as_ref(), &self.raw, self.is_request),
            Tab::Cookies => cookies_text(head.as_ref(), self.is_request),
            Tab::Hex => http::hexdump(&self.raw, 32 * 1024),
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let text = self.compute();
        self.editor
            .update(cx, |e, cx| e.set_value(text, window, cx));
    }

    /// "Explain", "Find vulns", "Suggest payloads": open the AI panel with this
    /// message's request attached.
    fn ask(&self, kind: AskKind, window: &mut Window, cx: &mut App) {
        let raw = if self.request_id.is_none() && self.is_request {
            Some(String::from_utf8_lossy(&self.raw).into_owned())
        } else {
            None
        };
        let label = if self.is_request {
            ai_ui::raw_label(&self.raw)
        } else {
            String::new()
        };
        window.dispatch_action(
            Box::new(AskAi {
                request_id: self.request_id,
                raw,
                label,
                kind,
            }),
            cx,
        );
    }

    fn ai_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = ai_ui::ready(cx);
        h_flex()
            .gap_1()
            .items_center()
            .children(AskKind::ALL.into_iter().enumerate().map(|(i, kind)| {
                let label = if kind == AskKind::SuggestPayloads {
                    "Payloads"
                } else {
                    kind.label()
                };
                ai_ui::ai_button(("detail-ai", i), label, ready)
                    .tooltip(ui::tip(if ready {
                        kind.tooltip()
                    } else {
                        ai_ui::NOT_CONFIGURED
                    }))
                    .when(ready, |el| {
                        el.on_click(
                            cx.listener(move |this, _, window, cx| this.ask(kind, window, cx)),
                        )
                    })
            }))
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.tab;
        // AI actions need a request: this one, or the response's stored request.
        let ai = !self.raw.is_empty() && (self.is_request || self.request_id.is_some());
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .items_center()
            .bg(c(theme::BG_1))
            .border_b_1()
            .border_color(c(theme::LINE))
            .children(Tab::ALL.iter().map(|&t| {
                let active = t == current;
                Button::new(SharedString::from(t.label()))
                    .label(t.label())
                    .small()
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = t;
                        this.dirty = true;
                        cx.notify();
                    }))
            }))
            .when(ai, |el| el.child(div().flex_1()).child(self.ai_row(cx)))
    }
}

impl Render for MessageDetail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply(window, cx);
        v_flex().size_full().child(self.tab_bar(cx)).child(
            div().flex_1().min_h_0().child(
                Editor::new(&self.editor)
                    .h_full()
                    .bordered(false)
                    .readonly(true),
            ),
        )
    }
}

fn headers_text(head: Option<&http::Head>) -> String {
    match head {
        Some(h) => {
            let mut out = h.start.join(" ");
            out.push('\n');
            for header in &h.headers {
                out.push_str(&format!("{}: {}\n", header.name, header.value));
            }
            out
        }
        None => String::new(),
    }
}

fn params_text(head: Option<&http::Head>, raw: &[u8], is_request: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    if is_request {
        if let Some(h) = head {
            if let Some((_, q)) = h.target().split_once('?') {
                for (k, v) in http::parse_query(q) {
                    lines.push(format!("query  {k} = {v}"));
                }
            }
            let is_form = h.header("content-type").is_some_and(|c| {
                c.to_ascii_lowercase()
                    .contains("application/x-www-form-urlencoded")
            });
            if is_form {
                let body = http::decoded_body(raw);
                for (k, v) in http::parse_query(&String::from_utf8_lossy(&body)) {
                    lines.push(format!("body   {k} = {v}"));
                }
            }
        }
    }
    if lines.is_empty() {
        "(no parameters)".into()
    } else {
        lines.join("\n")
    }
}

fn cookies_text(head: Option<&http::Head>, is_request: bool) -> String {
    let Some(h) = head else { return String::new() };
    let lines: Vec<String> = if is_request {
        http::request_cookies(h)
            .into_iter()
            .map(|(k, v)| format!("{k} = {v}"))
            .collect()
    } else {
        http::response_cookies(h)
            .into_iter()
            .map(|sc| {
                let attrs = if sc.attributes.is_empty() {
                    String::new()
                } else {
                    let a: Vec<String> = sc
                        .attributes
                        .iter()
                        .map(|(k, v)| {
                            if v.is_empty() {
                                k.clone()
                            } else {
                                format!("{k}={v}")
                            }
                        })
                        .collect();
                    format!("   [{}]", a.join("; "))
                };
                format!("{} = {}{}", sc.name, sc.value, attrs)
            })
            .collect()
    };
    if lines.is_empty() {
        "(no cookies)".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{cookies_text, headers_text, params_text};
    use corvid_core::http;

    const REQ: &[u8] = b"GET /search?q=hi&n=2 HTTP/1.1\r\nHost: ex.com\r\nCookie: a=1; b=2\r\n\r\n";
    const RESP: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: sid=xyz; Path=/; HttpOnly\r\n\r\n<p>hi</p>";

    #[test]
    fn headers_and_params() {
        let h = http::parse_head(REQ);
        let hs = headers_text(h.as_ref());
        assert!(hs.contains("GET /search?q=hi&n=2 HTTP/1.1"));
        assert!(hs.contains("Host: ex.com"));
        let ps = params_text(h.as_ref(), REQ, true);
        assert!(ps.contains("query  q = hi"));
        assert!(ps.contains("query  n = 2"));
    }

    #[test]
    fn request_and_response_cookies() {
        let rq = http::parse_head(REQ);
        assert!(cookies_text(rq.as_ref(), true).contains("a = 1"));
        let rs = http::parse_head(RESP);
        let cs = cookies_text(rs.as_ref(), false);
        assert!(cs.contains("sid = xyz"));
        assert!(cs.contains("HttpOnly"));
    }

    #[test]
    fn params_empty_when_none() {
        let h = http::parse_head(RESP);
        assert_eq!(params_text(h.as_ref(), RESP, false), "(no parameters)");
    }
}
