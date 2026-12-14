//! Dashboard: an at-a-glance overview of the current project's traffic.
//!
//! Refreshes itself (debounced) while traffic flows, and offers quick jumps
//! into the other tools.

use std::time::Duration;

use corvid_store::RequestStats;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ai_ui;
use crate::backend::BackendHandle;
use crate::nav::Page;
use crate::theme::{self, c, ca};
use crate::ui;

/// What the dashboard asks the shell to do.
pub enum DashboardEvent {
    Go(Page),
    Replay(i64),
}

impl EventEmitter<DashboardEvent> for DashboardPage {}

pub struct DashboardPage {
    backend: BackendHandle,
    stats: Option<RequestStats>,
    findings: i64,
    error: Option<SharedString>,
    /// New traffic arrived since the last reload.
    dirty: bool,
    live: bool,
    loading: bool,
    /// The last AI answer: (what was asked, text).
    ai_answer: Option<(&'static str, String)>,
    /// What the AI is working on, if anything.
    ai_busy: Option<AiAsk>,
    ai_error: Option<SharedString>,
}

/// What the AI summary card can ask.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AiAsk {
    Summary,
    NextSteps,
}

impl AiAsk {
    fn title(self) -> &'static str {
        match self {
            AiAsk::Summary => "Traffic summary",
            AiAsk::NextSteps => "Suggested next steps",
        }
    }

    fn prompt(self) -> &'static str {
        match self {
            AiAsk::Summary => "Summarize this project's captured traffic for a penetration tester in a few short paragraphs: what the target looks like (hosts, API style, auth), what stands out, and the riskiest areas. Use only the data below.",
            AiAsk::NextSteps => "Based on the captured traffic below, list the 5 most valuable next testing steps, most promising first. For each: the endpoint or request id, what to test, and why. Be concise and concrete.",
        }
    }
}

const QUICK: [(Page, &str); 6] = [
    (Page::History, "Browse every proxied request"),
    (Page::Intercept, "Hold and edit live traffic"),
    (Page::Replay, "Resend and tweak requests"),
    (Page::Automate, "Fuzz with payload lists"),
    (Page::Findings, "Review reported issues"),
    (Page::Assistant, "Ask the AI about traffic"),
];

impl DashboardPage {
    pub fn new(backend: BackendHandle, cx: &mut Context<Self>) -> Self {
        let mut this = DashboardPage {
            backend,
            stats: None,
            findings: 0,
            error: None,
            dirty: false,
            live: true,
            loading: false,
            ai_answer: None,
            ai_busy: None,
            ai_error: None,
        };
        this.reload(cx);
        this.watch(cx);
        this
    }

