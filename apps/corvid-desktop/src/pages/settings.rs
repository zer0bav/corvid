//! Settings: CA certificate export, listeners, upstream proxies, DNS,
//! storage, appearance and instance information.

use corvid_service::dns::{DnsOverrideConfig, DnsOverrideRule};
use corvid_service::transparent::InvisibleProxyConfig;
use corvid_store::{NewUpstreamProxy, UpstreamProxyRow};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;
use crate::ui_state;
use gpui_kit::assets::IconName;

/// The settings categories, in the order of the left-hand list.
const TABS: [(&str, IconName, &str); 8] = [
    (
        "CA certificate",
        IconName::ShieldCheck,
        "Trust the proxy for HTTPS",
    ),
    (
        "Proxy listener",
        IconName::Radio,
        "Where the proxy and API listen",
    ),
    (
        "Upstream proxy",
        IconName::Waypoints,
        "Chain through HTTP or SOCKS5",
    ),
    (
        "Invisible proxy",
        IconName::EyeOff,
        "Transparent interception",
    ),
    ("DNS overrides", IconName::Globe, "Pin hosts to addresses"),
    ("Storage", IconName::Database, "Data directory and projects"),
    ("Appearance", IconName::Palette, "Theme and accent colour"),
    ("About", IconName::Info, "Version and keyboard shortcuts"),
];

pub struct SettingsPage {
    tab: usize,
    backend: BackendHandle,
    status: Option<SharedString>,
    proxies: Vec<UpstreamProxyRow>,
    p_kind: &'static str, // "http" | "socks5"
    p_host: Entity<InputState>,
    p_port: Entity<InputState>,
    p_user: Entity<InputState>,
    p_pass: Entity<InputState>,
    p_error: Option<SharedString>,
    // Invisible (transparent) proxy.
    ivp: InvisibleProxyConfig,
    ivp_bound: Option<String>,
    ivp_listen: Entity<InputState>,
    ivp_tls: Entity<InputState>,
    ivp_http: Entity<InputState>,
    ivp_error: Option<SharedString>,
    /// Field values queued for the invisible-proxy inputs (listen, tls, http),
    /// applied in `render` (needs a window).
    pending_ivp: Option<(String, String, String)>,
    // DNS overrides.
    dns_rules: Vec<DnsOverrideRule>,
    dns_host: Entity<InputState>,
    dns_ip: Entity<InputState>,
    dns_error: Option<SharedString>,
}

