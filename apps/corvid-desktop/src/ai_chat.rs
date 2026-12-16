//! The AI chat: transcript, composer, streaming replies, the agent tool loop with
//! approval cards, saved conversations and an attachable request context.
//!
//! One entity type drives both the Assistant page (full layout, conversation list
//! on the left) and the global AI drawer (compact layout, list behind a toggle).
//! Every turn is persisted to the current project as it happens.

use std::sync::Arc;

use corvid_service::agent::{AgentItem, Catalogue, ToolCall};
use corvid_service::ai::{AiConfig, AiMessage, AiUsageTotals};
use corvid_service::ai_context::{clip_http, redact_secrets};
use corvid_service::ai_store::{agent_persist_in, agent_transcript_in};
use corvid_service::ai_stream::AiStreamEvent;
use corvid_service::Service;
use corvid_store::{AiConversationRow, Project};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::ai_ui;
use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

/// Separates what the operator typed from the attached request context in a
/// stored user message; the transcript shows only the part before it.
const ATTACH_MARK: &str = "\n\n[Attached ";

/// Longest attachment label put in front of the fenced context, in chars.
const MAX_LABEL: usize = 120;

/// Model turns per user message before the agent pauses.
const MAX_STEPS: usize = 16;

/// One-click conversation starters shown on an empty transcript.
const STARTERS: [(&str, &str); 4] = [
    ("Triage my traffic", "Look at the captured traffic, pick the five most promising requests to test and say why. Use the traffic-model tools."),
    ("Hunt for IDOR", "Find endpoints with object ids in captured traffic that look like IDOR candidates, and propose a concrete test for each."),
    ("Missing endpoints", "Which endpoints does the traffic model predict that were never requested? Rank the ones worth probing."),
    ("Spot SSRF candidates", "Which parameters and headers in captured traffic are good SSRF candidates, and how do I confirm one safely?"),
];

#[derive(Clone)]
struct ChatMsg {
    role: &'static str,
    /// What is shown (without the attached context).
    content: String,
    /// Label of the attached request, if any.
    attachment: Option<String>,
    /// Local time the message was added, `HH:MM`.
    at: String,
}