    /// Mark dirty on new traffic; reload at most every two seconds.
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
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let alive = this.update(cx, |this, cx| {
                if this.live && this.dirty && !this.loading {
                    this.dirty = false;
                    this.reload(cx);
                }
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws
                .current()
                .await
                .ok_or_else(|| "No project selected".to_string())?;
            let stats = p.request_stats().await.map_err(|e| e.to_string())?;
            let findings = p
                .findings(&corvid_store::FindingArgs {
                    first: Some(0),
                    ..Default::default()
                })
                .await
                .map(|pg| pg.count)
                .unwrap_or(0);
            Ok::<_, String>((stats, findings))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match r {
                    Ok((s, f)) => {
                        this.stats = Some(s);
                        this.findings = f;
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn status_color(label: &str) -> u32 {
        match label {
            "1xx" => theme::FG_DIM,
            "2xx" => theme::OK,
            "3xx" => theme::REDIR,
            "4xx" => theme::WARN,
            "5xx" => theme::ERR,
            _ => theme::FG_FAINT,
        }
    }

    fn source_color(label: &str) -> u32 {
        match label {
            "INTERCEPT" | "PROXY" => theme::ACCENT,
            "REPLAY" => theme::CYAN,
            "AUTOMATE" => theme::VIOLET,
            "WORKFLOW" => theme::PINK,
            _ => theme::FG_DIM,
        }
    }

    fn short_time(rfc: &Option<String>) -> String {
        rfc.as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%b %d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| "—".into())
    }

    fn cards(&self, s: &RequestStats) -> impl IntoElement {
        let answered = if s.total > 0 {
            s.with_response as f64 * 100.0 / s.total as f64
        } else {
            0.0
        };
        let slowest = s
            .slowest
            .first()
            .map(|r| format!("slowest {} ms", r.roundtrip_ms))
            .unwrap_or_default();
        let errors: i64 = s
            .status_classes
            .iter()
            .filter(|(l, _)| l == "4xx" || l == "5xx")
            .map(|(_, n)| n)
            .sum();
        h_flex()
            .flex_wrap()
            .gap_3()
            .child(ui::stat_card(
                IconName::Activity,
                "Requests",
                s.total.to_string(),
                format!("{} hosts seen", s.top_hosts.len()),
                theme::ACCENT,
            ))
            .child(ui::stat_card(
                IconName::ArrowDownToLine,
                "Responses",
                s.with_response.to_string(),
                format!("{answered:.0}% answered · {errors} errors"),
                theme::OK,
            ))
            .child(ui::stat_card(
                IconName::Flag,
                "Findings",
                self.findings.to_string(),
                "reported so far",
                if self.findings > 0 {
                    theme::ERR
                } else {
                    theme::FG_DIM
                },
            ))
            .child(ui::stat_card(
                IconName::Timer,
                "Avg round-trip",
                format!("{:.0} ms", s.avg_roundtrip_ms),
                slowest,
                theme::CYAN,
            ))
            .child(ui::stat_card(
                IconName::HardDrive,
                "Transferred",
                ui::human_bytes(s.request_bytes + s.response_bytes),
                format!(
                    "↑ {}  ↓ {}",
                    ui::human_bytes(s.request_bytes),
                    ui::human_bytes(s.response_bytes)
                ),
                theme::VIOLET,
            ))
    }

    fn timeline(&self, s: &RequestStats) -> impl IntoElement {
        let peak = s.timeline.iter().copied().max().unwrap_or(0);
        let parse = |t: &Option<String>| {
            t.as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        };
        let window = match (parse(&s.first_seen), parse(&s.last_seen)) {
            (Some(a), Some(b)) => {
                let mins = ((b - a).num_seconds() as f64 / 60.0).round() as i64;
                if mins >= 60 {
                    "last hour".to_string()
                } else {
                    format!("last {} min", mins.max(1))
                }
            }
            _ => String::new(),
        };
        ui::panel(
            IconName::ChartColumn,
            "Recent activity",
            ui::caption(format!("{window} · peak {peak} per slice")),
        )
        .child(
            v_flex()
                .p_3()
                .gap_2()
                .child(ui::sparkline(&s.timeline, theme::ACCENT, 84.))
                .child(
                    h_flex()
                        .child(ui::caption(Self::short_time(&s.first_seen)))
                        .child(div().flex_1())
                        .child(ui::caption(Self::short_time(&s.last_seen))),
                ),
        )
    }

    fn breakdowns(&self, s: &RequestStats) -> impl IntoElement {
        let status_max = s.status_classes.iter().map(|(_, n)| *n).max().unwrap_or(1);
        let method_max = s.methods.iter().map(|(_, n)| *n).max().unwrap_or(1);
        let source_max = s.sources.iter().map(|(_, n)| *n).max().unwrap_or(1);
        let tls_frac = if s.total > 0 {
            s.tls as f32 / s.total as f32
        } else {
            0.0
        };

        let status = ui::panel(
            IconName::CircleCheck,
            "Status codes",
            ui::caption(format!("{} responses", s.with_response)),
        )
        .child(
            v_flex()
                .p_3()
                .children(s.status_classes.iter().map(|(l, n)| {
                    let col = Self::status_color(l);
                    let label = if l == "none" {
                        "no response".to_string()
                    } else {
                        l.clone()
                    };
                    ui::bar_row(label, *n, status_max, s.total, col, col)
                })),
        );
        let methods = ui::panel(
            IconName::Braces,
            "Methods",
            ui::caption(format!("{} kinds", s.methods.len())),
        )
        .child(v_flex().p_3().children(s.methods.iter().map(|(l, n)| {
            let col = theme::method_color(l);
            ui::bar_row(l.clone(), *n, method_max, s.total, col, col)
        })));
        let transport = ui::panel(IconName::Lock, "Transport & sources", div()).child(
            v_flex()
                .p_3()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(ui::icon(IconName::Lock, 12., theme::OK))
                        .child(div().text_sm().child(format!("HTTPS {}", s.tls)))
                        .child(div().flex_1())
                        .child(ui::icon(IconName::LockOpen, 12., theme::WARN))
                        .child(div().text_sm().child(format!("HTTP {}", s.plaintext))),
                )
                .child(
                    h_flex()
                        .h(px(8.))
                        .bg(c(if s.total > 0 {
                            theme::WARN
                        } else {
                            theme::BG_3
                        }))
                        .child(div().h_full().w(relative(tls_frac)).bg(c(theme::OK))),
                )
                .child(div().h(px(6.)))
                .children(s.sources.iter().map(|(l, n)| {
                    let col = Self::source_color(l);
                    ui::bar_row(l.to_lowercase(), *n, source_max, s.total, col, theme::FG)
                })),
        );
        h_flex()
            .gap_3()
            .items_start()
            .flex_wrap()
            .child(status.flex_1().min_w(px(260.)))
            .child(methods.flex_1().min_w(px(260.)))
            .child(transport.flex_1().min_w(px(260.)))
    }

    fn tops(&self, s: &RequestStats) -> impl IntoElement {
        let host_max = s.top_hosts.iter().map(|(_, n)| *n).max().unwrap_or(1);
        let path_max = s.top_paths.iter().map(|(_, n)| *n).max().unwrap_or(1);
        h_flex()
            .gap_3()
            .items_start()
            .child(
                ui::panel(
                    IconName::Globe,
                    "Top hosts",
                    ui::caption(format!("{} shown", s.top_hosts.len())),
                )
                .flex_1()
                .child(v_flex().p_3().children(s.top_hosts.iter().map(|(l, n)| {
                    ui::bar_row(l.clone(), *n, host_max, s.total, theme::ACCENT, theme::FG)
                }))),
            )
            .child(
                ui::panel(
                    IconName::Route,
                    "Top endpoints",
                    ui::caption(format!("{} shown", s.top_paths.len())),
                )
                .flex_1()
                .child(v_flex().p_3().children(s.top_paths.iter().map(|(l, n)| {
                    ui::bar_row(l.clone(), *n, path_max, s.total, theme::CYAN, theme::FG)
                }))),
            )
    }

    fn slowest(&self, s: &RequestStats, cx: &mut Context<Self>) -> impl IntoElement {
        let max = s
            .slowest
            .first()
            .map(|r| r.roundtrip_ms)
            .unwrap_or(1)
            .max(1);
        ui::panel(
            IconName::Snail,
            "Slowest responses",
            ui::caption("click Replay to resend"),
        )
        .child(
            v_flex().children(s.slowest.iter().enumerate().map(|(i, r)| {
                let id = r.id;
                let frac = r.roundtrip_ms as f32 / max as f32;
                h_flex()
                    .id(("slow", i))
                    .h(px(34.))
                    .px_3()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(c(theme::LINE_SOFT))
                    .hover(|s| s.bg(c(theme::BG_2)))
                    .child(
                        div()
                            .w(px(40.))
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(format!("#{id}")),
                    )
                    .child(ui::method_badge(&r.method))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .child(SharedString::from(format!("{}{}", r.host, r.path))),
                    )
                    .child(ui::status_badge(Some(r.status)))
                    .child(
                        div()
                            .w(px(120.))
                            .flex_shrink_0()
                            .child(ui::meter(frac, theme::CYAN)),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .text_right()
                            .text_sm()
                            .text_color(c(theme::FG))
                            .child(format!("{} ms", r.roundtrip_ms)),
                    )
                    .child(
                        Button::new(("slow-replay", i))
                            .icon(IconName::Repeat)
                            .label("Replay")
                            .ghost()
                            .xsmall()
                            .on_click(
                                cx.listener(move |_, _, _, cx| cx.emit(DashboardEvent::Replay(id))),
                            ),
                    )
            })),
        )
    }

    fn quick(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ui::panel(
            IconName::Rocket,
            "Jump to",
            ui::caption("Alt 1–9 for favourites · Ctrl K for everything"),
        )
        .child(
            h_flex()
                .flex_wrap()
                .p_2()
                .gap_2()
                .children(QUICK.iter().enumerate().map(|(i, (page, hint))| {
                    let page = *page;
                    h_flex()
                        .id(("quick", i))
                        .flex_1()
                        .min_w(px(220.))
                        .gap_3()
                        .p_3()
                        .items_center()
                        .bg(c(theme::BG_2))
                        .border_1()
                        .border_color(c(theme::LINE))
                        .cursor_pointer()
                        .hover(|s| {
                            s.border_color(ca(theme::ACCENT, 0.6))
                                .bg(ca(theme::ACCENT, 0.06))
                        })
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(DashboardEvent::Go(page))))
                        .child(ui::icon_box(page.icon(), theme::ACCENT, 32.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(page.label()),
                                )
                                .child(ui::caption(*hint)),
                        )
                        .child(ui::icon(IconName::ChevronRight, 14., theme::FG_FAINT))
                })),
        )
    }

    /// Ask the model about the project's traffic: stats plus the traffic
    /// model's risky requests and anomalies, fenced as untrusted data.
    fn ask_ai(&mut self, ask: AiAsk, cx: &mut Context<Self>) {
        if self.ai_busy.is_some() {
            return;
        }
        self.ai_busy = Some(ask);
        self.ai_error = None;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let cfg = svc.ai_config().await.map_err(|e| e.to_string())?;
            let p = svc.project().await.map_err(|e| e.to_string())?;
            let stats = p.request_stats().await.map_err(|e| e.to_string())?;
            let mut data = traffic_digest(&stats);
            if let Ok(snap) = svc.intel(None, Some(2000)).await {
                let risky = snap.model.risky(&snap.samples, 12);
                if !risky.is_empty() {
                    data.push_str("\nRisky requests (traffic model):\n");
                    for r in &risky {
                        let tags: Vec<String> = r
                            .tags
                            .iter()
                            .map(|t| {
                                format!("{} ({:.0}%: {})", t.label, t.confidence * 100.0, t.reason)
                            })
                            .collect();
                        let status = r
                            .status
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| "-".into());
                        data.push_str(&format!(
                            "- #{} {} {}{} -> {status}; {}\n",
                            r.id,
                            r.method,
                            r.host,
                            r.path,
                            tags.join("; ")
                        ));
                    }
                }
                let anomalies = snap.model.anomalies(&snap.samples, 10);
                if !anomalies.is_empty() {
                    data.push_str("\nAnomalies:\n");
                    for a in &anomalies {
                        data.push_str(&format!(
                            "- #{} {} [{}] {}\n",
                            a.id, a.endpoint, a.kind, a.reason
                        ));
                    }
                }
            }
            let content = format!(
                "{}\n\n{}",
                ask.prompt(),
                cfg.untrusted("traffic-digest", &data)
            );
            svc.ai_chat(vec![corvid_service::ai::AiMessage {
                role: "user".into(),
                content,
            }])
            .await
            .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.ai_busy = None;
                match r {
                    Ok(text) => this.ai_answer = Some((ask.title(), text)),
                    Err(e) => this.ai_error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ai_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = ai_ui::ready(cx);
        let busy = self.ai_busy;
        let buttons = h_flex().gap_1().children(
            [
                (AiAsk::Summary, "Summarize traffic", "ai-summary"),
                (AiAsk::NextSteps, "Next steps", "ai-next"),
            ]
            .into_iter()
            .map(|(ask, label, id)| {
                let enabled = ready && busy.is_none();
                ai_ui::ai_button(
                    id,
                    if busy == Some(ask) {
                        "Thinking…"
                    } else {
                        label
                    },
                    enabled,
                )
                .tooltip(ui::tip(if ready {
                    ask.title()
                } else {
                    ai_ui::NOT_CONFIGURED
                }))
                .when(enabled, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.ask_ai(ask, cx)))
                })
            }),
        );
        ui::panel(IconName::Sparkles, "AI summary", buttons).child(
            v_flex()
                .p_3()
                .gap_2()
                .when_some(self.ai_error.clone(), |el, e| el.child(div().text_xs().text_color(c(theme::ERR)).child(e)))
                .map(|el| match (&self.ai_answer, busy) {
                    (_, Some(ask)) => el.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::icon(IconName::LoaderCircle, 13., theme::VIOLET))
                            .child(ui::caption(format!("Working on the {}…", ask.title().to_lowercase()))),
                    ),
                    (Some((title, text)), None) => el
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::VIOLET)).child(*title))
                        .child(div().text_sm().text_color(c(theme::FG)).child(text.clone())),
                    (None, None) => el.child(ui::caption(if ready {
                        "Let the AI read the stats and the traffic model's risky requests, then summarize them or suggest what to test next."
                    } else {
                        ai_ui::NOT_CONFIGURED
                    })),
                }),
        )
    }

    fn body(&self, s: &RequestStats, cx: &mut Context<Self>) -> AnyElement {
        if s.total == 0 {
            return v_flex()
                .gap_4()
                .p_5()
                .child(
                    ui::empty_state(
                        IconName::Radar,
                        "No traffic yet",
                        format!(
                            "Point your browser at {} and the dashboard fills in live.",
                            self.backend.listen()
                        ),
                    )
                    .h(px(320.)),
                )
                .child(self.quick(cx))
                .into_any_element();
        }
        v_flex()
            .gap_3()
            .p_4()
            .child(self.cards(s))
            .child(self.ai_card(cx))
            .child(self.timeline(s))
            .child(self.breakdowns(s))
            .child(self.tops(s))
            .when(!s.slowest.is_empty(), |el| el.child(self.slowest(s, cx)))
            .child(self.quick(cx))
            .into_any_element()
    }
}

