//! Intercept: hold matching requests, responses and WebSocket messages for
//! edit, forward or drop.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;
use corvid_service::intercept::{Kind, Pending};

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

pub struct InterceptPage {
    backend: BackendHandle,
    items: Vec<Pending>,
    selected: Option<u64>,
    editor: Entity<EditorState>,
    running: bool,
    req_enabled: bool,
    resp_enabled: bool,
    ws_enabled: bool,
    load: Option<String>,
    filter: Entity<InputState>,
    /// Filter text to push into the input at the next render.
    filter_load: Option<String>,
    flash: Option<SharedString>,
    _subs: Vec<Subscription>,
}

/// Which message kind an intercept toggle controls.
#[derive(Clone, Copy)]
enum Toggle {
    Requests,
    Responses,
    WebSockets,
}

impl InterceptPage {
    /// The selected held request as raw bytes (the editor text when edited) plus its
    /// connection. `None` for responses, WebSocket messages or no selection.
    pub fn selected_raw(&self, cx: &App) -> Option<(Vec<u8>, corvid_service::Connection)> {
        let id = self.selected?;
        let p = self.items.iter().find(|p| p.id == id)?;
        if p.kind != Kind::Request {
            return None;
        }
        let text = self.editor.read(cx).value().to_string();
        let raw = {
            let (shown, abbreviated) = editor_text(&p.raw);
            if shown == text {
                p.raw.clone()
            } else if abbreviated {
                corvid_core::http::splice_edited_head(&text, &p.raw)
            } else {
                text.into_bytes()
            }
        };
        let conn = corvid_service::Connection { host: p.target.host.clone(), port: p.target.port, is_tls: p.target.tls, sni: None };
        Some((raw, conn))
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = ui::code_editor(window, cx, "http");
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Hold only requests matching HTTPQL, e.g. req.host.cont:\"api\" — Enter saves"));
        let subs = vec![
            cx.subscribe(&filter, |this, state, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let q = state.read(cx).value().trim().to_string();
                    this.save_filter(q, cx);
                }
            }),
            // Ctrl/Cmd+Enter in the editor forwards the held message.
            cx.subscribe(&editor, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { secondary: true, .. } = ev {
                    this.forward(cx);
                }
            }),
        ];
        let mut this = InterceptPage {
            backend,
            items: Vec::new(),
            selected: None,
            editor,
            running: false,
            req_enabled: false,
            resp_enabled: false,
            ws_enabled: false,
            load: None,
            filter,
            filter_load: None,
            flash: None,
            _subs: subs,
        };
        this.refresh_queue(cx);
        this.refresh_options(cx);
        this.listen(cx);
        this
    }

    fn refresh_queue(&mut self, cx: &mut Context<Self>) {
        let items = self.backend.service().intercept.list();
        if self.selected.is_none() || !items.iter().any(|p| Some(p.id) == self.selected) {
            self.selected = items.first().map(|p| p.id);
            if let Some(p) = items.first() {
                self.load = Some(editor_text(&p.raw).0);
            } else {
                self.load = Some(String::new());
            }
        }
        self.items = items;
        cx.notify();
    }

    fn refresh_options(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let running = svc.intercept_running().await.unwrap_or(false);
            let opts = svc.intercept_options().await.ok();
            (running, opts)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((running, opts)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.running = running;
                    if let Some(o) = opts {
                        this.req_enabled = o.request_enabled;
                        this.resp_enabled = o.response_enabled;
                        this.ws_enabled = o.ws_enabled;
                        this.filter_load = Some(o.request_filter.unwrap_or_default());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                let alive = this.update(cx, |this, cx| match ev {
                    corvid_service::ServiceEvent::InterceptQueueChanged => this.refresh_queue(cx),
                    corvid_service::ServiceEvent::InterceptOptionsChanged => this.refresh_options(cx),
                    _ => {}
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        if let Some(p) = self.items.iter().find(|p| p.id == id) {
            self.load = Some(editor_text(&p.raw).0);
        }
        cx.notify();
    }

    fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.set_intercept_running(running).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.refresh_options(cx));
        })
        .detach();
    }

    fn set_enabled(&mut self, which: Toggle, value: bool, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let mut o = svc.intercept_options().await.map_err(|e| e.to_string())?;
            match which {
                Toggle::Requests => o.request_enabled = value,
                Toggle::Responses => o.response_enabled = value,
                Toggle::WebSockets => o.ws_enabled = value,
            }
            svc.set_intercept_options(o).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.refresh_options(cx));
        })
        .detach();
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let text = self.editor.read(cx).value().to_string();
        // Unchanged text forwards the original bytes, so binary payloads shown
        // lossily as text are not corrupted.
        // Binary or very large bodies are shown abbreviated; an edit then changes
        // only the head and the original body bytes are kept.
        let edited = self.items.iter().find(|p| p.id == id).and_then(|p| {
            let (shown, abbreviated) = editor_text(&p.raw);
            if shown == text {
                None
            } else if abbreviated {
                Some(corvid_core::http::splice_edited_head(&text, &p.raw))
            } else {
                Some(text.into_bytes())
            }
        });
        self.backend.service().forward_intercept(id, edited, true);
        self.refresh_queue(cx);
    }

    fn drop_one(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        self.backend.service().drop_intercept(id);
        self.refresh_queue(cx);
    }

    fn apply_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(q) = self.filter_load.take() {
            if self.filter.read(cx).value() != q.as_str() {
                self.filter.update(cx, |s, cx| s.set_value(q, window, cx));
            }
        }
        let Some(text) = self.load.take() else { return };
        self.editor.update(cx, |e, cx| e.set_value(text, window, cx));
    }

    fn save_filter(&mut self, q: String, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let mut o = svc.intercept_options().await.map_err(|e| e.to_string())?;
            o.request_filter = (!q.is_empty()).then_some(q);
            svc.set_intercept_options(o).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.flash = Some(match r {
                    Ok(_) => "Filter saved".into(),
                    Err(e) => format!("Filter not saved: {e}").into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn forward_all(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        for p in &self.items {
            svc.forward_intercept(p.id, None, true);
        }
        self.selected = None;
        self.refresh_queue(cx);
    }

    fn drop_all(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        for p in &self.items {
            svc.drop_intercept(p.id);
        }
        self.selected = None;
        self.refresh_queue(cx);
    }

    fn queue_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = chrono::Utc::now();
        let rows = self.items.iter().map(|p| {
            let id = p.id;
            let active = self.selected == Some(id);
            let (kind, color, name) = match (p.kind, &p.ws) {
                (Kind::Request, _) => ("REQ", theme::ACCENT, IconName::ArrowUpRight),
                (Kind::Response, _) => ("RES", theme::REDIR, IconName::ArrowDownLeft),
                (Kind::StreamWs, Some(w)) if w.direction == corvid_proxy::ws::Direction::ServerToClient => ("WS", theme::OK, IconName::ArrowDown),
                (Kind::StreamWs, _) => ("WS", theme::OK, IconName::ArrowUp),
            };
            let head = corvid_core::http::parse_head(&p.raw);
            let (method, line) = match p.kind {
                Kind::StreamWs => {
                    let text = String::from_utf8_lossy(&p.raw[..p.raw.len().min(120)]).replace(['\r', '\n'], " ");
                    (None, text)
                }
                Kind::Request => (head.as_ref().map(|h| h.method().to_string()), head.as_ref().map(|h| h.target().to_string()).unwrap_or_default()),
                Kind::Response => (None, String::from_utf8_lossy(p.raw.split(|b| *b == b'\n').next().unwrap_or_default()).trim().to_string()),
            };
            let age = (now - p.created_at).num_seconds().max(0);
            h_flex()
                .id(("held", id as usize))
                .h(px(46.))
                .pr_3()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .border_b_1()
                .border_color(c(theme::LINE_SOFT))
                .when(active, |e| e.bg(ca(theme::ACCENT, 0.08)))
                .hover(|e| e.bg(c(theme::BG_2)))
                .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
                .child(div().w(px(3.)).h_full().bg(if active { c(theme::ACCENT) } else { c(color) }))
                .child(ui::icon(name, 13., color))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(match method {
                                    Some(m) => ui::method_badge(&m).w_auto().into_any_element(),
                                    None => ui::tag(kind, c(color)).into_any_element(),
                                })
                                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().child(line)),
                        )
                        .child(ui::caption(p.target.authority())),
                )
                .child(ui::caption(if age < 60 { format!("{age}s") } else { format!("{}m", age / 60) }))
        });
        v_flex().children(rows)
    }

    fn panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(p) = self.selected.and_then(|id| self.items.iter().find(|p| p.id == id)) else {
            return (if self.running {
                ui::empty_state(IconName::Hourglass, "Waiting for a matching message…", "Requests that match the intercept filter stop here until you forward or drop them.")
            } else {
                ui::empty_state(IconName::Hand, "Intercept is off", "Turn it on to hold requests in flight, edit them, then forward or drop them.")
            })
            .into_any_element();
        };
        let kind = match p.kind {
            Kind::Request => "Held request",
            Kind::Response => "Held response",
            Kind::StreamWs => "Held WebSocket message",
        };
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::icon(IconName::Hand, 14., theme::ACCENT))
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(kind))
                    .child(ui::caption(p.target.authority()))
                    .child(div().flex_1())
                    .child(Button::new("drop").icon(IconName::Ban).label("Drop").small().ghost().on_click(cx.listener(|this, _, _, cx| this.drop_one(cx))))
                    .child(Button::new("fwd").icon(IconName::Send).label("Forward").small().primary().on_click(cx.listener(|this, _, _, cx| this.forward(cx))))
                    .child(ui::kbd("Ctrl ↵")),
            )
            .child(ui::editor(&self.editor, false))
            .into_any_element()
    }
}

