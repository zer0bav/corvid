//! HTTP History: live table of proxied requests with an HTTPQL filter and a
//! request/response detail split.


use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use corvid_store::{PageArgs, RequestRow};

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c};
use crate::ui;
use gpui_kit::assets::IconName;

const PAGE: i64 = 2000;

/// One-click HTTPQL filters shown above the table.
const QUICK_FILTERS: [(&str, &str); 9] = [
    ("All", ""),
    ("2xx", "resp.code.gte:200 AND resp.code.lt:300"),
    ("3xx", "resp.code.gte:300 AND resp.code.lt:400"),
    ("4xx", "resp.code.gte:400 AND resp.code.lt:500"),
    ("5xx", "resp.code.gte:500"),
    ("POST", r#"req.method.eq:"POST""#),
    ("API", r#"req.path.cont:"/api""#),
    ("Slow > 1s", "resp.roundtrip.gte:1000"),
    ("Plain HTTP", "req.tls.eq:false"),
];

// Right-click row actions. Handled by `CorvidApp` at the window root, which owns every
// page and the backend; the target row is whatever the menu was opened on.
actions!(corvid_history, [SendToReplay, SendToAutomate, SendToComparer, SendResponseToComparer, SendToDecoder, AnalyzeWithAi, CopyAsCurl, CopyRaw]);

fn presets(_: &str) -> Option<String> {
    None
}

pub struct HistoryDelegate {
    /// Newest first.
    pub rows: Vec<RequestRow>,
    columns: Vec<Column>,
    /// Request id of the row the context menu was last opened on.
    menu_row: Option<i64>,
}

impl HistoryDelegate {
    fn new() -> Self {
        let col = |k: &'static str, n: &'static str, w: f32| Column::new(k, n).width(px(w));
        HistoryDelegate {
            rows: Vec::new(),
            menu_row: None,
            columns: vec![
                col("id", "ID", 64.),
                col("host", "Host", 180.),
                col("method", "Method", 76.),
                col("path", "Path", 320.),
                col("query", "Query", 140.),
                col("status", "Status", 70.),
                col("length", "Length", 84.),
                col("rtt", "RTT", 76.),
                col("ext", "Ext", 56.),
                col("source", "Source", 100.),
                col("created", "Created", 140.),
            ],
        }
    }
}

fn human_bytes(n: i64) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{:.1} KB", n as f64 / 1024.),
        n => format!("{:.1} MB", n as f64 / 1048576.),
    }
}

