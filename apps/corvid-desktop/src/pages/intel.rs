//! Traffic Intel: a local model learned from captured traffic. Shows endpoints
//! the structure implies but were never requested, risky requests grouped by
//! bug class, statistical anomalies and the likely request flow.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use corvid_core::http;
use corvid_service::intel::{
    self, Anomaly, EndpointKey, EndpointPrediction, NextRequest, ParamPrediction, Sample, Snapshot,
    Tag,
};
use corvid_service::model::Connection;
use corvid_service::replay::RequestSource;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

/// What the page asks the shell to do.
pub enum IntelEvent {
    Replay(i64),
    Analyze(i64),
    /// A replay session was created from a predicted endpoint.
    OpenedReplay(String),
    Toast(String),
}

impl EventEmitter<IntelEvent> for IntelPage {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Predicted,
    Risky,
    Anomalies,
    Flow,
}

const TABS: [(Tab, &str); 4] = [
    (Tab::Predicted, "Predicted endpoints"),
    (Tab::Risky, "Risky requests"),
    (Tab::Anomalies, "Anomalies"),
    (Tab::Flow, "Flow"),
];

/// Tag kinds that make a request "risky" (everything except these).
const NOT_RISKY: [&str; 2] = ["static", "api"];
const MAX_HOST_CHIPS: usize = 6;
const MAX_ROWS: usize = 200;

type RiskItem = intel::Risky;

#[derive(Default)]
struct HostView {
    endpoint_count: usize,
    endpoints: Vec<(EndpointKey, u32)>,
    predictions: Vec<EndpointPrediction>,
}

/// Everything derived from one model build; computed off the UI thread.
struct View {
    snap: Snapshot,
    hosts: Vec<(String, u32)>,
    by_host: HashMap<Option<String>, HostView>,
    risky: Vec<RiskItem>,
    anomalies: Vec<Anomaly>,
}

struct FlowView {
    key: EndpointKey,
    next: Vec<NextRequest>,
    params: Vec<ParamPrediction>,
}

pub struct IntelPage {
    backend: BackendHandle,
    filter: Entity<InputState>,
    view: Option<Arc<View>>,
    host: Option<String>,
    tab: Tab,
    risk_kind: Option<&'static str>,
    flow: Option<FlowView>,
    loading: bool,
    dirty: bool,
    error: Option<SharedString>,
    /// Filter the current view was built with.
    built_filter: String,
}

fn kind_color(kind: &str) -> u32 {
    match kind {
        "idor" | "ssrf" | "injection" | "file" => theme::ERR,
        "redirect" | "reflected" | "upload" => theme::WARN,
        "admin" => theme::PINK,
        "auth" | "jwt" => theme::VIOLET,
        "graphql" => theme::CYAN,
        other => ui::hue_for(other),
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "idor" => "IDOR candidates",
        "ssrf" => "SSRF candidates",
        "redirect" => "Open redirects",
        "file" => "Path traversal",
        "injection" => "Injection-prone",
        "auth" => "Authentication",
        "upload" => "File uploads",
        "admin" => "Privileged surface",
        "graphql" => "GraphQL",
        "jwt" => "JWT",
        "reflected" => "Reflected input",
        _ => "Other",
    }
}

fn anomaly_color(kind: &str) -> u32 {
    match kind {
        "server_error" => theme::ERR,
        "status" => theme::WARN,
        "length" => theme::CYAN,
        _ => theme::VIOLET,
    }
}

fn pct(score: f32) -> String {
    format!("{:.0}%", (score.clamp(0.0, 1.0)) * 100.0)
}

fn mono(text: impl Into<SharedString>) -> Div {
    div()
        .font_family("monospace")
        .text_sm()
        .text_color(c(theme::FG))
        .child(text.into())
}

fn clip(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .child(text.into())
}

/// Rewrite the request line of an observed request to another method and path.
fn build_raw(sample: &Sample, method: &str, path: &str) -> Option<Vec<u8>> {
    let head = http::parse_head(&sample.request)?;
    let version = if head.start[2].is_empty() {
        "HTTP/1.1"
    } else {
        head.start[2].as_str()
    };
    let same = sample.method.eq_ignore_ascii_case(method);
    let mut headers = head.headers.clone();
    let body = if same {
        http::body(&sample.request).to_vec()
    } else {
        headers.retain(|h| {
            !h.name.eq_ignore_ascii_case("content-type")
                && !h.name.eq_ignore_ascii_case("content-length")
        });
        if matches!(
            method.to_ascii_uppercase().as_str(),
            "POST" | "PUT" | "PATCH"
        ) {
            headers.push(http::Header {
                name: "Content-Length".into(),
                value: "0".into(),
            });
        }
        Vec::new()
    };
    Some(http::build(
        &format!("{method} {path} {version}"),
        &headers,
        &body,
    ))
}