impl SettingsPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let p_host =
            cx.new(|cx| InputState::new(window, cx).placeholder("proxy host, e.g. 127.0.0.1"));
        let p_port = cx.new(|cx| InputState::new(window, cx).placeholder("port"));
        let p_user = cx.new(|cx| InputState::new(window, cx).placeholder("username (optional)"));
        let p_pass = cx.new(|cx| InputState::new(window, cx).placeholder("password (optional)"));
        let ivp_listen = cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1:8081"));
        let ivp_tls = cx.new(|cx| InputState::new(window, cx).placeholder("443"));
        let ivp_http = cx.new(|cx| InputState::new(window, cx).placeholder("80"));
        let dns_host = cx.new(|cx| {
            InputState::new(window, cx).placeholder("host, e.g. api.example.com or *.example.com")
        });
        let dns_ip = cx.new(|cx| InputState::new(window, cx).placeholder("IP, e.g. 203.0.113.10"));
        let mut this = SettingsPage {
            // Dev hook: CORVID_SETTINGS_TAB=<index> opens a category directly.
            // Accepts an index or a category title ("appearance").
            tab: std::env::var("CORVID_SETTINGS_TAB")
                .ok()
                .and_then(|s| {
                    s.parse().ok().or_else(|| {
                        TABS.iter()
                            .position(|(t, _, _)| t.eq_ignore_ascii_case(s.trim()))
                    })
                })
                .unwrap_or(0),
            backend,
            status: None,
            proxies: Vec::new(),
            p_kind: "http",
            p_host,
            p_port,
            p_user,
            p_pass,
            p_error: None,
            ivp: InvisibleProxyConfig::default(),
            ivp_bound: None,
            ivp_listen,
            ivp_tls,
            ivp_http,
            ivp_error: None,
            pending_ivp: None,
            dns_rules: Vec::new(),
            dns_host,
            dns_ip,
            dns_error: None,
        };
        this.reload(cx);
        this.reload_ivp(cx);
        this.reload_dns(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.upstream_proxies().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(p) = r {
                    this.proxies = p;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_ivp(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let cfg = svc
                .invisible_proxy_config()
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((cfg, svc.invisible_proxy_running().map(|a| a.to_string())))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok((cfg, bound)) = r {
                    this.pending_ivp = Some((
                        cfg.listen.clone(),
                        cfg.tls_port.to_string(),
                        cfg.http_port.to_string(),
                    ));
                    this.ivp = cfg;
                    this.ivp_bound = bound;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ivp(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let listen = self.ivp_listen.read(cx).value().trim().to_string();
        let listen = if listen.is_empty() {
            self.ivp.listen.clone()
        } else {
            listen
        };
        let tls_port = self
            .ivp_tls
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(self.ivp.tls_port);
        let http_port = self
            .ivp_http
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(self.ivp.http_port);
        let cfg = InvisibleProxyConfig {
            enabled,
            listen,
            tls_port,
            http_port,
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.set_invisible_proxy_config(cfg)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(cfg) => {
                        this.ivp = cfg;
                        this.ivp_error = None;
                    }
                    Err(e) => this.ivp_error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_dns(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.dns_overrides().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(cfg) = r {
                    this.dns_rules = cfg.rules;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Persist the current local rule set (add/toggle/remove all route through here).
    fn save_dns(&mut self, rules: Vec<DnsOverrideRule>, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.set_dns_overrides(DnsOverrideConfig { rules })
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(cfg) => {
                        this.dns_rules = cfg.rules;
                        this.dns_error = None;
                    }
                    Err(e) => this.dns_error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_dns_rule(&mut self, cx: &mut Context<Self>) {
        let host = self.dns_host.read(cx).value().trim().to_string();
        let ip = self.dns_ip.read(cx).value().trim().to_string();
        if host.is_empty() || ip.is_empty() {
            self.dns_error = Some("Both host and IP are required".into());
            cx.notify();
            return;
        }
        if ip.parse::<std::net::IpAddr>().is_err() {
            self.dns_error = Some("IP must be a valid IPv4 or IPv6 address".into());
            cx.notify();
            return;
        }
        let mut rules = self.dns_rules.clone();
        rules.push(DnsOverrideRule {
            host,
            ip,
            enabled: true,
        });
        self.save_dns(rules, cx);
    }

    fn toggle_dns_rule(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut rules = self.dns_rules.clone();
        if let Some(r) = rules.get_mut(idx) {
            r.enabled = !r.enabled;
            self.save_dns(rules, cx);
        }
    }

    fn remove_dns_rule(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.dns_rules.len() {
            let mut rules = self.dns_rules.clone();
            rules.remove(idx);
            self.save_dns(rules, cx);
        }
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                let r = match ev {
                    corvid_service::ServiceEvent::UpstreamProxiesChanged => {
                        this.update(cx, |this, cx| this.reload(cx))
                    }
                    corvid_service::ServiceEvent::TransparentProxyChanged => {
                        this.update(cx, |this, cx| this.reload_ivp(cx))
                    }
                    corvid_service::ServiceEvent::DnsOverridesChanged => {
                        this.update(cx, |this, cx| this.reload_dns(cx))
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

    fn export(&mut self, der: bool, cx: &mut Context<Self>) {
        let ca = &self.backend.server.proxy.ca;
        let (data, name) = if der {
            (ca.cert_der().to_vec(), "corvid-ca.der")
        } else {
            (ca.cert_pem().as_bytes().to_vec(), "corvid-ca.crt")
        };
        let dir = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default()
            .join("Downloads");
        let path = dir.join(name);
        self.status = Some(
            match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, data)) {
                Ok(()) => format!("Saved {}", path.display()).into(),
                Err(e) => format!("Could not save {}: {e}", path.display()).into(),
            },
        );
        cx.notify();
    }

    fn copy_pem(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.backend.server.proxy.ca.cert_pem().to_string(),
        ));
        self.status = Some("CA certificate copied to the clipboard".into());
        cx.notify();
    }

    fn add_proxy(&mut self, cx: &mut Context<Self>) {
        let host = self.p_host.read(cx).value().trim().to_string();
        let port_s = self.p_port.read(cx).value().trim().to_string();
        if host.is_empty() {
            self.p_error = Some("Proxy host is required".into());
            cx.notify();
            return;
        }
        let Ok(port) = port_s.parse::<i64>() else {
            self.p_error = Some("Port must be a number".into());
            cx.notify();
            return;
        };
        let user = self.p_user.read(cx).value().trim().to_string();
        let pass = self.p_pass.read(cx).value().to_string();
        let (auth_user, auth_pass) = if user.is_empty() {
            (None, None)
        } else {
            (Some(user), Some(pass))
        };
        let new = NewUpstreamProxy {
            kind: self.p_kind.to_string(),
            enabled: true,
            host,
            port,
            is_tls: false,
            sni: None,
            include_dns: self.p_kind == "socks5",
            auth_user,
            auth_pass,
            allowlist: "[]".into(),
            denylist: "[]".into(),
        };
        self.p_error = None;
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_upstream_proxy(new)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => this.p_error = None,
                    Err(e) => this.p_error = Some(e.into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn toggle_proxy(&mut self, id: i64, enabled: bool, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.set_upstream_proxy_enabled(id, enabled)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.reload(cx));
        })
        .detach();
    }

    fn remove_proxy(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_upstream_proxy(id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.p_error = r
                    .err()
                    .map(|e| format!("Could not remove the proxy: {e}").into());
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Switch palette and/or accent and remember the choice.
    fn set_appearance(&mut self, mode: theme::Mode, accent: theme::Accent, cx: &mut Context<Self>) {
        theme::set(mode, accent, cx);
        ui_state::update(cx, |s| {
            s.mode = mode;
            s.accent = accent;
        });
        cx.notify();
    }

    fn appearance(&self, cx: &mut Context<Self>) -> Div {
        let mode = theme::mode();
        let accent = theme::accent();
        let mode_button = |m: theme::Mode, label: &'static str, name: IconName| {
            let on = mode == m;
            Button::new(label)
                .icon(name)
                .label(label)
                .small()
                .when(on, |b| b.primary())
                .when(!on, |b| b.ghost())
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_appearance(m, theme::accent(), cx)),
                )
        };
        let swatches = theme::Accent::ALL.iter().map(|&a| {
            let on = a == accent;
            h_flex()
                .id(SharedString::from(format!("accent-{}", a.label())))
                .h(px(30.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .border_1()
                .border_color(if on { c(theme::FG_DIM) } else { c(theme::LINE) })
                .when(on, |e| e.bg(c(theme::BG_2)))
                .hover(|e| e.bg(c(theme::BG_2)))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_appearance(theme::mode(), a, cx)),
                )
                .child(div().size(px(14.)).bg(gpui_kit::rgb(a.value(mode))))
                .child(
                    div()
                        .text_sm()
                        .text_color(c(if on { theme::FG } else { theme::FG_DIM }))
                        .child(a.label()),
                )
        });
        section("Appearance")
            .child(div().text_color(c(theme::FG_DIM)).child("Dark is the default. The choice is saved with the window layout and applies at once."))
            .child(ui::caption("THEME"))
            .child(h_flex().gap_2().child(mode_button(theme::Mode::Dark, "Dark", IconName::Moon)).child(mode_button(theme::Mode::Light, "Light", IconName::Sun)))
            .child(ui::caption("ACCENT"))
            .child(h_flex().gap_2().flex_wrap().children(swatches))
            .child(ui::caption("Tip: the command palette (Ctrl K) has \"Switch to light/dark theme\"."))
    }

    fn kind_button(
        &self,
        kind: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.p_kind == kind;
        Button::new(label)
            .label(label)
            .small()
            .when(active, |b| b.primary())
            .when(!active, |b| b.ghost())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.p_kind = kind;
                cx.notify();
            }))
    }

    fn proxy_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.proxies.iter().map(|p| {
            let id = p.id;
            let enabled = p.enabled;
            let label = format!(
                "{}://{}:{}",
                if p.kind == "socks5" { "socks5" } else { "http" },
                p.host,
                p.port
            );
            let auth = p.auth_user.clone();
            h_flex()
                .py_1()
                .gap_2()
                .items_center()
                .child(ui::tag(
                    if enabled { "on" } else { "off" },
                    c(if enabled { theme::OK } else { theme::FG_FAINT }),
                ))
                .child(div().min_w(px(240.)).child(label))
                .when_some(auth, |el, u| el.child(ui::caption(format!("auth: {u}"))))
                .child(div().flex_1())
                .child(
                    Button::new(("tgl", id as usize))
                        .label(if enabled { "Disable" } else { "Enable" })
                        .small()
                        .ghost()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_proxy(id, !enabled, cx)),
                        ),
                )
                .child(
                    Button::new(("rm", id as usize))
                        .icon(IconName::Trash)
                        .label("Remove")
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |_, _, window, cx| {
                            ui::confirm(
                                window,
                                cx,
                                "Remove upstream proxy?",
                                "Outbound traffic will stop going through this proxy.",
                                "Remove",
                                move |this, _, cx| this.remove_proxy(id, cx),
                            );
                        })),
                )
        });
        v_flex().gap_1().children(rows)
    }

    fn dns_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.dns_rules.iter().enumerate().map(|(idx, r)| {
            let enabled = r.enabled;
            h_flex()
                .py_1()
                .gap_2()
                .items_center()
                .child(ui::tag(
                    if enabled { "on" } else { "off" },
                    c(if enabled { theme::OK } else { theme::FG_FAINT }),
                ))
                .child(div().min_w(px(240.)).child(r.host.clone()))
                .child(ui::caption("→"))
                .child(
                    div()
                        .min_w(px(140.))
                        .text_color(c(theme::ACCENT))
                        .child(r.ip.clone()),
                )
                .child(div().flex_1())
                .child(
                    Button::new(("dns-tgl", idx))
                        .label(if enabled { "Disable" } else { "Enable" })
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_dns_rule(idx, cx))),
                )
                .child(
                    Button::new(("dns-rm", idx))
                        .icon(IconName::Trash)
                        .label("Remove")
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |_, _, window, cx| {
                            ui::confirm(
                                window,
                                cx,
                                "Remove DNS override?",
                                "The host will resolve normally again.",
                                "Remove",
                                move |this, _, cx| this.remove_dns_rule(idx, cx),
                            );
                        })),
                )
        });
        v_flex().gap_1().children(rows)
    }
}