fn short_time(stored: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(stored)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

impl TableDelegate for HistoryDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }
    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }
    fn render_td(&mut self, row_ix: usize, col_ix: usize, _: &mut Window, _: &mut Context<TableState<Self>>) -> impl IntoElement {
        let Some(r) = self.rows.get(row_ix) else { return div() };
        let code = r.response.as_ref().map(|s| s.status_code);
        let cell = |text: String| div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(text);
        let dim = |text: String| cell(text).text_color(c(theme::FG_DIM));
        match col_ix {
            0 => dim(r.id.to_string()).text_color(c(theme::FG_FAINT)),
            1 => h_flex()
                .gap_1()
                .items_center()
                .overflow_hidden()
                .child(ui::icon(if r.is_tls { IconName::Lock } else { IconName::LockOpen }, 11., if r.is_tls { theme::OK } else { theme::FG_FAINT }))
                .child(cell(r.host.clone())),
            2 => ui::method_badge(&r.method),
            3 => {
                let edited = r.alteration != "NONE" || r.edited;
                h_flex()
                    .gap_1()
                    .items_center()
                    .overflow_hidden()
                    .when(r.annotation.as_deref().is_some_and(|a| !a.is_empty()), |el| el.child(ui::icon(IconName::StickyNote, 11., theme::ACCENT)))
                    .when(edited, |el| el.child(ui::icon(IconName::Pencil, 11., theme::VIOLET)))
                    .child(cell(r.path.clone()))
            }
            4 => dim(r.query.clone()),
            5 => match code {
                Some(_) => div().child(ui::status_badge(code)),
                None => dim("…".into()),
            },
            6 => cell(r.response.as_ref().map(|s| human_bytes(s.length)).unwrap_or_default()),
            7 => {
                let ms = r.response.as_ref().map(|s| s.roundtrip_time);
                let col = match ms {
                    Some(ms) if ms >= 1000 => theme::ERR,
                    Some(ms) if ms >= 300 => theme::WARN,
                    _ => theme::FG_DIM,
                };
                cell(ms.map(|m| format!("{m} ms")).unwrap_or_default()).text_color(c(col))
            }
            8 => dim(r.file_extension.clone()),
            9 => {
                let col = match r.source.as_str() {
                    "REPLAY" => theme::CYAN,
                    "AUTOMATE" => theme::VIOLET,
                    "WORKFLOW" => theme::PINK,
                    "INTERCEPT" => theme::ACCENT,
                    _ => theme::FG_DIM,
                };
                div().child(ui::tag(r.source.to_lowercase(), c(col)))
            }
            _ => dim(short_time(&r.created_at)),
        }
    }

    fn context_menu(&mut self, row_ix: usize, menu: PopupMenu, _: &mut Window, _: &mut Context<TableState<Self>>) -> PopupMenu {
        self.menu_row = self.rows.get(row_ix).map(|r| r.id);
        menu.menu("Send to Replay   Ctrl+R", Box::new(SendToReplay))
            .menu("Send to Automate   Ctrl+M", Box::new(SendToAutomate))
            .menu("Send request to Comparer   Ctrl+Shift+C", Box::new(SendToComparer))
            .menu("Send response to Comparer", Box::new(SendResponseToComparer))
            .menu("Send to Decoder   Ctrl+Shift+D", Box::new(SendToDecoder))
            .separator()
            .menu("Analyze with AI", Box::new(AnalyzeWithAi))
            .separator()
            .menu("Copy as cURL   Ctrl+Shift+X", Box::new(CopyAsCurl))
            .menu("Copy raw", Box::new(CopyRaw))
    }
}

