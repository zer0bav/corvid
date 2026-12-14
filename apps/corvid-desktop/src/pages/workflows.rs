//! Workflows: ordered chains of pure-Rust transform nodes. Convert workflows
//! run on a blob; active workflows run against a stored request (rewrite, send,
//! expect, report a finding). The editor uses a one-step-per-line DSL.

use corvid_service::model::{Workflow, WorkflowKind};
use corvid_service::workflow;
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct WorkflowsPage {
    backend: BackendHandle,
    workflows: Vec<Stored<Workflow>>,
    selected: Option<i64>,
    kind: WorkflowKind,
    enabled: bool,
    name: Entity<InputState>,
    steps: Entity<EditorState>,
    test_in: Entity<EditorState>,
    test_out: Entity<EditorState>,
    /// Request id an active workflow runs against.
    request_id: Entity<InputState>,
    /// (name, steps text, kind, enabled), applied in `render` where a window exists.
    load: Option<(String, String, WorkflowKind, bool)>,
    /// Dev aid: run the selected active workflow on this request once (`CORVID_WORKFLOW_RUN`).
    autorun: Option<i64>,
    /// Test output queued for the output editor, applied in `render`.
    pending_out: Option<String>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    search: Entity<InputState>,
    _subs: Vec<Subscription>,
}

const SAMPLE: &str = "# one step per line — decode/encode <codec>, replace/regex <a> => <b>, prefix/suffix <text>\ndecode base64\n";
const ACTIVE_SAMPLE: &str = "# active: rewrite the request, then header <Name>: <value>, send, expect/expect-not <regex>, finding <title>\nregex id=(\\d+) => id=$1'\nsend\nexpect (?i)sql syntax\nfinding SQL error in id parameter\n";
const PASSIVE_SAMPLE: &str = "# passive: runs on every captured response while enabled; expect/expect-not <regex> match the response, finding <title> reports it (no send)\nexpect (?i)(stack trace|traceback|exception in thread)\nfinding Stack trace in response\n";

impl WorkflowsPage {
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    /// Workflows shown in the list (matching the search box by name or kind).
    fn visible(&self, cx: &App) -> Vec<&Stored<Workflow>> {
        let q = self.search.read(cx).value().to_string();
        self.workflows
            .iter()
            .filter(|w| ui::matches_query(&q, &[&w.data.name, kind_label(w.data.kind)]))
            .collect()
    }