impl ChatMsg {
    fn new(role: &'static str, content: String, attachment: Option<String>) -> Self {
        ChatMsg {
            role,
            content,
            attachment,
            at: chrono::Local::now().format("%H:%M").to_string(),
        }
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

/// Context sent along with the next message: a stored request or raw text.
#[derive(Clone, Debug, PartialEq)]
pub struct Attachment {
    pub request_id: Option<i64>,
    /// "#1234 GET /api/x".
    pub label: String,
    /// Raw HTTP text, when there is no stored request.
    pub raw: Option<String>,
    /// Offered from the active page's selection (replaced when the selection changes).
    pub auto: bool,
}

impl Attachment {
    pub fn request(id: i64, label: impl Into<String>) -> Self {
        let label = clean_label(&label.into());
        let label = if label.is_empty() {
            format!("#{id}")
        } else {
            label
        };
        Attachment {
            request_id: Some(id),
            label,
            raw: None,
            auto: false,
        }
    }

    pub fn raw(label: impl Into<String>, raw: String) -> Self {
        let label = clean_label(&label.into());
        let label = if label.is_empty() {
            "HTTP message".to_string()
        } else {
            label
        };
        Attachment {
            request_id: None,
            label,
            raw: Some(raw),
            auto: false,
        }
    }
}

/// Work for the save queue: messages are written in order, and `Flushed` answers
/// once everything queued before it is written.
enum Persist {
    Item(Arc<Project>, i64, AgentItem),
    Flushed(tokio::sync::oneshot::Sender<()>),
}

pub struct AiChat {
    backend: BackendHandle,
    /// Drawer layout: narrow, conversation list behind a toggle.
    compact: bool,
    cfg: AiConfig,
    transcript: Vec<Entry>,
    /// The conversation in the provider-neutral form (plain chat uses it too).
    items: Vec<AgentItem>,
    input: Entity<EditorState>,
    /// Let the model call tools.
    agent_mode: bool,
    /// Run read-only tool calls without asking.
    auto_read_only: bool,
    catalogue: Option<Arc<Catalogue>>,
    /// `ai_ui::tools_generation()` the catalogue was built at.
    tools_gen: u64,
    batch: usize,
    steps: usize,
    stopped: bool,
    /// Bumped whenever the running turn is abandoned (stop, new message, other
    /// conversation, clear, project change); late results of older runs are dropped.
    run_gen: u64,
    /// Waiting on the model (or on preparing a message).
    busy: bool,
    /// The streaming reply; dropping it cancels the request.
    stream: Option<Task<()>>,
    /// Transcript index of the message being streamed.
    stream_ix: Option<usize>,
    error: Option<SharedString>,
    copied: Option<usize>,
    scroll: ScrollHandle,
    conversations: Vec<AiConversationRow>,
    conv_id: Option<i64>,
    /// The project `conv_id` lives in; its items are saved there even after a switch.
    conv_project: Option<Arc<Project>>,
    /// Items of `conv_id` saved (or queued) by this chat, to notice writes by another one.
    persisted: usize,
    show_convs: bool,
    renaming: Option<i64>,
    rename_input: Entity<InputState>,
    /// Title queued for the rename input, applied in `render` (needs a window).
    pending_rename: Option<String>,
    attached: Option<Attachment>,
    /// The request id the active page offered last.
    page_ctx: Option<i64>,
    /// A page selection the operator removed (or already sent); not re-attached.
    dismissed_ctx: Option<i64>,
    /// Text queued for the composer, applied in `render`.
    pending_input: Option<String>,
    usage: Option<AiUsageTotals>,
    /// Ordered persistence of transcript items: `(conversation, item)`.
    persist_tx: UnboundedSender<Persist>,
    /// Dev aid (like CORVID_PAGE): a prompt sent once the endpoint is ready (`CORVID_ASSISTANT_PROMPT`).
    autoprompt: Option<String>,
    /// Dev aid: press "Approve all" once the first approval is pending (`CORVID_ASSISTANT_AUTOAPPROVE=1`).
    autoapprove: bool,
    _subs: Vec<Subscription>,
}

impl AiChat {
    pub fn new(
        backend: BackendHandle,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| EditorState::new(window, cx).soft_wrap(true));
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Conversation title"));
        let subs = vec![
            // Ctrl/Cmd+Enter in the composer sends.
            cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter {
                    secondary: true, ..
                } = ev
                {
                    this.send(window, cx);
                }
            }),
            cx.subscribe(&rename_input, |this, _, ev: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.commit_rename(cx);
                }
            }),
        ];

        // Items are written one after the other on the backend runtime, so the
        // saved order is the transcript order.
        let (persist_tx, mut persist_rx) = tokio::sync::mpsc::unbounded_channel::<Persist>();
        // `call` spawns right away; the completion future is not needed.
        drop(backend.call(async move {
            while let Some(job) = persist_rx.recv().await {
                match job {
                    Persist::Item(project, conv, item) => {
                        if let Err(e) = agent_persist_in(&project, conv, &item).await {
                            tracing::warn!("could not save AI message: {e}");
                        }
                    }
                    Persist::Flushed(done) => {
                        let _ = done.send(());
                    }
                }
            }
        }));

        let mut this = AiChat {
            backend,
            compact,
            cfg: AiConfig::default(),
            transcript: Vec::new(),
            items: Vec::new(),
            input,
            agent_mode: true,
            auto_read_only: true,
            catalogue: None,
            tools_gen: 0,
            batch: 0,
            steps: 0,
            stopped: false,
            run_gen: 0,
            busy: false,
            stream: None,
            stream_ix: None,
            error: None,
            copied: None,
            scroll: ScrollHandle::new(),
            conversations: Vec::new(),
            conv_id: None,
            conv_project: None,
            persisted: 0,
            show_convs: false,
            renaming: None,
            rename_input,
            pending_rename: None,
            attached: None,
            page_ctx: None,
            dismissed_ctx: None,
            pending_input: None,
            usage: None,
            persist_tx,
            autoprompt: if compact {
                None
            } else {
                std::env::var("CORVID_ASSISTANT_PROMPT")
                    .ok()
                    .filter(|p| !p.trim().is_empty())
            },
            autoapprove: !compact
                && std::env::var("CORVID_ASSISTANT_AUTOAPPROVE").is_ok_and(|v| v == "1"),
            _subs: subs,
        };
        this.reload_config(cx);
        this.reload_conversations(cx);
        this.reload_usage(cx);
        this.listen(cx);
        this
    }

    /// Follow config and project changes.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                use corvid_service::ServiceEvent as E;
                let alive = match ev {
                    E::AiConfigChanged => this.update(cx, |this, cx| this.reload_config(cx)),
                    E::ProjectChanged => this.update(cx, |this, cx| this.project_changed(cx)),
                    _ => Ok(()),
                };
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn reload_config(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.ai_config().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(cfg) = r {
                    ai_ui::set_status(&cfg, cx);
                    this.cfg = cfg;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload_conversations(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        // Read after the messages queued so far are saved, so the counts are current.
        let (done, flushed) = tokio::sync::oneshot::channel();
        let _ = self.persist_tx.send(Persist::Flushed(done));
        let fut = self.backend.call(async move {
            let _ = flushed.await;
            svc.ai_conversations().await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Ok(list) = r {
                    this.conversations = list;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload_usage(&mut self, cx: &mut Context<Self>) {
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

    /// Another project is open: its conversations and usage replace ours.
    fn project_changed(&mut self, cx: &mut Context<Self>) {
        self.stream = None;
        self.stream_ix = None;
        self.busy = false;
        self.stopped = true;
        self.clear(cx);
        self.attached = None;
        self.page_ctx = None;
        self.dismissed_ctx = None;
        self.reload_conversations(cx);
        self.reload_usage(cx);
    }

    pub fn ready(&self) -> bool {
        ai_ui::is_ready(&self.cfg)
    }

    /// The model is thinking or streaming, a tool is running, or a call waits for approval.
    pub fn active(&self) -> bool {
        self.busy
            || self.stream.is_some()
            || self.cards().any(|(_, t)| {
                t.batch == self.batch && matches!(t.state, CardState::Pending | CardState::Running)
            })
    }

    /// Drop the MCP tool catalogue so the next agent turn rebuilds it.
    pub fn reset_tools(&mut self) {
        self.catalogue = None;
    }

    /// Focus the composer.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |e, cx| e.focus(window, cx));
    }

    // -----------------------------------------------------------------------
    // Context attachment
    // -----------------------------------------------------------------------

    /// Offer the active page's selected request as context for the next message.
    /// Cheap to call on every frame: it only acts when the selection changes.
    pub fn offer_context(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        if id == self.page_ctx {
            return;
        }
        self.page_ctx = id;
        let explicit = self.attached.as_ref().is_some_and(|a| !a.auto);
        if explicit {
            return;
        }
        match id {
            Some(id) if self.dismissed_ctx != Some(id) => self.attach_request(id, true, cx),
            _ => {
                if self.attached.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    /// Attach stored request `id`, then fill in its method and path.
    pub fn attach_request(&mut self, id: i64, auto: bool, cx: &mut Context<Self>) {
        self.attached = Some(Attachment {
            auto,
            ..Attachment::request(id, "")
        });
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let p = svc.project().await.ok()?;
            let r = p.request(id).await.ok().flatten()?;
            // No query string: it can carry tokens, and the label is not fenced.
            Some(clean_label(&format!(
                "#{id} {} {}{}",
                r.method, r.host, r.path
            )))
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(label)) = fut.await else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(a) = this.attached.as_mut().filter(|a| a.request_id == Some(id)) {
                    a.label = label;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn detach(&mut self, cx: &mut Context<Self>) {
        if let Some(a) = self.attached.take() {
            self.dismissed_ctx = a.request_id.or(self.dismissed_ctx);
        }
        cx.notify();
    }

    /// Attach `attach` and send `prompt` (or put it in the composer when no model is set up).
    pub fn ask(
        &mut self,
        attach: Attachment,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active() {
            self.error = Some("Wait for the current reply or press Stop first".into());
            cx.notify();
            return;
        }
        let label_missing = attach.request_id.is_some()
            && attach.label.starts_with('#')
            && !attach.label.contains(' ');
        let id = attach.request_id;
        self.attached = Some(attach);
        if self.ready() {
            self.submit(prompt, cx);
        } else {
            if let (Some(id), true) = (id, label_missing) {
                self.attach_request(id, false, cx);
            }
            self.input
                .update(cx, |e, cx| e.set_value(prompt, window, cx));
            self.error = Some(ai_ui::NOT_CONFIGURED.into());
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------------

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() || self.active() || !self.ready() {
            return;
        }
        self.input.update(cx, |e, cx| e.set_value("", window, cx));
        self.submit(text, cx);
    }

    /// Add the user's message, make sure a conversation exists, build the attached
    /// context, then stream a reply (chat) or run the agent.
    fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        if self.active() {
            return;
        }
        let attach = self.attached.take();
        if let Some(a) = &attach {
            // Do not offer the same selection again for the next message.
            if a.request_id.is_some() {
                self.dismissed_ctx = a.request_id;
            }
        }
        self.transcript.push(Entry::Msg(ChatMsg::new(
            "user",
            text.clone(),
            attach.as_ref().map(|a| a.label.clone()),
        )));
        self.error = None;
        self.busy = true;
        self.stopped = false;
        self.run_gen += 1;
        let run = self.run_gen;
        self.scroll.scroll_to_bottom();
        cx.notify();

        let svc = self.backend.service();
        let existing = self.conv_id.zip(self.conv_project.clone());
        let kind = if self.agent_mode { "agent" } else { "chat" };
        let title = title_from(&text);
        let cfg = self.cfg.clone();
        let fut = self.backend.call(async move {
            let (project, conv, saved) = match existing {
                Some((id, p)) => {
                    // The other chat (drawer or Assistant page) may have continued it.
                    let saved = agent_transcript_in(&p, id)
                        .await
                        .map_err(|e| e.to_string())?;
                    (p, None, Some(saved))
                }
                None => {
                    let p = svc.project().await.map_err(|e| e.to_string())?;
                    let row = p
                        .create_ai_conversation(&title, kind)
                        .await
                        .map_err(|e| e.to_string())?;
                    (p, Some(row), None)
                }
            };
            let context = match attach {
                Some(a) => Some(attachment_context(&svc, &cfg, &a).await?),
                None => None,
            };
            Ok::<_, String>((project, conv, saved, context))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if this.run_gen != run {
                    // Stopped or switched away meanwhile: only keep a new conversation listed.
                    if let Ok((_, Some(row), _, _)) = r {
                        if !this.conversations.iter().any(|c| c.id == row.id) {
                            this.conversations.insert(0, row);
                        }
                    }
                    cx.notify();
                    return;
                }
                this.busy = false;
                match r {
                    Ok((project, conv, saved, context)) => {
                        if let Some(row) = conv {
                            this.conv_id = Some(row.id);
                            this.conv_project = Some(project);
                            this.persisted = 0;
                            this.conversations.retain(|c| c.id != row.id);
                            this.conversations.insert(0, row);
                        }
                        if let (Some(saved), Some(id)) = (saved, this.conv_id) {
                            if saved.len() > this.persisted {
                                // Saved by the other chat since we loaded it: continue
                                // from what is stored, keeping the message just added.
                                let typed = this.transcript.pop();
                                this.rebuild(id, saved);
                                this.transcript.extend(typed);
                            }
                        }
                        let full = match context {
                            Some(ctx) => format!("{text}{ATTACH_MARK}{ctx}"),
                            None => text,
                        };
                        this.push_item(AgentItem::User(full));
                        if this.agent_mode {
                            this.steps = 0;
                            this.step(cx);
                        } else {
                            this.stream_reply(cx);
                        }
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Keep an item and save it to the current conversation.
    fn push_item(&mut self, item: AgentItem) {
        if let (Some(conv), Some(project)) = (self.conv_id, self.conv_project.clone()) {
            let _ = self
                .persist_tx
                .send(Persist::Item(project, conv, item.clone()));
            self.persisted += 1;
        }
        self.items.push(item);
    }

    /// Plain chat: stream the reply into a new assistant message.
    fn stream_reply(&mut self, cx: &mut Context<Self>) {
        let msgs = chat_messages(&self.items);
        self.transcript
            .push(Entry::Msg(ChatMsg::new("assistant", String::new(), None)));
        let ix = self.transcript.len() - 1;
        self.stream_ix = Some(ix);
        let run = self.run_gen;
        self.scroll.scroll_to_bottom();
        cx.notify();
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.ai_chat_stream(msgs).await.map_err(|e| e.to_string()) });
        let task = cx.spawn(async move |this, cx| {
            let mut rx = match fut.await.and_then(|r| r) {
                Ok(rx) => rx,
                Err(e) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.run_gen == run {
                            this.end_stream(Some(e), None, cx);
                        }
                    });
                    return;
                }
            };
            while let Some(ev) = rx.recv().await {
                let finished = this.update(cx, |this, cx| match ev {
                    // Stopped or switched away: append nothing more.
                    _ if this.run_gen != run => true,
                    AiStreamEvent::Delta(d) => {
                        if let Some(Entry::Msg(m)) = this.transcript.get_mut(ix) {
                            m.content.push_str(&d);
                        }
                        this.scroll.scroll_to_bottom();
                        cx.notify();
                        false
                    }
                    AiStreamEvent::Done { text, .. } => {
                        this.end_stream(None, Some(text), cx);
                        true
                    }
                    AiStreamEvent::Error(e) => {
                        this.end_stream(Some(e), None, cx);
                        true
                    }
                });
                if !matches!(finished, Ok(false)) {
                    return;
                }
            }
            // The stream closed without a final event.
            let _ = this.update(cx, |this, cx| {
                if this.run_gen == run {
                    this.end_stream(None, None, cx);
                }
            });
        });
        self.stream = Some(task);
    }

    /// Finish a streamed reply: keep what arrived, save it, surface an error.
    fn end_stream(&mut self, err: Option<String>, text: Option<String>, cx: &mut Context<Self>) {
        // Dropping the task (if still held) cancels the request.
        self.stream = None;
        let Some(ix) = self.stream_ix.take() else {
            return;
        };
        let mut content = String::new();
        if let Some(Entry::Msg(m)) = self.transcript.get_mut(ix) {
            if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                m.content = t;
            }
            content = m.content.clone();
        }
        if content.trim().is_empty() {
            if ix + 1 == self.transcript.len() {
                self.transcript.pop();
            }
        } else {
            self.push_item(AgentItem::Assistant {
                text: content,
                calls: Vec::new(),
            });
        }
        if let Some(e) = err {
            self.error = Some(e.into());
        }
        self.reload_usage(cx);
        self.reload_conversations(cx);
        cx.notify();
    }

    /// Stop streaming or the agent.
    fn stop(&mut self, cx: &mut Context<Self>) {
        // Late replies and tool results of this run are dropped from here on.
        self.run_gen += 1;
        if self.stream_ix.is_some() {
            self.end_stream(None, None, cx);
            self.transcript
                .push(Entry::Note("Stopped. Send a message to continue.".into()));
            cx.notify();
            return;
        }
        self.stopped = true;
        self.busy = false;
        // Answer every open call (a running one's late result is dropped) so the
        // saved transcript stays valid for the provider.
        let open: Vec<usize> = self
            .cards()
            .filter(|(_, t)| {
                t.batch == self.batch && matches!(t.state, CardState::Pending | CardState::Running)
            })
            .map(|(i, _)| i)
            .collect();
        for ix in open {
            self.refuse_card(ix, "Stopped by the operator.");
        }
        self.transcript
            .push(Entry::Note("Stopped. Send a message to continue.".into()));
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Agent loop
    // -----------------------------------------------------------------------

    fn cards(&self) -> impl Iterator<Item = (usize, &ToolCard)> {
        self.transcript
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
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

    fn waiting_for_approval(&self) -> usize {
        if self
            .cards()
            .any(|(_, t)| t.batch == self.batch && t.state == CardState::Running)
        {
            return 0;
        }
        self.cards()
            .filter(|(_, t)| {
                t.batch == self.batch && t.state == CardState::Pending && !self.auto_ok(t)
            })
            .count()
    }

    /// Only Corvid's own read-only tools run without asking; external MCP tools
    /// always wait for approval, whatever their server claims.
    fn auto_ok(&self, t: &ToolCard) -> bool {
        t.approved || (t.read_only && t.server == "corvid" && self.auto_read_only)
    }

    /// Ask the model for its next turn.
    fn step(&mut self, cx: &mut Context<Self>) {
        if self.stopped {
            return;
        }
        if self.steps >= MAX_STEPS {
            self.transcript.push(Entry::Note(format!(
                "Paused after {MAX_STEPS} model turns. Send a message to continue."
            )));
            cx.notify();
            return;
        }
        let generation = ai_ui::tools_generation();
        if generation != self.tools_gen {
            self.catalogue = None;
        }
        self.steps += 1;
        self.busy = true;
        self.scroll.scroll_to_bottom();
        cx.notify();
        let run = self.run_gen;
        let svc = self.backend.service();
        let items = self.items.clone();
        let cat = self.catalogue.clone();
        let fut = self.backend.call(async move {
            let cat = match cat {
                Some(c) => c,
                None => Arc::new(svc.agent_tools().await.map_err(|e| e.to_string())?),
            };
            let reply = svc
                .agent_step(&items, &cat)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((cat, reply))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if this.run_gen != run {
                    return;
                }
                this.busy = false;
                match r {
                    Ok((cat, reply)) => {
                        if this.catalogue.is_none() {
                            for (server, err) in &cat.errors {
                                this.transcript.push(Entry::Note(format!(
                                    "MCP server `{server}` is unavailable: {err}"
                                )));
                            }
                        }
                        this.catalogue = Some(cat.clone());
                        this.tools_gen = generation;
                        if this.stopped {
                            cx.notify();
                            return;
                        }
                        if !reply.text.trim().is_empty() {
                            this.transcript.push(Entry::Msg(ChatMsg::new(
                                "assistant",
                                reply.text.clone(),
                                None,
                            )));
                        }
                        this.push_item(AgentItem::Assistant {
                            text: reply.text.clone(),
                            calls: reply.calls.clone(),
                        });
                        if reply.calls.is_empty() {
                            this.reload_usage(cx);
                            this.reload_conversations(cx);
                        } else {
                            this.batch += 1;
                            for call in reply.calls {
                                let spec = cat.find(&call.name);
                                this.transcript.push(Entry::Tool(ToolCard {
                                    server: spec
                                        .map(|s| {
                                            s.server.clone().unwrap_or_else(|| "corvid".into())
                                        })
                                        .unwrap_or_else(|| "?".into()),
                                    tool: spec
                                        .map(|s| s.tool.clone())
                                        .unwrap_or_else(|| call.name.clone()),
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
                        this.scroll.scroll_to_bottom();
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
        if self
            .cards()
            .any(|(_, t)| t.batch == batch && t.state == CardState::Running)
        {
            return;
        }
        let next = self
            .cards()
            .find(|(_, t)| t.batch == batch && t.state == CardState::Pending && self.auto_ok(t))
            .map(|(i, _)| i);
        if let Some(ix) = next {
            self.run_card(ix, cx);
            return;
        }
        let waiting = self
            .cards()
            .any(|(_, t)| t.batch == batch && t.state == CardState::Pending);
        if !waiting && !self.stopped && batch > 0 && self.cards().any(|(_, t)| t.batch == batch) {
            self.step(cx);
        }
        cx.notify();
    }

    fn run_card(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(cat) = self.catalogue.clone() else {
            return;
        };
        let Some(card) = self.card_mut(ix) else {
            return;
        };
        card.state = CardState::Running;
        let call = card.call.clone();
        let run = self.run_gen;
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.agent_execute(&call, &cat).await });
        cx.spawn(async move |this, cx| {
            let r = fut.await.unwrap_or_else(|e| (e, true));
            let _ = this.update(cx, |this, cx| {
                if this.run_gen != run {
                    return;
                }
                let Some(card) = this.card_mut(ix) else {
                    return;
                };
                card.state = CardState::Done;
                card.result = Some(r.clone());
                let item = AgentItem::ToolResult {
                    call_id: card.call.id.clone(),
                    name: card.call.name.clone(),
                    content: r.0,
                    is_error: r.1,
                };
                this.push_item(item);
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
        if self
            .card_mut(ix)
            .is_some_and(|c| c.state == CardState::Pending)
        {
            self.refuse_card(ix, reason);
            self.advance(cx);
        }
    }

    /// Mark a pending or running call as not run and answer it with `reason`.
    fn refuse_card(&mut self, ix: usize, reason: &str) {
        let Some(card) = self.card_mut(ix) else {
            return;
        };
        if !matches!(card.state, CardState::Pending | CardState::Running) {
            return;
        }
        card.state = CardState::Denied;
        let item = AgentItem::ToolResult {
            call_id: card.call.id.clone(),
            name: card.call.name.clone(),
            content: reason.to_string(),
            is_error: true,
        };
        self.push_item(item);
    }

    // -----------------------------------------------------------------------
    // Conversations
    // -----------------------------------------------------------------------

    fn current_title(&self) -> String {
        self.conv_id
            .and_then(|id| self.conversations.iter().find(|c| c.id == id))
            .map(|c| c.title.clone())
            .unwrap_or_else(|| "New conversation".to_string())
    }

    /// Empty the transcript (the saved conversation is kept).
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.run_gen += 1;
        self.conv_id = None;
        self.conv_project = None;
        self.persisted = 0;
        self.transcript.clear();
        self.items.clear();
        self.steps = 0;
        self.batch = 0;
        self.error = None;
        self.copied = None;
        cx.notify();
    }

    pub fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if self.active() {
            return;
        }
        self.stopped = false;
        self.clear(cx);
        if self.compact {
            self.show_convs = false;
        }
    }

    fn open_conversation(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.active() {
            self.error = Some("Stop the current reply before switching conversations".into());
            cx.notify();
            return;
        }
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let p = svc.project().await.map_err(|e| e.to_string())?;
            let items = agent_transcript_in(&p, id)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((p, items))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((project, items)) => {
                        this.load_items(id, project, items);
                        if this.compact {
                            this.show_convs = false;
                        }
                        this.scroll.scroll_to_bottom();
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open saved conversation `id` of `project`.
    fn load_items(&mut self, id: i64, project: Arc<Project>, items: Vec<AgentItem>) {
        self.run_gen += 1;
        self.conv_project = Some(project);
        self.rebuild(id, items);
    }

    /// Rebuild the transcript from saved items.
    fn rebuild(&mut self, id: i64, mut items: Vec<AgentItem>) {
        self.conv_id = Some(id);
        self.persisted = items.len();
        self.transcript.clear();
        self.batch = 0;
        self.steps = 0;
        self.error = None;
        self.copied = None;
        self.stopped = false;
        if let Some(agent) = self
            .conversations
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.kind == "agent")
        {
            self.agent_mode = agent;
        }
        for item in &items {
            match item {
                AgentItem::User(t) => {
                    let (shown, att) = split_attachment(t);
                    self.transcript
                        .push(Entry::Msg(ChatMsg::new("user", shown, att)));
                }
                AgentItem::Assistant { text, calls } => {
                    if !text.trim().is_empty() {
                        self.transcript.push(Entry::Msg(ChatMsg::new(
                            "assistant",
                            text.clone(),
                            None,
                        )));
                    }
                    if !calls.is_empty() {
                        self.batch += 1;
                        for call in calls {
                            let (server, tool) = match call.name.split_once("__") {
                                Some((s, t)) => (s.to_string(), t.to_string()),
                                None => ("?".to_string(), call.name.clone()),
                            };
                            self.transcript.push(Entry::Tool(ToolCard {
                                server,
                                tool,
                                read_only: false,
                                batch: self.batch,
                                state: CardState::Denied,
                                approved: false,
                                result: None,
                                expanded: false,
                                call: call.clone(),
                            }));
                        }
                    }
                }
                AgentItem::ToolResult {
                    call_id,
                    content,
                    is_error,
                    ..
                } => {
                    let card = self.transcript.iter_mut().rev().find_map(|e| match e {
                        Entry::Tool(t) if t.call.id == *call_id => Some(t),
                        _ => None,
                    });
                    if let Some(card) = card {
                        card.state = CardState::Done;
                        card.result = Some((content.clone(), *is_error));
                    }
                }
            }
        }
        // Calls that never got a result (the app closed mid-turn): answer them so
        // the provider accepts the transcript. Not saved.
        let unanswered: Vec<ToolCall> = self
            .cards()
            .filter(|(_, t)| t.result.is_none())
            .map(|(_, t)| t.call.clone())
            .collect();
        for call in unanswered {
            items.push(AgentItem::ToolResult {
                call_id: call.id,
                name: call.name,
                content: "Not run: the conversation was closed before this call ran.".into(),
                is_error: true,
            });
        }
        self.items = items;
    }

    fn start_rename(&mut self, id: i64, cx: &mut Context<Self>) {
        let title = self
            .conversations
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.title.clone())
            .unwrap_or_default();
        self.renaming = Some(id);
        self.pending_rename = Some(title);
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming.take() else {
            return;
        };
        let title = self.rename_input.read(cx).value().trim().to_string();
        cx.notify();
        if title.is_empty() {
            return;
        }
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.rename_ai_conversation(id, &title)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(row) => {
                        if let Some(c) = this.conversations.iter_mut().find(|c| c.id == row.id) {
                            *c = row;
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not rename: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_conversation(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.conv_id == Some(id) && self.active() {
            self.error = Some("Stop the current reply before deleting this conversation".into());
            cx.notify();
            return;
        }
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_ai_conversation(id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        this.conversations.retain(|c| c.id != id);
                        if this.conv_id == Some(id) {
                            // Its items are gone: nothing more may be saved to it.
                            this.stream = None;
                            this.stream_ix = None;
                            this.busy = false;
                            this.clear(cx);
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not delete: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn usage_badge(&self) -> AnyElement {
        let Some(u) = self.usage.as_ref() else {
            return div().into_any_element();
        };
        let mut tip = format!(
            "Tokens used in this project: {} in, {} out, {} requests",
            u.prompt_tokens, u.completion_tokens, u.requests
        );
        for m in &u.models {
            tip.push_str(&format!(
                "\n{} ({}): {} in, {} out, {} requests",
                m.model, m.provider, m.prompt_tokens, m.completion_tokens, m.requests
            ));
        }
        tip.push_str("\nReset under AI Assistant > Setup.");
        let model = if self.cfg.model.is_empty() {
            String::new()
        } else {
            self.cfg.model.clone()
        };
        h_flex()
            .id("ai-usage")
            .flex_shrink_0()
            .h(px(22.))
            .px_2()
            .gap_1()
            .items_center()
            .border_1()
            .border_color(c(theme::LINE))
            .bg(c(theme::BG_2))
            .tooltip(ui::tip(tip))
            .child(ui::icon(IconName::Coins, 11., theme::CYAN))
            .child(
                div()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(c(theme::FG_DIM))
                    .child(format!(
                        "↑{} ↓{}",
                        ai_ui::compact_num(u.prompt_tokens),
                        ai_ui::compact_num(u.completion_tokens)
                    )),
            )
            .when(!self.compact && !model.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(c(theme::FG_FAINT))
                        .child(model),
                )
            })
            .into_any_element()
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = self.compact;
        let locked = self.active();
        let title = self.current_title();
        let open = self.show_convs;
        ui::toolbar()
            .when(compact, |el| {
                el.child(ui::icon(IconName::Sparkles, 14., theme::VIOLET))
                    .child(
                        h_flex()
                            .id("ai-convs-toggle")
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .items_center()
                            .cursor_pointer()
                            .tooltip(ui::tip("Saved conversations"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_convs = !this.show_convs;
                                if this.show_convs {
                                    this.reload_conversations(cx);
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title.clone()),
                            )
                            .child(ui::icon(
                                if open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                                12.,
                                theme::FG_DIM,
                            )),
                    )
            })
            .when(!compact, |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .child(
                ui::switch_chip(
                    "ai-agent",
                    IconName::Bot,
                    "Agent",
                    self.agent_mode,
                    theme::VIOLET,
                )
                .tooltip(ui::tip("Let the model call Corvid's tools and MCP servers"))
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.active() {
                        this.agent_mode = !this.agent_mode;
                        cx.notify();
                    }
                })),
            )
            .when(!compact && self.agent_mode, |el| {
                el.child(
                    ui::switch_chip(
                        "ai-auto",
                        IconName::ShieldCheck,
                        "Auto-run read-only",
                        self.auto_read_only,
                        theme::OK,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.auto_read_only = !this.auto_read_only;
                        this.advance(cx);
                        cx.notify();
                    })),
                )
                .when_some(self.catalogue.as_ref(), |el, cat| {
                    el.child(ui::caption(format!("{} tools", cat.tools.len())))
                })
            })
            .child(self.usage_badge())
            .child(
                ui::icon_button(
                    "ai-new",
                    IconName::MessageSquarePlus,
                    "New conversation",
                    None,
                )
                .disabled(locked)
                .on_click(cx.listener(|this, _, _, cx| this.new_conversation(cx))),
            )
            .when(compact, |el| {
                el.child(
                    ui::icon_button(
                        "ai-close",
                        IconName::X,
                        "Close the AI panel",
                        Some("Ctrl J"),
                    )
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ai_ui::ToggleAiDrawer), cx)
                    }),
                )
            })
    }

    fn conv_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.active();
        let rows: Vec<AnyElement> = self
            .conversations
            .iter()
            .map(|conv| {
                let id = conv.id;
                if self.renaming == Some(id) {
                    return h_flex()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(Input::new(&self.rename_input).small()))
                        .child(Button::new(("conv-rename-ok", id as usize)).icon(IconName::Check).ghost().xsmall().tooltip("Save title").on_click(cx.listener(|this, _, _, cx| this.commit_rename(cx))))
                        .child(Button::new(("conv-rename-x", id as usize)).icon(IconName::X).ghost().xsmall().tooltip("Cancel").on_click(cx.listener(|this, _, _, cx| {
                            this.renaming = None;
                            cx.notify();
                        })))
                        .into_any_element();
                }
                let active = self.conv_id == Some(id);
                let ago = ui::time_ago(&conv.updated_at);
                let n = conv.message_count;
                let count = if n == 1 { "1 message".to_string() } else { format!("{n} messages") };
                let sub = if ago.is_empty() { count } else { format!("{count} · {ago}") };
                let title = conv.title.clone();
                let icon = if conv.kind == "agent" { IconName::Bot } else { IconName::MessageSquare };
                ui::list_row(("conv", id as usize), icon, conv.title.clone(), Some(sub.into()), active)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_conversation(id, cx)))
                    .child(Button::new(("conv-rename", id as usize)).icon(IconName::Pencil).ghost().xsmall().tooltip("Rename").on_click(cx.listener(move |this, _, _, cx| this.start_rename(id, cx))))
                    .child(Button::new(("conv-del", id as usize)).icon(IconName::Trash).ghost().xsmall().tooltip("Delete").disabled(locked && active).on_click(cx.listener(move |_, _, window, cx| {
                        let title = title.clone();
                        ui::confirm(window, cx, "Delete conversation?", format!("\"{title}\" and all its messages will be removed from this project."), "Delete", move |this, _, cx| {
                            this.delete_conversation(id, cx)
                        });
                    })))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        v_flex()
            .flex_1()
            .min_h_0()
            .child(ui::section_with(
                "Conversations",
                Button::new("ai-conv-new").icon(IconName::Plus).label("New").ghost().xsmall().disabled(locked).on_click(cx.listener(|this, _, _, cx| this.new_conversation(cx))),
            ))
            .child(
                div()
                    .id("ai-convs")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(empty, |el| el.child(div().p_3().child(ui::caption("No saved conversations yet. Every chat is saved to the project as you go."))))
                    .children(rows),
            )
    }

    fn bubble(&self, ix: usize, m: &ChatMsg, cx: &mut Context<Self>) -> impl IntoElement {
        let user = m.role == "user";
        let (label, color, name) = if user {
            ("You", theme::ACCENT, IconName::User)
        } else {
            ("Assistant", theme::VIOLET, IconName::Sparkles)
        };
        let text = m.content.clone();
        let copied = self.copied == Some(ix);
        let streaming = self.stream_ix == Some(ix);
        let pad = if self.compact { 12. } else { 20. };
        h_flex()
            .w_full()
            .px(px(pad))
            .py_3()
            .gap_3()
            .items_start()
            .when(!user, |el| el.bg(c(theme::BG_1)))
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .when(!self.compact, |el| el.child(ui::icon_box(name, color, 28.)))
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
                            .when(self.compact, |el| el.child(ui::icon(name, 12., color)))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(color))
                                    .child(label),
                            )
                            .child(ui::caption(m.at.clone()))
                            .when(streaming, |el| {
                                el.child(ui::icon(IconName::LoaderCircle, 12., theme::VIOLET))
                            })
                            .child(div().flex_1())
                            .when(!user && !streaming, |el| {
                                el.child(
                                    Button::new(("copy-msg", ix))
                                        .icon(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        })
                                        .label(if copied { "Copied" } else { "Copy" })
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                text.clone(),
                                            ));
                                            this.copied = Some(ix);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(m.attachment.clone(), |el, a| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(ui::icon(IconName::Paperclip, 11., theme::VIOLET))
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .text_color(c(theme::FG_DIM))
                                        .child(a),
                                ),
                        )
                    })
                    .child(div().text_sm().text_color(c(theme::FG)).child(
                        if streaming && m.content.is_empty() {
                            "…".to_string()
                        } else {
                            m.content.clone()
                        },
                    )),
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
            CardState::Denied => ("Not run", theme::FG_FAINT),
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
        let needs = t.state == CardState::Pending && !self.auto_ok(t);
        let pad = if self.compact { 12. } else { 20. };
        h_flex()
            .w_full()
            .px(px(pad))
            .py_2()
            .gap_3()
            .items_start()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .when(needs, |el| {
                el.bg(ca(theme::WARN, 0.05))
                    .border_l_2()
                    .border_color(c(theme::WARN))
            })
            .when(!self.compact, |el| {
                el.child(ui::icon_box(
                    if builtin {
                        IconName::Wrench
                    } else {
                        IconName::Server
                    },
                    if builtin { theme::ACCENT } else { theme::CYAN },
                    28.,
                ))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .max_w(px(900.))
                    .gap_1()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(c(theme::FG_FAINT))
                                    .child(t.server.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t.tool.clone()),
                            )
                            .child(if t.read_only {
                                ui::tag("read-only", c(theme::OK))
                            } else {
                                ui::tag("acts", c(theme::WARN))
                            })
                            .child(ui::tag(state_label, c(state_color)))
                            .when(t.state == CardState::Running, |el| {
                                el.child(ui::icon(IconName::LoaderCircle, 13., theme::CYAN))
                            })
                            .child(div().flex_1())
                            .when(needs, |el| {
                                el.child(
                                    Button::new(("tool-approve", ix))
                                        .primary()
                                        .xsmall()
                                        .icon(IconName::Check)
                                        .label("Approve")
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| this.approve(ix, cx)),
                                        ),
                                )
                                .child(
                                    Button::new(("tool-deny", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::X)
                                        .label("Deny")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.deny(ix, "The operator denied this tool call.", cx)
                                        })),
                                )
                            })
                            .when(result.is_some(), |el| {
                                el.child(
                                    Button::new(("tool-expand", ix))
                                        .ghost()
                                        .xsmall()
                                        .icon(if expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        })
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

    fn starters(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = self.compact;
        v_flex()
            .w_full()
            .items_center()
            .gap_4()
            .p(px(if compact { 16. } else { 24. }))
            .child(ui::icon_box(IconName::Sparkles, theme::VIOLET, if compact { 40. } else { 56. }))
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Ask the AI about your traffic"))
            .child(div().max_w(px(520.)).text_sm().text_center().text_color(c(theme::FG_DIM)).child(if compact {
                "The selected request on the current page is attached to your next message. Remove the chip to ask without it."
            } else {
                "In agent mode the assistant queries your traffic, the traffic model and any MCP servers you add, and asks before it sends anything."
            }))
            .child(h_flex().flex_wrap().gap_2().max_w(px(720.)).justify_center().children(STARTERS.iter().enumerate().map(|(i, (title, shown))| {
                let prompt = shown.to_string();
                v_flex()
                    .id(("starter", i))
                    .when(compact, |el| el.w_full())
                    .when(!compact, |el| el.w(px(340.)))
                    .p_3()
                    .gap_1()
                    .bg(c(theme::BG_1))
                    .border_1()
                    .border_color(c(theme::LINE))
                    .when(ready, |el| el.cursor_pointer().hover(|s| s.border_color(ca(theme::VIOLET, 0.7)).bg(ca(theme::VIOLET, 0.06))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.ready() {
                            this.submit(prompt.clone(), cx);
                        }
                    }))
                    .child(h_flex().gap_2().items_center().child(ui::icon(IconName::MessageSquare, 13., theme::VIOLET)).child(div().text_sm().font_weight(FontWeight::MEDIUM).child(*title)))
                    .when(!compact, |el| el.child(div().text_xs().text_color(c(theme::FG_FAINT)).child(*shown)))
            })))
            .when(!ready, |el| el.child(ui::tag("Set up and enable a model endpoint on the AI Assistant page to start", c(theme::WARN))))
    }

    fn transcript_view(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let msgs = self.transcript.clone();
        let empty = msgs.is_empty() && !self.busy;
        let pad = if self.compact { 12. } else { 20. };
        v_flex()
            .id("ai-transcript")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .when(empty, |d| d.child(self.starters(ready, cx)))
            .children(msgs.iter().enumerate().map(|(i, e)| {
                match e {
                    Entry::Msg(m) => self.bubble(i, m, cx).into_any_element(),
                    Entry::Tool(t) => self.tool_card(i, t, cx).into_any_element(),
                    Entry::Note(n) => h_flex()
                        .px(px(pad))
                        .py_2()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(c(theme::LINE_SOFT))
                        .child(ui::icon(IconName::Info, 12., theme::FG_FAINT))
                        .child(ui::caption(n.clone()))
                        .into_any_element(),
                }
            }))
            .when(self.busy && self.stream_ix.is_none(), |d| {
                d.child(
                    h_flex()
                        .px(px(pad))
                        .py_3()
                        .gap_3()
                        .items_center()
                        .bg(c(theme::BG_1))
                        .child(ui::icon(IconName::LoaderCircle, 14., theme::VIOLET))
                        .child(div().text_sm().text_color(c(theme::FG_DIM)).child(
                            if self.catalogue.is_none() && self.agent_mode {
                                "Connecting tools and thinking…"
                            } else {
                                "Thinking…"
                            },
                        )),
                )
            })
    }

    fn agent_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = self.waiting_for_approval();
        h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .bg(if waiting > 0 {
                ca(theme::WARN, 0.08)
            } else {
                c(theme::BG_1)
            })
            .border_t_1()
            .border_color(c(if waiting > 0 {
                theme::WARN
            } else {
                theme::LINE
            }))
            .child(ui::icon(
                if waiting > 0 {
                    IconName::Hand
                } else {
                    IconName::Bot
                },
                13.,
                if waiting > 0 {
                    theme::WARN
                } else {
                    theme::VIOLET
                },
            ))
            .child(div().flex_1().min_w_0().text_sm().child(if waiting > 0 {
                format!(
                    "{waiting} tool call{} waiting for your approval",
                    if waiting == 1 { "" } else { "s" }
                )
            } else {
                format!("Agent working · turn {} of {MAX_STEPS}", self.steps)
            }))
            .when(waiting > 1, |el| {
                el.child(
                    Button::new("ai-approve-all")
                        .primary()
                        .small()
                        .icon(IconName::ListChecks)
                        .label("Approve all")
                        .on_click(cx.listener(|this, _, _, cx| this.approve_all(cx))),
                )
            })
    }

    fn attachment_chip(&self, a: &Attachment, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .pl_2()
            .min_w_0()
            .items_center()
            .bg(ca(theme::VIOLET, 0.08))
            .border_1()
            .border_color(ca(theme::VIOLET, 0.4))
            .child(ui::icon(IconName::Paperclip, 11., theme::VIOLET))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(c(theme::FG_DIM))
                    .child(if a.auto {
                        "Attached (selection):"
                    } else {
                        "Attached:"
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(c(theme::FG))
                    .child(a.label.clone()),
            )
            .child(
                Button::new("ai-detach")
                    .icon(IconName::X)
                    .ghost()
                    .xsmall()
                    .tooltip("Send without this request")
                    .on_click(cx.listener(|this, _, _, cx| this.detach(cx))),
            )
    }

    fn composer(&self, ready: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active();
        let compact = self.compact;
        v_flex()
            .p(px(if compact { 8. } else { 12. }))
            .gap_2()
            .bg(c(theme::BG_1))
            .border_t_1()
            .border_color(c(theme::LINE))
            .when_some(self.attached.clone(), |el, a| el.child(self.attachment_chip(&a, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .items_stretch()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(if compact { 64. } else { 76. }))
                            .bg(c(theme::BG))
                            .border_1()
                            .border_color(c(theme::LINE))
                            .child(Editor::new(&self.input).h_full().bordered(false)),
                    )
                    .child(if active {
                        Button::new("ai-stop").icon(IconName::CircleStop).label("Stop").on_click(cx.listener(|this, _, _, cx| this.stop(cx))).into_any_element()
                    } else {
                        Button::new("ai-send").primary().icon(IconName::Send).label("Send").disabled(!ready).on_click(cx.listener(|this, _, window, cx| this.send(window, cx))).into_any_element()
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(ui::kbd("Ctrl ↵"))
                    .child(ui::caption("send"))
                    .child(div().flex_1())
                    .when(!compact, |el| {
                        el.child(ui::caption(if self.agent_mode {
                            "Agent mode: tools run on this machine, calls that send traffic need approval"
                        } else {
                            "Chat mode: replies stream in; saved to this project"
                        }))
                    }),
            )
    }
}

impl Render for AiChat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.pending_input.take() {
            self.input.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        if let Some(title) = self.pending_rename.take() {
            self.rename_input.update(cx, |s, cx| {
                s.set_value(title, window, cx);
                s.focus(window, cx);
            });
        }
        let ready = self.ready();
        if ready && !self.active() {
            if let Some(prompt) = self.autoprompt.take() {
                self.submit(prompt, cx);
            }
        }
        if self.autoapprove && self.waiting_for_approval() > 0 {
            self.autoapprove = false;
            self.approve_all(cx);
        }
        let list_view = self.compact && self.show_convs;
        let body = if list_view {
            self.conv_list(cx).into_any_element()
        } else {
            self.transcript_view(ready, cx).into_any_element()
        };
        let main = v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(self.header(cx))
            .child(ui::error_banner(&self.error))
            .child(body)
            .when(
                !list_view && self.agent_mode && self.active() && self.stream_ix.is_none(),
                |el| el.child(self.agent_bar(cx)),
            )
            .when(!list_view, |el| el.child(self.composer(ready, cx)));
        if self.compact {
            return main.into_any_element();
        }
        h_flex()
            .size_full()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(250.))
                    .h_full()
                    .flex_shrink_0()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(self.conv_list(cx)),
            )
            .child(div().flex_1().min_w_0().h_full().child(main))
            .into_any_element()
    }
}

/// Messages for a plain chat call, from the provider-neutral transcript.
fn chat_messages(items: &[AgentItem]) -> Vec<AiMessage> {
    items
        .iter()
        .filter_map(|it| match it {
            AgentItem::User(t) => Some(AiMessage {
                role: "user".into(),
                content: t.clone(),
            }),
            AgentItem::Assistant { text, .. } if !text.trim().is_empty() => Some(AiMessage {
                role: "assistant".into(),
                content: text.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// A conversation title from its first message.
fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("New conversation")
        .trim();
    if line.chars().count() <= 60 {
        return line.to_string();
    }
    let cut: String = line.chars().take(59).collect();
    format!("{}…", cut.trim_end())
}

/// An attachment label safe to put before the fenced context: one line, no query
/// strings (they can carry tokens) and at most [`MAX_LABEL`] chars.
fn clean_label(label: &str) -> String {
    let mut out = String::new();
    let mut in_query = false;
    for ch in label.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if ch.is_whitespace() {
            in_query = false;
        } else if ch == '?' {
            in_query = true;
        }
        if !in_query {
            out.push(ch);
        }
    }
    let out = out.trim();
    if out.chars().count() <= MAX_LABEL {
        return out.to_string();
    }
    let cut: String = out.chars().take(MAX_LABEL - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Split a stored user message into what was typed and the attachment label.
fn split_attachment(stored: &str) -> (String, Option<String>) {
    match stored.split_once(ATTACH_MARK) {
        Some((shown, rest)) => {
            // The label never holds a line break (see `clean_label`), so `]\n`
            // ends it even when it contains `]`.
            let label = rest
                .split_once("]\n")
                .map(|(l, _)| l.trim().to_string())
                .filter(|l| !l.is_empty());
            (shown.to_string(), label)
        }
        None => (stored.to_string(), None),
    }
}

/// The context text for an attachment: the stored request and response (or the
/// raw text), clipped, redacted per config and fenced as untrusted data.
/// Starts with the attachment label and `]`, after [`ATTACH_MARK`].
async fn attachment_context(
    svc: &Service,
    cfg: &AiConfig,
    a: &Attachment,
) -> Result<String, String> {
    let label = clean_label(&a.label);
    let label = if cfg.redacts() {
        redact_secrets(&label)
    } else {
        label
    };
    let mut out = format!("{label}]\n");
    match a.request_id {
        Some(id) => {
            let p = svc.project().await.map_err(|e| e.to_string())?;
            let req = p
                .request(id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("request {id} no longer exists"))?;
            let req_raw = p.raw(req.raw_id).await.map_err(|e| e.to_string())?;
            let scheme = if req.is_tls { "https" } else { "http" };
            out.push_str(&format!(
                "Target: {scheme}://{}:{}\n\nRequest:\n",
                req.host, req.port
            ));
            out.push_str(&cfg.untrusted(&format!("request-{id}"), &clip_http(&req_raw, 8 * 1024)));
            match &req.response {
                Some(r) => {
                    let resp_raw = p.raw(r.raw_id).await.map_err(|e| e.to_string())?;
                    out.push_str("\n\nResponse:\n");
                    out.push_str(
                        &cfg.untrusted(&format!("response-{id}"), &clip_http(&resp_raw, 8 * 1024)),
                    );
                }
                None => out.push_str("\n\n(no response captured)"),
            }
        }
        None => {
            let raw = a.raw.clone().unwrap_or_default();
            out.push_str("HTTP message:\n");
            out.push_str(&cfg.untrusted("http-message", &clip_http(raw.as_bytes(), 16 * 1024)));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{clean_label, split_attachment, title_from, ATTACH_MARK, MAX_LABEL};

    #[test]
    fn attachment_round_trip() {
        let stored = format!("What is this?{ATTACH_MARK}#12 GET /x]\nTarget: http://a:80");
        let (shown, label) = split_attachment(&stored);
        assert_eq!(shown, "What is this?");
        assert_eq!(label.as_deref(), Some("#12 GET /x"));
        assert_eq!(split_attachment("plain"), ("plain".to_string(), None));
        // A `]` inside the label does not cut it short.
        let stored = format!("hi{ATTACH_MARK}#3 GET /a[0]/b]\nTarget: http://a:80");
        assert_eq!(
            split_attachment(&stored).1.as_deref(),
            Some("#3 GET /a[0]/b")
        );
    }

    #[test]
    fn labels_are_cleaned() {
        assert_eq!(
            clean_label("#1 GET a.test/x?token=s3cret&b=1 extra"),
            "#1 GET a.test/x extra"
        );
        assert_eq!(clean_label("a\nb]\nc"), "a b] c");
        let long = clean_label(&"é".repeat(500));
        assert_eq!(long.chars().count(), MAX_LABEL);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn titles() {
        assert_eq!(title_from("\n  hello\nworld"), "hello");
        assert_eq!(title_from(&"x".repeat(100)).chars().count(), 60);
    }
}