pub struct HistoryPage {
    backend: BackendHandle,
    filter: Entity<InputState>,
    table: Entity<TableState<HistoryDelegate>>,
    req_detail: Entity<MessageDetail>,
    resp_detail: Entity<MessageDetail>,
    applied: String,
    error: Option<SharedString>,
    count: i64,
    selected: Option<RequestRow>,
    note: Entity<InputState>,
    /// Note text queued for the note input, applied in `render` (needs a window).
    pending_note: Option<String>,
    note_status: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl HistoryPage {
    /// Request id of the selected row, for the root's keyboard shortcuts.
    pub fn selected_id(&self) -> Option<i64> {
        self.selected.as_ref().map(|r| r.id)
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("HTTPQL filter, e.g. req.host.cont:\"api\" AND resp.code.gte:400"));
        let table = cx.new(|cx| TableState::new(HistoryDelegate::new(), window, cx).col_movable(true).col_resizable(true));
        let req_detail = cx.new(|cx| MessageDetail::new(true, window, cx));
        let resp_detail = cx.new(|cx| MessageDetail::new(false, window, cx));
        let note = cx.new(|cx| InputState::new(window, cx).placeholder("Add a note for this request…"));

        let subs = vec![
            cx.subscribe_in(&filter, window, |this, state, ev: &InputEvent, _, cx| {
                let value = state.read(cx).value().to_string();
                let cleared = matches!(ev, InputEvent::Change) && value.trim().is_empty() && !this.applied.is_empty();
                if matches!(ev, InputEvent::PressEnter { .. }) || cleared {
                    this.applied = value;
                    this.reload(cx);
                }
            }),
            cx.subscribe_in(&table, window, |this, table, ev: &TableEvent, _, cx| {
                if let TableEvent::SelectRow(ix) = ev {
                    let row = table.read(cx).delegate().rows.get(*ix).cloned();
                    if let Some(row) = row {
                        this.show(row, cx);
                    }
                }
            }),
        ];

        let mut this = HistoryPage {
            backend,
            filter,
            table,
            req_detail,
            resp_detail,
            applied: String::new(),
            error: None,
            count: 0,
            selected: None,
            note,
            pending_note: None,
            note_status: None,
            _subs: subs,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    /// The request id the row context menu was opened on, for `CorvidApp`'s send-to handlers.
    pub fn context_target(&self, cx: &App) -> Option<i64> {
        self.table.read(cx).delegate().menu_row
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let filter = self.applied.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await.ok_or_else(|| "No project selected".to_string())?;
            let args = PageArgs { last: Some(PAGE), filter: (!filter.trim().is_empty()).then_some(filter), ..Default::default() };
            p.requests(&args, &presets).await.map_err(|e| match e {
                corvid_store::Error::Httpql(e) => format!("Invalid HTTPQL query: {e}"),
                e => e.to_string(),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(page) => {
                        this.error = None;
                        this.count = page.count;
                        let mut rows: Vec<RequestRow> = page.items.into_iter().map(|(_, r)| r).collect();
                        rows.reverse();
                        this.table.update(cx, |t, cx| {
                            t.delegate_mut().rows = rows;
                            t.refresh(cx);
                        });
                    }
                    Err(e) => {
                        this.error = Some(e.into());
                        this.count = 0;
                        this.table.update(cx, |t, cx| {
                            t.delegate_mut().rows.clear();
                            t.refresh(cx);
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Apply proxy events to the table as they happen.
    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.events();
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                let (project_id, request_id, is_new) = match ev {
                    corvid_proxy::Event::RequestCreated { project_id, request_id } => (project_id, request_id, true),
                    corvid_proxy::Event::ResponseCreated { project_id, request_id, .. } => (project_id, request_id, false),
                };
                let Ok(filter) = this.read_with(cx, |this, _| this.applied.clone()) else { break };
                let ws = backend.server.workspace.clone();
                let fetched = backend
                    .call(async move {
                        let p = ws.current().await.filter(|p| p.id == project_id)?;
                        if !filter.trim().is_empty() && !p.request_matches(request_id, &filter, &presets).await.ok()? {
                            return None;
                        }
                        p.request(request_id).await.ok().flatten()
                    })
                    .await;
                let Ok(Some(row)) = fetched else { continue };
                let alive = this.update(cx, |this, cx| {
                    let mut new_row = false;
                    this.table.update(cx, |t, cx| {
                        let rows = &mut t.delegate_mut().rows;
                        match rows.iter_mut().find(|r| r.id == row.id) {
                            Some(existing) => *existing = row.clone(),
                            None => {
                                rows.insert(0, row.clone());
                                new_row = true;
                            }
                        }
                        t.refresh(cx);
                    });
                    if new_row && is_new {
                        this.count += 1;
                    }
                    if this.selected.as_ref().is_some_and(|s| s.id == row.id) {
                        this.show(row.clone(), cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Put `q` in the filter box and apply it.
    fn apply_filter(&mut self, q: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |s, cx| s.set_value(q.clone(), window, cx));
        self.applied = q;
        self.reload(cx);
    }

    fn save_note(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.as_ref().map(|r| r.id) else { return };
        let text = self.note.read(cx).value().to_string();
        let note = (!text.is_empty()).then(|| text.clone());
        if let Some(sel) = self.selected.as_mut() {
            sel.annotation = note.clone();
        }
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await.ok_or_else(|| "No project selected".to_string())?;
            p.set_request_note(id, note.as_deref()).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.note_status = Some(if r.is_ok() { "Note saved".into() } else { "Could not save note".into() });
                cx.notify();
            });
        })
        .detach();
    }

    fn show(&mut self, row: RequestRow, cx: &mut Context<Self>) {
        self.pending_note = Some(row.annotation.clone().unwrap_or_default());
        self.note_status = None;
        self.selected = Some(row.clone());
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let req = p.raw(row.raw_id).await.ok()?;
            let resp = match &row.response {
                Some(s) => p.raw(s.raw_id).await.ok(),
                None => None,
            };
            Some((req, resp))
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some((req, resp))) = fut.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.req_detail.update(cx, |d, cx| d.set_raw(req, cx));
                this.resp_detail.update(cx, |d, cx| match resp {
                    Some(bytes) => d.set_raw(bytes, cx),
                    None => d.clear(cx),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn note_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(36.))
            .px_3()
            .gap_2()
            .items_center()
            .bg(c(theme::BG_1))
            .border_t_1()
            .border_color(c(theme::LINE))
            .child(div().text_xs().text_color(c(theme::FG_DIM)).child("Note"))
            .child(div().flex_1().child(Input::new(&self.note).small()))
            .when_some(self.note_status.clone(), |el, s| el.child(div().text_xs().text_color(c(theme::OK)).child(s)))
            .child(Button::new("save-note").label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save_note(cx))))
    }

    fn detail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let row = self.selected.as_ref();
        let url = row.map(|r| format!("{}://{}:{}{}", if r.is_tls { "https" } else { "http" }, r.host, r.port, r.path)).unwrap_or_default();
        let method = row.map(|r| r.method.clone()).unwrap_or_default();
        let resp = row.and_then(|r| r.response.clone());
        let code = resp.as_ref().map(|s| s.status_code);
        let header = |title: &'static str, extra: AnyElement| {
            h_flex()
                .h(px(34.))
                .px_3()
                .gap_3()
                .items_center()
                .bg(c(theme::BG_1))
                .border_b_1()
                .border_color(c(theme::LINE))
                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG_DIM)).child(title.to_uppercase()))
                .child(extra)
        };
        let req_extra = h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(ui::method_badge(&method).w_auto())
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_sm().child(url))
            .into_any_element();
        let resp_extra = h_flex()
            .gap_2()
            .items_center()
            .child(ui::status_badge(code))
            .when_some(resp.as_ref(), |el, r| {
                el.child(ui::caption(human_bytes(r.length))).child(ui::caption("·")).child(ui::caption(format!("{} ms", r.roundtrip_time)))
            })
            .into_any_element();
        h_resizable("history-detail")
            .child(
                resizable_panel().child(
                    v_flex()
                        .size_full()
                        .border_r_1()
                        .border_color(cx.theme().border)
                        .child(header("Request", req_extra))
                        .child(div().flex_1().min_h_0().child(self.req_detail.clone()))
                        .child(self.note_bar(cx)),
                ),
            )
            .child(
                resizable_panel().child(
                    v_flex()
                        .size_full()
                        .child(header("Response", resp_extra))
                        .child(div().flex_1().min_h_0().child(self.resp_detail.clone())),
                ),
            )
    }
}

