//! Automate: send a templated request over payload sets and tabulate results.

use corvid_service::automate::{AutomateConfig, AutomateResults, Mode, PayloadSet};
use corvid_service::model::Connection;
use corvid_service::replay::default_request;
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Sniper => "Sniper",
        Mode::BatteringRam => "Battering ram",
        Mode::Pitchfork => "Pitchfork",
        Mode::ClusterBomb => "Cluster bomb",
    }
}
const MODES: [Mode; 4] = [
    Mode::Sniper,
    Mode::BatteringRam,
    Mode::Pitchfork,
    Mode::ClusterBomb,
];

struct Load {
    name: String,
    host: String,
    port: String,
    tls: bool,
    template: String,
    payloads: String,
    concurrency: String,
    delay: String,
    grep: String,
    extract: String,
}

pub struct AutomatePage {
    backend: BackendHandle,
    sessions: Vec<Stored<AutomateConfig>>,
    selected: Option<i64>,
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    template: Entity<gpui_kit::component::input::EditorState>,
    payloads: Entity<gpui_kit::component::input::EditorState>,
    concurrency: Entity<InputState>,
    delay: Entity<InputState>,
    grep: Entity<InputState>,
    extract: Entity<InputState>,
    tls: bool,
    mode: Mode,
    results: Option<AutomateResults>,
    load: Option<Load>,
    error: Option<SharedString>,
}

impl AutomatePage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line = |ph: &str, window: &mut Window, cx: &mut Context<Self>| {
            let ph = ph.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let mut this = AutomatePage {
            name: line("Name", window, cx),
            host: line("host", window, cx),
            port: line("443", window, cx),
            template: ui::code_editor(window, cx, "http"),
            payloads: ui::code_editor(window, cx, ""),
            concurrency: line("10", window, cx),
            delay: line("0", window, cx),
            grep: line("grep (optional)", window, cx),
            extract: line("extract regex (optional)", window, cx),
            backend,
            sessions: Vec::new(),
            selected: None,
            tls: true,
            mode: Mode::Sniper,
            results: None,
            load: None,
            error: None,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.automate_sessions().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(list) => {
                        let first = list.first().map(|s| s.id);
                        this.sessions = list;
                        this.error = None;
                        if this.selected.is_none()
                            || !this.sessions.iter().any(|s| Some(s.id) == this.selected)
                        {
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
                let alive = this.update(cx, |this, cx| match ev {
                    corvid_service::ServiceEvent::AutomateChanged { .. } => this.reload(cx),
                    corvid_service::ServiceEvent::AutomateResult { session_id, .. }
                        if this.selected == Some(session_id) =>
                    {
                        this.refresh_results(cx);
                    }
                    _ => {}
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_results(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.results = self.backend.service().automate.results(id);
            cx.notify();
        }
    }

    fn open(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        let Some(cfg) = self
            .sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.data.clone())
        else {
            return;
        };
        self.tls = cfg.connection.is_tls;
        self.mode = cfg.mode;
        let payloads = cfg
            .payload_sets
            .first()
            .map(|p| match p {
                PayloadSet::List(v) => v.join("\n"),
                _ => String::new(),
            })
            .unwrap_or_default();
        self.load = Some(Load {
            name: cfg.name,
            host: cfg.connection.host,
            port: cfg.connection.port.to_string(),
            tls: cfg.connection.is_tls,
            template: String::from_utf8_lossy(&cfg.template).into_owned(),
            payloads,
            concurrency: cfg.concurrency.to_string(),
            delay: cfg.delay_ms.to_string(),
            grep: cfg.grep.unwrap_or_default(),
            extract: cfg.extract.unwrap_or_default(),
        });
        self.results = self.backend.service().automate.results(id);
        cx.notify();
    }

    fn gather(&self, cx: &Context<Self>) -> AutomateConfig {
        let host = self.host.read(cx).value().trim().to_string();
        let port: u16 = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(if self.tls { 443 } else { 80 });
        let payloads: Vec<String> = self
            .payloads
            .read(cx)
            .value()
            .lines()
            .map(|l| l.to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let grep = self.grep.read(cx).value().trim().to_string();
        let extract = self.extract.read(cx).value().trim().to_string();
        AutomateConfig {
            name: self.name.read(cx).value().trim().to_string(),
            connection: Connection {
                host,
                port,
                is_tls: self.tls,
                sni: None,
            },
            template: self.template.read(cx).value().as_bytes().to_vec(),
            mode: self.mode,
            payload_sets: vec![PayloadSet::List(payloads)],
            concurrency: self
                .concurrency
                .read(cx)
                .value()
                .trim()
                .parse()
                .unwrap_or(10),
            delay_ms: self.delay.read(cx).value().trim().parse().unwrap_or(0),
            retries: 0,
            extract: (!extract.is_empty()).then_some(extract),
            grep: (!grep.is_empty()).then_some(grep),
        }
    }

    fn new_session(&mut self, cx: &mut Context<Self>) {
        let conn = Connection {
            host: "example.com".into(),
            port: 443,
            is_tls: true,
            sni: None,
        };
        self.create_session(
            "New attack".into(),
            conn,
            default_request("example.com"),
            cx,
        );
    }

    /// Create an Automate session from a raw request (e.g. from history) and show it in the editor.
    pub fn new_from_request(
        &mut self,
        raw: Vec<u8>,
        connection: Connection,
        cx: &mut Context<Self>,
    ) {
        let line = String::from_utf8_lossy(raw.split(|&b| b == b'\n').next().unwrap_or(&[]))
            .trim()
            .to_string();
        let mut parts = line.split_whitespace();
        let name = match (parts.next(), parts.next()) {
            (Some(m), Some(p)) => {
                let path: String = p.chars().take(60).collect();
                format!("{m} {}{path}", connection.host)
            }
            _ => "From history".to_string(),
        };
        self.create_session(name, connection, raw, cx);
    }

    fn create_session(
        &mut self,
        name: String,
        connection: Connection,
        template: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let cfg = AutomateConfig {
            name,
            connection,
            template,
            mode: Mode::Sniper,
            payload_sets: vec![PayloadSet::List(vec![])],
            concurrency: 10,
            delay_ms: 0,
            retries: 0,
            extract: None,
            grep: None,
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_automate_session(cfg)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    let id = s.id;
                    if !this.sessions.iter().any(|x| x.id == id) {
                        this.sessions.insert(0, s);
                    }
                    // open() fills the editor (template/host/etc.) from the session data.
                    this.open(id, cx);
                    this.reload(cx);
                });
            }
        })
        .detach();
    }

