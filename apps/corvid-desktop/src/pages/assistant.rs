//! AI Assistant: chat with a user-configured LLM over captured traffic, analyze
//! requests, and get payload suggestions. The endpoint is configured here; the
//! call goes out over Corvid's own HTTP stack, so AI traffic is never recorded.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use corvid_service::ai::{AiConfig, AiMessage};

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

/// One-click conversation starters shown on an empty transcript.
const STARTERS: [(&str, &str); 4] = [
    ("Login form checklist", "What should I test first on a login form, and what does a positive result look like for each check?"),
    ("XSS payloads", "Give me 10 reflected XSS payloads that get past naive filters, with what each one probes."),
    ("IDOR on REST APIs", "How do I test a REST API for IDOR / BOLA systematically with an intercepting proxy?"),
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
    transcript: Vec<ChatMsg>,
    input: Entity<EditorState>,
    req_id: Entity<InputState>,
    busy: bool,
    error: Option<SharedString>,
    /// A preset to push into the config inputs at the next render.
    preset: Option<(&'static str, &'static str, &'static str)>,
    copied: Option<usize>,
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
            req_id,
            busy: false,
            error: None,
            preset: None,
            copied: None,
            _subs: subs,
        };
        this.reload_config(cx);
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
            api_key: if key_input.trim().is_empty() { self.cfg.api_key.clone() } else { key_input.trim().to_string() },
            model: self.model.read(cx).value().trim().to_string(),
            max_tokens: self.max_tokens.read(cx).value().trim().parse().unwrap_or(self.cfg.max_tokens).clamp(1, 200_000),
            temperature: self.temperature.read(cx).value().trim().parse().unwrap_or(self.cfg.temperature).clamp(0.0, 2.0),
            system_prompt: self.system_prompt.read(cx).value().to_string(),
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
        if text.is_empty() || self.busy {
            return;
        }
        self.input.update(cx, |e, cx| e.set_value("", window, cx));
        self.transcript.push(ChatMsg::new("user", text));
        self.error = None;
        self.busy = true;
        cx.notify();
        let msgs: Vec<AiMessage> = self.transcript.iter().map(|m| AiMessage { role: m.role.to_string(), content: m.content.clone() }).collect();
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
        self.transcript.push(ChatMsg::new("user", format!("{label} #{id}")));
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
                    Ok(reply) => this.transcript.push(ChatMsg::new("assistant", reply)),
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_chat(&mut self, cx: &mut Context<Self>) {
        self.transcript.clear();
        self.error = None;
        cx.notify();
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
                    .child("Analyze a captured request by id, get payload ideas, or ask anything. Right-click a row in HTTP History to send it here."),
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
                    .child(div().flex_1())
                    .child(div().w(px(130.)).child(Input::new(&self.req_id).small().prefix(ui::caption("#"))))
                    .child(Button::new("ai-analyze").small().icon(IconName::ScanSearch).label("Analyze").disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.analyze(false, cx))))
                    .child(Button::new("ai-suggest").small().icon(IconName::Syringe).label("Payloads").disabled(!ready).on_click(cx.listener(|this, _, _, cx| this.analyze(true, cx))))
                    .child(div().w(px(1.)).h(px(20.)).bg(c(theme::LINE)))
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
                    .when(count > 0, |d| {
                        d.child(Button::new("ai-clear").ghost().small().icon(IconName::Eraser).label("Clear").on_click(cx.listener(|this, _, _, cx| this.clear_chat(cx))))
                    }),
            )
            .child(ui::error_banner(&self.error))
            .when(self.show_config, |d| d.child(self.config_panel(cx)))
            .child(
                v_flex()
                    .id("ai-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(count == 0 && !self.busy, |d| d.child(self.starters(ready, cx)))
                    .children(msgs.iter().enumerate().map(|(i, m)| self.bubble(i, m, cx)))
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
                                .child(div().text_sm().text_color(c(theme::FG_DIM)).child("Thinking…")),
                        )
                    }),
            )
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
                                    .disabled(self.busy || !ready)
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
                            .child(ui::caption(format!("{count} messages · history stays on this machine"))),
                    ),
            )
    }
}