impl Render for HistoryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(note) = self.pending_note.take() {
            self.note.update(cx, |s, cx| s.set_value(note, window, cx));
        }
        let applied = self.applied.trim().to_string();
        let chips = QUICK_FILTERS.iter().enumerate().map(|(i, (label, q))| {
            let active = applied == *q;
            let q = q.to_string();
            ui::chip(("qf", i), *label, active).on_click(cx.listener(move |this, _, window, cx| this.apply_filter(q.clone(), window, cx)))
        });
        let toolbar = v_flex()
            .bg(c(theme::BG_1))
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .items_center()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.filter)
                                .prefix(ui::icon(IconName::Search, 14., theme::FG_DIM))
                                .cleanable(true),
                        ),
                    )
                    .child(ui::tag(format!("{} requests", self.count), c(theme::FG_DIM)))
                    .child(
                        Button::new("hist-refresh")
                            .icon(IconName::RefreshCw)
                            .ghost()
                            .small()
                            .tooltip("Reload")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .child(
                h_flex()
                    .px_2()
                    .pb_2()
                    .gap_1()
                    .flex_wrap()
                    .items_center()
                    .child(ui::icon(IconName::ListFilter, 12., theme::FG_FAINT))
                    .children(chips)
                    .child(div().flex_1())
                    .child(ui::caption("Enter applies · right-click a row for actions")),
            );

        let table = div().size_full().child(DataTable::new(&self.table).stripe(false).bordered(false));

        v_flex()
            .size_full()
            .child(toolbar)
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("history-split")
                        .child(resizable_panel().size(px(460.)).child(table))
                        .when(self.selected.is_some(), |g| g.child(resizable_panel().child(self.detail(cx)))),
                ),
            )
    }
}