    pub fn select_step(&mut self, delta: i32, _: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.visible(cx).iter().map(|w| w.id).collect();
        if let Some(id) = ui::step_id(&ids, self.selected, delta) {
            if Some(id) != self.selected {
                self.select(id, cx);
            }
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Workflow name"));
        let steps = ui::code_editor(window, cx, "");
        let test_in = ui::code_editor(window, cx, "");
        let test_out = ui::code_editor(window, cx, "");
        let request_id = cx.new(|cx| InputState::new(window, cx).placeholder("Request ID"));
        let (search, sub) = ui::search_input("Search workflows", window, cx);
        let mut this = WorkflowsPage {
            backend,
            workflows: Vec::new(),
            selected: None,
            kind: WorkflowKind::Convert,
            enabled: true,
            name,
            steps,
            test_in,
            test_out,
            request_id,
            load: Some((
                String::new(),
                SAMPLE.to_string(),
                WorkflowKind::Convert,
                true,
            )),
            pending_out: None,
            autorun: None,
            error: None,
            status: None,
            search,
            _subs: vec![sub],
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.workflows().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(wfs) => {
                        this.workflows = wfs;
                        this.error = None;
                        // Dev aid (like CORVID_PAGE): preselect a workflow, optionally run it once.
                        if this.selected.is_none() {
                            if let Some(id) = std::env::var("CORVID_WORKFLOW")
                                .ok()
                                .and_then(|v| v.parse::<i64>().ok())
                            {
                                this.select(id, cx);
                                this.autorun = std::env::var("CORVID_WORKFLOW_RUN")
                                    .ok()
                                    .and_then(|v| v.parse::<i64>().ok());
                            }
                        }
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
                let alive = match ev {
                    corvid_service::ServiceEvent::WorkflowsChanged => {
                        this.update(cx, |this, cx| this.reload(cx)).is_ok()
                    }
                    corvid_service::ServiceEvent::WorkflowRunFinished { workflow_id, .. } => this
                        .update(cx, |this, cx| {
                            if this.selected == Some(workflow_id) {
                                this.show_last_run(cx);
                            }
                        })
                        .is_ok(),
                    _ => true,
                };
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn new_workflow(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.kind = WorkflowKind::Convert;
        self.enabled = true;
        self.status = None;
        self.error = None;
        self.load = Some((
            String::new(),
            SAMPLE.to_string(),
            WorkflowKind::Convert,
            true,
        ));
        cx.notify();
    }

    fn select(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(s) = self.workflows.iter().find(|w| w.id == id) {
            self.selected = Some(id);
            self.kind = s.data.kind;
            self.enabled = s.data.enabled;
            self.status = None;
            self.error = None;
            self.load = Some((
                s.data.name.clone(),
                workflow::steps_to_text(&s.data.steps),
                s.data.kind,
                s.data.enabled,
            ));
            if s.data.kind == WorkflowKind::Active {
                self.show_last_run(cx);
            }
            cx.notify();
        }
    }

    fn set_kind(&mut self, k: WorkflowKind, cx: &mut Context<Self>) {
        // A fresh, unsaved active workflow starts from a useful example.
        let current = self.steps.read(cx).value().trim().to_string();
        let untouched = [SAMPLE, ACTIVE_SAMPLE, PASSIVE_SAMPLE]
            .iter()
            .any(|x| x.trim() == current);
        if self.selected.is_none() && untouched {
            let sample = match k {
                WorkflowKind::Active => ACTIVE_SAMPLE,
                WorkflowKind::Passive => PASSIVE_SAMPLE,
                _ => SAMPLE,
            };
            self.load = Some((
                self.name.read(cx).value().to_string(),
                sample.to_string(),
                k,
                self.enabled,
            ));
        }
        self.kind = k;
        cx.notify();
    }

    /// Run the saved active workflow against the request id in the input.
    fn run_active(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else {
            self.error = Some("Save the workflow before running it".into());
            cx.notify();
            return;
        };
        let Ok(rid) = self.request_id.read(cx).value().trim().parse::<i64>() else {
            self.error = Some("Enter a numeric request ID (from HTTP History)".into());
            cx.notify();
            return;
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.run_active_workflow(id, rid)
                .await
                .map_err(|e| e.to_string())
        });
        self.status = Some("Running…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r).and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(task) => {
                        this.error = None;
                        this.status = Some(format!("Started task {task}").into());
                    }
                    Err(e) => {
                        this.status = None;
                        this.error = Some(e.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put the newest run report of the selected workflow in the output pane.
    fn show_last_run(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let text = match self.backend.service().workflow_runs(Some(id)).pop() {
            Some(r) => {
                let mut out = format!(
                    "Task {} on request {}: {} send(s), {} finding(s), {} ms\n",
                    r.task_id,
                    r.source_request_id,
                    r.run.sends,
                    r.run.findings,
                    r.finished_at - r.started_at
                );
                if let Some(rid) = r.run.request_id {
                    out.push_str(&format!("Last request: {rid}\n"));
                }
                out.push('\n');
                out.push_str(&r.run.log.join("\n"));
                if let Some(e) = r.error {
                    out.push_str(&format!("\n\nError: {e}"));
                } else if r.run.stopped.is_none() {
                    out.push_str("\n\nCompleted all steps.");
                }
                out
            }
            None => "No runs yet. Enter a request ID and press Run on request.".to_string(),
        };
        self.status = None;
        self.load_test_output(text, cx);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Workflow name is required".into());
            cx.notify();
            return;
        }
        let steps = match workflow::parse_steps(&self.steps.read(cx).value()) {
            Ok(s) => s,
            Err(e) => {
                self.error = Some(format!("Step error: {e}").into());
                cx.notify();
                return;
            }
        };
        let wf = Workflow {
            name,
            kind: self.kind,
            enabled: self.enabled,
            steps,
        };
        let id = self.selected;
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.save_workflow(id, wf).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(s) => {
                        this.selected = Some(s.id);
                        this.error = None;
                        this.status = Some("Saved".into());
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.delete_workflow(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.new_workflow(cx);
                        }
                    }
                    Err(e) => {
                        this.error = Some(format!("Could not delete the workflow: {e}").into())
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Run the current (unsaved) step chain locally over the test input.
    fn run_test(&mut self, cx: &mut Context<Self>) {
        let input = self.test_in.read(cx).value().to_string();
        match workflow::parse_steps(&self.steps.read(cx).value()) {
            Ok(steps) => match workflow::run_convert(&steps, input.as_bytes()) {
                Ok(out) => {
                    let text = String::from_utf8_lossy(&out).to_string();
                    self.load_test_output(text, cx);
                    self.status = Some("Ran".into());
                    self.error = None;
                }
                Err(e) => self.error = Some(format!("Run error: {e}").into()),
            },
            Err(e) => self.error = Some(format!("Step error: {e}").into()),
        }
        cx.notify();
    }

    fn load_test_output(&mut self, text: String, cx: &mut Context<Self>) {
        // test_out set here needs a window; stash and apply in render via a pending flag on load.
        self.pending_out = Some(text);
        let _ = cx;
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible(cx);
        if visible.is_empty() && !self.workflows.is_empty() {
            return v_flex()
                .size_full()
                .child(ui::empty_state(
                    IconName::Search,
                    "No matching workflows",
                    "",
                ))
                .into_any_element();
        }
        let rows = visible.into_iter().map(|w| {
            let id = w.id;
            let active = self.selected == Some(id);
            let on = w.data.enabled;
            let kind = kind_label(w.data.kind);
            ui::list_row(
                ("wf", id as usize),
                IconName::Workflow,
                w.data.name.clone(),
                None,
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
            .child(ui::tag(kind, c(theme::FG_DIM)))
            .child(ui::tag(
                if on { "on" } else { "off" },
                c(if on { theme::OK } else { theme::FG_FAINT }),
            ))
        });
        v_flex().size_full().children(rows).into_any_element()
    }

    fn kind_button(
        &self,
        k: WorkflowKind,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.kind == k;
        Button::new(label)
            .label(label)
            .small()
            .when(active, |b| b.primary())
            .when(!active, |b| b.ghost())
            .on_click(cx.listener(move |this, _, _, cx| this.set_kind(k, cx)))
    }

    fn editor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected;
        let enabled = self.enabled;
        let is_convert = self.kind == WorkflowKind::Convert;
        let is_active = self.kind == WorkflowKind::Active;
        v_flex()
            .size_full()
            .child(
                // Wraps onto a second row in narrow windows instead of clipping Save/Delete.
                ui::toolbar()
                    .h_auto()
                    .min_h(px(40.))
                    .py_1()
                    .flex_wrap()
                    .child(div().flex_1().min_w(px(120.)).max_w(px(260.)).child(Input::new(&self.name)))
                    .child(self.kind_button(WorkflowKind::Convert, "Convert", cx))
                    .child(self.kind_button(WorkflowKind::Passive, "Passive", cx))
                    .child(self.kind_button(WorkflowKind::Active, "Active", cx))
                    .child(
                        Button::new("enabled")
                            .label(if enabled { "Enabled" } else { "Disabled" })
                            .small()
                            .when(enabled, |b| b.primary())
                            .when(!enabled, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.enabled = !this.enabled;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when_some(self.status.clone(), |el, s| el.child(div().text_xs().text_color(c(theme::OK)).child(s)))
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .when_some(selected, |el, id| {
                        el.child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, window, cx| {
                            let name = this.workflows.iter().find(|w| w.id == id).map(|w| w.data.name.clone()).unwrap_or_default();
                            ui::confirm(window, cx, "Delete workflow?", format!("\"{name}\" and its steps will be removed. This cannot be undone."), "Delete workflow", move |this, _, cx| this.delete(id, cx));
                        })))
                    }),
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section("Steps"))
            .child(ui::editor(&self.steps, false))
            .when(self.kind == WorkflowKind::Passive, |el| {
                el.child(div().px_3().py_2().child(ui::caption("While enabled, this runs on every captured response; findings it reports show up in Findings")))
            })
            .when(!is_active, |el| {
                el.child(
                    ui::section_with(
                        "Test",
                        Button::new("run")
                            .icon(IconName::Play)
                            .label("Run convert")
                            .xsmall()
                            .primary()
                            .when(!is_convert, |b| b.disabled(true))
                            .on_click(cx.listener(|this, _, _, cx| this.run_test(cx))),
                    ),
                )
                .child(
                    h_flex().items_stretch()
                        .flex_1()
                        .min_h_0()
                        .child(v_flex().flex_1().min_w_0().border_r_1().border_color(c(theme::LINE)).child(ui::caption("Input")).child(ui::editor(&self.test_in, false)))
                        .child(v_flex().flex_1().min_w_0().child(ui::caption("Output")).child(ui::editor(&self.test_out, true))),
                )
            })
            .when(is_active, |el| {
                el.child(
                    ui::section_with(
                        "Run",
                        h_flex()
                            .gap_2()
                            .child(div().w(px(140.)).child(Input::new(&self.request_id).small()))
                            .child(
                                Button::new("run-active")
                                    .icon(IconName::Play)
                                    .label("Run on request")
                                    .xsmall()
                                    .primary()
                                    .when(selected.is_none(), |b| b.disabled(true))
                                    .on_click(cx.listener(|this, _, _, cx| this.run_active(cx))),
                            ),
                    ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .child(ui::caption("Last run (the saved version runs; requests it sends appear in HTTP History as WORKFLOW)"))
                        .child(ui::editor(&self.test_out, true)),
                )
            })
            .into_any_element()
    }
}

impl Render for WorkflowsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((name, steps, kind, enabled)) = self.load.take() {
            self.kind = kind;
            self.enabled = enabled;
            self.name.update(cx, |s, cx| s.set_value(name, window, cx));
            self.steps
                .update(cx, |s, cx| s.set_value(steps, window, cx));
        }
        if let Some(rid) = self.autorun.take() {
            self.request_id
                .update(cx, |s, cx| s.set_value(rid.to_string(), window, cx));
            self.run_active(cx);
        }
        if let Some(text) = self.pending_out.take() {
            self.test_out
                .update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let side = v_flex()
            .size_full()
            .child(ui::list_toolbar(
                &self.search,
                self.workflows.len().to_string(),
                Some(
                    ui::new_button("new", "New workflow")
                        .on_click(cx.listener(|this, _, _, cx| this.new_workflow(cx))),
                ),
            ))
            .child(
                div()
                    .id("wf-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.list(cx)),
            );
        ui::page_split("workflows", 260., true, side, self.editor_panel(cx), cx)
    }
}

fn kind_label(kind: WorkflowKind) -> &'static str {
    match kind {
        WorkflowKind::Convert => "convert",
        WorkflowKind::Passive => "passive",
        WorkflowKind::Active => "active",
    }
}
