//! Search: raw full-text search across request and response bytes.

use corvid_store::{PageArgs, RequestRow};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, status_color};
use crate::ui;

fn presets(_: &str) -> Option<String> {
    None
}

pub struct SearchPage {
    backend: BackendHandle,
    query: Entity<InputState>,
    rows: Vec<RequestRow>,
    selected: Option<i64>,
    req_detail: Entity<MessageDetail>,
    resp_detail: Entity<MessageDetail>,
    searched: bool,
    error: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl SearchPage {
    /// History request id of the selected result, for the root's keyboard shortcuts.
    /// The search box, for `/`.
    pub fn search_input(&self) -> Entity<InputState> {
        self.query.clone()
    }

    pub fn selected_id(&self) -> Option<i64> {
        self.selected
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx
            .new(|cx| InputState::new(window, cx).placeholder("Search request & response bytes…"));
        let req_detail = cx.new(|cx| MessageDetail::new(true, window, cx));
        let resp_detail = cx.new(|cx| MessageDetail::new(false, window, cx));
        let subs = vec![
            cx.subscribe_in(&query, window, |this, state, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let term = state.read(cx).value().to_string();
                    this.run(term, cx);
                }
            }),
        ];
        SearchPage {
            backend,
            query,
            rows: Vec::new(),
            selected: None,
            req_detail,
            resp_detail,
            searched: false,
            error: None,
            _subs: subs,
        }
    }

    fn run(&mut self, term: String, cx: &mut Context<Self>) {
        let term = term.trim().to_string();
        if term.is_empty() {
            self.rows.clear();
            self.searched = false;
            cx.notify();
            return;
        }
        let escaped = term.replace('\\', "\\\\").replace('"', "\\\"");
        let filter = format!("req.raw.cont:\"{escaped}\" OR resp.raw.cont:\"{escaped}\"");
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws
                .current()
                .await
                .ok_or_else(|| "No project selected".to_string())?;
            let args = PageArgs {
                last: Some(500),
                filter: Some(filter),
                ..Default::default()
            };
            p.requests(&args, &presets).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.searched = true;
                match r {
                    Ok(page) => {
                        let mut rows: Vec<RequestRow> =
                            page.items.into_iter().map(|(_, r)| r).collect();
                        rows.reverse();
                        this.rows = rows;
                        this.error = None;
                    }
                    Err(e) => {
                        this.error = Some(e.into());
                        this.rows.clear();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show(&mut self, row: RequestRow, cx: &mut Context<Self>) {
        self.selected = Some(row.id);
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
            let Ok(Some((req, resp))) = fut.await else {
                return;
            };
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

    fn results(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.searched {
            return ui::empty_state(
                IconName::Search,
                "Search stored traffic",
                "Type a term and press Enter. Request and response bytes are searched.",
            )
            .into_any_element();
        }
        if self.rows.is_empty() {
            return ui::empty_state(
                IconName::SearchX,
                "No matches",
                "Try a shorter term, or check the current project.",
            )
            .into_any_element();
        }
        let rows = self.rows.iter().map(|r| {
            let row = r.clone();
            let id = r.id;
            let active = self.selected == Some(id);
            let code = r.response.as_ref().map(|s| s.status_code);
            h_flex()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .border_b_1()
                .id(("search-row", id as usize))
                .border_color(c(theme::LINE_SOFT))
                .when(active, |e| e.bg(theme::selection()))
                .when(!active, |e| e.hover(|s| s.bg(c(theme::BG_2))))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.show(row.clone(), cx)),
                )
                .context_menu(move |menu, _, _| ui::request_menu(menu, id))
                .child(ui::method_badge(&r.method).w(px(52.)))
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(format!("{}{}", r.host, r.path)),
                )
                .child(
                    div()
                        .w(px(44.))
                        .text_xs()
                        .text_color(status_color(code))
                        .child(code.map(|c| c.to_string()).unwrap_or_default()),
                )
        });
        v_flex().size_full().children(rows).into_any_element()
    }
}

impl Render for SearchPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.query)
                                .prefix(ui::icon(IconName::Search, 13., theme::FG_FAINT))
                                .cleanable(true),
                        ),
                    )
                    .when(self.searched, |el| {
                        el.child(
                            div()
                                .text_color(c(theme::FG_DIM))
                                .child(format!("{} matches", self.rows.len())),
                        )
                    }),
            )
            .child(ui::error_banner(&self.error))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("search-split")
                        .child(
                            resizable_panel().size(px(380.)).child(
                                div()
                                    .id("srlist")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .border_r_1()
                                    .border_color(c(theme::LINE))
                                    .child(self.results(cx)),
                            ),
                        )
                        .when(self.selected.is_some(), |g| {
                            g.child(
                                resizable_panel().child(
                                    h_flex()
                                        .size_full()
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .border_r_1()
                                                .border_color(c(theme::LINE))
                                                .child(ui::section("Request"))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_h_0()
                                                        .child(self.req_detail.clone()),
                                                ),
                                        )
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(ui::section("Response"))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_h_0()
                                                        .child(self.resp_detail.clone()),
                                                ),
                                        ),
                                ),
                            )
                        }),
                ),
            )
    }
}