impl IntelPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("HTTPQL filter, e.g. req.host.cont:\"api\" (Enter to rebuild)")
        });
        cx.subscribe(&filter, |this, _, ev: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.rebuild(cx);
            }
        })
        .detach();
        let mut this = IntelPage {
            backend,
            filter,
            view: None,
            host: None,
            tab: Tab::Predicted,
            risk_kind: None,
            flow: None,
            loading: false,
            dirty: false,
            error: None,
            built_filter: String::new(),
        };
        this.rebuild(cx);
        this.watch(cx);
        this
    }

    /// Mark dirty on new traffic; rebuild at most every five seconds.
    fn watch(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = crate::app::recv(&mut rx).await {
                if matches!(
                    ev,
                    corvid_proxy::Event::RequestCreated { .. }
                        | corvid_proxy::Event::ResponseCreated { .. }
                ) && this.update(cx, |this, _| this.dirty = true).is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            let alive = this.update(cx, |this, cx| {
                if this.dirty && !this.loading {
                    this.dirty = false;
                    this.rebuild(cx);
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let filter = self.filter.read(cx).value().trim().to_string();
        self.built_filter = filter.clone();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let snap = svc
                .intel(Some(&filter), None)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(derive(snap))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match r {
                    Ok(view) => {
                        if let Some(h) = &this.host {
                            if !view.by_host.contains_key(&Some(h.clone())) {
                                this.host = None;
                            }
                        }
                        this.error = None;
                        this.view = Some(Arc::new(view));
                        this.flow = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_endpoint(&mut self, key: EndpointKey) {
        let Some(view) = &self.view else { return };
        let next = view.snap.model.next_requests(&key, 12);
        let params = view.snap.model.predict_params(&key, 16);
        self.flow = Some(FlowView { key, next, params });
    }

    /// Connection details (port, TLS) of an observed request.
    fn lookup_conn(
        &self,
        id: i64,
    ) -> impl std::future::Future<Output = Result<Connection, String>> + 'static {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let p = svc.project().await.map_err(|e| e.to_string())?;
            let r = p
                .request(id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "The observed request no longer exists".to_string())?;
            Ok::<_, String>(Connection {
                host: r.host,
                port: r.port as u16,
                is_tls: r.is_tls,
                sni: None,
            })
        });
        async move { fut.await.and_then(|r| r) }
    }

    /// The observed sample to base a predicted request on: same host, same method preferred.
    fn base_sample(&self, p: &EndpointPrediction) -> Option<Sample> {
        let view = self.view.as_ref()?;
        let on_host = || {
            view.snap
                .samples
                .iter()
                .filter(|s| s.host == p.host && !s.request.is_empty())
        };
        on_host()
            .find(|s| s.method.eq_ignore_ascii_case(&p.method))
            .or_else(|| on_host().next())
            .cloned()
    }

    fn open_in_replay(&mut self, p: EndpointPrediction, cx: &mut Context<Self>) {
        let Some(base) = self.base_sample(&p) else {
            cx.emit(IntelEvent::Toast(
                "No observed request on this host to base it on".into(),
            ));
            return;
        };
        let Some(raw) = build_raw(&base, &p.method, &p.path) else {
            cx.emit(IntelEvent::Toast(
                "Could not parse the observed request".into(),
            ));
            return;
        };
        let conn = self.lookup_conn(base.id);
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let connection = conn.await?;
            svc.create_replay_session(RequestSource::Raw { raw, connection }, None, None)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(())
        });
        let label = format!("{} {} sent to Replay", p.method, p.path);
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => cx.emit(IntelEvent::OpenedReplay(label)),
                Err(e) => {
                    this.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_url(&mut self, p: EndpointPrediction, cx: &mut Context<Self>) {
        let Some(base) = self.base_sample(&p) else {
            cx.emit(IntelEvent::Toast("No observed request on this host".into()));
            return;
        };
        let conn = self.lookup_conn(base.id);
        cx.spawn(async move |this, cx| {
            let r = conn.await;
            let _ = this.update(cx, |this, cx| match r {
                Ok(conn) => {
                    let default = if conn.is_tls { 443 } else { 80 };
                    let port = if conn.port == default {
                        String::new()
                    } else {
                        format!(":{}", conn.port)
                    };
                    let url = format!(
                        "{}://{}{}{}",
                        if conn.is_tls { "https" } else { "http" },
                        conn.host,
                        port,
                        p.path
                    );
                    cx.write_to_clipboard(ClipboardItem::new_string(url));
                    cx.emit(IntelEvent::Toast("Copied the URL".into()));
                }
                Err(e) => {
                    this.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn host_view(&self) -> Option<&HostView> {
        self.view.as_ref()?.by_host.get(&self.host)
    }

    // ---- rendering --------------------------------------------------------

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self
            .view
            .as_ref()
            .map(|v| v.snap.samples.len())
            .unwrap_or(0);
        let hosts: Vec<(String, u32)> = self
            .view
            .as_ref()
            .map(|v| v.hosts.iter().take(MAX_HOST_CHIPS).cloned().collect())
            .unwrap_or_default();
        let mut chips: Vec<AnyElement> = Vec::new();
        chips.push(
            ui::chip("host-all", "All", self.host.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.host = None;
                    this.flow = None;
                    cx.notify();
                }))
                .into_any_element(),
        );
        for (i, (h, n)) in hosts.into_iter().enumerate() {
            let active = self.host.as_deref() == Some(h.as_str());
            let h2 = h.clone();
            chips.push(
                ui::chip(("host", i), format!("{h} · {n}"), active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.host = Some(h2.clone());
                        this.flow = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        ui::toolbar()
            .child(ui::icon(IconName::Radar, 14., theme::ACCENT))
            .child(ui::caption(format!("Learned from {total} requests")))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .min_w_0()
                    .overflow_hidden()
                    .children(chips),
            )
            .child(div().flex_1())
            .child(div().w(px(300.)).child(Input::new(&self.filter)))
            .child(
                Button::new("rebuild")
                    .icon(IconName::RefreshCw)
                    .label("Rebuild")
                    .small()
                    .primary()
                    .loading(self.loading)
                    .on_click(cx.listener(|this, _, _, cx| this.rebuild(cx))),
            )
    }

    fn stats(&self) -> impl IntoElement {
        let (endpoints, predicted) = self
            .host_view()
            .map(|h| (h.endpoint_count, h.predictions.len()))
            .unwrap_or((0, 0));
        let host = self.host.clone();
        let (risky, anomalies) = match &self.view {
            Some(v) => (
                v.risky
                    .iter()
                    .filter(|r| host.as_ref().is_none_or(|h| &r.host == h))
                    .count(),
                v.anomalies
                    .iter()
                    .filter(|a| host.as_ref().is_none_or(|h| &a.endpoint.host == h))
                    .count(),
            ),
            None => (0, 0),
        };
        h_flex()
            .gap_3()
            .p_3()
            .flex_shrink_0()
            .child(ui::stat_card(
                IconName::Route,
                "Endpoints seen",
                endpoints.to_string(),
                "distinct method + path templates",
                theme::CYAN,
            ))
            .child(ui::stat_card(
                IconName::Telescope,
                "Predicted endpoints",
                predicted.to_string(),
                "implied but never requested",
                theme::ACCENT,
            ))
            .child(ui::stat_card(
                IconName::ShieldAlert,
                "Risky requests",
                risky.to_string(),
                "endpoints that fit a bug class",
                theme::ERR,
            ))
            .child(ui::stat_card(
                IconName::Activity,
                "Anomalies",
                anomalies.to_string(),
                "unusual status, size or timing",
                theme::VIOLET,
            ))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs: Vec<AnyElement> = Vec::new();
        for (i, (tab, label)) in TABS.iter().enumerate() {
            let tab = *tab;
            tabs.push(
                ui::chip(("tab", i), *label, self.tab == tab)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        h_flex()
            .gap_1()
            .px_3()
            .pb_3()
            .flex_shrink_0()
            .children(tabs)
    }

    fn predicted(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(hv) = self.host_view() else {
            return ui::empty("No predictions").into_any_element();
        };
        if hv.predictions.is_empty() {
            return ui::empty_state(
                IconName::Telescope,
                "Nothing to predict yet",
                "Predictions appear once enough related endpoints have been seen.",
            )
            .into_any_element();
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, p) in hv.predictions.iter().take(MAX_ROWS).enumerate() {
            let open = p.clone();
            let copy = p.clone();
            rows.push(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(c(theme::LINE_SOFT))
                    .child(ui::method_badge(&p.method))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                mono(p.template.clone())
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap(),
                            )
                            .child(
                                clip(p.path.clone())
                                    .text_xs()
                                    .text_color(c(theme::FG_FAINT)),
                            )
                            .child(
                                clip(p.reason.clone())
                                    .text_xs()
                                    .text_color(c(theme::FG_DIM)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .child(ui::meter(p.score, theme::ACCENT)),
                    )
                    .child(ui::tag(pct(p.score), c(theme::ACCENT)))
                    .child(
                        Button::new(("copy", i))
                            .icon(IconName::Copy)
                            .label("Copy URL")
                            .xsmall()
                            .ghost()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.copy_url(copy.clone(), cx)),
                            ),
                    )
                    .child(
                        Button::new(("replay", i))
                            .icon(IconName::Repeat)
                            .label("Open in Replay")
                            .xsmall()
                            .primary()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_in_replay(open.clone(), cx)
                            })),
                    )
                    .into_any_element(),
            );
        }
        div()
            .id("pred-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(v_flex().children(rows))
            .into_any_element()
    }

    fn risky(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &self.view else {
            return ui::empty("No data").into_any_element();
        };
        let host = self.host.clone();
        let items: Vec<&RiskItem> = view
            .risky
            .iter()
            .filter(|r| host.as_ref().is_none_or(|h| &r.host == h))
            .collect();
        if items.is_empty() {
            return ui::empty_state(
                IconName::ShieldAlert,
                "No risky requests",
                "None of the learned requests matched a bug-class heuristic.",
            )
            .into_any_element();
        }
        let mut counts: HashMap<&'static str, usize> = HashMap::new();
        for it in &items {
            for t in &it.tags {
                if !NOT_RISKY.contains(&t.kind) {
                    *counts.entry(t.kind).or_default() += 1;
                }
            }
        }
        let mut kinds: Vec<(&'static str, usize)> = counts.into_iter().collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let selected = match self.risk_kind {
            Some(k) if kinds.iter().any(|(x, _)| *x == k) => k,
            _ => kinds.first().map(|k| k.0).unwrap_or(""),
        };

        let mut kind_rows: Vec<AnyElement> = Vec::new();
        for (i, (kind, n)) in kinds.iter().enumerate() {
            let kind = *kind;
            kind_rows.push(
                ui::list_row(
                    ("kind", i),
                    IconName::ShieldAlert,
                    kind_label(kind),
                    Some(kind.into()),
                    kind == selected,
                )
                .child(ui::tag(n.to_string(), c(kind_color(kind))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.risk_kind = Some(kind);
                    cx.notify();
                }))
                .into_any_element(),
            );
        }

        let mut matching: Vec<(&RiskItem, &Tag)> = items
            .iter()
            .filter_map(|it| {
                it.tags
                    .iter()
                    .find(|t| t.kind == selected)
                    .map(|t| (*it, t))
            })
            .collect();
        matching.sort_by(|a, b| {
            b.1.confidence
                .partial_cmp(&a.1.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total = matching.len();
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, (it, t)) in matching.into_iter().take(MAX_ROWS).enumerate() {
            let id = it.id;
            rows.push(
                h_flex()
                    .id(("risk", i))
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(c(theme::LINE_SOFT))
                    .hover(|e| e.bg(c(theme::BG_2)))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(IntelEvent::Replay(id))))
                    .child(ui::method_badge(&it.method))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                clip(format!("{}{}", it.host, it.path))
                                    .text_sm()
                                    .text_color(c(theme::FG)),
                            )
                            .child(
                                clip(t.reason.clone())
                                    .text_xs()
                                    .text_color(c(theme::FG_DIM)),
                            ),
                    )
                    .when(it.similar > 0, |el| {
                        el.child(ui::caption(format!("+{} similar", it.similar)))
                    })
                    .child(ui::tag(pct(t.confidence), c(kind_color(selected))))
                    .child(
                        Button::new(("analyze", i))
                            .icon(IconName::Sparkles)
                            .label("Analyze with AI")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(IntelEvent::Analyze(id));
                            })),
                    )
                    .into_any_element(),
            );
        }
        h_flex()
            .size_full()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(250.))
                    .flex_shrink_0()
                    .h_full()
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(ui::section("Bug classes"))
                    .child(
                        div()
                            .id("kinds")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(v_flex().children(kind_rows)),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(ui::section_with(
                        kind_label(selected),
                        ui::caption(format!("{total} requests · click to open in Replay")),
                    ))
                    .child(
                        div()
                            .id("risk-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(v_flex().children(rows)),
                    ),
            )
            .into_any_element()
    }

    fn anomalies(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = &self.view else {
            return ui::empty("No data").into_any_element();
        };
        let host = self.host.clone();
        let items: Vec<&Anomaly> = view
            .anomalies
            .iter()
            .filter(|a| host.as_ref().is_none_or(|h| &a.endpoint.host == h))
            .collect();
        if items.is_empty() {
            return ui::empty_state(
                IconName::Activity,
                "No anomalies",
                "Responses look consistent with what the model has learned.",
            )
            .into_any_element();
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, a) in items.into_iter().take(MAX_ROWS).enumerate() {
            let id = a.id;
            rows.push(
                h_flex()
                    .id(("anom", i))
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(c(theme::LINE_SOFT))
                    .hover(|e| e.bg(c(theme::BG_2)))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(IntelEvent::Replay(id))))
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .child(ui::tag(a.kind.replace('_', " "), c(anomaly_color(a.kind)))),
                    )
                    .child(ui::method_badge(&a.endpoint.method))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                mono(format!("{}{}", a.endpoint.host, a.endpoint.template))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap(),
                            )
                            .child(
                                clip(a.reason.clone())
                                    .text_xs()
                                    .text_color(c(theme::FG_DIM)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(70.))
                            .flex_shrink_0()
                            .child(ui::meter(a.score, anomaly_color(a.kind))),
                    )
                    .child(ui::tag(pct(a.score), c(anomaly_color(a.kind))))
                    .into_any_element(),
            );
        }
        div()
            .id("anom-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(v_flex().children(rows))
            .into_any_element()
    }

    fn flow(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(hv) = self.host_view() else {
            return ui::empty("No data").into_any_element();
        };
        if hv.endpoints.is_empty() {
            return ui::empty_state(
                IconName::Route,
                "No endpoints",
                "Capture some traffic first.",
            )
            .into_any_element();
        }
        let selected = self.flow.as_ref().map(|f| &f.key);
        let mut list: Vec<AnyElement> = Vec::new();
        for (i, (key, n)) in hv.endpoints.iter().enumerate() {
            let k = key.clone();
            let active = selected == Some(key);
            list.push(
                ui::list_row(
                    ("ep", i),
                    IconName::Route,
                    format!("{} {}", key.method, key.template),
                    if self.host.is_none() {
                        Some(key.host.clone().into())
                    } else {
                        None
                    },
                    active,
                )
                .child(ui::tag(n.to_string(), c(theme::FG_DIM)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select_endpoint(k.clone());
                    cx.notify();
                }))
                .into_any_element(),
            );
        }

        let detail: AnyElement = match &self.flow {
            None => ui::empty_state(
                IconName::Route,
                "Pick an endpoint",
                "See which requests usually follow it and which parameters it probably accepts.",
            )
            .into_any_element(),
            Some(f) => {
                let mut next_rows: Vec<AnyElement> = Vec::new();
                for n in &f.next {
                    next_rows.push(
                        h_flex()
                            .px_3()
                            .py_2()
                            .gap_3()
                            .items_center()
                            .border_b_1()
                            .border_color(c(theme::LINE_SOFT))
                            .child(ui::method_badge(&n.endpoint.method))
                            .child(
                                mono(n.endpoint.template.clone())
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap(),
                            )
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_shrink_0()
                                    .child(ui::meter(n.probability, theme::CYAN)),
                            )
                            .child(
                                div()
                                    .w(px(44.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_sm()
                                    .child(pct(n.probability)),
                            )
                            .child(
                                div()
                                    .w(px(50.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .child(ui::caption(format!("×{}", n.count))),
                            )
                            .into_any_element(),
                    );
                }
                let next: AnyElement = if next_rows.is_empty() {
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(c(theme::FG_FAINT))
                        .child("No follow-up requests observed.")
                        .into_any_element()
                } else {
                    v_flex().children(next_rows).into_any_element()
                };
                let mut params: Vec<AnyElement> = Vec::new();
                for p in &f.params {
                    params.push(
                        v_flex()
                            .gap_1()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(c(theme::LINE_SOFT))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(ui::tag(p.name.clone(), c(theme::ACCENT)))
                                    .child(ui::caption(pct(p.score))),
                            )
                            .child(ui::caption(p.reason.clone()))
                            .into_any_element(),
                    );
                }
                let params: AnyElement = if params.is_empty() {
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(c(theme::FG_FAINT))
                        .child("No parameter suggestions.")
                        .into_any_element()
                } else {
                    v_flex().children(params).into_any_element()
                };
                div()
                    .id("flow-detail")
                    .size_full()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_3()
                            .p_3()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(ui::method_badge(&f.key.method))
                                    .child(mono(format!("{}{}", f.key.host, f.key.template))),
                            )
                            .child(
                                ui::panel(
                                    IconName::Route,
                                    "Likely next requests",
                                    ui::caption(format!("{}", f.next.len())),
                                )
                                .child(next),
                            )
                            .child(
                                ui::panel(
                                    IconName::ScanSearch,
                                    "Predicted parameters",
                                    ui::caption(format!("{}", f.params.len())),
                                )
                                .child(params),
                            ),
                    )
                    .into_any_element()
            }
        };

        h_flex()
            .size_full()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(320.))
                    .flex_shrink_0()
                    .h_full()
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(ui::section_with(
                        "Observed endpoints",
                        ui::caption("top 50"),
                    ))
                    .child(
                        div()
                            .id("eps")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(v_flex().children(list)),
                    ),
            )
            .child(div().flex_1().min_w_0().h_full().child(detail))
            .into_any_element()
    }
}

