//! Findings: issues reported against a request, by the scanner or by hand.
//! Triage (severity, status), multi-select bulk actions, Markdown export and
//! AI triage / report.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use corvid_service::ai_tasks::FindingTriage;
use corvid_store::{FindingArgs, FindingRow};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

/// Finding severities, lowest first (as `corvid_store::findings::SEVERITIES`).
const SEVERITIES: [&str; 5] = ["info", "low", "medium", "high", "critical"];
/// Finding statuses (as `corvid_store::findings::STATUSES`).
const STATUSES: [&str; 4] = ["open", "confirmed", "false_positive", "fixed"];
/// The severity filter value for findings without a severity.
const UNRATED: &str = "unrated";
/// Tooltip on AI buttons when no model is configured.
const AI_OFF: &str = "Configure an AI endpoint in Settings to use this";

fn sev_color(sev: Option<&str>) -> u32 {
    match sev {
        Some("critical") => theme::ERR,
        Some("high") => theme::ORANGE,
        Some("medium") => theme::WARN,
        Some("low") => theme::REDIR,
        Some("info") => theme::FG_DIM,
        _ => theme::FG_FAINT,
    }
}

fn status_color(status: &str) -> u32 {
    match status {
        "confirmed" => theme::ORANGE,
        "false_positive" => theme::FG_FAINT,
        "fixed" => theme::OK,
        _ => theme::CYAN,
    }
}

/// `false_positive` → `False positive`.
fn label(s: &str) -> String {
    let s = s.replace('_', " ");
    let mut it = s.chars();
    match it.next() {
        Some(f) => f.to_uppercase().chain(it).collect(),
        None => String::new(),
    }
}

/// What the findings page asks the shell to do.
pub enum FindingsEvent {
    Replay(i64),
    Analyze(i64),
    /// Show a message in the corner.
    Toast(SharedString),
}

impl EventEmitter<FindingsEvent> for FindingsPage {}

pub struct FindingsPage {
    backend: BackendHandle,
    rows: Vec<FindingRow>,
    selected: Option<i64>,
    /// Ctrl/Shift-clicked findings, for bulk actions. Empty: just `selected`.
    checked: HashSet<i64>,
    req_view: Entity<EditorState>,
    error: Option<SharedString>,
    search: Entity<InputState>,
    query: String,
    reporter: Option<String>,
    /// A severity, or [`UNRATED`].
    sev_filter: Option<String>,
    status_filter: Option<String>,
    flash: Option<SharedString>,
    /// Select the first finding at the next render (needs a window).
    autoselect: bool,
    /// An AI model is configured and enabled.
    ai_ready: bool,
    /// What the AI is doing, while it works.
    ai_busy: Option<SharedString>,
    /// The latest AI triage per finding.
    triage: HashMap<i64, FindingTriage>,
    /// The AI report, shown over the detail pane while `report_open`.
    report_view: Entity<EditorState>,
    report_open: bool,
    _subs: Vec<Subscription>,
}

