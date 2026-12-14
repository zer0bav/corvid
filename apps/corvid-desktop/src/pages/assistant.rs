//! AI Assistant: chat with a user-configured LLM over captured traffic, analyze
//! requests, and get payload suggestions. The endpoint is configured here; the
//! call goes out over Corvid's own HTTP stack, so AI traffic is never recorded.
//!
//! Agent mode lets the model call Corvid's own tools and tools from external MCP
//! servers. Read-only calls can run on their own; anything that sends traffic or
//! changes state waits on an approval card.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use corvid_service::agent::{AgentItem, Catalogue, ToolCall};
use corvid_service::ai::{AiConfig, AiMessage};
use corvid_service::mcp_client::McpServerConfig;

use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use gpui_kit::assets::IconName;
use crate::ui;

#[derive(Clone)]
struct ChatMsg {
    role: &'static str,
    content: String,
    /// Local time the message was added, `HH:MM`.
    at: String,
}

impl ChatMsg {
    fn new(role: &'static str, content: String) -> Self {
        ChatMsg { role, content, at: chrono::Local::now().format("%H:%M").to_string() }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum CardState {
    Pending,
    Running,
    Done,
    Denied,
}

/// A tool call proposed by the model.
#[derive(Clone)]
struct ToolCard {
    call: ToolCall,
    /// `corvid` or the MCP server's name.
    server: String,
    tool: String,
    read_only: bool,
    batch: usize,
    state: CardState,
    /// Approved by the operator; runs as soon as it is its turn.
    approved: bool,
    result: Option<(String, bool)>,
    expanded: bool,
}

#[derive(Clone)]
enum Entry {
    Msg(ChatMsg),
    Tool(ToolCard),
    Note(String),
}

/// Model turns per user message before the agent pauses.
const MAX_STEPS: usize = 16;

/// One-click conversation starters shown on an empty transcript.
const STARTERS: [(&str, &str); 4] = [
    ("Triage my traffic", "Look at the captured traffic, pick the five most promising requests to test and say why. Use the traffic-model tools."),
    ("Hunt for IDOR", "Find endpoints with object ids in captured traffic that look like IDOR candidates, and propose a concrete test for each."),
    ("Missing endpoints", "Which endpoints does the traffic model predict that were never requested? Rank the ones worth probing."),
    ("Spot SSRF candidates", "Which parameters and headers in captured traffic are good SSRF candidates, and how do I confirm one safely?"),
];

/// Endpoint presets: provider, base URL, model.
const PRESETS: [(&str, &str, &str, &str); 3] = [
    ("OpenAI", "openai", "https://api.openai.com", "gpt-4o-mini"),
    ("Anthropic", "anthropic", "https://api.anthropic.com", "claude-sonnet-5-5"),
    ("Ollama (local)", "openai", "http://127.0.0.1:11434", "llama3.1"),
];

pub struct AssistantPage {
    backend: BackendHandle,
    cfg: AiConfig,
    show_config: bool,
    provider: Entity<InputState>,
    base_url: Entity<InputState>,
    model: Entity<InputState>,
    api_key: Entity<InputState>,
    max_tokens: Entity<InputState>,
    temperature: Entity<InputState>,
    system_prompt: Entity<EditorState>,
    /// Config queued for the inputs, applied in `render` (needs a window).
    pending_fill: Option<AiConfig>,
    transcript: Vec<Entry>,
    input: Entity<EditorState>,
    /// Let the model call tools.
    agent_mode: bool,
    /// Run read-only tool calls without asking.
    auto_read_only: bool,
    /// The agent conversation in the provider-neutral form.
    items: Vec<AgentItem>,
    catalogue: Option<Arc<Catalogue>>,
    batch: usize,
    steps: usize,
    stopped: bool,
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
    busy: bool,
    error: Option<SharedString>,
    /// A preset to push into the config inputs at the next render.
    preset: Option<(&'static str, &'static str, &'static str)>,
    copied: Option<usize>,
    /// Dev aid (like CORVID_PAGE): a prompt sent once the endpoint is ready (`CORVID_ASSISTANT_PROMPT`).
    autoprompt: Option<String>,
    /// Dev aid: press "Approve all" once the first approval is pending (`CORVID_ASSISTANT_AUTOAPPROVE=1`).
    autoapprove: bool,
    _subs: Vec<Subscription>,
}

impl AssistantPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let provider = cx.new(|cx| InputState::new(window, cx).placeholder("openai or anthropic"));
        let base_url = cx.new(|cx| InputState::new(window, cx).placeholder("https://api.openai.com"));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("gpt-4o-mini"));
        let api_key = cx.new(|cx| InputState::new(window, cx).placeholder("API key (leave blank to keep stored)").masked(true));
        let max_tokens = cx.new(|cx| InputState::new(window, cx).placeholder("1024"));
        let temperature = cx.new(|cx| InputState::new(window, cx).placeholder("0.2"));
        let system_prompt = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
        let input = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
        let req_id = cx.new(|cx| InputState::new(window, cx).placeholder("request #id"));
        let mcp_name = cx.new(|cx| InputState::new(window, cx).placeholder("name"));
        let mcp_target = cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:3000/mcp"));
        let mcp_extra = cx.new(|cx| InputState::new(window, cx).placeholder("Headers, ; separated (Authorization: Bearer …)"));
        let subs = vec![
            // Ctrl/Cmd+Enter in the composer sends.
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { secondary: true, .. } = ev {
                    this.send(window, cx);
                }
            }),
            cx.subscribe(&req_id, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.analyze(false, cx);
                }
            }),
        ];
        let mut this = AssistantPage {
            backend,
            cfg: AiConfig::default(),
            show_config: false,
            provider,
            base_url,
            model,
            api_key,
            max_tokens,
            temperature,
            system_prompt,
            pending_fill: None,
            transcript: Vec::new(),
            input,
            agent_mode: true,
            auto_read_only: true,
            items: Vec::new(),
            catalogue: None,
            batch: 0,
            steps: 0,
            stopped: false,
            show_tools: std::env::var("CORVID_ASSISTANT_PANEL").is_ok_and(|v| v == "tools"),
            mcp: Vec::new(),
            mcp_status: HashMap::new(),
            mcp_testing: None,
            mcp_transport: "http",
            mcp_name,
            mcp_target,
            mcp_extra,
            req_id,
            busy: false,
            error: None,
            preset: None,
            copied: None,
            autoprompt: std::env::var("CORVID_ASSISTANT_PROMPT").ok().filter(|p| !p.trim().is_empty()),
            autoapprove: std::env::var("CORVID_ASSISTANT_AUTOAPPROVE").is_ok_and(|v| v == "1"),
            _subs: subs,
        };
        this.reload_config(cx);
        this.reload_mcp(cx);
        this
    }

    fn reload_config(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.ai_config().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(cfg) = r {
                    // Show the config panel until an endpoint is usable.
                    if !cfg.enabled || cfg.api_key.is_empty() {
                        this.show_config = true;
                    }
                    this.pending_fill = Some(cfg.clone());
                    this.cfg = cfg;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let key_input = self.api_key.read(cx).value().to_string();
        let mut cfg = AiConfig {
            enabled,
            provider: self.provider.read(cx).value().trim().to_lowercase(),
            base_url: self.base_url.read(cx).value().trim().trim_end_matches('/').to_string(),
            // Preserve the stored key when the field is left blank.
            // (dropped when the base URL moves to another host).
            api_key: corvid_service::ai::carry_api_key(&self.cfg, self.base_url.read(cx).value().trim(), Some(key_input.trim().to_string()).filter(|k| !k.is_empty())),
            model: self.model.read(cx).value().trim().to_string(),
            max_tokens: self.max_tokens.read(cx).value().trim().parse().unwrap_or(self.cfg.max_tokens).clamp(1, 200_000),
            temperature: self.temperature.read(cx).value().trim().parse().unwrap_or(self.cfg.temperature).clamp(0.0, 2.0),
            system_prompt: self.system_prompt.read(cx).value().to_string(),
            ..self.cfg.clone()
        };
        if cfg.provider.is_empty() {
            cfg.provider = "openai".into();
        }
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.set_ai_config(cfg).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(cfg) => {
                        this.cfg = cfg;
                        this.error = None;
                        if this.cfg.enabled {
                            this.show_config = false;
                        }
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() || self.agent_active() {
            return;
        }
        self.input.update(cx, |e, cx| e.set_value("", window, cx));
        self.transcript.push(Entry::Msg(ChatMsg::new("user", text.clone())));
        self.error = None;
        if self.agent_mode {
            self.items.push(AgentItem::User(text));
            self.steps = 0;
            self.stopped = false;
            self.step(cx);
            return;
        }
        self.busy = true;
        cx.notify();
        let msgs: Vec<AiMessage> = self
            .transcript
            .iter()
            .filter_map(|e| match e {
                Entry::Msg(m) => Some(AiMessage { role: m.role.to_string(), content: m.content.clone() }),
                _ => None,
            })
            .collect();
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.ai_chat(msgs).await.map_err(|e| e.to_string()) });
        self.finish(fut, cx);
    }

    fn analyze(&mut self, suggest: bool, cx: &mut Context<Self>) {
        let Ok(id) = self.req_id.read(cx).value().trim().trim_start_matches('#').parse::<i64>() else {
            self.error = Some("Enter a numeric request id".into());
            cx.notify();
            return;
        };
        if self.busy {
            return;
        }
        let label = if suggest { "Suggest payloads" } else { "Analyze request" };
        self.transcript.push(Entry::Msg(ChatMsg::new("user", format!("{label} #{id}"))));
        self.error = None;
        self.busy = true;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            if suggest {
                svc.ai_suggest_payloads(id).await.map_err(|e| e.to_string())
            } else {
                svc.ai_analyze_request(id).await.map_err(|e| e.to_string())
            }
        });
        self.finish(fut, cx);
    }

    /// Await a reply future, append it to the transcript (or surface an error).
    fn finish(&mut self, fut: impl std::future::Future<Output = Result<Result<String, String>, String>> + 'static, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok(reply) => this.transcript.push(Entry::Msg(ChatMsg::new("assistant", reply))),
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_chat(&mut self, cx: &mut Context<Self>) {
        if self.agent_active() {
            return;
        }
        self.transcript.clear();
        self.items.clear();
        self.steps = 0;
        self.error = None;
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Agent loop
    // -----------------------------------------------------------------------

    fn cards(&self) -> impl Iterator<Item = (usize, &ToolCard)> {
        self.transcript.iter().enumerate().filter_map(|(i, e)| match e {
            Entry::Tool(t) => Some((i, t)),
            _ => None,
        })
    }

    fn card_mut(&mut self, ix: usize) -> Option<&mut ToolCard> {
        match self.transcript.get_mut(ix) {
            Some(Entry::Tool(t)) => Some(t),
            _ => None,
        }
    }

    /// The model is thinking, a tool is running, or a call waits for approval.
    fn agent_active(&self) -> bool {
        self.busy || self.cards().any(|(_, t)| t.batch == self.batch && matches!(t.state, CardState::Pending | CardState::Running))
    }

    fn waiting_for_approval(&self) -> usize {
        if self.cards().any(|(_, t)| t.batch == self.batch && t.state == CardState::Running) {
            return 0;
        }
        self.cards().filter(|(_, t)| t.batch == self.batch && t.state == CardState::Pending && !self.auto_ok(t)).count()
    }

    fn auto_ok(&self, t: &ToolCard) -> bool {
        t.approved || (t.read_only && self.auto_read_only)
    }

    /// Ask the model for its next turn.
    fn step(&mut self, cx: &mut Context<Self>) {
        if self.stopped {
            return;
        }
        if self.steps >= MAX_STEPS {
            self.transcript.push(Entry::Note(format!("Paused after {MAX_STEPS} model turns. Send a message to continue.")));
            cx.notify();
            return;
        }
        self.steps += 1;
        self.busy = true;
        cx.notify();
        let svc = self.backend.service();
        let items = self.items.clone();
        let cat = self.catalogue.clone();
        let fut = self.backend.call(async move {
            let cat = match cat {
                Some(c) => c,
                None => Arc::new(svc.agent_tools().await.map_err(|e| e.to_string())?),
            };
            let reply = svc.agent_step(&items, &cat).await.map_err(|e| e.to_string())?;
            Ok::<_, String>((cat, reply))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match r {
                    Ok((cat, reply)) => {
                        if this.catalogue.is_none() {
                            for (server, err) in &cat.errors {
                                this.mcp_status.insert(server.clone(), (false, err.clone()));
                                this.transcript.push(Entry::Note(format!("MCP server `{server}` is unavailable: {err}")));
                            }
                        }
                        this.catalogue = Some(cat.clone());
                        if this.stopped {
                            cx.notify();
                            return;
                        }
                        if !reply.text.trim().is_empty() {
                            this.transcript.push(Entry::Msg(ChatMsg::new("assistant", reply.text.clone())));
                        }
                        this.items.push(AgentItem::Assistant { text: reply.text.clone(), calls: reply.calls.clone() });
                        if !reply.calls.is_empty() {
                            this.batch += 1;
                            for call in reply.calls {
                                let spec = cat.find(&call.name);
                                this.transcript.push(Entry::Tool(ToolCard {
                                    server: spec.map(|s| s.server.clone().unwrap_or_else(|| "corvid".into())).unwrap_or_else(|| "?".into()),
                                    tool: spec.map(|s| s.tool.clone()).unwrap_or_else(|| call.name.clone()),
                                    read_only: spec.is_some_and(|s| s.read_only),
                                    batch: this.batch,
                                    state: CardState::Pending,
                                    approved: false,
                                    result: None,
                                    expanded: false,
                                    call,
                                }));
                            }
                            this.advance(cx);
                        }
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run the next call that may run, or step the model once the batch is resolved.
    fn advance(&mut self, cx: &mut Context<Self>) {
        let batch = self.batch;
        if self.cards().any(|(_, t)| t.batch == batch && t.state == CardState::Running) {
            return;
        }
        let next = self.cards().find(|(_, t)| t.batch == batch && t.state == CardState::Pending && self.auto_ok(t)).map(|(i, _)| i);
        if let Some(ix) = next {
            self.run_card(ix, cx);
            return;
        }
        let waiting = self.cards().any(|(_, t)| t.batch == batch && t.state == CardState::Pending);
        if !waiting && !self.stopped {
            self.step(cx);
        }
        cx.notify();
    }

    fn run_card(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(card) = self.card_mut(ix) else { return };
        card.state = CardState::Running;
        let call = card.call.clone();
        let Some(cat) = self.catalogue.clone() else { return };
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.agent_execute(&call, &cat).await });
        cx.spawn(async move |this, cx| {
            let r = fut.await.unwrap_or_else(|e| (e, true));
            let _ = this.update(cx, |this, cx| {
                let Some(card) = this.card_mut(ix) else { return };
                card.state = CardState::Done;
                card.result = Some(r.clone());
                let item = AgentItem::ToolResult { call_id: card.call.id.clone(), name: card.call.name.clone(), content: r.0, is_error: r.1 };
                this.items.push(item);
                this.advance(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn approve(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(card) = self.card_mut(ix) {
            card.approved = true;
        }
        self.advance(cx);
    }

    fn approve_all(&mut self, cx: &mut Context<Self>) {
        let batch = self.batch;
        for e in &mut self.transcript {
            if let Entry::Tool(t) = e {
                if t.batch == batch && t.state == CardState::Pending {
                    t.approved = true;
                }
            }
        }
        self.advance(cx);
    }

    fn deny(&mut self, ix: usize, reason: &str, cx: &mut Context<Self>) {
        let Some(card) = self.card_mut(ix) else { return };
        if card.state != CardState::Pending {
            return;
        }
        card.state = CardState::Denied;
        let item = AgentItem::ToolResult { call_id: card.call.id.clone(), name: card.call.name.clone(), content: reason.to_string(), is_error: true };
        self.items.push(item);
        self.advance(cx);
    }

    /// Stop the agent: deny what is still pending; running calls finish on their own.
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.stopped = true;
        let pending: Vec<usize> = self.cards().filter(|(_, t)| t.batch == self.batch && t.state == CardState::Pending).map(|(i, _)| i).collect();
        for ix in pending {
            self.deny(ix, "Stopped by the operator.", cx);
        }
        self.transcript.push(Entry::Note("Stopped. Send a message to continue.".into()));
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // MCP servers
    // -----------------------------------------------------------------------

    fn reload_mcp(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.mcp_servers().await.map_err(|e| e.to_string()) });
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
        let fut = self.backend.call(async move { svc.set_mcp_servers(list).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(list) => {
                        this.mcp = list;
                        this.catalogue = None;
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
        let extra: Vec<String> = self.mcp_extra.read(cx).value().split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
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
        let mut list: Vec<McpServerConfig> = self.mcp.iter().filter(|s| s.name != name).cloned().collect();
        list.push(cfg);
        for s in [&self.mcp_name, &self.mcp_target, &self.mcp_extra] {
            s.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.mcp_status.remove(&name);
        self.save_mcp(list, cx);
    }

    fn test_mcp(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(cfg) = self.mcp.iter().find(|s| s.name == name).cloned() else { return };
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
                this.catalogue = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Pre-fill a request id and run analysis (used by History's "Analyze with AI").
    pub fn analyze_request_id(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.req_id.update(cx, |s, cx| s.set_value(id.to_string(), window, cx));
        self.analyze(false, cx);
    }

    fn ready(&self) -> bool {
        let local = self.cfg.base_url.contains("127.0.0.1") || self.cfg.base_url.contains("localhost");
        self.cfg.enabled && (!self.cfg.api_key.is_empty() || local)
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
                    .children(PRESETS.iter().enumerate().map(|(i, (label, prov, url, model))| {
                        let (prov, url, model) = (*prov, *url, *model);
                        ui::chip(("preset", i), *label, self.cfg.base_url == url).on_click(cx.listener(move |this, _, _, cx| {
                            this.preset = Some((prov, url, model));
                            cx.notify();
                        }))
                    })),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(field("Provider", &self.provider, Some(140.)))
                    .child(field("Base URL", &self.base_url, None))
                    .child(field("Model", &self.model, Some(200.))),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(field("API key", &self.api_key, None))
                    .child(field("Max tokens", &self.max_tokens, Some(110.)))
                    .child(field("Temperature", &self.temperature, Some(110.))),
            )
            .child(ui::caption("System prompt"))
            .child(v_flex().h(px(96.)).border_1().border_color(c(theme::LINE)).child(Editor::new(&self.system_prompt).h_full().bordered(false)))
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

    fn bubble(&self, ix: usize, m: &ChatMsg, cx: &mut Context<Self>) -> impl IntoElement {
        let user = m.role == "user";
        let (label, color, name) = if user { ("You", theme::ACCENT, IconName::User) } else { ("Assistant", theme::VIOLET, IconName::Sparkles) };
        let text = m.content.clone();
        let copied = self.copied == Some(ix);
        h_flex()
            .w_full()
            .px_5()
            .py_3()
            .gap_3()
            .items_start()
            .when(!user, |el| el.bg(c(theme::BG_1)))
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .child(ui::icon_box(name, color, 28.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(900.))
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(color)).child(label))
                            .child(ui::caption(m.at.clone()))
                            .child(div().flex_1())
                            .when(!user, |el| {
                                el.child(
                                    Button::new(("copy-msg", ix))
                                        .icon(if copied { IconName::Check } else { IconName::Copy })
                                        .label(if copied { "Copied" } else { "Copy" })
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                            this.copied = Some(ix);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(div().text_sm().text_color(c(theme::FG)).child(m.content.clone())),
            )
    }

    fn tool_card(&self, ix: usize, t: &ToolCard, cx: &mut Context<Self>) -> impl IntoElement {
        let builtin = t.server == "corvid";
        let (state_label, state_color) = match t.state {
            CardState::Pending if self.auto_ok(t) => ("Queued", theme::FG_DIM),
            CardState::Pending => ("Needs approval", theme::WARN),
            CardState::Running => ("Running", theme::CYAN),
            CardState::Done if t.result.as_ref().is_some_and(|r| r.1) => ("Error", theme::ERR),
            CardState::Done => ("Done", theme::OK),
            CardState::Denied => ("Denied", theme::FG_FAINT),
        };
        let mut args = t.call.arguments.to_string();
        if args == "{}" || args == "null" {
            args = "no arguments".into();
        } else if args.len() > 400 {
            let mut cut = 400;
            while !args.is_char_boundary(cut) {
                cut -= 1;
            }
            args = format!("{}…", &args[..cut]);
        }
        let result = t.result.clone();
        let expanded = t.expanded;
        h_flex()
            .w_full()
            .px_5()
            .py_2()
            .gap_3()
            .items_start()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .when(t.state == CardState::Pending && !self.auto_ok(t), |el| el.bg(ca(theme::WARN, 0.05)).border_l_2().border_color(c(theme::WARN)))
            .child(ui::icon_box(if builtin { IconName::Wrench } else { IconName::Server }, if builtin { theme::ACCENT } else { theme::CYAN }, 28.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(900.))
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().text_color(c(theme::FG_FAINT)).child(t.server.clone()))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t.tool.clone()))
                            .child(if t.read_only { ui::tag("read-only", c(theme::OK)) } else { ui::tag("acts", c(theme::WARN)) })
                            .child(ui::tag(state_label, c(state_color)))
                            .when(t.state == CardState::Running, |el| el.child(ui::icon(IconName::LoaderCircle, 13., theme::CYAN)))
                            .child(div().flex_1())
                            .when(t.state == CardState::Pending && !self.auto_ok(t), |el| {
                                el.child(
                                    Button::new(("tool-approve", ix))
                                        .primary()
                                        .xsmall()
                                        .icon(IconName::Check)
                                        .label("Approve")
                                        .on_click(cx.listener(move |this, _, _, cx| this.approve(ix, cx))),
                                )
                                .child(
                                    Button::new(("tool-deny", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .label("Deny")
                                        .on_click(cx.listener(move |this, _, _, cx| this.deny(ix, "The operator denied this tool call.", cx))),
                                )
                            })
                            .when(result.is_some(), |el| {
                                el.child(
                                    Button::new(("tool-expand", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(if expanded { IconName::ChevronUp } else { IconName::ChevronDown })
                                        .label(if expanded { "Hide result" } else { "Result" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(card) = this.card_mut(ix) {
                                                card.expanded = !card.expanded;
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(div().text_xs().text_color(c(theme::FG_DIM)).child(args))
                    .when_some(result.filter(|_| expanded), |el, (text, err)| {
                        let mut shown = text;
                        if shown.len() > 12_000 {
                            let mut cut = 12_000;
                            while !shown.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            shown.truncate(cut);
                            shown.push_str("\n…");
                        }
                        el.child(
                            div()
                                .id(("tool-result", ix))
                                .max_h(px(320.))
                                .overflow_y_scroll()
                                .p_2()
                                .bg(c(theme::BG))
                                .border_1()
                                .border_color(c(if err { theme::ERR } else { theme::LINE }))
                                .text_xs()
                                .text_color(c(if err { theme::ERR } else { theme::FG }))
                                .child(shown),
                        )
                    }),
            )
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

    fn starters(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .p_6()
            .child(ui::icon_box(IconName::Sparkles, theme::VIOLET, 56.))
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Ask the AI about your traffic"))
            .child(
                div()
                    .max_w(px(520.))
                    .text_sm()
                    .text_center()
                    .text_color(c(theme::FG_DIM))
                    .child("In agent mode the assistant queries your traffic, the traffic model and any MCP servers you add, and asks before it sends anything. Right-click a row in HTTP History to analyze it here."),
            )
            .child(
                h_flex().flex_wrap().gap_2().max_w(px(720.)).justify_center().children(STARTERS.iter().enumerate().map(|(i, (title, shown))| {
                    let prompt = shown.to_string();
                    v_flex()
                        .id(("starter", i))
                        .w(px(340.))
                        .p_3()
                        .gap_1()
                        .bg(c(theme::BG_1))
                        .border_1()
                        .border_color(c(theme::LINE))
                        .when(ready, |el| el.cursor_pointer().hover(|s| s.border_color(ca(theme::VIOLET, 0.7)).bg(ca(theme::VIOLET, 0.06))))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.ready() {
                                this.input.update(cx, |e, cx| e.set_value(prompt.clone(), window, cx));
                                this.send(window, cx);
                            }
                        }))
                        .child(h_flex().gap_2().items_center().child(ui::icon(IconName::MessageSquare, 13., theme::VIOLET)).child(div().text_sm().font_weight(FontWeight::MEDIUM).child(*title)))
                        .child(div().text_xs().text_color(c(theme::FG_FAINT)).child(*shown))
                })),
            )
            .when(!ready, |el| el.child(ui::tag("Configure and enable a model endpoint to start", c(theme::WARN))))
    }
}

impl Render for AssistantPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(cfg) = self.pending_fill.take() {
            self.provider.update(cx, |s, cx| s.set_value(cfg.provider.clone(), window, cx));
            self.base_url.update(cx, |s, cx| s.set_value(cfg.base_url.clone(), window, cx));
            self.model.update(cx, |s, cx| s.set_value(cfg.model.clone(), window, cx));
            self.max_tokens.update(cx, |s, cx| s.set_value(cfg.max_tokens.to_string(), window, cx));
            self.temperature.update(cx, |s, cx| s.set_value(format!("{}", cfg.temperature), window, cx));
            self.system_prompt.update(cx, |e, cx| e.set_value(cfg.system_prompt.clone(), window, cx));
        }
        if let Some((prov, url, model)) = self.preset.take() {
            self.provider.update(cx, |s, cx| s.set_value(prov, window, cx));
            self.base_url.update(cx, |s, cx| s.set_value(url, window, cx));
            self.model.update(cx, |s, cx| s.set_value(model, window, cx));
        }
        let ready = self.ready();
        if ready {
            if let Some(prompt) = self.autoprompt.take() {
                self.input.update(cx, |e, cx| e.set_value(prompt, window, cx));
                self.send(window, cx);
            }
        }
        if self.autoapprove && self.waiting_for_approval() > 0 {
            self.autoapprove = false;
            self.approve_all(cx);
        }
        let status = if ready {
            (format!("{} · {}", self.cfg.provider, self.cfg.model), theme::OK)
        } else if self.cfg.enabled {
            ("Enabled, but no API key set".to_string(), theme::WARN)
        } else {
            ("Disabled".to_string(), theme::FG_FAINT)
        };
        let count = self.transcript.len();
        let msgs = self.transcript.clone();
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                ui::toolbar()
                    .child(h_flex().gap_1().items_center().child(div().size(px(7.)).bg(c(status.1))).child(ui::tag(status.0, c(status.1))))
                    .child(ui::switch_chip("ai-agent", IconName::Bot, "Agent", self.agent_mode, theme::VIOLET).on_click(cx.listener(|this, _, _, cx| {
                        if !this.agent_active() {
                            this.agent_mode = !this.agent_mode;
                            cx.notify();
                        }
                    })))
                    .when(self.agent_mode, |el| {
                        el.child(ui::switch_chip("ai-auto", IconName::ShieldCheck, "Auto-run read-only", self.auto_read_only, theme::OK).on_click(cx.listener(|this, _, _, cx| {
                            this.auto_read_only = !this.auto_read_only;
                            this.advance(cx);
                            cx.notify();
                        })))
                        .when_some(self.catalogue.as_ref(), |el, cat| el.child(ui::caption(format!("{} tools", cat.tools.len()))))
                    })
                    .child(div().flex_1())
                    .child(div().w(px(130.)).child(Input::new(&self.req_id).small().prefix(ui::caption("#"))))
                    .child(Button::new("ai-analyze").small().icon(IconName::ScanSearch).label("Analyze").disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.analyze(false, cx))))
                    .child(Button::new("ai-suggest").small().icon(IconName::Syringe).label("Payloads").disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.analyze(true, cx))))
                    .child(div().w(px(1.)).h(px(20.)).bg(c(theme::LINE)))
                    .child(
                        Button::new("ai-tools-toggle")
                            .ghost()
                            .small()
                            .icon(IconName::Server)
                            .label(format!("MCP servers ({})", self.mcp.iter().filter(|s| s.enabled).count()))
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
                            .label(if self.show_config { "Hide setup" } else { "Setup" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_config = !this.show_config;
                                cx.notify();
                            })),
                    )
                    .when(count > 0 && !self.agent_active(), |d| {
                        d.child(Button::new("ai-clear").ghost().small().icon(IconName::Eraser).label("Clear").on_click(cx.listener(|_, _, window, cx| {
                            ui::confirm(window, cx, "Clear the conversation?", "The chat transcript and its tool results will be removed.", "Clear chat", |this, _, cx| this.clear_chat(cx));
                        })))
                    }),
            )
            .child(ui::error_banner(&self.error))
            .when(self.show_config, |d| d.child(self.config_panel(cx)))
            .when(self.show_tools, |d| d.child(self.tools_panel(cx)))
            .child(
                v_flex()
                    .id("ai-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(count == 0 && !self.busy, |d| d.child(self.starters(ready, cx)))
                    .children(msgs.iter().enumerate().map(|(i, e)| match e {
                        Entry::Msg(m) => self.bubble(i, m, cx).into_any_element(),
                        Entry::Tool(t) => self.tool_card(i, t, cx).into_any_element(),
                        Entry::Note(n) => h_flex()
                            .px_5()
                            .py_2()
                            .gap_2()
                            .items_center()
                            .border_b_1()
                            .border_color(c(theme::LINE_SOFT))
                            .child(ui::icon(IconName::Info, 12., theme::FG_FAINT))
                            .child(ui::caption(n.clone()))
                            .into_any_element(),
                    }))
                    .when(self.busy, |d| {
                        d.child(
                            h_flex()
                                .px_5()
                                .py_3()
                                .gap_3()
                                .items_center()
                                .bg(c(theme::BG_1))
                                .child(ui::icon_box(IconName::Sparkles, theme::VIOLET, 28.))
                                .child(ui::icon(IconName::LoaderCircle, 14., theme::FG_DIM))
                                .child(div().text_sm().text_color(c(theme::FG_DIM)).child(if self.catalogue.is_none() && self.agent_mode { "Connecting tools and thinking…" } else { "Thinking…" })),
                        )
                    }),
            )
            .when(self.agent_mode && self.agent_active(), |d| {
                let waiting = self.waiting_for_approval();
                d.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_center()
                        .bg(if waiting > 0 { ca(theme::WARN, 0.08) } else { c(theme::BG_1) })
                        .border_t_1()
                        .border_color(c(if waiting > 0 { theme::WARN } else { theme::LINE }))
                        .child(ui::icon(if waiting > 0 { IconName::Hand } else { IconName::Bot }, 13., if waiting > 0 { theme::WARN } else { theme::VIOLET }))
                        .child(div().text_sm().child(if waiting > 0 {
                            format!("{waiting} tool call{} waiting for your approval", if waiting == 1 { "" } else { "s" })
                        } else {
                            format!("Agent working · turn {} of {MAX_STEPS}", self.steps)
                        }))
                        .child(div().flex_1())
                        .when(waiting > 1, |el| {
                            el.child(Button::new("ai-approve-all").primary().small().icon(IconName::ListChecks).label("Approve all").on_click(cx.listener(|this, _, _, cx| this.approve_all(cx))))
                        })
                        .child(Button::new("ai-stop").ghost().small().icon(IconName::CircleStop).label("Stop").on_click(cx.listener(|this, _, _, cx| this.stop(cx)))),
                )
            })
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .bg(c(theme::BG_1))
                    .border_t_1()
                    .border_color(c(theme::LINE))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_stretch()
                            .child(v_flex().flex_1().h(px(76.)).bg(c(theme::BG)).border_1().border_color(c(theme::LINE)).child(Editor::new(&self.input).h_full().bordered(false)))
                            .child(
                                Button::new("ai-send")
                                    .primary()
                                    .icon(IconName::Send)
                                    .label("Send")
                                    .loading(self.busy)
                                    .disabled(self.agent_active() || !ready)
                                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::kbd("Ctrl ↵"))
                            .child(ui::caption("send"))
                            .child(div().flex_1())
                            .child(ui::caption(if self.agent_mode {
                                format!("{count} entries · agent mode: tools run on this machine, sending calls need approval")
                            } else {
                                format!("{count} messages · history stays on this machine")
                            })),
                    ),
            )
    }
}