/// Precompute every view the page shows so rendering stays cheap.
fn derive(snap: Snapshot) -> View {
    let hosts = snap.model.hosts();
    let mut by_host: HashMap<Option<String>, HostView> = HashMap::new();
    let mut keys: Vec<Option<String>> = vec![None];
    keys.extend(
        hosts
            .iter()
            .take(MAX_HOST_CHIPS)
            .map(|(h, _)| Some(h.clone())),
    );
    for key in keys {
        let all = snap.model.endpoints(key.as_deref());
        let hv = HostView {
            endpoint_count: all.len(),
            endpoints: all.into_iter().take(50).collect(),
            predictions: snap.model.predict_endpoints(key.as_deref(), 100),
        };
        by_host.insert(key, hv);
    }
    let risky = snap.model.risky(&snap.samples, usize::MAX);
    let anomalies = snap.model.anomalies(&snap.samples, 300);
    View {
        snap,
        hosts,
        by_host,
        risky,
        anomalies,
    }
}

impl Render for IntelPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self
            .view
            .as_ref()
            .is_some_and(|v| v.snap.samples.is_empty());
        let body: AnyElement = if self.view.is_none() {
            ui::empty_state(
                if self.loading {
                    IconName::Loader
                } else {
                    IconName::Radar
                },
                if self.loading {
                    "Learning from your traffic…"
                } else {
                    "No model yet"
                },
                "",
            )
            .into_any_element()
        } else if empty {
            ui::empty_state(
                IconName::Radar,
                "No traffic to learn from yet",
                if self.built_filter.is_empty() {
                    "Proxy some requests and the model builds itself."
                } else {
                    "No request matches the filter."
                },
            )
            .into_any_element()
        } else {
            let content = match self.tab {
                Tab::Predicted => self.predicted(cx),
                Tab::Risky => self.risky(cx),
                Tab::Anomalies => self.anomalies(cx),
                Tab::Flow => self.flow(cx),
            };
            v_flex()
                .size_full()
                .child(self.stats())
                .child(self.tabs(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .mx_3()
                        .mb_3()
                        .bg(c(theme::BG_1))
                        .border_1()
                        .border_color(ca(theme::LINE, 1.0))
                        .child(content),
                )
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(self.toolbar(cx))
            .child(ui::error_banner(&self.error))
            .child(div().flex_1().min_h_0().child(body))
    }
}
