//! Parameter discovery: probe a request with candidate query-parameter names and
//! list the ones the server reacts to. Probes are sent via the backend and are not
//! stored in history.

use corvid_service::model::Connection;
use corvid_service::paramdiscovery::ParamReport;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct ParamDiscoveryPage {
    backend: BackendHandle,
    host: Entity<InputState>,
    port: Entity<InputState>,
    tls: bool,
    request: Entity<EditorState>,
    words: Entity<EditorState>,
    report: Option<ParamReport>,
    running: bool,
    error: Option<SharedString>,
}

const DEFAULT_REQUEST: &str = "GET / HTTP/1.1\r\nHost: example.com\r\nUser-Agent: corvid\r\nAccept: */*\r\nConnection: close\r\n\r\n";
const DEFAULT_WORDS: &str = "id\nuser\nuser_id\nadmin\ndebug\ntest\npage\nlimit\noffset\nsort\norder\nq\nquery\nsearch\nredirect\nurl\nnext\ncallback\ntoken\napi_key\nformat\ncallback\nlang\nref\nutm_source\nfilter\nfields\ninclude\nexpand\npreview\n";

impl ParamDiscoveryPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder("host, e.g. example.com"));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder("443"));
        let request = ui::code_editor(window, cx, DEFAULT_REQUEST);
        let words = ui::code_editor(window, cx, DEFAULT_WORDS);
        ParamDiscoveryPage {
            backend,
            host,
            port,
            tls: true,
            request,
            words,
            report: None,
            running: false,
            error: None,
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        let host = self.host.read(cx).value().trim().to_string();
        if host.is_empty() {
            self.error = Some("Host is required".into());
            cx.notify();
            return;
        }
        let port: u16 = self
            .port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(if self.tls { 443 } else { 80 });
        let conn = Connection {
            host,
            port,
            is_tls: self.tls,
            sni: None,
        };
        let raw = self
            .request
            .read(cx)
            .value()
            .replace('\n', "\r\n")
            .into_bytes();
        let words: Vec<String> = self
            .words
            .read(cx)
            .value()
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if words.is_empty() {
            self.error = Some("Add at least one candidate parameter".into());
            cx.notify();
            return;
        }
        self.running = true;
        self.error = None;
        self.report = None;
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.discover_params(&conn, &raw, &words)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                match r {
                    Ok(report) => this.report = Some(report),
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn results(&self, r: &ParamReport) -> AnyElement {
        let header = h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(div().text_sm().child(format!(
                "Baseline {} · {} bytes",
                r.baseline_status, r.baseline_length
            )))
            .child(div().flex_1())
            .child(ui::caption(format!(
                "tested {} · {} reacted",
                r.tested,
                r.hits.len()
            )));
        if r.hits.is_empty() {
            return v_flex()
                .child(header)
                .child(
                    div()
                        .p_4()
                        .text_color(c(theme::FG_FAINT))
                        .child("No candidate parameters changed the response."),
                )
                .into_any_element();
        }
        let rows = r.hits.iter().map(|h| {
            h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(c(theme::LINE))
                .child(
                    div()
                        .min_w(px(160.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(h.name.clone()),
                )
                .child(ui::tag(
                    h.status.to_string(),
                    c(if h.status_changed {
                        theme::ACCENT
                    } else {
                        theme::FG_DIM
                    }),
                ))
                .child(ui::caption(format!("{} B", h.length)))
                .child(div().flex_1())
                .when(h.reflected, |e| {
                    e.child(ui::tag("reflected", c(theme::ERR)))
                })
                .when(h.status_changed, |e| {
                    e.child(ui::tag("status Δ", c(theme::ACCENT)))
                })
                .when(h.length_changed, |e| {
                    e.child(ui::tag("length Δ", c(theme::OK)))
                })
        });
        v_flex()
            .child(header)
            .child(v_flex().children(rows))
            .into_any_element()
    }
}

impl Render for ParamDiscoveryPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running;
        ui::page_split(
            "paramdiscovery",
            420.,
            true,
                v_flex()
                    .size_full()
                    .child(
                        ui::toolbar()
                            .child(div().w(px(180.)).child(Input::new(&self.host)))
                            .child(div().w(px(64.)).child(Input::new(&self.port)))
                            .child(
                                Button::new("tls")
                                    .icon(if self.tls { IconName::Lock } else { IconName::LockOpen })
                                    .label(if self.tls { "TLS" } else { "Plain" })
                                    .small()
                                    .when(self.tls, |b| b.primary())
                                    .when(!self.tls, |b| b.ghost())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.tls = !this.tls;
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("run")
                                    .icon(IconName::Play)
                                    .label(if running { "Running…" } else { "Run" })
                                    .small()
                                    .primary()
                                    .when(running, |b| b.disabled(true))
                                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                            ),
                    )
                    .child(ui::error_banner(&self.error))
                    .child(ui::section("Base request"))
                    .child(v_flex().flex_1().min_h_0().child(ui::editor(&self.request, false)))
                    .child(ui::section("Candidate parameters"))
                    .child(v_flex().flex_1().min_h_0().child(ui::editor(&self.words, false))),
                div().size_full().child(match &self.report {
                    Some(r) => self.results(r),
                    None => v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .child(if running { ui::empty_state(IconName::Loader, "Probing…", "Each candidate is sent in batches and compared with the baseline response.") } else { ui::empty_state(IconName::ScanSearch, "No results yet", "Set a host, paste a base request and a list of candidate names, then press Run. Parameters that change the response are listed here.") })
                        .into_any_element(),
                }),
            cx,
        )
    }
}
