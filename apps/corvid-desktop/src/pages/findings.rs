//! Findings: issues reported against a request, by the scanner or by hand.

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;
use corvid_store::{FindingArgs, FindingRow};

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c, ca};
use crate::ui;

/// What the findings page asks the shell to do.
pub enum FindingsEvent {
    Replay(i64),
    Analyze(i64),
}

impl EventEmitter<FindingsEvent> for FindingsPage {}

pub struct FindingsPage {
    backend: BackendHandle,
    rows: Vec<FindingRow>,
    selected: Option<i64>,
    req_view: Entity<EditorState>,
    error: Option<SharedString>,
    search: Entity<InputState>,
    query: String,
    reporter: Option<String>,
    flash: Option<SharedString>,
    /// Select the first finding at the next render (needs a window).
    autoselect: bool,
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
                self.show(row, window, cx);
            }
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req_view = cx.new(|cx| EditorState::new(window, cx).line_number(true).soft_wrap(true).searchable(true));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search title, host or path"));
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
            req_view,
            error: None,
            search,
            query: String::new(),
            reporter: None,
            flash: None,
            autoselect: true,
            _subs: subs,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await.ok_or_else(|| "No project selected".to_string())?;
            let args = FindingArgs { last: Some(1000), ..Default::default() };
            p.findings(&args).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(page) => {
                        let mut rows: Vec<FindingRow> = page.items.into_iter().map(|(_, r)| r).collect();
                        rows.reverse();
                        this.rows = rows;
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
                if matches!(ev, corvid_service::ServiceEvent::FindingsChanged | corvid_service::ServiceEvent::FindingCreated { .. })
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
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
                Ok(Some(bytes)) => Arc::new(corvid_core::http::display_text(&bytes, corvid_core::http::MAX_DISPLAY_BODY).0),
                _ => Arc::new("Request no longer available.".to_string()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.req_view.update(cx, |e, cx| e.set_value(text.as_str().to_string(), window, cx));
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.delete_findings(Some(&[id]), None).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.selected = None;
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not delete the finding: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn copy_url(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.current() else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(format!("{}{}", row.host, row.path)));
        self.flash = Some("Location copied".into());
        cx.notify();
    }

    fn current(&self) -> Option<&FindingRow> {
        self.selected.and_then(|id| self.rows.iter().find(|r| r.id == id))
    }

    fn visible(&self) -> Vec<FindingRow> {
        let q = self.query.to_lowercase();
        self.rows
            .iter()
            .filter(|r| self.reporter.as_ref().is_none_or(|rep| &r.reporter == rep))
            .filter(|r| q.is_empty() || r.title.to_lowercase().contains(&q) || r.host.to_lowercase().contains(&q) || r.path.to_lowercase().contains(&q))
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
        let hue = ui::hue_for(&row.reporter);
        let rowc = row.clone();
        let request_id = row.request_id;
        h_flex()
            .id(("finding", id as usize))
            .pr_3()
            .gap_3()
            .items_center()
            .cursor_pointer()
            .border_b_1()
            .border_color(c(theme::LINE_SOFT))
            .when(active, |e| e.bg(theme::selection()))
            .when(!active, |e| e.hover(|s| s.bg(c(theme::BG_2))))
            .on_click(cx.listener(move |this, _, window, cx| this.show(&rowc, window, cx)))
            .child(div().w(px(3.)).h(px(48.)).bg(if active { c(theme::ACCENT) } else { c(hue) }))
            .child(ui::icon(IconName::Flag, 14., hue))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .py_2()
                    .child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().font_weight(FontWeight::MEDIUM).child(row.title.clone()))
                    .child(
                        div()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(format!("{}{}", row.host, row.path)),
                    ),
            )
            .child(
                v_flex()
                    .items_end()
                    .gap_1()
                    .child(ui::tag(row.reporter.clone(), c(hue)))
                    .child(ui::caption(ui::time_ago(&row.created_at))),
            )
            .context_menu(move |menu, _, _| ui::request_menu(menu, request_id))
    }

    fn detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.current() else {
            return ui::empty_state(IconName::Flag, "Select a finding", "Its description, reporter and the request it was reported on show here.").into_any_element();
        };
        let id = row.id;
        let request_id = row.request_id;
        let hue = ui::hue_for(&row.reporter);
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
                            .child(ui::icon_box(IconName::Flag, hue, 36.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(row.title.clone()))
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(ui::tag(row.reporter.clone(), c(hue)))
                                            .child(ui::caption(format!("#{id} · {}", ui::time_ago(&row.created_at))))
                                            .when_some(row.dedupe_key.clone(), |el, k| el.child(ui::caption(format!("· key {k}")))),
                                    ),
                            ),
                    )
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
                                        ui::confirm(window, cx, "Delete finding?", format!("\"{title}\" will be removed from this project. The request itself stays in History."), "Delete finding", move |this, _, cx| this.delete(id, cx));
                                    })),
                            ),
                    ),
            )
            .child(ui::section_with(format!("Request #{request_id}"), ui::caption("as captured")))
            .child(div().flex_1().min_h_0().child(Editor::new(&self.req_view).h_full().bordered(false).readonly(true)))
            .into_any_element()
    }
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
            ui::empty_state(IconName::ShieldCheck, "No findings yet", "The passive scanner, active workflows and the AI assistant report issues here.").into_any_element()
        } else if rows.is_empty() {
            ui::empty_state(IconName::SearchX, "Nothing matches", "Clear the search or pick another reporter.").into_any_element()
        } else {
            v_flex().children(rows.iter().map(|r| self.row_el(r, cx))).into_any_element()
        };
        let cur = self.reporter.clone();
        let mut chips = vec![ui::chip("rep-all", format!("All {}", self.rows.len()), cur.is_none())
            .on_click(cx.listener(|this, _, _, cx| {
                this.reporter = None;
                cx.notify();
            }))
            .into_any_element()];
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
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(260.)).child(Input::new(&self.search).small().prefix(ui::icon(IconName::Search, 12., theme::FG_FAINT)).cleanable(true)))
                    .child(h_flex().gap_1().flex_1().min_w_0().overflow_hidden().children(chips))
                    .child(ui::tag(format!("{} shown", rows.len()), c(theme::FG_DIM))),
            )
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    ui::page_split("findings", 440., true, div().id("flist").size_full().overflow_y_scroll().child(list), self.detail(cx), cx),
                ),
            )
    }
}