    fn save_and_run(&mut self, run: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let cfg = self.gather(cx);
        let svc = self.backend.service();
        self.error = None;
        let fut = self.backend.call(async move {
            svc.update_automate_session(id, cfg)
                .await
                .map_err(|e| e.to_string())?;
            if run {
                svc.start_automate(id).await.map_err(|e| e.to_string())?;
            }
            Ok::<_, String>(())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.error = r.err().map(Into::into);
                this.refresh_results(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_automate_session(id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    this.selected = None;
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn apply_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(l) = self.load.take() else { return };
        self.tls = l.tls;
        self.name
            .update(cx, |s, cx| s.set_value(l.name, window, cx));
        self.host
            .update(cx, |s, cx| s.set_value(l.host, window, cx));
        self.port
            .update(cx, |s, cx| s.set_value(l.port, window, cx));
        self.template
            .update(cx, |s, cx| s.set_value(l.template, window, cx));
        self.payloads
            .update(cx, |s, cx| s.set_value(l.payloads, window, cx));
        self.concurrency
            .update(cx, |s, cx| s.set_value(l.concurrency, window, cx));
        self.delay
            .update(cx, |s, cx| s.set_value(l.delay, window, cx));
        self.grep
            .update(cx, |s, cx| s.set_value(l.grep, window, cx));
        self.extract
            .update(cx, |s, cx| s.set_value(l.extract, window, cx));
    }

    fn sessions_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.sessions.iter().map(|s| {
            let id = s.id;
            let active = self.selected == Some(id);
            ui::list_row(
                ("attack", id as usize),
                IconName::Zap,
                s.name.clone(),
                None,
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.open(id, cx)))
            .child(
                Button::new(("x", id as usize))
                    .icon(IconName::X)
                    .ghost()
                    .xsmall()
                    .tooltip("Delete attack")
                    .on_click(cx.listener(move |this, _, _, cx| this.delete(id, cx))),
            )
        });
        v_flex().size_full().children(rows)
    }

    fn results_table(&self) -> impl IntoElement {
        let head = h_flex()
            .px_3()
            .py_1()
            .gap_4()
            .bg(c(theme::BG_1))
            .text_xs()
            .text_color(c(theme::FG_DIM))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(div().w(px(44.)).child("#"))
            .child(div().flex_1().child("Payload"))
            .child(div().w(px(56.)).child("Status"))
            .child(div().w(px(80.)).child("Length"))
            .child(div().w(px(70.)).child("Time"))
            .child(div().w(px(50.)).child("Grep"));
        let rows: Vec<AnyElement> = match &self.results {
            Some(r) => r
                .entries
                .iter()
                .map(|e| {
                    h_flex()
                        .px_3()
                        .py(px(3.))
                        .gap_4()
                        .text_xs()
                        .border_b_1()
                        .border_color(c(theme::LINE))
                        .child(
                            div()
                                .w(px(44.))
                                .text_color(c(theme::FG_DIM))
                                .child(e.index.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(e.payloads.join(", ")),
                        )
                        .child(
                            div()
                                .w(px(56.))
                                .child(ui::status_badge(e.status.map(|s| s as i64))),
                        )
                        .child(div().w(px(80.)).child(e.length.to_string()))
                        .child(
                            div()
                                .w(px(70.))
                                .text_color(c(theme::FG_DIM))
                                .child(format!("{} ms", e.roundtrip_ms)),
                        )
                        .child(div().w(px(50.)).when(e.grep_match, |d| {
                            d.child(ui::icon(IconName::Check, 13., theme::OK))
                        }))
                        .into_any_element()
                })
                .collect(),
            None => vec![],
        };
        let empty = rows.is_empty();
        v_flex().size_full().child(head).child(
            div().id("ares").flex_1().min_h_0().overflow_y_scroll().child(if empty {
                ui::empty_state(IconName::Table, "No results yet", "Press Start to send the template over every payload; one row per request shows up here.").into_any_element()
            } else {
                v_flex().children(rows).into_any_element()
            }),
        )
    }

    fn panel(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.selected.is_none() {
            return ui::empty_state(IconName::Zap, "No attack yet", "Press New, mark positions in the request with §payload§, add payloads one per line, then Start.").into_any_element();
        }
        let tls = self.tls;
        let mode = self.mode;
        let progress = self
            .results
            .as_ref()
            .map(|r| {
                format!(
                    "{}/{}{}",
                    r.done,
                    r.total,
                    if r.running { " running" } else { "" }
                )
            })
            .unwrap_or_default();
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(160.)).child(Input::new(&self.name)))
                    .child(ui::caption("Host"))
                    .child(div().w(px(160.)).child(Input::new(&self.host)))
                    .child(div().w(px(64.)).child(Input::new(&self.port)))
                    .child(
                        Button::new("tls")
                            .label(if tls { "TLS" } else { "Plain" })
                            .small()
                            .when(tls, |b| b.primary())
                            .when(!tls, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tls = !this.tls;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(c(theme::FG_DIM)).child(progress))
                    .child(
                        Button::new("save")
                            .icon(IconName::Save)
                            .label("Save")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| this.save_and_run(false, cx))),
                    )
                    .child(
                        Button::new("start")
                            .icon(IconName::Play)
                            .label("Start")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.save_and_run(true, cx))),
                    ),
            )
            .child(ui::error_banner(&self.error))
            .child(
                h_flex()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .items_center()
                    .bg(c(theme::BG_1))
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    .child(ui::caption("Mode"))
                    .children(MODES.iter().map(|&m| {
                        let active = m == mode;
                        Button::new(SharedString::from(mode_label(m)))
                            .label(mode_label(m))
                            .small()
                            .when(active, |b| b.primary())
                            .when(!active, |b| b.ghost())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.mode = m;
                                cx.notify();
                            }))
                    }))
                    .child(div().flex_1())
                    .child(ui::caption("Threads"))
                    .child(div().w(px(56.)).child(Input::new(&self.concurrency)))
                    .child(ui::caption("Delay ms"))
                    .child(div().w(px(64.)).child(Input::new(&self.delay)))
                    .child(div().w(px(150.)).child(Input::new(&self.grep)))
                    .child(div().w(px(170.)).child(Input::new(&self.extract))),
            )
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("automate-split")
                        .child(
                            resizable_panel().child(
                                h_flex()
                                    .items_stretch()
                                    .size_full()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .border_r_1()
                                            .border_color(c(theme::LINE))
                                            .child(ui::section(
                                                "Template — mark positions with §payload§",
                                            ))
                                            .child(ui::editor(&self.template, false)),
                                    )
                                    .child(
                                        v_flex()
                                            .w(px(280.))
                                            .child(ui::section("Payloads — one per line"))
                                            .child(ui::editor(&self.payloads, false)),
                                    ),
                            ),
                        )
                        .child(resizable_panel().size(px(260.)).child(self.results_table())),
                ),
            )
            .into_any_element()
    }
}

impl Render for AutomatePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_load(window, cx);
        let side = v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption(format!("{} attacks", self.sessions.len())))
                    .child(div().flex_1())
                    .child(
                        Button::new("new")
                            .icon(IconName::Plus)
                            .label("New")
                            .small()
                            .tooltip("New Automate attack")
                            .on_click(cx.listener(|this, _, _, cx| this.new_session(cx))),
                    ),
            )
            .child(
                div()
                    .id("aslist")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.sessions_list(cx)),
            );
        ui::page_split("automate", 220., true, side, self.panel(cx), cx)
    }
}
