//! OOB interaction client: configure the DNS/HTTP listeners, generate payloads,
//! and watch interactions arrive live. Correlation ties each hit to its payload id.

use corvid_service::oob::OobConfig;
use corvid_store::OobInteractionRow;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct OobPage {
    backend: BackendHandle,
    cfg: OobConfig,
    running: bool,
    domain: Entity<InputState>,
    public_ip: Entity<InputState>,
    dns_listen: Entity<InputState>,
    http_listen: Entity<InputState>,
    /// Values queued for the config inputs, applied in `render` (needs a window).
    pending_fill: Option<(String, String, String, String)>,
    payload: Option<SharedString>,
    interactions: Vec<OobInteractionRow>,
    error: Option<SharedString>,
}

impl OobPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let domain = cx
            .new(|cx| InputState::new(window, cx).placeholder("oob domain, e.g. oob.example.com"));
        let public_ip =
            cx.new(|cx| InputState::new(window, cx).placeholder("A-record IP, e.g. 203.0.113.10"));
        let dns_listen = cx.new(|cx| {
            InputState::new(window, cx).placeholder(corvid_service::oob::DEFAULT_DNS_LISTEN)
        });
        let http_listen = cx.new(|cx| {
            InputState::new(window, cx).placeholder(corvid_service::oob::DEFAULT_HTTP_LISTEN)
        });
        let mut this = OobPage {
            backend,
            cfg: OobConfig::default(),
            running: false,
            domain,
            public_ip,
            dns_listen,
            http_listen,
            pending_fill: None,
            payload: None,
            interactions: Vec::new(),
            error: None,
        };
        this.reload_config(cx);
        this.reload_interactions(cx);
        this.listen(cx);
        this
    }

    fn reload_config(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let cfg = svc.oob_config().await.map_err(|e| e.to_string())?;
            Ok::<_, String>((cfg, svc.oob_running()))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok((cfg, running)) = r {
                    this.pending_fill = Some((
                        cfg.domain.clone(),
                        cfg.public_ip.clone(),
                        cfg.dns_listen.clone(),
                        cfg.http_listen.clone(),
                    ));
                    this.cfg = cfg;
                    this.running = running;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_interactions(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.oob_interactions(None, 200)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(rows) = r {
                    this.interactions = rows;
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
                let r = match ev {
                    corvid_service::ServiceEvent::OobConfigChanged => {
                        this.update(cx, |this, cx| {
                            this.reload_config(cx);
                            this.reload_interactions(cx);
                        })
                    }
                    corvid_service::ServiceEvent::OobInteraction { .. } => {
                        this.update(cx, |this, cx| this.reload_interactions(cx))
                    }
                    _ => continue,
                };
                if r.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn save(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let cfg = OobConfig {
            enabled,
            domain: self.domain.read(cx).value().trim().to_string(),
            public_ip: self.public_ip.read(cx).value().trim().to_string(),
            dns_listen: self.dns_listen.read(cx).value().trim().to_string(),
            http_listen: self.http_listen.read(cx).value().trim().to_string(),
        };
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.set_oob_config(cfg).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(cfg) => {
                        this.cfg = cfg;
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(e.into());
                        // The service rolls back to disabled on a failed start.
                        this.reload_config(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.new_oob_payload()
                .await
                .map(|p| p.payload)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(p) => {
                        this.payload = Some(p.into());
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.clear_oob_interactions(None)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.reload_interactions(cx));
        })
        .detach();
    }

    fn interaction_row(&self, i: &OobInteractionRow) -> impl IntoElement {
        let (label, color) = if i.kind == "dns" {
            ("DNS", theme::ACCENT)
        } else {
            ("HTTP", theme::OK)
        };
        h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .child(ui::tag(label, c(color)))
            .child(
                div()
                    .min_w(px(280.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(i.hostname.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(c(theme::FG_DIM))
                    .child(i.detail.clone()),
            )
            .child(ui::caption(i.remote_addr.clone()))
            .child(ui::caption(i.created_at.clone()))
    }
}

impl Render for OobPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((d, ip, dns, http)) = self.pending_fill.take() {
            self.domain.update(cx, |s, cx| s.set_value(d, window, cx));
            self.public_ip
                .update(cx, |s, cx| s.set_value(ip, window, cx));
            self.dns_listen
                .update(cx, |s, cx| s.set_value(dns, window, cx));
            self.http_listen
                .update(cx, |s, cx| s.set_value(http, window, cx));
        }
        let enabled = self.cfg.enabled;
        let status = match (enabled, self.running) {
            (true, true) => ("Listeners running".to_string(), theme::OK),
            (true, false) => (
                "Enabled, but a listener failed to bind (check addresses/permissions).".to_string(),
                theme::ERR,
            ),
            (false, _) => ("Disabled.".to_string(), theme::FG_FAINT),
        };
        let count = self.interactions.len();
        v_flex()
            .id("oob-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .p_4()
                    .gap_3()
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    .child(
                        div().text_color(c(theme::FG_DIM)).child(
                            "Self-hosted out-of-band listener. Delegate an OOB domain to this host, then insert a generated payload (id.domain) into requests to catch blind SSRF/RCE/XXE callbacks and DNS exfiltration.",
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::caption("Domain"))
                            .child(div().w(px(220.)).child(Input::new(&self.domain)))
                            .child(ui::caption("A-record IP"))
                            .child(div().w(px(140.)).child(Input::new(&self.public_ip))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::caption("DNS listen"))
                            .child(div().w(px(150.)).child(Input::new(&self.dns_listen)))
                            .child(ui::caption("HTTP listen"))
                            .child(div().w(px(150.)).child(Input::new(&self.http_listen))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("oob-apply")
                                    .primary()
                                    .small()
                                    .icon(if enabled { IconName::Check } else { IconName::Play })
                                    .label(if enabled { "Apply" } else { "Enable" })
                                    .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                            )
                            .when(enabled, |d| {
                                d.child(Button::new("oob-disable").ghost().small().icon(IconName::Square).label("Disable").on_click(cx.listener(|this, _, _, cx| this.save(false, cx))))
                            })
                            .child(Button::new("oob-gen").small().icon(IconName::Zap).label("Generate payload").on_click(cx.listener(|this, _, _, cx| this.generate(cx))))
                            .child(div().flex_1())
                            .child(ui::tag(status.0, c(status.1))),
                    )
                    .when_some(self.payload.clone(), |d, p| {
                        d.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(ui::caption("Payload"))
                                .child(div().font_weight(FontWeight::MEDIUM).text_color(c(theme::ACCENT)).child(p.clone()))
                                .child(
                                    Button::new("oob-copy").ghost().small().icon(IconName::Copy).label("Copy").on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(p.to_string()));
                                    })),
                                ),
                        )
                    })
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section_with(
                format!("Interactions ({count})"),
                h_flex()
                    .gap_1()
                    .child(Button::new("oob-refresh").ghost().xsmall().icon(IconName::RefreshCw).label("Refresh").on_click(cx.listener(|this, _, _, cx| this.reload_interactions(cx))))
                    .when(count > 0, |d| {
                        d.child(Button::new("oob-clear").ghost().xsmall().icon(IconName::Trash).label("Clear").on_click(cx.listener(|_, _, window, cx| {
                            ui::confirm(window, cx, "Clear interactions?", "Every captured DNS and HTTP callback will be removed from the list.", "Clear", |this, _, cx| this.clear(cx));
                        })))
                    }),
            ))
            .when(count == 0, |d| {
                d.child(div().h(px(240.)).child(ui::empty_state(IconName::SatelliteDish, "No interactions yet", "Fire a payload at a target and watch for DNS and HTTP callbacks here.")))
            })
            .child(v_flex().children(self.interactions.iter().map(|i| self.interaction_row(i))))
    }
}
