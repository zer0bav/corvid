//! Match & Replace: rewrite parts of requests and responses by rule.

use corvid_service::model::{Matcher, Operation, Replacer, Section, TamperRule};
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::ai_ui::{self, AiNotify};
use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Replace,
    Update,
    Add,
    Remove,
}

impl OpKind {
    fn label(self) -> &'static str {
        match self {
            OpKind::Replace => "Replace",
            OpKind::Update => "Update",
            OpKind::Add => "Add",
            OpKind::Remove => "Remove",
        }
    }
    const ALL: [OpKind; 4] = [OpKind::Replace, OpKind::Update, OpKind::Add, OpKind::Remove];
}

pub struct MatchReplacePage {
    backend: BackendHandle,
    rules: Vec<Stored<TamperRule>>,
    default_col: Option<i64>,
    selected: Option<i64>,
    name: Entity<InputState>,
    match_in: Entity<InputState>,
    replace_in: Entity<InputState>,
    name_field: Entity<InputState>,
    condition: Entity<InputState>,
    section: Section,
    op_kind: OpKind,
    regex: bool,
    whole: bool,
    dirty: bool,
    error: Option<SharedString>,
    /// The "Generate with AI" row is open.
    ai_open: bool,
    ai_input: Entity<InputState>,
    ai_busy: bool,
    /// A rule the AI wrote, being edited; not saved until Save.
    draft: Option<TamperRule>,
    _subs: Vec<Subscription>,
}

