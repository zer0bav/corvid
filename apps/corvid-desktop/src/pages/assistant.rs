//! AI Assistant: chat with a user-configured LLM over captured traffic, analyze
//! requests, and get payload suggestions. The endpoint is configured here; the
//! call goes out over Corvid's own HTTP stack, so AI traffic is never recorded.
//!
//! The chat itself (transcript, streaming, agent mode, saved conversations) is
//! [`AiChat`], shared with the global AI drawer. This page adds the endpoint
//! setup, usage totals and the MCP server list.

use std::collections::HashMap;

use corvid_service::ai::{AiConfig, AiUsageTotals};
use corvid_service::mcp_client::McpServerConfig;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ai_chat::{AiChat, Attachment};
use crate::ai_ui::{self, AskKind};
use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

/// Display names for `corvid_service::ai::PRESETS` (same order).
fn preset_label(provider: &str) -> &'static str {
    match provider {
        "openai" => "OpenAI",
        "anthropic" => "Anthropic",
        "ollama" => "Ollama (local)",
        _ => "Custom",
    }
}

pub struct AssistantPage {
    backend: BackendHandle,
    chat: Entity<AiChat>,
    cfg: AiConfig,
    show_config: bool,
    provider: Entity<InputState>,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    max_tokens: Entity<InputState>,
    temperature: Entity<InputState>,
    context_budget: Entity<InputState>,
    max_retries: Entity<InputState>,
    system_prompt: Entity<EditorState>,
    /// Config queued for the inputs, applied in `render` (needs a window).
    pending_fill: Option<AiConfig>,
    /// A preset to push into the config inputs at the next render.
    preset: Option<(&'static str, &'static str, &'static str)>,
    /// A detected model to put in the model input at the next render.
    pending_model: Option<String>,
    // Draft values for the toggles (saved with the rest on Save).
    scope_ids: Vec<i64>,
    allow_out_of_scope: bool,
    redact_secrets: Option<bool>,
    use_upstream_proxy: bool,
    /// The project's scopes: (id, name).
    scopes: Vec<(i64, String)>,
    /// Models reported by the endpoint ("Detect models").
    models: Vec<String>,
    detecting: bool,
    usage: Option<AiUsageTotals>,
    show_tools: bool,
    mcp: Vec<McpServerConfig>,
    /// Per-server test result: (ok, message).
    mcp_status: HashMap<String, (bool, String)>,
    mcp_testing: Option<String>,
    mcp_transport: &'static str,
    mcp_name: Entity<InputState>,
    mcp_target: Entity<InputState>,
    mcp_extra: Entity<InputState>,
    req_id: Entity<InputState>,
    error: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl AssistantPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| AiChat::new(backend.clone(), false, window, cx));
        let provider =
            cx.new(|cx| InputState::new(window, cx).placeholder("openai, ollama or anthropic"));
        let base_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com"));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("gpt-4o-mini"));
        let api_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("API key (leave blank to keep stored)")
                .masked(true)
        });
        let max_tokens = cx.new(|cx| InputState::new(window, cx).placeholder("1024"));
        let temperature = cx.new(|cx| InputState::new(window, cx).placeholder("0.2"));
        let context_budget = cx.new(|cx| InputState::new(window, cx).placeholder("32000"));
        let max_retries = cx.new(|cx| InputState::new(window, cx).placeholder("3"));
        let system_prompt = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
        let req_id = cx.new(|cx| InputState::new(window, cx).placeholder("request #id"));
        let mcp_name = cx.new(|cx| InputState::new(window, cx).placeholder("name"));
        let mcp_target =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:3000/mcp"));
        let mcp_extra = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Headers, ; separated (Authorization: Bearer …)")
        });
        let subs =
            vec![
                cx.subscribe_in(&req_id, window, |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.ask_id(AskKind::Explain, window, cx);
                    }
                }),
            ];
        let mut this = AssistantPage {
            backend,
            chat,
            cfg: AiConfig::default(),
            show_config: false,
            provider,
            base_url,
            model,
            api_key,
            max_tokens,
            temperature,
            context_budget,
            max_retries,
            system_prompt,
            pending_fill: None,
            preset: None,
            pending_model: None,
            scope_ids: Vec::new(),
            allow_out_of_scope: false,
            redact_secrets: None,
            use_upstream_proxy: true,
            scopes: Vec::new(),
            models: Vec::new(),
            detecting: false,
            usage: None,
            show_tools: std::env::var("CORVID_ASSISTANT_PANEL").is_ok_and(|v| v == "tools"),
            mcp: Vec::new(),
            mcp_status: HashMap::new(),
            mcp_testing: None,
            mcp_transport: "http",
            mcp_name,
            mcp_target,
            mcp_extra,
            req_id,
            error: None,
            _subs: subs,
        };
        this.reload_config(cx);
        this.reload_mcp(cx);
        this
    }

    fn reload_config(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.ai_config().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(cfg) = r {
                    ai_ui::set_status(&cfg, cx);
                    // Show the config panel until an endpoint is usable.
                    if !ai_ui::is_ready(&cfg) {
                        this.open_config(cx);
                    }
                    this.fill(cfg);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Take `cfg` as the stored config and queue it for the inputs.
    fn fill(&mut self, cfg: AiConfig) {
        self.scope_ids = cfg.scope_ids.clone();
        self.allow_out_of_scope = cfg.allow_out_of_scope;
        self.redact_secrets = cfg.redact_secrets;
        self.use_upstream_proxy = cfg.use_upstream_proxy;
        self.pending_fill = Some(cfg.clone());
        self.cfg = cfg;
    }

    fn open_config(&mut self, cx: &mut Context<Self>) {
        self.show_config = true;
        self.reload_scopes(cx);
        self.reload_usage(cx);
    }

    fn reload_scopes(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.scopes().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(list) = r {
                    this.scopes = list.into_iter().map(|s| (s.id, s.data.name)).collect();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reload_usage(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.ai_usage().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.usage = r.ok();
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_usage(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.reset_ai_usage().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = r {
                    this.error = Some(format!("Could not reset usage: {e}").into());
                }
                this.reload_usage(cx);
                this.chat.update(cx, |c, cx| c.reload_usage(cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// The config as typed in the panel (not saved).
    fn draft(&self, enabled: bool, cx: &App) -> AiConfig {
        let key_input = self.api_key.read(cx).value().trim().to_string();
        let base_url = self
            .base_url
            .read(cx)
            .value()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let mut cfg = AiConfig {
            enabled,
            provider: self.provider.read(cx).value().trim().to_lowercase(),
            // Keep the stored key when the field is left blank (dropped when the
            // base URL moves to another host).
            api_key: corvid_service::ai::carry_api_key(
                &self.cfg,
                &base_url,
                Some(key_input).filter(|k| !k.is_empty()),
            ),
            base_url,
            model: self.model.read(cx).value().trim().to_string(),
            max_tokens: self
                .max_tokens
                .read(cx)
                .value()
                .trim()
                .parse()
                .unwrap_or(self.cfg.max_tokens)
                .clamp(1, 200_000),
            temperature: self
                .temperature
                .read(cx)
                .value()
                .trim()
                .parse()
                .unwrap_or(self.cfg.temperature)
                .clamp(0.0, 2.0),
            system_prompt: self.system_prompt.read(cx).value().to_string(),
            scope_ids: self.scope_ids.clone(),
            allow_out_of_scope: self.allow_out_of_scope,
            redact_secrets: self.redact_secrets,
            use_upstream_proxy: self.use_upstream_proxy,
            context_budget: self
                .context_budget
                .read(cx)
                .value()
                .trim()
                .parse()
                .unwrap_or(self.cfg.context_budget)
                .min(2_000_000),
            max_retries: self
                .max_retries
                .read(cx)
                .value()
                .trim()
                .parse()
                .unwrap_or(self.cfg.max_retries)
                .min(10),
        };
        if cfg.provider.is_empty() {
            cfg.provider = "openai".into();
        }
        cfg
    }

    fn save(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let cfg = self.draft(enabled, cx);
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.set_ai_config(cfg).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(cfg) => {
                        ai_ui::set_status(&cfg, cx);
                        this.error = None;
                        if cfg.enabled {
                            this.show_config = false;
                        }
                        this.fill(cfg);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask the endpoint (as typed, not saved) which models it serves.
    fn detect_models(&mut self, cx: &mut Context<Self>) {
        let cfg = self.draft(true, cx);
        self.detecting = true;
        self.error = None;
        cx.notify();
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.ai_models_for(&cfg).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.detecting = false;
                match r {
                    Ok(list) if list.is_empty() => {
                        this.error = Some("The endpoint listed no models".into())
                    }
                    Ok(list) => this.models = list,
                    Err(e) => this.error = Some(format!("Could not list models: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask about the request whose id is in the toolbar.
    fn ask_id(&mut self, kind: AskKind, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(id) = self
            .req_id
            .read(cx)
            .value()
            .trim()
            .trim_start_matches('#')
            .parse::<i64>()
        else {
            self.error = Some("Enter a numeric request id".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.chat.update(cx, |c, cx| {
            c.ask(
                Attachment::request(id, ""),
                kind.prompt().to_string(),
                window,
                cx,
            )
        });
        cx.notify();
    }

    /// Analyze a stored request in this page's chat (History's "Analyze with AI").
    pub fn analyze_request_id(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.req_id
            .update(cx, |s, cx| s.set_value(id.to_string(), window, cx));
        self.ask_id(AskKind::FindVulns, window, cx);
    }

    fn ready(&self) -> bool {
        ai_ui::is_ready(&self.cfg)
    }

    fn config_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.cfg.enabled;
        let field = |label: &'static str, input: &Entity<InputState>, w: Option<f32>| {
            v_flex()
                .gap_1()
                .when_some(w, |el, w| el.w(px(w)))
                .when(w.is_none(), |el| el.flex_1())
                .child(ui::caption(label))
                .child(Input::new(input).small())
        };
        let redact = self.redact_secrets;
        v_flex()
            .id("ai-config")
            // At most half the page, so the chat stays usable in small windows.
            .max_h(relative(0.5))
            .flex_shrink_0()
            .overflow_y_scroll()
            .m_3()
            .p_4()
            .gap_3()
            .bg(c(theme::BG_1))
            .border_1()
            .border_color(c(theme::LINE))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(ui::icon_box(IconName::Settings2, theme::VIOLET, 32.))
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Model endpoint"))
                            .child(ui::caption(
                                "OpenAI-compatible (/v1/chat/completions: OpenAI, Ollama, llama.cpp, gateways) or Anthropic (/v1/messages). Nothing leaves this machine until enabled; model traffic is never recorded.",
                            )),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(ui::caption("Presets"))
                    .children(corvid_service::ai::PRESETS.iter().enumerate().map(|(i, (prov, url, model))| {
                        let (prov, url, model): (&'static str, &'static str, &'static str) = (*prov, *url, *model);
                        ui::chip(("preset", i), preset_label(prov), self.cfg.provider == prov && self.cfg.base_url == url).on_click(cx.listener(move |this, _, _, cx| {
                            this.preset = Some((prov, url, model));
                            this.models.clear();
                            cx.notify();
                        }))
                    })),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_end()
                    .child(field("Provider", &self.provider, Some(140.)))
                    .child(field("Base URL", &self.base_url, None))
                    .child(field("Model", &self.model, Some(200.)))
                    .child(
                        Button::new("ai-detect")
                            .small()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .label("Detect models")
                            .loading(self.detecting)
                            .tooltip("List the models this endpoint serves (uses the values typed here)")
                            .on_click(cx.listener(|this, _, _, cx| this.detect_models(cx))),
                    ),
            )
            .when(!self.models.is_empty(), |el| {
                let current = self.model.read(cx).value().to_string();
                el.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .items_center()
                        .child(ui::caption("Models"))
                        .children(self.models.iter().take(60).enumerate().map(|(i, m)| {
                            let name = m.clone();
                            ui::chip(("ai-model", i), m.clone(), *m == current).on_click(cx.listener(move |this, _, _, cx| {
                                this.pending_model = Some(name.clone());
                                cx.notify();
                            }))
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(field("API key", &self.api_key, None).min_w(px(220.)))
                    .child(field("Max tokens", &self.max_tokens, Some(110.)))
                    .child(field("Temperature", &self.temperature, Some(110.)))
                    .child(field("Context budget (tokens)", &self.context_budget, Some(170.)))
                    .child(field("Max retries", &self.max_retries, Some(100.))),
            )
            .child(ui::caption("System prompt"))
            .child(v_flex().h(px(96.)).border_1().border_color(c(theme::LINE)).child(Editor::new(&self.system_prompt).h_full().bordered(false)))
            .child(ui::section("Safety"))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .items_center()
                    .child(ui::caption("Traffic the AI sends stays in"))
                    .child(ui::chip("ai-scope-all", "All project scopes", self.scope_ids.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                        this.scope_ids.clear();
                        cx.notify();
                    })))
                    .children(self.scopes.iter().map(|(id, name)| {
                        let id = *id;
                        let on = self.scope_ids.contains(&id);
                        ui::chip(("ai-scope", id as usize), name.clone(), on).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(pos) = this.scope_ids.iter().position(|s| *s == id) {
                                this.scope_ids.remove(pos);
                            } else {
                                this.scope_ids.push(id);
                            }
                            cx.notify();
                        }))
                    }))
                    .when(self.scopes.is_empty(), |el| el.child(ui::caption("(this project has no scopes yet)"))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        ui::switch_chip("ai-oos", IconName::ShieldAlert, "Allow out-of-scope traffic", self.allow_out_of_scope, theme::WARN)
                            .tooltip(ui::tip("Let AI tools send requests to hosts outside the scopes above"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.allow_out_of_scope = !this.allow_out_of_scope;
                                cx.notify();
                            })),
                    )
                    .child(
                        ui::switch_chip("ai-upstream", IconName::Globe, "Use upstream proxy", self.use_upstream_proxy, theme::CYAN)
                            .tooltip(ui::tip("Send model calls through the active upstream proxy (remote endpoints only)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.use_upstream_proxy = !this.use_upstream_proxy;
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(1.)).h(px(18.)).bg(c(theme::LINE)))
                    .child(ui::caption("Redact secrets"))
                    .children([(None, "Auto"), (Some(true), "On"), (Some(false), "Off")].into_iter().enumerate().map(|(i, (v, label))| {
                        ui::chip(("ai-redact", i), label, redact == v)
                            .tooltip(ui::tip(match v {
                                None => "Hide cookies and authorization values from remote endpoints; show them to local ones",
                                Some(true) => "Always hide cookies and authorization values from the model",
                                Some(false) => "Never hide them (the model sees session tokens)",
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.redact_secrets = v;
                                cx.notify();
                            }))
                    })),
            )
            .when(self.allow_out_of_scope, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1()
                        .bg(ca(theme::WARN, 0.08))
                        .border_1()
                        .border_color(ca(theme::WARN, 0.5))
                        .child(ui::icon(IconName::TriangleAlert, 12., theme::WARN))
                        .child(div().text_xs().text_color(c(theme::WARN)).child("The agent may send traffic to any host. Approve each call with care.")),
                )
            })
            .child(self.usage_row(cx))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Button::new("ai-apply")
                            .primary()
                            .small()
                            .icon(if enabled { IconName::Save } else { IconName::Power })
                            .label(if enabled { "Save" } else { "Enable" })
                            .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                    )
                    .when(enabled, |d| {
                        d.child(Button::new("ai-disable").ghost().small().icon(IconName::PowerOff).label("Disable").on_click(cx.listener(|this, _, _, cx| this.save(false, cx))))
                    })
                    .child(div().flex_1()),
            )
    }

    fn usage_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let text = match &self.usage {
            Some(u) => format!(
                "{} requests · {} tokens in · {} tokens out (this project)",
                u.requests,
                ai_ui::compact_num(u.prompt_tokens),
                ai_ui::compact_num(u.completion_tokens)
            ),
            None => "No usage recorded yet".to_string(),
        };
        let has = self.usage.as_ref().is_some_and(|u| u.requests > 0);
        h_flex()
            .gap_2()
            .items_center()
            .child(ui::icon(IconName::Coins, 12., theme::CYAN))
            .child(ui::caption(text))
            .child(div().flex_1())
            .when(has, |el| {
                el.child(
                    Button::new("ai-usage-reset")
                        .ghost()
                        .xsmall()
                        .icon(IconName::RotateCcw)
                        .label("Reset usage")
                        .on_click(cx.listener(|_, _, window, cx| {
                            ui::confirm(
                                window,
                                cx,
                                "Reset AI usage?",
                                "The token counters for this project are set back to zero.",
                                "Reset",
                                |this, _, cx| this.reset_usage(cx),
                            );
                        })),
                )
            })
    }

    // -----------------------------------------------------------------------
    // MCP servers
    // -----------------------------------------------------------------------

    fn reload_mcp(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.mcp_servers().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(list) = r {
                    this.mcp = list;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_mcp(&mut self, list: Vec<McpServerConfig>, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.set_mcp_servers(list).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(list) => {
                        this.mcp = list;
                        ai_ui::tools_changed();
                        this.chat.update(cx, |c, _| c.reset_tools());
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.mcp_name.read(cx).value().trim().to_string();
        let target = self.mcp_target.read(cx).value().trim().to_string();
        let extra: Vec<String> = self
            .mcp_extra
            .read(cx)
            .value()
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if name.is_empty() || target.is_empty() {
            self.error = Some("An MCP server needs a name and a URL or command".into());
            cx.notify();
            return;
        }
        let stdio = self.mcp_transport == "stdio";
        let cfg = McpServerConfig {
            name: name.clone(),
            enabled: true,
            transport: self.mcp_transport.into(),
            url: if stdio { String::new() } else { target.clone() },
            headers: if stdio { Vec::new() } else { extra.clone() },
            command: if stdio { target } else { String::new() },
            env: if stdio { extra } else { Vec::new() },
        };
        let mut list: Vec<McpServerConfig> = self
            .mcp
            .iter()
            .filter(|s| s.name != name)
            .cloned()
            .collect();
        list.push(cfg);
        for s in [&self.mcp_name, &self.mcp_target, &self.mcp_extra] {
            s.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.mcp_status.remove(&name);
        self.save_mcp(list, cx);
    }

    fn test_mcp(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(cfg) = self.mcp.iter().find(|s| s.name == name).cloned() else {
            return;
        };
        self.mcp_testing = Some(name.clone());
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.mcp_reconnect(&cfg.name).await;
            svc.mcp_server_tools(&cfg).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.mcp_testing = None;
                let status = match r {
                    Ok(tools) => {
                        let ro = tools.iter().filter(|t| t.read_only).count();
                        (true, format!("{} tools ({ro} read-only)", tools.len()))
                    }
                    Err(e) => (false, e),
                };
                this.mcp_status.insert(name, status);
                ai_ui::tools_changed();
                this.chat.update(cx, |c, _| c.reset_tools());
                cx.notify();
            });
        })
        .detach();
    }

    fn tools_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let stdio = self.mcp_transport == "stdio";
        let builtin = corvid_service::tools::tools().len();
        v_flex()
            .m_3()
            .p_4()
            .gap_3()
            .bg(c(theme::BG_1))
            .border_1()
            .border_color(c(theme::LINE))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(ui::icon_box(IconName::Server, theme::CYAN, 32.))
                    .child(
                        v_flex().flex_1().child(div().font_weight(FontWeight::SEMIBOLD).child("MCP servers")).child(ui::caption(format!(
                            "The agent gets Corvid's {builtin} built-in tools plus the tools of every enabled server here. Calls not marked read-only always wait for your approval."
                        ))),
                    ),
            )
            .when(self.mcp.is_empty(), |el| el.child(ui::caption("No external servers yet. Add one below (Streamable HTTP or a stdio command).")))
            .children(self.mcp.iter().enumerate().map(|(i, s)| {
                let name = s.name.clone();
                let (n1, n2, n3) = (name.clone(), name.clone(), name.clone());
                let target = if s.transport == "stdio" { s.command.clone() } else { s.url.clone() };
                let status = self.mcp_status.get(&s.name).cloned();
                let testing = self.mcp_testing.as_deref() == Some(s.name.as_str());
                h_flex()
                    .gap_3()
                    .items_center()
                    .px_3()
                    .py_2()
                    .bg(c(theme::BG))
                    .border_1()
                    .border_color(c(theme::LINE_SOFT))
                    .child(ui::switch_chip(("mcp-on", i), IconName::Power, if s.enabled { "On" } else { "Off" }, s.enabled, theme::OK).on_click(cx.listener(move |this, _, _, cx| {
                        let list = this.mcp.iter().cloned().map(|mut x| {
                            if x.name == n1 {
                                x.enabled = !x.enabled;
                            }
                            x
                        });
                        let list = list.collect();
                        this.save_mcp(list, cx);
                    })))
                    .child(div().w(px(140.)).text_sm().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                    .child(ui::tag(if s.transport == "stdio" { "stdio" } else { "http" }, c(theme::VIOLET)))
                    .child(div().flex_1().min_w_0().text_xs().text_color(c(theme::FG_DIM)).child(target))
                    .when_some(status, |el, (ok, msg)| {
                        let mut msg = msg;
                        if msg.len() > 90 {
                            let mut cut = 90;
                            while !msg.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            msg = format!("{}…", &msg[..cut]);
                        }
                        el.child(ui::tag(msg, c(if ok { theme::OK } else { theme::ERR })))
                    })
                    .child(
                        Button::new(("mcp-test", i))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plug)
                            .label("Test")
                            .loading(testing)
                            .on_click(cx.listener(move |this, _, _, cx| this.test_mcp(n2.clone(), cx))),
                    )
                    .child(Button::new(("mcp-remove", i)).ghost().xsmall().icon(IconName::Trash).tooltip("Remove server").on_click(cx.listener(move |_, _, window, cx| {
                        let n3 = n3.clone();
                        ui::confirm(window, cx, "Remove MCP server?", format!("\"{n3}\" will be removed from the assistant's tools."), "Remove", move |this, _, cx| {
                            let list = this.mcp.iter().filter(|x| x.name != n3).cloned().collect();
                            this.save_mcp(list, cx);
                        });
                    })))
            }))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(ui::chip("mcp-http", "HTTP", !stdio).on_click(cx.listener(|this, _, window, cx| {
                        this.mcp_transport = "http";
                        this.mcp_target.update(cx, |s, cx| s.set_placeholder("http://127.0.0.1:3000/mcp", window, cx));
                        this.mcp_extra.update(cx, |s, cx| s.set_placeholder("Headers, ; separated (Authorization: Bearer …)", window, cx));
                        cx.notify();
                    })))
                    .child(ui::chip("mcp-stdio", "stdio", stdio).on_click(cx.listener(|this, _, window, cx| {
                        this.mcp_transport = "stdio";
                        this.mcp_target.update(cx, |s, cx| s.set_placeholder("npx -y @modelcontextprotocol/server-everything", window, cx));
                        this.mcp_extra.update(cx, |s, cx| s.set_placeholder("Environment, ; separated (API_KEY=…)", window, cx));
                        cx.notify();
                    })))
                    .child(div().w(px(140.)).child(Input::new(&self.mcp_name).small()))
                    .child(div().flex_1().child(Input::new(&self.mcp_target).small()))
                    .child(div().w(px(260.)).child(Input::new(&self.mcp_extra).small()))
                    .child(Button::new("mcp-add").primary().small().icon(IconName::Plus).label("Add").on_click(cx.listener(|this, _, window, cx| this.add_mcp(window, cx)))),
            )
    }
}

impl Render for AssistantPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(cfg) = self.pending_fill.take() {
            self.provider
                .update(cx, |s, cx| s.set_value(cfg.provider.clone(), window, cx));
            self.base_url
                .update(cx, |s, cx| s.set_value(cfg.base_url.clone(), window, cx));
            self.model
                .update(cx, |s, cx| s.set_value(cfg.model.clone(), window, cx));
            self.max_tokens.update(cx, |s, cx| {
                s.set_value(cfg.max_tokens.to_string(), window, cx)
            });
            self.temperature.update(cx, |s, cx| {
                s.set_value(format!("{}", cfg.temperature), window, cx)
            });
            let budget = if cfg.context_budget == 0 {
                String::new()
            } else {
                cfg.context_budget.to_string()
            };
            self.context_budget
                .update(cx, |s, cx| s.set_value(budget, window, cx));
            self.max_retries.update(cx, |s, cx| {
                s.set_value(cfg.max_retries.to_string(), window, cx)
            });
            self.system_prompt.update(cx, |e, cx| {
                e.set_value(cfg.system_prompt.clone(), window, cx)
            });
        }
        if let Some((prov, url, model)) = self.preset.take() {
            self.provider
                .update(cx, |s, cx| s.set_value(prov, window, cx));
            self.base_url
                .update(cx, |s, cx| s.set_value(url, window, cx));
            self.model
                .update(cx, |s, cx| s.set_value(model, window, cx));
        }
        if let Some(model) = self.pending_model.take() {
            self.model
                .update(cx, |s, cx| s.set_value(model, window, cx));
        }
        let ready = self.ready();
        let status = if ready {
            (
                format!("{} · {}", self.cfg.provider, self.cfg.model),
                theme::OK,
            )
        } else if self.cfg.enabled {
            ("Enabled, but no API key set".to_string(), theme::WARN)
        } else {
            ("Disabled".to_string(), theme::FG_FAINT)
        };
        let tip = if ready {
            "Ask about this request in the chat below"
        } else {
            ai_ui::NOT_CONFIGURED
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                ui::toolbar()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(div().size(px(7.)).bg(c(status.1)))
                            .child(ui::tag(status.0, c(status.1))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .w(px(130.))
                            .child(Input::new(&self.req_id).small().prefix(ui::caption("#"))),
                    )
                    .children(AskKind::ALL.into_iter().enumerate().map(|(i, kind)| {
                        ai_ui::ai_button(("ai-ask", i), kind.label(), ready)
                            .tooltip(ui::tip(if ready {
                                kind.tooltip().replace("Open the AI panel and ", "")
                            } else {
                                tip.to_string()
                            }))
                            .when(ready, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    this.ask_id(kind, window, cx)
                                }))
                            })
                    }))
                    .child(div().w(px(1.)).h(px(20.)).bg(c(theme::LINE)))
                    .child(
                        Button::new("ai-tools-toggle")
                            .ghost()
                            .small()
                            .icon(IconName::Server)
                            .label(format!(
                                "MCP servers ({})",
                                self.mcp.iter().filter(|s| s.enabled).count()
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_tools = !this.show_tools;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ai-config-toggle")
                            .ghost()
                            .small()
                            .icon(IconName::Settings2)
                            .label(if self.show_config {
                                "Hide setup"
                            } else {
                                "Setup"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.show_config {
                                    this.show_config = false;
                                } else {
                                    this.open_config(cx);
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(ui::error_banner(&self.error))
            .when(self.show_config, |d| d.child(self.config_panel(cx)))
            .when(self.show_tools, |d| d.child(self.tools_panel(cx)))
            .child(div().flex_1().min_h_0().child(self.chat.clone()))
    }
}