/// A settings card: icon + title header, then content.
fn section(title: &'static str) -> Div {
    let (_, name, hint) = TABS
        .iter()
        .find(|(t, _, _)| *t == title)
        .copied()
        .unwrap_or((title, IconName::Settings, ""));
    v_flex()
        .gap_3()
        .p_5()
        .bg(c(theme::BG_1))
        .border_1()
        .border_color(c(theme::LINE))
        .text_sm()
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .pb_3()
                .border_b_1()
                .border_color(c(theme::LINE_SOFT))
                .child(ui::icon_box(name, theme::ACCENT, 34.))
                .child(
                    v_flex()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c(theme::FG))
                                .child(title),
                        )
                        .child(ui::caption(hint)),
                ),
        )
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((listen, tls, http)) = self.pending_ivp.take() {
            self.ivp_listen
                .update(cx, |s, cx| s.set_value(listen, window, cx));
            self.ivp_tls
                .update(cx, |s, cx| s.set_value(tls, window, cx));
            self.ivp_http
                .update(cx, |s, cx| s.set_value(http, window, cx));
        }
        let addr = self.backend.listen();
        let data = self.backend.server.data_path.display().to_string();
        let has_proxies = !self.proxies.is_empty();
        let ivp_enabled = self.ivp.enabled;
        let ivp_status = match (&ivp_enabled, &self.ivp_bound) {
            (true, Some(b)) => (format!("Intercepting on {b}"), theme::OK),
            (true, None) => (
                "Enabled, but the listener is not bound (check the address).".to_string(),
                theme::ERR,
            ),
            (false, _) => ("Disabled.".to_string(), theme::FG_FAINT),
        };
        let cards: Vec<AnyElement> = vec![
                section("CA certificate")
                    .child(div().text_color(c(theme::FG_DIM)).child("Install it as a trusted root in your browser or OS to intercept HTTPS."))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("pem").primary().label("Save PEM to ~/Downloads").on_click(cx.listener(|this, _, _, cx| this.export(false, cx))))
                            .child(Button::new("der").label("Save DER").on_click(cx.listener(|this, _, _, cx| this.export(true, cx))))
                            .child(Button::new("copy").ghost().label("Copy PEM").on_click(cx.listener(|this, _, _, cx| this.copy_pem(cx)))),
                    )
                    .when_some(self.status.clone(), |d, s| d.child(div().text_color(c(theme::FG_DIM)).child(s)))
                    .into_any_element(),
                section("Proxy listener")
                    .child(format!("Listening on {addr} (HTTP proxy, CONNECT for HTTPS)."))
                    .child(div().text_color(c(theme::FG_DIM)).child(format!("GraphQL API and web UI: http://{addr}/")))
                    .into_any_element(),
                section("Upstream proxy")
                    .child(div().text_color(c(theme::FG_DIM)).child("Chain outbound traffic through an HTTP or SOCKS5 proxy. The first enabled proxy is used."))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(self.kind_button("http", "HTTP", cx))
                            .child(self.kind_button("socks5", "SOCKS5", cx))
                            .child(div().w(px(200.)).child(Input::new(&self.p_host)))
                            .child(div().w(px(80.)).child(Input::new(&self.p_port)))
                            .child(div().w(px(150.)).child(Input::new(&self.p_user)))
                            .child(div().w(px(150.)).child(Input::new(&self.p_pass)))
                            .child(Button::new("add-proxy").primary().small().label("Add").on_click(cx.listener(|this, _, _, cx| this.add_proxy(cx)))),
                    )
                    .when_some(self.p_error.clone(), |d, e| d.child(div().text_color(c(theme::ERR)).child(e)))
                    .when(has_proxies, |d| d.child(self.proxy_list(cx)))
                    .when(!has_proxies, |d| d.child(div().text_color(c(theme::FG_FAINT)).child("No upstream proxies configured — connecting directly.")))
                    .into_any_element(),
                section("Invisible proxy")
                    .child(div().text_color(c(theme::FG_DIM)).child(
                        "Intercept direct connections (no CONNECT) on a separate listener, taking the target from the TLS SNI or the Host header. Point an iptables/pf redirect at it, or test with curl --connect-to host:port:listen.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::caption("Listen"))
                            .child(div().w(px(160.)).child(Input::new(&self.ivp_listen)))
                            .child(ui::caption("TLS port"))
                            .child(div().w(px(70.)).child(Input::new(&self.ivp_tls)))
                            .child(ui::caption("HTTP port"))
                            .child(div().w(px(70.)).child(Input::new(&self.ivp_http))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("ivp-apply")
                                    .primary()
                                    .small()
                                    .label(if ivp_enabled { "Apply" } else { "Enable" })
                                    .on_click(cx.listener(|this, _, _, cx| this.save_ivp(true, cx))),
                            )
                            .when(ivp_enabled, |d| {
                                d.child(
                                    Button::new("ivp-disable")
                                        .ghost()
                                        .small()
                                        .label("Disable")
                                        .on_click(cx.listener(|this, _, _, cx| this.save_ivp(false, cx))),
                                )
                            })
                            .child(div().flex_1())
                            .child(div().text_color(c(ivp_status.1)).child(ivp_status.0)),
                    )
                    .when_some(self.ivp_error.clone(), |d, e| d.child(div().text_color(c(theme::ERR)).child(e)))
                    .into_any_element(),
                section("DNS overrides")
                    .child(div().text_color(c(theme::FG_DIM)).child(
                        "Pin chosen hosts to specific addresses for outbound connections (like curl --resolve or /etc/hosts). The TLS SNI and Host header keep the original host. Use *.example.com for a wildcard.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(300.)).child(Input::new(&self.dns_host)))
                            .child(ui::caption("→"))
                            .child(div().w(px(160.)).child(Input::new(&self.dns_ip)))
                            .child(Button::new("add-dns").primary().small().label("Add").on_click(cx.listener(|this, _, _, cx| this.add_dns_rule(cx)))),
                    )
                    .when_some(self.dns_error.clone(), |d, e| d.child(div().text_color(c(theme::ERR)).child(e)))
                    .when(!self.dns_rules.is_empty(), |d| d.child(self.dns_list(cx)))
                    .when(self.dns_rules.is_empty(), |d| d.child(div().text_color(c(theme::FG_FAINT)).child("No overrides — hosts resolve normally.")))
                    .into_any_element(),
                section("Storage")
                    .child(div().text_color(c(theme::FG_DIM)).child("Projects, the CA key pair and configuration live in this directory."))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .px_2()
                            .py_1()
                            .bg(c(theme::BG_2))
                            .border_1()
                            .border_color(c(theme::LINE))
                            .child(ui::icon(IconName::FolderOpen, 13., theme::FG_DIM))
                            .child(div().flex_1().min_w_0().child(data.clone()))
                            .child(Button::new("copy-data").icon(IconName::Copy).ghost().xsmall().tooltip("Copy path").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(data.clone())))),
                    )
                    .into_any_element(),
                self.appearance(cx).into_any_element(),
                section("About")
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(ui::icon_box(IconName::Radar, theme::ACCENT, 44.))
                            .child(
                                v_flex()
                                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(format!("Corvid {}", env!("CARGO_PKG_VERSION"))))
                                    .child(ui::caption("Open-source intercepting proxy with an AI assistant. Pure Rust, GPU-rendered UI.")),
                            ),
                    )
                    .child(div().pt_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG_DIM)).child("KEYBOARD SHORTCUTS"))
                    .children(crate::app::SHORTCUTS.iter().map(|(keys, what)| {
                        h_flex()
                            .h(px(28.))
                            .gap_3()
                            .items_center()
                            .border_b_1()
                            .border_color(c(theme::LINE_SOFT))
                            .child(div().flex_1().text_color(c(theme::FG_DIM)).child(*what))
                            .child(ui::kbd(*keys))
                    }))
                    .into_any_element(),
        ];
        let tab = self.tab.min(cards.len() - 1);
        let card = cards.into_iter().nth(tab);
        h_flex()
            .size_full()
            .items_start()
            .child(
                v_flex()
                    .w(px(232.))
                    .h_full()
                    .flex_shrink_0()
                    .py_2()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .children(TABS.iter().enumerate().map(|(i, (title, name, hint))| {
                        let active = i == tab;
                        h_flex()
                            .id(("stab", i))
                            .h(px(48.))
                            .px_3()
                            .gap_3()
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.tab = i;
                                cx.notify();
                            }))
                            .child(ui::icon(
                                *name,
                                15.,
                                if active { theme::ACCENT } else { theme::FG_DIM },
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(c(if active {
                                                theme::FG
                                            } else {
                                                theme::FG_SOFT
                                            }))
                                            .child(*title),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(c(theme::FG_FAINT))
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(*hint),
                                    ),
                            )
                    })),
            )
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p_5()
                    .child(div().max_w(px(860.)).children(card)),
            )
    }
}