impl Render for InterceptPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_load(window, cx);
        let running = self.running;
        let req_on = self.req_enabled;
        let resp_on = self.resp_enabled;
        let ws_on = self.ws_enabled;
        let n = self.items.len();
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(
                        h_flex()
                            .id("run")
                            .h(px(28.))
                            .px_3()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .bg(if running { ca(theme::ACCENT, 0.16) } else { c(theme::BG_2) })
                            .border_1()
                            .border_color(if running { c(theme::ACCENT) } else { c(theme::LINE) })
                            .on_click(cx.listener(move |this, _, _, cx| this.set_running(!running, cx)))
                            .child(ui::icon(if running { IconName::Pause } else { IconName::Play }, 13., if running { theme::ACCENT } else { theme::FG_DIM }))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(if running { theme::ACCENT } else { theme::FG_DIM }))
                                    .child(if running { "Intercepting" } else { "Passthrough" }),
                            ),
                    )
                    .child(div().w(px(1.)).h(px(20.)).bg(c(theme::LINE)))
                    .child(ui::switch_chip("req", IconName::ArrowUpRight, "Requests", req_on, theme::ACCENT).on_click(cx.listener(move |this, _, _, cx| this.set_enabled(Toggle::Requests, !req_on, cx))))
                    .child(ui::switch_chip("res", IconName::ArrowDownLeft, "Responses", resp_on, theme::REDIR).on_click(cx.listener(move |this, _, _, cx| this.set_enabled(Toggle::Responses, !resp_on, cx))))
                    .child(ui::switch_chip("ws", IconName::Cable, "WebSockets", ws_on, theme::OK).on_click(cx.listener(move |this, _, _, cx| this.set_enabled(Toggle::WebSockets, !ws_on, cx))))
                    .child(div().flex_1())
                    .child(ui::tag(format!("{n} held"), c(if n > 0 { theme::ACCENT } else { theme::FG_DIM })))
                    .child(Button::new("fwd-all").icon(IconName::ChevronsRight).label("Forward all").small().ghost().disabled(n == 0).on_click(cx.listener(|this, _, _, cx| this.forward_all(cx))))
                    .child(Button::new("drop-all").icon(IconName::Ban).label("Drop all").small().ghost().disabled(n == 0).on_click(cx.listener(|this, _, _, cx| this.drop_all(cx)))),
            )
            .child(
                h_flex()
                    .h(px(38.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(c(theme::BG_1))
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    .child(ui::icon(IconName::ListFilter, 13., theme::FG_DIM))
                    .child(div().flex_1().child(Input::new(&self.filter).small().cleanable(true)))
                    .when_some(self.flash.clone(), |el, f| el.child(div().text_xs().text_color(c(theme::OK)).child(f))),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .w(px(320.))
                            .h_full()
                            .bg(c(theme::BG_1))
                            .border_r_1()
                            .border_color(c(theme::LINE))
                            .child(ui::section_with("Queue", ui::caption(if n == 0 { "empty".to_string() } else { format!("{n} waiting") })))
                            .child(
                                div()
                                    .id("qlist")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .when(n == 0, |el| el.child(div().p_4().child(ui::caption("Nothing held right now."))))
                                    .child(self.queue_list(cx)),
                            ),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(self.panel(cx))),
            )
    }
}

/// What the intercept editor shows for a message, and whether it is abbreviated.
fn editor_text(raw: &[u8]) -> (String, bool) {
    corvid_core::http::display_text(raw, corvid_core::http::MAX_DISPLAY_BODY)
}