impl MatchReplacePage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mk = |ph: &str, window: &mut Window, cx: &mut Context<Self>| {
            let ph = ph.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let name = mk("Rule name", window, cx);
        let match_in = mk("Match (text or regex)", window, cx);
        let replace_in = mk("Replace with", window, cx);
        let name_field = mk("Header / parameter name", window, cx);
        let condition = mk("Optional HTTPQL condition", window, cx);
        let ai_input = mk(
            "Describe the rule, e.g. \"replace the User-Agent with curl/8.0 on requests\"",
            window,
            cx,
        );
        let subs =
            vec![
                cx.subscribe_in(&ai_input, window, |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.generate(window, cx);
                    }
                }),
            ];
        let mut this = MatchReplacePage {
            backend,
            rules: Vec::new(),
            default_col: None,
            selected: None,
            name,
            match_in,
            replace_in,
            name_field,
            condition,
            section: Section::RequestHeader,
            op_kind: OpKind::Replace,
            regex: false,
            whole: false,
            dirty: false,
            error: None,
            ai_open: false,
            ai_input,
            ai_busy: false,
            draft: None,
            _subs: subs,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let cols = svc.tamper_collections().await.map_err(|e| e.to_string())?;
            let col = match cols.first() {
                Some((c, _)) => c.id,
                None => {
                    svc.save_tamper_collection(None, "Default")
                        .await
                        .map_err(|e| e.to_string())?
                        .id
                }
            };
            let rules: Vec<Stored<TamperRule>> = cols.into_iter().flat_map(|(_, rs)| rs).collect();
            Ok::<_, String>((col, rules))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((col, rules)) => {
                        this.default_col = Some(col);
                        if this.selected.is_none()
                            || !rules.iter().any(|s| Some(s.id) == this.selected)
                        {
                            this.selected = rules.first().map(|s| s.id);
                            this.dirty = true;
                        }
                        this.rules = rules;
                        this.error = None;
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
                if matches!(ev, corvid_service::ServiceEvent::TamperChanged)
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn current(&self) -> Option<&Stored<TamperRule>> {
        self.selected
            .and_then(|id| self.rules.iter().find(|s| s.id == id))
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rule = match &self.draft {
            Some(d) => Some(d.clone()),
            None => self.current().map(|s| s.data.clone()),
        };
        let (name, section, op, cond) = match rule {
            Some(r) => (
                r.name,
                r.section,
                r.operation,
                r.condition.unwrap_or_default(),
            ),
            None => (
                String::new(),
                Section::RequestHeader,
                Operation::Raw {
                    matcher: Matcher::Value(String::new()),
                    replacer: Replacer::Term(String::new()),
                },
                String::new(),
            ),
        };
        self.section = section;
        let (kind, name_field, match_text, replace_text, regex, whole) = decompose(&op);
        self.op_kind = kind;
        self.regex = regex;
        self.whole = whole;
        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.name_field
            .update(cx, |s, cx| s.set_value(name_field, window, cx));
        self.match_in
            .update(cx, |s, cx| s.set_value(match_text, window, cx));
        self.replace_in
            .update(cx, |s, cx| s.set_value(replace_text, window, cx));
        self.condition
            .update(cx, |s, cx| s.set_value(cond, window, cx));
    }

    /// Ask the AI for a rule matching the description and open it unsaved.
    fn generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let description = self.ai_input.read(cx).value().trim().to_string();
        if description.is_empty() || self.ai_busy {
            return;
        }
        if !ai_ui::ready(cx) {
            window.dispatch_action(
                Box::new(AiNotify {
                    text: ai_ui::NOT_CONFIGURED.into(),
                    error: true,
                }),
                cx,
            );
            return;
        }
        self.ai_busy = true;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let v = svc
                .ai_suggest_tamper_rule(&description)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::from_value::<TamperRule>(v)
                .map_err(|e| format!("the AI's rule is not valid: {e}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                this.ai_busy = false;
                match r {
                    Ok(rule) => {
                        this.draft = Some(rule);
                        this.dirty = true;
                        this.ai_open = false;
                        this.error = None;
                    }
                    Err(e) => window.dispatch_action(
                        Box::new(AiNotify {
                            text: format!("AI could not write a rule: {e}"),
                            error: true,
                        }),
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(col) = self.default_col else { return };
        self.draft = None;
        let rule = TamperRule {
            collection_id: col,
            name: "New rule".into(),
            section: Section::RequestHeader,
            operation: Operation::Raw {
                matcher: Matcher::Value(String::new()),
                replacer: Replacer::Term(String::new()),
            },
            condition: None,
            sources: vec![],
            enabled: true,
            rank: 0,
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.save_tamper_rule(None, rule)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.selected = Some(s.id);
                    this.dirty = true;
                    this.reload(cx);
                });
            }
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(col) = self.default_col else { return };
        // An AI draft is created on save; otherwise the selected rule is updated.
        let draft = self.draft.clone();
        let id = match (&draft, self.selected) {
            (Some(_), _) => None,
            (None, Some(id)) => Some(id),
            (None, None) => return,
        };
        let name_field = self.name_field.read(cx).value().to_string();
        let replacer = Replacer::Term(self.replace_in.read(cx).value().to_string());
        let match_text = self.match_in.read(cx).value().to_string();
        let operation = match self.op_kind {
            OpKind::Replace => {
                let matcher = if self.whole {
                    Matcher::Full
                } else if self.regex {
                    Matcher::Regex(match_text)
                } else {
                    Matcher::Value(match_text)
                };
                Operation::Raw { matcher, replacer }
            }
            OpKind::Update => Operation::Update {
                name: name_field,
                replacer,
            },
            OpKind::Add => Operation::Add {
                name: name_field,
                replacer,
            },
            OpKind::Remove => Operation::Remove { name: name_field },
        };
        let condition = self.condition.read(cx).value().trim().to_string();
        let rule = TamperRule {
            collection_id: col,
            name: self.name.read(cx).value().trim().to_string(),
            section: self.section,
            operation,
            condition: (!condition.is_empty()).then_some(condition),
            sources: vec![],
            // AI rules are saved disabled: turn them on from the list once reviewed.
            enabled: match &draft {
                Some(d) => d.enabled,
                None => self.current().map(|r| r.enabled).unwrap_or(true),
            },
            rank: match &draft {
                Some(d) => d.rank,
                None => self.current().map(|r| r.rank).unwrap_or(0),
            },
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.save_tamper_rule(id, rule)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(saved) => {
                        if this.draft.is_some() {
                            this.draft = None;
                            this.selected = Some(saved.id);
                        }
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn toggle(&mut self, id: i64, enabled: bool, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.toggle_tamper_rule(id, enabled)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.reload(cx));
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.delete_tamper_rule(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.selected = None;
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not delete the rule: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rules.iter().map(|s| {
            let id = s.id;
            let enabled = s.enabled;
            let active = self.selected == Some(id);
            ui::list_row(
                ("rule", id as usize),
                IconName::Replace,
                s.name.clone(),
                Some(s.section.label().into()),
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id);
                this.draft = None;
                this.dirty = true;
                cx.notify();
            }))
            .child(
                Button::new(("en", id as usize))
                    .icon(if enabled {
                        IconName::ToggleRight
                    } else {
                        IconName::ToggleLeft
                    })
                    .ghost()
                    .xsmall()
                    .tooltip(if enabled {
                        "Enabled: click to disable"
                    } else {
                        "Disabled: click to enable"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, !enabled, cx))),
            )
        });
        v_flex().size_full().children(rows)
    }

    fn section_grid(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.section;
        h_flex()
            .flex_wrap()
            .gap_1()
            .p_2()
            .children(Section::ALL.iter().map(|&section| {
                let active = section == current;
                Button::new(SharedString::from(section.label()))
                    .label(section.label())
                    .small()
                    .when(active, |b| b.primary())
                    .when(!active, |b| b.ghost())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = section;
                        cx.notify();
                    }))
            }))
    }

    fn panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let draft = self.draft.is_some();
        let selected = self.selected.filter(|_| !draft);
        if !draft && selected.is_none() {
            return ui::empty_state(IconName::Replace, "No rule selected", "Rules rewrite matching requests or responses as they pass through the proxy, Replay and Automate.").into_any_element();
        }
        let kind = self.op_kind;
        let needs_name = !matches!(kind, OpKind::Replace);
        let is_replace = matches!(kind, OpKind::Replace);
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(220.)).child(Input::new(&self.name)))
                    .child(div().flex_1())
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .when(draft, |el| {
                        el.child(Button::new("discard").icon(IconName::X).label("Discard").small().ghost().on_click(cx.listener(|this, _, _, cx| {
                            this.draft = None;
                            this.dirty = true;
                            cx.notify();
                        })))
                    })
                    .when_some(selected, |el, id| {
                        el.child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, window, cx| {
                            let name = this.rules.iter().find(|r| r.id == id).map(|r| r.name.clone()).unwrap_or_default();
                            ui::confirm(window, cx, "Delete rule?", format!("\"{name}\" will stop rewriting traffic and be removed."), "Delete rule", move |this, _, cx| this.delete(id, cx));
                        })))
                    }),
            )
            .when(draft, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .px_3()
                        .py_2()
                        .bg(theme::ca(theme::VIOLET, 0.08))
                        .border_b_1()
                        .border_color(theme::ca(theme::VIOLET, 0.4))
                        .child(ui::icon(IconName::Sparkles, 13., theme::VIOLET))
                        .child(div().text_xs().text_color(c(theme::FG)).child("Written by AI and not saved yet. Review it, then Save; it is saved disabled so you can turn it on from the list.")),
                )
            })
            .child(ui::error_banner(&self.error))
            .child(ui::section("Operation"))
            .child(
                h_flex().gap_1().p_2().children(OpKind::ALL.iter().map(|&k| {
                    let active = k == kind;
                    Button::new(SharedString::from(k.label()))
                        .label(k.label())
                        .small()
                        .when(active, |b| b.primary())
                        .when(!active, |b| b.ghost())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.op_kind = k;
                            cx.notify();
                        }))
                })),
            )
            .child(ui::section("Section"))
            .child(self.section_grid(cx))
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .when(needs_name, |el| el.child(ui::caption("Name")).child(Input::new(&self.name_field)))
                    .when(is_replace, |el| {
                        el.child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("regex")
                                        .label("Regex")
                                        .small()
                                        .when(self.regex, |b| b.primary())
                                        .when(!self.regex, |b| b.ghost())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.regex = !this.regex;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("whole")
                                        .label("Whole section")
                                        .small()
                                        .when(self.whole, |b| b.primary())
                                        .when(!self.whole, |b| b.ghost())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.whole = !this.whole;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(!self.whole, |el| el.child(ui::caption("Match")).child(Input::new(&self.match_in)))
                    })
                    .when(!matches!(kind, OpKind::Remove), |el| el.child(ui::caption("Replace with")).child(Input::new(&self.replace_in)))
                    .child(ui::caption("Condition"))
                    .child(Input::new(&self.condition)),
            )
            .into_any_element()
    }
}

