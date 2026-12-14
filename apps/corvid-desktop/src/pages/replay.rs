//! Replay: editable requests sent on demand, grouped into sessions.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;
use corvid_service::model::{Connection, ReplaySession};
use corvid_service::replay::RequestSource;
use corvid_store::Stored;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

actions!(corvid_replay, [ReplaySend]);

/// One attempt in a session's history, for the attempt strip.
#[derive(Clone)]
struct Attempt {
    id: i64,
    status: Option<i64>,
    rtt: Option<i64>,
    length: Option<i64>,
    failed: bool,
    draft: bool,
}

/// A snapshot to push into the editors on the next render (which has a window).
struct Load {
    raw: String,
    host: String,
    port: String,
    tls: bool,
    resp: Vec<u8>,
}

pub struct ReplayPage {
    backend: BackendHandle,
    sessions: Vec<Stored<ReplaySession>>,
    selected: Option<i64>,
    active_entry: Option<i64>,
    /// The active request as loaded, when shown abbreviated: (shown text, real bytes).
    req_original: Option<(String, Vec<u8>)>,
    tls: bool,
    req: Entity<EditorState>,
    resp: Entity<MessageDetail>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    load: Option<Load>,
    sending: bool,
    error: Option<SharedString>,
    attempts: Vec<Attempt>,
    collections: Vec<(i64, String)>,
    flash: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl ReplayPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req = ui::code_editor(window, cx, "http");
        let resp = cx.new(|cx| MessageDetail::new(false, window, cx));
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("host"));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("443"));
        // Ctrl/Cmd+Enter in the request editor sends it.
        let subs = vec![cx.subscribe(&req, |this, _, ev: &InputEvent, cx| {
            if let InputEvent::PressEnter { secondary: true, .. } = ev {
                this.send(cx);
            }
        })];
        let mut this = ReplayPage {
            backend,
            sessions: Vec::new(),
            selected: None,
            active_entry: None,
            req_original: None,
            tls: true,
            req,
            resp,
            host,
            port,
            load: None,
            sending: false,
            error: None,
            attempts: Vec::new(),
            collections: Vec::new(),
            flash: None,
            _subs: subs,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let sessions = svc.replay_sessions().await.map_err(|e| e.to_string())?;
            let cols = svc.replay_collections().await.map(|v| v.into_iter().map(|c| (c.id, c.name.clone())).collect()).unwrap_or_default();
            Ok::<_, String>((sessions, cols))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((list, cols)) => {
                        this.collections = cols;
                        let first = list.first().map(|s| s.id);
                        this.sessions = list;
                        this.error = None;
                        if this.selected.is_none() || !this.sessions.iter().any(|s| Some(s.id) == this.selected) {
                            if let Some(id) = first {
                                this.open(id, cx);
                            }
                        }
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                if matches!(ev, corvid_service::ServiceEvent::ReplayChanged) && this.update(cx, |this, cx| this.reload(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn open(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.flash = None;
        let svc = self.backend.service();
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let session = svc.replay_session(id).await.ok().flatten()?;
            let entry_id = session.active_entry?;
            let entry = svc.replay_entry(entry_id).await.ok().flatten()?;
            let (raw_bytes, conn) = entry.current();
            // Binary or huge bodies are shown abbreviated; `send` restores them.
            let (raw, abbreviated) = corvid_core::http::display_text(raw_bytes, corvid_core::http::MAX_DISPLAY_BODY);
            let original = abbreviated.then(|| (raw.clone(), raw_bytes.to_vec()));
            let conn = conn.clone();
            // The response, if this entry was already sent.
            let resp = match entry.request_id {
                Some(rid) => (async {
                    let p = ws.current().await?;
                    let r = p.request(rid).await.ok().flatten()?;
                    let s = r.response.as_ref()?;
                    p.raw(s.raw_id).await.ok()
                })
                .await,
                None => None,
            };
            // The session's attempts (most recent 40), with response metadata.
            let mut attempts = Vec::new();
            let entries = svc.replay_entries(id).await.unwrap_or_default();
            let p = ws.current().await;
            for e in entries.iter().rev().take(40).rev() {
                let row = match (e.request_id, p.as_ref()) {
                    (Some(rid), Some(p)) => p.request(rid).await.ok().flatten(),
                    _ => None,
                };
                let r = row.as_ref().and_then(|r| r.response.as_ref());
                attempts.push(Attempt {
                    id: e.id,
                    status: r.map(|r| r.status_code),
                    rtt: r.map(|r| r.roundtrip_time),
                    length: r.map(|r| r.length),
                    failed: e.error.is_some(),
                    draft: e.request_id.is_none(),
                });
            }
            Some((entry_id, raw, original, conn, resp, entry.error.clone(), attempts))
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some((entry_id, raw, original, conn, resp, err, attempts)) = got {
                    this.req_original = original;
                    this.attempts = attempts;
                    this.active_entry = Some(entry_id);
                    this.tls = conn.is_tls;
                    this.error = err.map(Into::into);
                    this.load = Some(Load {
                        raw,
                        host: conn.host,
                        port: conn.port.to_string(),
                        tls: conn.is_tls,
                        resp: resp.unwrap_or_default(),
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.create_replay_session(RequestSource::Empty, None, None).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| this.open(s.id, cx));
            }
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.delete_replay_sessions(&[id]).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    this.selected = None;
                    this.active_entry = None;
                    this.req_original = None;
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let (Some(session_id), Some(entry_id)) = (self.selected, self.active_entry) else { return };
        let text = self.req.read(cx).value().to_string();
        let raw = match &self.req_original {
            Some((shown, bytes)) if *shown == text => bytes.clone(),
            Some((_, bytes)) => corvid_core::http::splice_edited_head(&text, bytes),
            None => text.into_bytes(),
        };
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self.port.read(cx).value().trim().parse().unwrap_or(if self.tls { 443 } else { 80 });
        let conn = Connection { host, port, is_tls: self.tls, sni: None };
        let svc = self.backend.service();
        let ws = self.backend.server.workspace.clone();
        self.sending = true;
        self.error = None;
        cx.notify();
        let fut = self.backend.call(async move {
            svc.update_replay_draft(entry_id, raw, conn).await.map_err(|e| e.to_string())?;
            let entry = svc.send_replay(session_id).await.map_err(|e| e.to_string())?;
            let (raw, c) = entry.current();
            let sent_raw = raw.len();
            let conn = c.clone();
            let resp = match entry.request_id {
                Some(rid) => (async {
                    let p = ws.current().await?;
                    let r = p.request(rid).await.ok().flatten()?;
                    let s = r.response.as_ref()?;
                    p.raw(s.raw_id).await.ok()
                })
                .await,
                None => None,
            };
            Ok::<_, String>((entry.id, sent_raw, conn, resp, entry.error.clone()))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                match r {
                    Ok((_entry_id, _raw, _conn, _resp, err)) => {
                        // Re-read the session: new active entry, attempts and response.
                        this.open(session_id, cx);
                        this.error = err.map(Into::into);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(load) = self.load.take() else { return };
        self.tls = load.tls;
        self.req.update(cx, |e, cx| e.set_value(load.raw, window, cx));
        self.resp.update(cx, |d, cx| d.set_raw(load.resp, cx));
        self.host.update(cx, |s, cx| s.set_value(load.host, window, cx));
        self.port.update(cx, |s, cx| s.set_value(load.port, window, cx));
    }

    /// Make an earlier attempt the active one and load it.
    fn pick_attempt(&mut self, entry_id: i64, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected else { return };
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.set_active_replay_entry(session_id, entry_id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => this.open(session_id, cx),
                Err(e) => {
                    this.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn step_attempt(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(pos) = self.attempts.iter().position(|a| Some(a.id) == self.active_entry) else { return };
        let next = pos as isize + delta;
        if next < 0 || next as usize >= self.attempts.len() {
            return;
        }
        let id = self.attempts[next as usize].id;
        self.pick_attempt(id, cx);
    }

    fn copy_curl(&mut self, cx: &mut Context<Self>) {
        let raw = self.req.read(cx).value().to_string();
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self.port.read(cx).value().trim().parse().unwrap_or(if self.tls { 443 } else { 80 });
        cx.write_to_clipboard(ClipboardItem::new_string(corvid_core::http::to_curl(raw.as_bytes(), &host, port, self.tls)));
        self.flash = Some("Copied as cURL".into());
        cx.notify();
    }

    fn sessions_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut groups: Vec<(String, Vec<&Stored<ReplaySession>>)> = Vec::new();
        for s in &self.sessions {
            let name = self.collections.iter().find(|(id, _)| *id == s.collection_id).map(|(_, n)| n.clone()).unwrap_or_else(|| "Sessions".into());
            match groups.iter_mut().find(|(n, _)| *n == name) {
                Some((_, v)) => v.push(s),
                None => groups.push((name, vec![s])),
            }
        }
        v_flex().children(groups.into_iter().map(|(name, list)| {
            let n = list.len();
            v_flex()
                .child(
                    h_flex()
                        .h(px(26.))
                        .px_3()
                        .gap_2()
                        .items_center()
                        .child(ui::icon(IconName::FolderOpen, 12., theme::FG_FAINT))
                        .child(div().flex_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG_FAINT)).child(name.to_uppercase()))
                        .child(div().text_xs().text_color(c(theme::FG_FAINT)).child(n.to_string())),
                )
                .children(list.into_iter().map(|s| {
                    let id = s.id;
                    let active = self.selected == Some(id);
                    h_flex()
                        .id(("rs", id as usize))
                        .h(px(32.))
                        .pl_3()
                        .pr_1()
                        .gap_2()
                        .items_center()
                        .cursor_pointer()
                        .border_l_2()
                        .border_color(if active { c(theme::ACCENT) } else { gpui_kit::transparent_black() })
                        .when(active, |e| e.bg(ca(theme::ACCENT, 0.10)))
                        .hover(|e| e.bg(c(theme::BG_2)))
                        .on_click(cx.listener(move |this, _, _, cx| this.open(id, cx)))
                        .child(ui::icon(IconName::Repeat, 13., if active { theme::ACCENT } else { theme::FG_DIM }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_sm()
                                .text_color(c(if active { theme::FG } else { theme::FG_DIM }))
                                .child(s.name.clone()),
                        )
                        .child(
                            Button::new(("x", id as usize))
                                .icon(IconName::X)
                                .ghost()
                                .xsmall()
                                .tooltip("Delete session")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let name = this.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default();
                                    ui::confirm(window, cx, "Delete Replay session?", format!("\"{name}\" and all its attempts will be removed."), "Delete session", move |this, _, cx| this.delete(id, cx));
                                })),
                        )
                }))
        }))
    }

    fn attempts_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pos = self.attempts.iter().position(|a| Some(a.id) == self.active_entry);
        let total = self.attempts.len();
        h_flex()
            .h(px(34.))
            .px_2()
            .gap_1()
            .items_center()
            .bg(c(theme::BG))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(ui::icon(IconName::Clock, 13., theme::FG_FAINT))
            .child(ui::caption(match pos {
                Some(p) => format!("Attempt {} of {total}", p + 1),
                None => "No attempts".into(),
            }))
            .child(
                Button::new("prev")
                    .icon(IconName::ChevronLeft)
                    .ghost()
                    .tooltip("Previous attempt")
                    .xsmall()
                    .disabled(pos.is_none_or(|p| p == 0))
                    .on_click(cx.listener(|this, _, _, cx| this.step_attempt(-1, cx))),
            )
            .child(
                Button::new("next")
                    .icon(IconName::ChevronRight)
                    .ghost()
                    .tooltip("Next attempt")
                    .xsmall()
                    .disabled(pos.is_none_or(|p| p + 1 >= total))
                    .on_click(cx.listener(|this, _, _, cx| this.step_attempt(1, cx))),
            )
            .child(
                h_flex()
                    .id("attempts")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(self.attempts.iter().enumerate().map(|(i, a)| {
                        let active = Some(a.id) == self.active_entry;
                        let id = a.id;
                        let col = if a.failed {
                            c(theme::ERR)
                        } else if a.draft {
                            c(theme::FG_FAINT)
                        } else {
                            theme::status_color(a.status)
                        };
                        let label = if a.failed {
                            "error".to_string()
                        } else if a.draft {
                            "draft".to_string()
                        } else {
                            a.status.map(|s| s.to_string()).unwrap_or_else(|| "—".into())
                        };
                        h_flex()
                            .id(("att", i))
                            .flex_shrink_0()
                            .h(px(22.))
                            .px_2()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if active { c(theme::ACCENT) } else { c(theme::LINE) })
                            .bg(if active { ca(theme::ACCENT, 0.10) } else { c(theme::BG_2) })
                            .on_click(cx.listener(move |this, _, _, cx| this.pick_attempt(id, cx)))
                            .child(div().text_xs().text_color(c(theme::FG_FAINT)).child(format!("{}", i + 1)))
                            .child(div().size(px(6.)).bg(col))
                            .child(div().text_xs().text_color(c(theme::FG_DIM)).child(label))
                    })),
            )
    }

    fn workbench(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.selected.is_none() {
            return ui::empty_state(IconName::Repeat, "No replay session", "Press New, or right-click a request in HTTP History and choose Send to Replay.").into_any_element();
        }
        let tls = self.tls;
        let sending = self.sending;
        let current = self.attempts.iter().find(|a| Some(a.id) == self.active_entry).cloned();
        let resp_meta = h_flex()
            .gap_2()
            .items_center()
            .when_some(current.clone().filter(|a| !a.draft), |el, a| {
                el.child(ui::status_badge(a.status))
                    .when_some(a.length, |el, l| el.child(ui::caption(ui::human_bytes(l))))
                    .when_some(a.rtt, |el, r| el.child(ui::caption(format!("{r} ms"))))
            });
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(
                        div()
                            .id("tls")
                            .h(px(26.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if tls { ca(theme::OK, 0.5) } else { c(theme::LINE) })
                            .bg(if tls { ca(theme::OK, 0.10) } else { c(theme::BG_2) })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tls = !this.tls;
                                cx.notify();
                            }))
                            .child(ui::icon(if tls { IconName::Lock } else { IconName::LockOpen }, 12., if tls { theme::OK } else { theme::FG_DIM }))
                            .child(div().text_xs().text_color(c(if tls { theme::OK } else { theme::FG_DIM })).child(if tls { "HTTPS" } else { "HTTP" })),
                    )
                    .child(div().flex_1().min_w(px(140.)).max_w(px(320.)).child(Input::new(&self.host).small().prefix(ui::icon(IconName::Globe, 12., theme::FG_FAINT))))
                    .child(div().w(px(80.)).child(Input::new(&self.port).small().prefix(ui::caption(":"))))
                    .child(div().flex_1())
                    .when_some(self.flash.clone(), |el, f| el.child(div().text_xs().text_color(c(theme::OK)).child(f)))
                    .child(Button::new("curl").icon(IconName::Copy).label("cURL").ghost().small().tooltip("Copy the request as cURL").on_click(cx.listener(|this, _, _, cx| this.copy_curl(cx))))
                    .child(
                        Button::new("send")
                            .icon(IconName::Send)
                            .label(if sending { "Sending…" } else { "Send" })
                            .small()
                            .primary()
                            .loading(sending)
                            .disabled(sending)
                            .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                    )
                    .child(ui::kbd("Ctrl ↵")),
            )
            .child(self.attempts_strip(cx))
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("replay-split")
                        .child(resizable_panel().child(
                            v_flex()
                                .size_full()
                                .border_r_1()
                                .border_color(c(theme::LINE))
                                .child(ui::section_with("Request", ui::caption("editable")))
                                .child(ui::editor(&self.req, false)),
                        ))
                        .child(resizable_panel().child(
                            v_flex().size_full().child(ui::section_with("Response", resp_meta)).child(div().flex_1().min_h_0().child(self.resp.clone())),
                        )),
                ),
            )
            .into_any_element()
    }
}

impl Render for ReplayPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_load(window, cx);
        let side = v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption(format!("{} sessions", self.sessions.len())))
                    .child(div().flex_1())
                    .child(Button::new("new").icon(IconName::Plus).label("New").small().tooltip("New Replay session").on_click(cx.listener(|this, _, _, cx| this.new_session(cx)))),
            )
            .child(div().id("rlist").flex_1().min_h_0().overflow_y_scroll().child(self.sessions_list(cx)));
        div()
            .key_context("Replay")
            .on_action(cx.listener(|this, _: &ReplaySend, _, cx| this.send(cx)))
            .size_full()
            .child(ui::page_split("replay", 240., true, side, self.workbench(cx), cx))
    }
}