impl Render for DashboardPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live;
        let stats = self.stats.clone();
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption("Overview of the current project"))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("live")
                            .gap_2()
                            .px_2()
                            .h(px(24.))
                            .items_center()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if live {
                                ca(theme::OK, 0.4)
                            } else {
                                c(theme::LINE)
                            })
                            .bg(if live {
                                ca(theme::OK, 0.08)
                            } else {
                                c(theme::BG_2)
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.live = !this.live;
                                cx.notify();
                            }))
                            .child(div().size(px(7.)).bg(c(if live {
                                theme::OK
                            } else {
                                theme::FG_FAINT
                            })))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c(if live { theme::OK } else { theme::FG_DIM }))
                                    .child(if live { "Live" } else { "Paused" }),
                            ),
                    )
                    .child(
                        Button::new("refresh")
                            .icon(IconName::RefreshCw)
                            .label("Refresh")
                            .small()
                            .loading(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .child(ui::error_banner(&self.error))
            .child(
                div()
                    .id("dashboard-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when_some(stats, |el, s| el.child(self.body(&s, cx))),
            )
    }
}

/// The project's traffic statistics as plain text for the model.
fn traffic_digest(s: &RequestStats) -> String {
    let list = |v: &[(String, i64)]| {
        v.iter()
            .take(12)
            .map(|(k, n)| format!("{k}: {n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "Requests: {} ({} with a response); TLS {} / plaintext {}; average round trip {:.0} ms; {} bytes sent, {} bytes received.\n",
        s.total, s.with_response, s.tls, s.plaintext, s.avg_roundtrip_ms, s.request_bytes, s.response_bytes
    );
    out.push_str(&format!("Status classes: {}\n", list(&s.status_classes)));
    out.push_str(&format!("Methods: {}\n", list(&s.methods)));
    out.push_str(&format!("Sources: {}\n", list(&s.sources)));
    out.push_str(&format!("Top hosts: {}\n", list(&s.top_hosts)));
    out.push_str(&format!("Top paths: {}\n", list(&s.top_paths)));
    out
}