/// Unpack an operation into editor state.
fn decompose(op: &Operation) -> (OpKind, String, String, String, bool, bool) {
    match op {
        Operation::Raw { matcher, replacer } => {
            let (text, regex, whole) = match matcher {
                Matcher::Value(v) => (v.clone(), false, false),
                Matcher::Regex(r) => (r.clone(), true, false),
                Matcher::Full => (String::new(), false, true),
            };
            (
                OpKind::Replace,
                String::new(),
                text,
                replacer.term().to_string(),
                regex,
                whole,
            )
        }
        Operation::Update { name, replacer } => (
            OpKind::Update,
            name.clone(),
            String::new(),
            replacer.term().to_string(),
            false,
            false,
        ),
        Operation::Add { name, replacer } => (
            OpKind::Add,
            name.clone(),
            String::new(),
            replacer.term().to_string(),
            false,
            false,
        ),
        Operation::Remove { name } => (
            OpKind::Remove,
            name.clone(),
            String::new(),
            String::new(),
            false,
            false,
        ),
    }
}

impl Render for MatchReplacePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            self.dirty = false;
            self.sync(window, cx);
        }
        h_flex()
            .size_full()
            .child(
                v_flex()
                    .w(px(280.))
                    .h_full()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(
                        ui::toolbar()
                            .child(ui::caption(format!("{} rules", self.rules.len())))
                            .child(div().flex_1())
                            .child(
                                Button::new("add")
                                    .icon(IconName::Plus)
                                    .label("New")
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                            ),
                    )
                    .child({
                        let ready = ai_ui::ready(cx);
                        h_flex()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(c(theme::LINE))
                            .child(
                                ai_ui::ai_button("mr-ai", "Generate with AI", ready)
                                    .tooltip(ui::tip(if ready {
                                        "Describe a rule in plain words; the AI fills in the editor"
                                    } else {
                                        ai_ui::NOT_CONFIGURED
                                    }))
                                    .when(ready, |el| {
                                        el.on_click(cx.listener(|this, _, window, cx| {
                                            this.ai_open = !this.ai_open;
                                            if this.ai_open {
                                                this.ai_input
                                                    .update(cx, |s, cx| s.focus(window, cx));
                                            }
                                            cx.notify();
                                        }))
                                    }),
                            )
                    })
                    .when(self.ai_open, |el| {
                        el.child(
                            v_flex()
                                .p_2()
                                .gap_2()
                                .border_b_1()
                                .border_color(c(theme::LINE))
                                .child(Input::new(&self.ai_input).small())
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("mr-ai-go")
                                                .small()
                                                .primary()
                                                .icon(IconName::WandSparkles)
                                                .label("Write rule")
                                                .loading(self.ai_busy)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.generate(window, cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("mr-ai-x")
                                                .small()
                                                .ghost()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.ai_open = false;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("mrlist")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(self.list(cx)),
                    ),
            )
            .child(
                div()
                    .id("mrpanel")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(self.panel(cx)),
            )
    }
}