impl FindingsPage {
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    /// ↑/↓ through the visible findings.
    pub fn select_step(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.visible();
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        if let Some(id) = ui::step_id(&ids, self.selected, delta) {
            if let Some(row) = rows.iter().find(|r| r.id == id) {
                self.checked.clear();
                self.show(row, window, cx);
            }
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req_view = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(true)
                .searchable(true)
        });
        let report_view = cx.new(|cx| {
            EditorState::new(window, cx)
                .soft_wrap(true)
                .searchable(true)
        });
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search title, host or path"));
        let subs = vec![cx.subscribe(&search, |this, state, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.query = state.read(cx).value().to_string();
                cx.notify();
            }
        })];
        let mut this = FindingsPage {
            backend,
            rows: Vec::new(),
            selected: None,
            checked: HashSet::new(),
            req_view,
            error: None,
            search,
            query: String::new(),
            reporter: None,
            sev_filter: None,
            status_filter: None,
            flash: None,
            autoselect: true,
            ai_ready: false,
            ai_busy: None,
            triage: HashMap::new(),
            report_view,
            report_open: false,
            _subs: subs,
        };
        this.reload(cx);
        this.refresh_ai(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws
                .current()
                .await
                .ok_or_else(|| "No project selected".to_string())?;
            let args = FindingArgs {
                last: Some(1000),
                ..Default::default()
            };
            p.findings(&args).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(page) => {
                        let mut rows: Vec<FindingRow> =
                            page.items.into_iter().map(|(_, r)| r).collect();
                        rows.reverse();
                        this.rows = rows;
                        let ids: HashSet<i64> = this.rows.iter().map(|r| r.id).collect();
                        this.checked.retain(|id| ids.contains(id));
                        this.triage.retain(|id, _| ids.contains(id));
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether an AI model is usable (mirrors the service's readiness check).
    fn refresh_ai(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.ai_config()
                .await
                .map(|c| c.enabled && (!c.api_key.trim().is_empty() || !c.needs_key()))
                .unwrap_or(false)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(ready) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.ai_ready = ready;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                use corvid_service::ServiceEvent as E;
                let alive = match ev {
                    E::FindingsChanged | E::FindingCreated { .. } | E::ProjectChanged => {
                        this.update(cx, |this, cx| this.reload(cx))
                    }
                    E::AiConfigChanged => this.update(cx, |this, cx| this.refresh_ai(cx)),
                    _ => Ok(()),
                };
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn show(&mut self, row: &FindingRow, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(row.id);
        self.flash = None;
        let ws = self.backend.server.workspace.clone();
        let request_id = row.request_id;
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let r = p.request(request_id).await.ok().flatten()?;
            p.raw(r.raw_id).await.ok()
        });
        cx.spawn_in(window, async move |this, cx| {
            let text = match fut.await {
                Ok(Some(bytes)) => Arc::new(
                    corvid_core::http::display_text(&bytes, corvid_core::http::MAX_DISPLAY_BODY).0,
                ),
                _ => Arc::new("Request no longer available.".to_string()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.req_view.update(cx, |e, cx| {
                    e.set_value(text.as_str().to_string(), window, cx)
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_id(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter().find(|r| r.id == id).cloned() {
            self.show(&row, window, cx);
        }
    }

    /// A click on a row: plain selects one, Ctrl toggles, Shift selects a range.
    fn click_row(
        &mut self,
        id: i64,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.shift {
            let ids: Vec<i64> = self.visible().iter().map(|r| r.id).collect();
            let anchor = self.selected.and_then(|a| ids.iter().position(|i| *i == a));
            let target = ids.iter().position(|i| *i == id);
            if let (Some(a), Some(b)) = (anchor, target) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                self.checked.extend(ids[lo..=hi].iter().copied());
                cx.notify();
                return;
            }
        }
        if modifiers.control || modifiers.platform || modifiers.shift {
            if self.checked.is_empty() {
                if let Some(cur) = self.selected {
                    self.checked.insert(cur);
                }
            }
            if !self.checked.remove(&id) {
                self.checked.insert(id);
            }
        } else {
            self.checked.clear();
        }
        self.show_id(id, window, cx);
    }

    /// The findings a bulk action applies to: the checked ones, else the selected one.
    fn targets(&self) -> Vec<i64> {
        if self.checked.is_empty() {
            return self.selected.into_iter().collect();
        }
        let mut ids: Vec<i64> = self.checked.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// What exports and reports cover: the checked findings, else every visible one.
    fn report_ids(&self) -> Vec<i64> {
        if self.checked.is_empty() {
            self.visible().iter().map(|r| r.id).collect()
        } else {
            self.targets()
        }
    }

    /// Set severity and/or status on `ids`.
    fn set_triage(
        &mut self,
        ids: Vec<i64>,
        severity: Option<String>,
        status: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if ids.is_empty() {
            return;
        }
        let n = ids.len();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            for id in ids {
                svc.set_finding_triage(id, severity.as_deref(), status.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok::<_, String>(())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(()) => {
                        this.flash = Some(if n == 1 {
                            "Finding updated".into()
                        } else {
                            format!("{n} findings updated").into()
                        })
                    }
                    Err(e) => this.error = Some(format!("Could not update: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let svc = self.backend.service();
        let del = ids.clone();
        let fut = self.backend.call(async move {
            svc.delete_findings(Some(&del), None)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected.is_some_and(|s| ids.contains(&s)) {
                            this.selected = None;
                        }
                        this.checked.retain(|id| !ids.contains(id));
                    }
                    Err(e) => this.error = Some(format!("Could not delete: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// The plain Markdown report: saved under `<data>/exports/` or copied.
    fn export_markdown(&mut self, copy: bool, cx: &mut Context<Self>) {
        let ids = self.report_ids();
        if ids.is_empty() {
            self.flash = Some("Nothing to export".into());
            cx.notify();
            return;
        }
        let svc = self.backend.service();
        let dir = self.backend.server.workspace.data_dir.join("exports");
        let fut = self.backend.call(async move {
            let md = svc
                .findings_report(Some(ids.as_slice()))
                .await
                .map_err(|e| e.to_string())?;
            if copy {
                return Ok((md, None));
            }
            let path = save_markdown(&dir, "findings", &md)?;
            Ok::<_, String>((md, Some(path)))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((md, None)) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(md));
                        cx.emit(FindingsEvent::Toast(
                            "Findings report copied as Markdown".into(),
                        ));
                    }
                    Ok((_, Some(path))) => cx.emit(FindingsEvent::Toast(
                        format!("Report saved to {}", path.display()).into(),
                    )),
                    Err(e) => this.error = Some(format!("Export failed: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask the AI for severity / false-positive estimates on the targets.
    fn ai_triage(&mut self, cx: &mut Context<Self>) {
        let ids = self.targets();
        if ids.is_empty() || self.ai_busy.is_some() {
            return;
        }
        self.ai_busy = Some(format!("AI is triaging {} finding(s)…", ids.len()).into());
        self.error = None;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.ai_triage_findings(&ids)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.ai_busy = None;
                match r {
                    Ok(list) => {
                        let n = list.len();
                        for t in list {
                            this.triage.insert(t.finding_id, t);
                        }
                        this.flash = Some(format!("AI triaged {n} finding(s)").into());
                    }
                    Err(e) => this.error = Some(format!("AI triage failed: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Apply the AI-suggested severity to `ids` that have a triage.
    fn apply_triage(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        let mut by_sev: HashMap<String, Vec<i64>> = HashMap::new();
        for id in ids {
            if let Some(t) = self.triage.get(&id) {
                by_sev.entry(t.severity.clone()).or_default().push(id);
            }
        }
        for (sev, ids) in by_sev {
            self.set_triage(ids, Some(sev), None, cx);
        }
    }

    /// Write a report with the AI (plain Markdown without a model) and show it.
    fn ai_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.report_ids();
        if ids.is_empty() || self.ai_busy.is_some() {
            return;
        }
        self.ai_busy = Some(format!("AI is writing a report on {} finding(s)…", ids.len()).into());
        self.error = None;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.ai_report(Some(ids.as_slice()))
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update_in(cx, |this, window, cx| {
                this.ai_busy = None;
                match r {
                    Ok(md) => {
                        this.report_view
                            .update(cx, |e, cx| e.set_value(md, window, cx));
                        this.report_open = true;
                    }
                    Err(e) => this.error = Some(format!("AI report failed: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_report(&mut self, cx: &mut Context<Self>) {
        let md = self.report_view.read(cx).value().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(md));
        cx.emit(FindingsEvent::Toast("Report copied".into()));
    }

    fn save_report(&mut self, cx: &mut Context<Self>) {
        let md = self.report_view.read(cx).value().to_string();
        let dir = self.backend.server.workspace.data_dir.join("exports");
        let fut = self
            .backend
            .call(async move { save_markdown(&dir, "report", &md) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(path) => cx.emit(FindingsEvent::Toast(
                        format!("Report saved to {}", path.display()).into(),
                    )),
                    Err(e) => this.error = Some(format!("Could not save the report: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_url(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.current() else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(format!(
            "{}{}",
            row.host, row.path
        )));
        self.flash = Some("Location copied".into());
        cx.notify();
    }

    fn current(&self) -> Option<&FindingRow> {
        self.selected
            .and_then(|id| self.rows.iter().find(|r| r.id == id))
    }

    fn visible(&self) -> Vec<FindingRow> {
        let q = self.query.to_lowercase();
        self.rows
            .iter()
            .filter(|r| self.reporter.as_ref().is_none_or(|rep| &r.reporter == rep))
            .filter(|r| match self.sev_filter.as_deref() {
                None => true,
                Some(UNRATED) => r.severity.is_none(),
                Some(s) => r.severity.as_deref() == Some(s),
            })
            .filter(|r| self.status_filter.as_ref().is_none_or(|s| &r.status == s))
            .filter(|r| {
                q.is_empty()
                    || r.title.to_lowercase().contains(&q)
                    || r.host.to_lowercase().contains(&q)
                    || r.path.to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    fn reporters(&self) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = Vec::new();
        for r in &self.rows {
            match out.iter_mut().find(|(n, _)| n == &r.reporter) {
                Some((_, k)) => *k += 1,
                None => out.push((r.reporter.clone(), 1)),
            }
        }
        out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }

    fn row_el(&self, row: &FindingRow, cx: &mut Context<Self>) -> impl IntoElement {
        let id = row.id;
        let active = self.selected == Some(id);
        let checked = self.checked.contains(&id);
        let multi = !self.checked.is_empty();
        let hue = ui::hue_for(&row.reporter);
        let sev = row.severity.as_deref();
        let sevc = sev_color(sev);
        let request_id = row.request_id;
        let triaged = self.triage.contains_key(&id);
        h_flex()
            .id(("finding", id as usize))
            .pr_3()
            .gap_3()
            .items_center()
            .cursor_pointer()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .when(active || checked, |e| e.bg(theme::selection()))
            .when(!active && !checked, |e| e.hover(|s| s.bg(c(theme::BG_2))))
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                this.click_row(id, ev.modifiers(), window, cx)
            }))
            .child(
                div()
                    .w(px(3.))
                    .h(px(48.))
                    .bg(if active { c(theme::ACCENT) } else { c(sevc) }),
            )
            .when(multi, |el| {
                el.child(ui::icon(
                    if checked {
                        IconName::SquareCheck
                    } else {
                        IconName::Square
                    },
                    14.,
                    if checked {
                        theme::ACCENT
                    } else {
                        theme::FG_FAINT
                    },
                ))
            })
            .when(!multi, |el| {
                el.child(ui::icon(
                    IconName::Flag,
                    14.,
                    if sev.is_some() { sevc } else { hue },
                ))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .py_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .when_some(sev, |el, s| el.child(ui::tag(s.to_uppercase(), c(sevc))))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(row.title.clone()),
                            )
                            .when(triaged, |el| {
                                el.child(ui::icon(IconName::Sparkles, 12., theme::VIOLET))
                            })
                            .child(
                                div().flex_shrink_0().child(ui::tag(
                                    label(&row.status),
                                    c(status_color(&row.status)),
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(c(theme::FG_FAINT))
                                    .child(format!("{}{}", row.host, row.path)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(c(theme::FG_FAINT))
                                    .child(ui::time_ago(&row.created_at)),
                            ),
                    ),
            )
            .context_menu(move |menu, _, _| ui::request_menu(menu, request_id))
    }

    /// The AI's view of finding `id`, with a button to apply its severity.
    fn triage_box(
        &self,
        id: i64,
        current: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.triage.get(&id)?;
        let same = current == Some(t.severity.as_str());
        let fp = (t.false_positive_likelihood * 100.0)
            .round()
            .clamp(0.0, 100.0);
        Some(
            v_flex()
                .gap_2()
                .p_3()
                .bg(ca(theme::VIOLET, 0.06))
                .border_1()
                .border_color(ca(theme::VIOLET, 0.35))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(ui::icon(IconName::Sparkles, 13., theme::VIOLET))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("AI triage"),
                        )
                        .child(ui::tag(
                            t.severity.to_uppercase(),
                            c(sev_color(Some(t.severity.as_str()))),
                        ))
                        .child(ui::caption(format!("false positive likelihood {fp:.0}%")))
                        .child(div().flex_1())
                        .child(
                            Button::new("f-apply-ai")
                                .icon(IconName::Check)
                                .label(if same { "Applied" } else { "Apply severity" })
                                .small()
                                .ghost()
                                .disabled(same)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.apply_triage(vec![id], cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(c(theme::FG_DIM))
                        .child(t.rationale.clone()),
                )
                .into_any_element(),
        )
    }

    /// A dropdown button setting the severity or the status of finding `id`.
    fn triage_dropdown(
        &self,
        id: i64,
        status: bool,
        current: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let text = match (&current, status) {
            (Some(v), true) => format!("Status: {}", label(v)),
            (Some(v), false) => format!("Severity: {}", label(v)),
            (None, true) => "Set status".to_string(),
            (None, false) => "Set severity".to_string(),
        };
        let choices: &'static [&'static str] = if status { &STATUSES } else { &SEVERITIES };
        Button::new(if status { "f-status" } else { "f-sev" })
            .label(text)
            .icon(if status {
                IconName::ListChecks
            } else {
                IconName::Flag
            })
            .small()
            .ghost()
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for v in choices.iter().copied() {
                    let weak = weak.clone();
                    let col = if status {
                        status_color(v)
                    } else {
                        sev_color(Some(v))
                    };
                    menu = menu.item(
                        PopupMenuItem::new(label(v))
                            .icon(ui::icon(IconName::Flag, 12., col))
                            .checked(current.as_deref() == Some(v))
                            .on_click(move |_, _, cx: &mut App| {
                                let _ = weak.update(cx, |this, cx| {
                                    let value = Some(v.to_string());
                                    if status {
                                        this.set_triage(vec![id], None, value, cx);
                                    } else {
                                        this.set_triage(vec![id], value, None, cx);
                                    }
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn detail(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.report_open {
            return self.report_panel(cx);
        }
        let Some(row) = self.current() else {
            return ui::empty_state(IconName::Flag, "Select a finding", "Its description, reporter and the request it was reported on show here. Ctrl- or Shift-click to select several.").into_any_element();
        };
        let id = row.id;
        let request_id = row.request_id;
        let hue = ui::hue_for(&row.reporter);
        let sevc = sev_color(row.severity.as_deref());
        let triage = self.triage_box(id, row.severity.as_deref(), cx);
        let sev_dd = self.triage_dropdown(id, false, row.severity.clone(), cx);
        let status_dd = self.triage_dropdown(id, true, Some(row.status.clone()), cx);
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .p_4()
                    .gap_3()
                    .bg(c(theme::BG_1))
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(ui::icon_box(IconName::Flag, if row.severity.is_some() { sevc } else { hue }, 36.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(row.title.clone()))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .when_some(row.severity.clone(), |el, s| el.child(ui::tag(s.to_uppercase(), c(sevc))))
                                            .child(ui::tag(label(&row.status), c(status_color(&row.status))))
                                            .child(ui::tag(row.reporter.clone(), c(hue)))
                                            .child(ui::caption(format!("#{id} · {}", ui::time_ago(&row.created_at))))
                                            .when_some(row.dedupe_key.clone(), |el, k| el.child(ui::caption(format!("· key {k}")))),
                                    ),
                            ),
                    )
                    .child(h_flex().gap_2().items_center().child(sev_dd).child(status_dd))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .px_2()
                            .py_1()
                            .bg(c(theme::BG_2))
                            .border_1()
                            .border_color(c(theme::LINE))
                            .child(ui::icon(IconName::Globe, 12., theme::FG_DIM))
                            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().child(format!("{}{}", row.host, row.path))),
                    )
                    .when_some(row.description.clone().filter(|d| !d.trim().is_empty()), |el, d| {
                        el.child(div().text_sm().text_color(c(theme::FG_DIM)).border_l_2().border_color(ca(hue, 0.5)).pl_3().child(d))
                    })
                    .when_some(triage, |el, t| el.child(t))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("f-replay")
                                    .icon(IconName::Repeat)
                                    .label("Open in Replay")
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(FindingsEvent::Replay(request_id)))),
                            )
                            .child(
                                Button::new("f-ai")
                                    .icon(IconName::Sparkles)
                                    .label("Explain with AI")
                                    .small()
                                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(FindingsEvent::Analyze(request_id)))),
                            )
                            .child(Button::new("f-copy").icon(IconName::Copy).label("Copy location").small().ghost().on_click(cx.listener(|this, _, _, cx| this.copy_url(cx))))
                            .child(div().flex_1())
                            .when_some(self.flash.clone(), |el, f| el.child(div().text_xs().text_color(c(theme::OK)).child(f)))
                            .child(
                                Button::new("f-del")
                                    .icon(IconName::Trash)
                                    .label("Delete")
                                    .small()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let title = this.current().map(|r| r.title.clone()).unwrap_or_default();
                                        ui::confirm(window, cx, "Delete finding?", format!("\"{title}\" will be removed from this project. The request itself stays in History."), "Delete finding", move |this, _, cx| this.delete(vec![id], cx));
                                    })),
                            ),
                    ),
            )
            .child(ui::section_with(format!("Request #{request_id}"), ui::caption("as captured")))
            .child(div().flex_1().min_h_0().child(Editor::new(&self.req_view).h_full().bordered(false).readonly(true)))
            .into_any_element()
    }

    /// The AI report: an editable Markdown draft with Copy, Save and Close.
    fn report_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::icon(IconName::Sparkles, 14., theme::VIOLET))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Findings report"),
                    )
                    .child(ui::caption("Markdown · editable"))
                    .child(div().flex_1())
                    .child(
                        Button::new("rep-copy")
                            .icon(IconName::Copy)
                            .label("Copy")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| this.copy_report(cx))),
                    )
                    .child(
                        Button::new("rep-save")
                            .icon(IconName::FileDown)
                            .label("Save")
                            .small()
                            .ghost()
                            .tooltip("Save to the exports folder")
                            .on_click(cx.listener(|this, _, _, cx| this.save_report(cx))),
                    )
                    .child(
                        Button::new("rep-close")
                            .icon(IconName::X)
                            .small()
                            .ghost()
                            .tooltip("Close the report")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.report_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.report_view).h_full().bordered(false)),
            )
            .into_any_element()
    }

    /// The bar shown while several findings are selected.
    fn bulk_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.checked.len();
        let weak = cx.entity().downgrade();
        let any_triage = self.checked.iter().any(|id| self.triage.contains_key(id));
        let ai_ready = self.ai_ready;
        let busy = self.ai_busy.is_some();
        ui::toolbar()
            .bg(ca(theme::ACCENT, 0.06))
            .child(ui::icon(IconName::SquareCheck, 14., theme::ACCENT))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{n} selected")),
            )
            .child(
                Button::new("bulk-status")
                    .icon(IconName::ListChecks)
                    .label("Mark status")
                    .small()
                    .ghost()
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for st in STATUSES.iter().copied() {
                            let weak = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(label(st))
                                    .icon(ui::icon(IconName::Flag, 12., status_color(st)))
                                    .on_click(move |_, _, cx: &mut App| {
                                        let _ = weak.update(cx, |this, cx| {
                                            let ids = this.targets();
                                            this.set_triage(ids, None, Some(st.to_string()), cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                Button::new("bulk-ai")
                    .icon(IconName::Sparkles)
                    .label("AI triage")
                    .small()
                    .ghost()
                    .disabled(!ai_ready || busy)
                    .tooltip(if ai_ready {
                        "Estimate severity and false-positive likelihood with the AI"
                    } else {
                        AI_OFF
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.ai_triage(cx))),
            )
            .when(any_triage, |el| {
                el.child(
                    Button::new("bulk-apply")
                        .icon(IconName::Check)
                        .label("Apply AI severities")
                        .small()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            let ids = this.targets();
                            this.apply_triage(ids, cx);
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("bulk-del")
                    .icon(IconName::Trash)
                    .label("Delete")
                    .small()
                    .ghost()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let ids = this.targets();
                        let n = ids.len();
                        ui::confirm(
                            window,
                            cx,
                            format!("Delete {n} findings?"),
                            "They will be removed from this project. The requests stay in History.",
                            "Delete findings",
                            move |this, _, cx| this.delete(ids.clone(), cx),
                        );
                    })),
            )
            .child(
                Button::new("bulk-clear")
                    .icon(IconName::X)
                    .label("Clear")
                    .small()
                    .ghost()
                    .tooltip("Clear the selection")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.checked.clear();
                        cx.notify();
                    })),
            )
    }

    /// Severity and status filter chips.
    fn filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut chips: Vec<AnyElement> = Vec::new();
        chips.push(ui::caption("Severity").into_any_element());
        let sev = self.sev_filter.clone();
        chips.push(
            ui::chip("sev-all", "All", sev.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sev_filter = None;
                    cx.notify();
                }))
                .into_any_element(),
        );
        for (i, s) in SEVERITIES
            .iter()
            .rev()
            .copied()
            .chain(std::iter::once(UNRATED))
            .enumerate()
        {
            let n = self
                .rows
                .iter()
                .filter(|r| {
                    if s == UNRATED {
                        r.severity.is_none()
                    } else {
                        r.severity.as_deref() == Some(s)
                    }
                })
                .count();
            if n == 0 && sev.as_deref() != Some(s) {
                continue;
            }
            chips.push(
                ui::chip(
                    ("sev", i),
                    format!("{} {n}", label(s)),
                    sev.as_deref() == Some(s),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sev_filter = Some(s.to_string());
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        chips.push(
            div()
                .w(px(1.))
                .h(px(16.))
                .mx_1()
                .bg(c(theme::LINE))
                .into_any_element(),
        );
        chips.push(ui::caption("Status").into_any_element());
        let st = self.status_filter.clone();
        chips.push(
            ui::chip("st-all", "All", st.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.status_filter = None;
                    cx.notify();
                }))
                .into_any_element(),
        );
        for (i, s) in STATUSES.iter().copied().enumerate() {
            let n = self.rows.iter().filter(|r| r.status == s).count();
            chips.push(
                ui::chip(
                    ("st", i),
                    format!("{} {n}", label(s)),
                    st.as_deref() == Some(s),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.status_filter = Some(s.to_string());
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        ui::toolbar().child(
            h_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .items_center()
                .overflow_hidden()
                .children(chips),
        )
    }
}

/// Write `md` to `<dir>/<stem>-<timestamp>.md`.
fn save_markdown(
    dir: &std::path::Path,
    stem: &str,
    md: &str,
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!(
        "{stem}-{}.md",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    std::fs::write(&path, md).map_err(|e| e.to_string())?;
    Ok(path)
}

impl Render for FindingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.autoselect && self.selected.is_none() {
            if let Some(first) = self.rows.first().cloned() {
                self.autoselect = false;
                self.show(&first, window, cx);
            }
        }
        let rows = self.visible();
        let list = if self.rows.is_empty() {
            ui::empty_state(
                IconName::ShieldCheck,
                "No findings yet",
                "The passive scanner, active workflows and the AI assistant report issues here.",
            )
            .into_any_element()
        } else if rows.is_empty() {
            ui::empty_state(
                IconName::SearchX,
                "Nothing matches",
                "Clear the search or pick another reporter, severity or status.",
            )
            .into_any_element()
        } else {
            v_flex()
                .children(rows.iter().map(|r| self.row_el(r, cx)))
                .into_any_element()
        };
        let cur = self.reporter.clone();
        let mut chips =
            vec![
                ui::chip("rep-all", format!("All {}", self.rows.len()), cur.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reporter = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            ];
        for (i, (name, n)) in self.reporters().into_iter().enumerate() {
            let active = cur.as_deref() == Some(name.as_str());
            let pick = name.clone();
            chips.push(
                ui::chip(("rep", i), format!("{name} {n}"), active)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.reporter = Some(pick.clone());
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let ai_ready = self.ai_ready;
        let busy = self.ai_busy.is_some();
        let scope_hint = if self.checked.is_empty() {
            format!("the {} shown", rows.len())
        } else {
            format!("the {} selected", self.checked.len())
        };
        let weak = cx.entity().downgrade();
        let export = Button::new("f-export")
            .icon(IconName::Download)
            .label("Export")
            .small()
            .ghost()
            .tooltip(format!("Markdown report of {scope_hint}"))
            .dropdown_menu(move |menu, _, _| {
                let (save, copy) = (weak.clone(), weak.clone());
                menu.item(
                    PopupMenuItem::new("Save Markdown to exports folder")
                        .icon(IconName::FileDown)
                        .on_click(move |_, _, cx: &mut App| {
                            let _ = save.update(cx, |this, cx| this.export_markdown(false, cx));
                        }),
                )
                .item(
                    PopupMenuItem::new("Copy Markdown")
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx: &mut App| {
                            let _ = copy.update(cx, |this, cx| this.export_markdown(true, cx));
                        }),
                )
            });
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(260.)).child(Input::new(&self.search).small().prefix(ui::icon(IconName::Search, 12., theme::FG_FAINT)).cleanable(true)))
                    .child(h_flex().gap_1().flex_1().min_w_0().overflow_hidden().children(chips))
                    .child(ui::tag(format!("{} shown", rows.len()), c(theme::FG_DIM)))
                    .child(export)
                    .child(
                        Button::new("f-ai-triage")
                            .icon(IconName::Sparkles)
                            .label("AI triage")
                            .small()
                            .ghost()
                            .disabled(!ai_ready || busy || (self.selected.is_none() && self.checked.is_empty()))
                            .tooltip(if ai_ready { "Estimate severity and false-positive likelihood of the selected finding(s)" } else { AI_OFF })
                            .on_click(cx.listener(|this, _, _, cx| this.ai_triage(cx))),
                    )
                    .child(
                        Button::new("f-ai-report")
                            .icon(IconName::FileText)
                            .label("AI report")
                            .small()
                            .ghost()
                            .disabled(!ai_ready || busy)
                            .tooltip(if ai_ready { format!("Write a report on {scope_hint} with the AI") } else { AI_OFF.to_string() })
                            .on_click(cx.listener(|this, _, window, cx| this.ai_report(window, cx))),
                    ),
            )
            .child(self.filter_bar(cx))
            .when(!self.checked.is_empty(), |el| el.child(self.bulk_bar(cx)))
            .when_some(self.ai_busy.clone(), |el, msg| {
                el.child(
                    h_flex()
                        .px_3()
                        .py(px(6.))
                        .gap_2()
                        .items_center()
                        .bg(ca(theme::VIOLET, 0.08))
                        .border_b_1()
                        .border_color(c(theme::LINE))
                        .child(ui::icon(IconName::Sparkles, 13., theme::VIOLET))
                        .child(div().text_sm().text_color(c(theme::FG_DIM)).child(msg)),
                )
            })
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    ui::page_split("findings", 440., true, div().id("flist").size_full().overflow_y_scroll().child(list), self.detail(cx), cx),
                ),
            )
    }
}
