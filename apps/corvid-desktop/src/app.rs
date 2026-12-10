//! Root view: sidebar, top bar, page content, status bar.

use gpui_kit::component::command::{Command, CommandItem, CommandState};
use std::collections::VecDeque;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::command::CommandGroup;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::nav::{Page, NAV};

actions!(
    corvid_desktop,
    [
        TogglePalette,
        ToggleSidebar,
        ToggleIntercept,
        ShowShortcuts,
        GoFav1,
        GoFav2,
        GoFav3,
        GoFav4,
        GoFav5,
        GoFav6,
        GoFav7,
        GoFav8,
        GoFav9,
        NextPage,
        PrevPage,
        SendSelectedToReplay,
        SendSelectedToAutomate,
        SendSelectedToComparer,
        SendSelectedToDecoder,
        CopySelectedCurl
    ]
);

/// Pages reachable with Alt+1..9, in order.
pub const FAVOURITES: [Page; 9] = [
    Page::History,
    Page::Intercept,
    Page::Replay,
    Page::Automate,
    Page::Findings,
    Page::Dashboard,
    Page::Decoder,
    Page::Workflows,
    Page::Assistant,
];

/// Keyboard shortcuts, for the help overlay.
pub const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl K", "Command palette: jump to a page or run an action"),
    ("Ctrl B", "Collapse or expand the sidebar"),
    ("Ctrl I", "Turn intercept on or off"),
    ("Alt 1…9", "History, Intercept, Replay, Automate, Findings, Dashboard, Decoder, Workflows, AI"),
    ("Ctrl Tab", "Next page (Ctrl Shift Tab: previous)"),
    ("Ctrl R", "Send the selected request to Replay (History, Search, Intercept)"),
    ("Ctrl M", "Send the selected request to Automate"),
    ("Ctrl Shift C", "Send the selected request to Comparer"),
    ("Ctrl Shift D", "Send the selected request to Decoder"),
    ("Ctrl Shift X", "Copy the selected request as cURL"),
    ("Ctrl ↵ · Ctrl Space", "Send in Replay · Ctrl ↵ forwards in Intercept"),
    ("Ctrl /", "Show this help"),
    ("Esc", "Close an overlay"),
];

/// Seconds of traffic shown in the status-bar sparkline.
const TRAFFIC_WINDOW: usize = 40;

/// A transient message in the bottom-right corner.
struct Toast {
    id: u64,
    text: SharedString,
    icon: IconName,
    color: u32,
}

/// Where a right-clicked history request is sent.
#[derive(Clone, Copy)]
enum SendDest {
    Replay,
    Automate,
    Comparer,
    ComparerResponse,
    Decoder,
    CopyCurl,
    CopyRaw,
}
use crate::pages::{
    assistant::AssistantPage,
    automate::AutomatePage, comparer::ComparerPage, dashboard::DashboardPage, decoder::DecoderPage, environment::EnvironmentPage, exports::ExportsPage,
    files::FilesPage, filters::FiltersPage, findings::FindingsPage,
    history::{AnalyzeWithAi, CopyAsCurl, CopyRaw, HistoryPage, SendResponseToComparer, SendToAutomate, SendToComparer, SendToDecoder, SendToReplay},
    intel::IntelPage, intercept::InterceptPage, matchreplace::MatchReplacePage, oob::OobPage, paramdiscovery::ParamDiscoveryPage, plugins::PluginsPage,
    projects::ProjectsPage, replay::ReplayPage, scopes::ScopesPage, search::SearchPage, settings::SettingsPage,
    sequencer::SequencerPage, sitemap::SitemapPage, workflows::WorkflowsPage, ws_history::WsHistoryPage,
};
use crate::theme::{self, c, ca};
use crate::ui;

pub struct CorvidApp {
    backend: BackendHandle,
    page: Page,
    history: Entity<HistoryPage>,
    projects: Entity<ProjectsPage>,
    settings: Entity<SettingsPage>,
    scopes: Entity<ScopesPage>,
    filters: Entity<FiltersPage>,
    findings: Entity<FindingsPage>,
    environment: Entity<EnvironmentPage>,
    decoder: Entity<DecoderPage>,
    comparer: Entity<ComparerPage>,
    intercept: Entity<InterceptPage>,
    replay: Entity<ReplayPage>,
    sitemap: Entity<SitemapPage>,
    ws_history: Entity<WsHistoryPage>,
    files: Entity<FilesPage>,
    workflows: Entity<WorkflowsPage>,
    plugins: Entity<PluginsPage>,
    sequencer: Entity<SequencerPage>,
    dashboard: Entity<DashboardPage>,
    paramdiscovery: Entity<ParamDiscoveryPage>,
    intel: Entity<IntelPage>,
    oob: Entity<OobPage>,
    assistant: Entity<AssistantPage>,
    matchreplace: Entity<MatchReplacePage>,
    automate: Entity<AutomatePage>,
    search: Entity<SearchPage>,
    exports: Entity<ExportsPage>,
    project_name: SharedString,
    proxied: u64,
    focus_handle: FocusHandle,
    palette: Entity<CommandState>,
    palette_open: bool,
    shortcuts_open: bool,
    sidebar_collapsed: bool,
    /// Live counters shown as sidebar badges.
    held: usize,
    findings_count: i64,
    intercept_on: bool,
    /// Requests per second over the last [`TRAFFIC_WINDOW`] seconds, oldest first.
    traffic: VecDeque<u32>,
    toasts: Vec<Toast>,
    next_toast: u64,
}

/// All pages in sidebar order, for the command palette.
fn all_pages() -> Vec<Page> {
    NAV.iter().flat_map(|g| g.pages.iter().copied()).collect()
}

impl CorvidApp {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let history = cx.new(|cx| HistoryPage::new(backend.clone(), window, cx));
        let projects = cx.new(|cx| ProjectsPage::new(backend.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPage::new(backend.clone(), window, cx));
        let scopes = cx.new(|cx| ScopesPage::new(backend.clone(), window, cx));
        let filters = cx.new(|cx| FiltersPage::new(backend.clone(), window, cx));
        let findings = cx.new(|cx| FindingsPage::new(backend.clone(), window, cx));
        let environment = cx.new(|cx| EnvironmentPage::new(backend.clone(), window, cx));
        let decoder = cx.new(|cx| DecoderPage::new(window, cx));
        let comparer = cx.new(|cx| ComparerPage::new(window, cx));
        let intercept = cx.new(|cx| InterceptPage::new(backend.clone(), window, cx));
        let replay = cx.new(|cx| ReplayPage::new(backend.clone(), window, cx));
        let sitemap = cx.new(|cx| SitemapPage::new(backend.clone(), window, cx));
        let ws_history = cx.new(|cx| WsHistoryPage::new(backend.clone(), window, cx));
        let files = cx.new(|cx| FilesPage::new(backend.clone(), window, cx));
        let workflows = cx.new(|cx| WorkflowsPage::new(backend.clone(), window, cx));
        let plugins = cx.new(|cx| PluginsPage::new(backend.clone(), window, cx));
        let sequencer = cx.new(|cx| SequencerPage::new(backend.clone(), window, cx));
        let dashboard = cx.new(|cx| DashboardPage::new(backend.clone(), cx));
        let paramdiscovery = cx.new(|cx| ParamDiscoveryPage::new(backend.clone(), window, cx));
        let intel = cx.new(|cx| IntelPage::new(backend.clone(), window, cx));
        let oob = cx.new(|cx| OobPage::new(backend.clone(), window, cx));
        let assistant = cx.new(|cx| AssistantPage::new(backend.clone(), window, cx));
        let matchreplace = cx.new(|cx| MatchReplacePage::new(backend.clone(), window, cx));
        let automate = cx.new(|cx| AutomatePage::new(backend.clone(), window, cx));
        let search = cx.new(|cx| SearchPage::new(backend.clone(), window, cx));
        let exports = cx.new(|cx| ExportsPage::new(backend.clone(), window, cx));
        let palette = cx.new(|cx| CommandState::new(window, cx));
        let focus_handle = cx.focus_handle();

        cx.subscribe(&dashboard, |this, _, ev: &crate::pages::dashboard::DashboardEvent, cx| {
            use crate::pages::dashboard::DashboardEvent as D;
            match ev {
                D::Go(page) => this.go(*page, cx),
                D::Replay(id) => this.replay_request(*id, cx),
            }
        })
        .detach();

        cx.subscribe_in(&findings, window, |this, _, ev: &crate::pages::findings::FindingsEvent, window, cx| {
            use crate::pages::findings::FindingsEvent as F;
            match ev {
                F::Replay(id) => this.replay_request(*id, cx),
                F::Analyze(id) => {
                    this.page = Page::Assistant;
                    this.assistant.update(cx, |a, cx| a.analyze_request_id(*id, window, cx));
                    cx.notify();
                }
            }
        })
        .detach();

        cx.subscribe_in(&intel, window, |this, _, ev: &crate::pages::intel::IntelEvent, window, cx| {
            use crate::pages::intel::IntelEvent as I;
            match ev {
                I::Replay(id) => this.replay_request(*id, cx),
                I::Analyze(id) => {
                    this.page = Page::Assistant;
                    this.assistant.update(cx, |a, cx| a.analyze_request_id(*id, window, cx));
                    cx.notify();
                }
                I::OpenedReplay(msg) => {
                    this.page = Page::Replay;
                    this.toast(msg.clone(), IconName::Repeat, theme::OK, cx);
                }
                I::Toast(msg) => this.toast(msg.clone(), IconName::Copy, theme::OK, cx),
            }
        })
        .detach();

        // Keep the top bar's project name in sync and history fresh after a switch.
        cx.subscribe(&projects, |this, _, _: &crate::pages::projects::ProjectChanged, cx| {
            this.refresh_project(cx);
            this.history.update(cx, |h, cx| h.reload(cx));
        })
        .detach();

        let page = std::env::var("CORVID_PAGE").ok().and_then(|s| Page::from_key(&s)).unwrap_or(Page::History);
        let mut this = CorvidApp {
            backend,
            page,
            history,
            projects,
            settings,
            scopes,
            filters,
            findings,
            environment,
            decoder,
            comparer,
            intercept,
            replay,
            sitemap,
            ws_history,
            files,
            workflows,
            plugins,
            sequencer,
            dashboard,
            paramdiscovery,
            intel,
            oob,
            assistant,
            matchreplace,
            automate,
            search,
            exports,
            project_name: "".into(),
            proxied: 0,
            focus_handle,
            palette,
            palette_open: false,
            shortcuts_open: false,
            sidebar_collapsed: false,
            held: 0,
            findings_count: 0,
            intercept_on: false,
            traffic: std::iter::repeat_n(0, TRAFFIC_WINDOW).collect(),
            toasts: Vec::new(),
            next_toast: 0,
        };
        this.refresh_project(cx);
        this.count_traffic(cx);
        this.refresh_counts(cx);
        this.watch_service(cx);
        this.tick(cx);
        window.focus(&this.focus_handle, cx);
        this
    }

    fn refresh_project(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            ws.project_info(&p.id).await.ok().map(|i| i.name)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(name)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.project_name = name.into();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn count_traffic(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                if matches!(ev, corvid_proxy::Event::RequestCreated { .. })
                    && this
                        .update(cx, |this, cx| {
                            this.proxied += 1;
                            if let Some(last) = this.traffic.back_mut() {
                                *last += 1;
                            }
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Re-read the badge counters (held messages, findings, intercept state).
    fn refresh_counts(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let held = svc.intercept.list().len();
            let on = svc.intercept_running().await.unwrap_or(false);
            let findings = match svc.project().await {
                Ok(p) => p.findings(&corvid_store::FindingArgs { first: Some(0), ..Default::default() }).await.map(|pg| pg.count).unwrap_or(0),
                Err(_) => 0,
            };
            (held, on, findings)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((held, on, findings)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.held = held;
                    this.intercept_on = on;
                    this.findings_count = findings;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Keep the badges live.
    fn watch_service(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                use corvid_service::ServiceEvent as E;
                let relevant = matches!(
                    ev,
                    E::InterceptQueueChanged | E::InterceptOptionsChanged | E::FindingCreated { .. } | E::FindingsChanged | E::ProjectChanged
                );
                if relevant && this.update(cx, |this, cx| this.refresh_counts(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Advance the traffic sparkline once a second.
    fn tick(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let alive = this.update(cx, |this, cx| {
                this.traffic.pop_front();
                this.traffic.push_back(0);
                cx.notify();
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Show a short message in the corner for a few seconds.
    pub fn toast(&mut self, text: impl Into<SharedString>, icon: IconName, color: u32, cx: &mut Context<Self>) {
        let id = self.next_toast;
        self.next_toast += 1;
        self.toasts.push(Toast { id, text: text.into(), icon, color });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(2600)).await;
            let _ = this.update(cx, |this, cx| {
                this.toasts.retain(|t| t.id != id);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    /// Cycle through the Alt+1..9 pages; from any other page, start at the first.
    fn cycle_page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = FAVOURITES.len();
        let next = match FAVOURITES.iter().position(|p| *p == self.page) {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None => 0,
        };
        self.go(FAVOURITES[next], cx);
    }

    /// The history request selected on the current page, for keyboard shortcuts.
    fn selected_request(&self, cx: &App) -> Option<i64> {
        match self.page {
            Page::History => self.history.read(cx).selected_id(),
            Page::Search => self.search.read(cx).selected_id(),
            _ => None,
        }
    }

    /// Keyboard "send to": route the selected request instead of the right-clicked one.
    fn send_selected(&mut self, dest: SendDest, cx: &mut Context<Self>) {
        if matches!(dest, SendDest::Replay) && self.page == Page::Intercept {
            self.replay_intercepted(cx);
            return;
        }
        let Some(id) = self.selected_request(cx) else {
            self.toast("Select a request in History or Search first", IconName::Info, theme::WARN, cx);
            return;
        };
        match dest {
            SendDest::Replay => self.replay_request(id, cx),
            _ => self.send_raw(id, dest, cx),
        }
    }

    /// Clone the selected intercepted request (with any edits) into a new Replay session.
    fn replay_intercepted(&mut self, cx: &mut Context<Self>) {
        let Some((raw, connection)) = self.intercept.read(cx).selected_raw(cx) else {
            self.toast("Select an intercepted request first", IconName::Info, theme::WARN, cx);
            return;
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_replay_session(corvid_service::replay::RequestSource::Raw { raw, connection }, None, None).await.map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(_) => {
                    this.page = Page::Replay;
                    this.toast("Intercepted request sent to Replay", IconName::Repeat, theme::OK, cx);
                }
                Err(e) => this.toast(format!("Replay failed: {e}"), IconName::Info, theme::ERR, cx),
            });
        })
        .detach();
    }

    fn toggle_intercept(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let on = !self.intercept_on;
        let fut = self.backend.call(async move { svc.set_intercept_running(on).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => {
                    this.intercept_on = on;
                    let (msg, icon, col) = if on {
                        ("Intercept is on: matching requests will be held", IconName::Hand, theme::ACCENT)
                    } else {
                        ("Intercept is off: held requests were released", IconName::Play, theme::OK)
                    };
                    this.toast(msg, icon, col, cx);
                }
                Err(e) => this.toast(format!("Intercept: {e}"), IconName::TriangleAlert, theme::ERR, cx),
            });
        })
        .detach();
    }

    /// Badge text for a page in the sidebar, if it has one.
    fn badge(&self, page: Page) -> Option<(String, u32)> {
        match page {
            Page::History if self.proxied > 0 => Some((compact(self.proxied as i64), theme::FG_DIM)),
            Page::Intercept if self.held > 0 => Some((self.held.to_string(), theme::ACCENT)),
            Page::Intercept if self.intercept_on => Some(("ON".into(), theme::ACCENT)),
            Page::Findings if self.findings_count > 0 => Some((compact(self.findings_count), theme::ERR)),
            _ => None,
        }
    }

    fn nav_item(&self, page: Page, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.page == page;
        let collapsed = self.sidebar_collapsed;
        let badge = self.badge(page);
        h_flex()
            .id(SharedString::from(format!("nav-{page:?}")))
            .h(px(30.))
            .mx_2()
            .gap_2()
            .items_center()
            .when(collapsed, |el| el.justify_center())
            .when(!collapsed, |el| el.px_2())
            .cursor_pointer()
            .border_l_2()
            .border_color(if active { c(theme::ACCENT) } else { ca(theme::ACCENT, 0.0) })
            .when(active, |el| el.bg(ca(theme::ACCENT, 0.10)))
            .when(!active, |el| el.hover(|s| s.bg(c(theme::BG_2))))
            .on_click(cx.listener(move |this, _, _, cx| this.go(page, cx)))
            .child(ui::icon(page.icon(), 15., if active { theme::ACCENT } else { theme::FG_DIM }))
            .when(!collapsed, |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_sm()
                        .text_color(c(if active { theme::FG } else { 0xb4b9c4 }))
                        .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                        .child(page.label()),
                )
                .when_some(badge.clone(), |el, (text, col)| {
                    el.child(div().px(px(5.)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(col)).bg(ca(col, 0.14)).child(text))
                })
            })
            .when(collapsed && badge.is_some(), |el| el.relative().child(div().absolute().top(px(5.)).right(px(6.)).size(px(6.)).bg(c(theme::ACCENT))))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let collapsed = self.sidebar_collapsed;
        let groups: Vec<AnyElement> = NAV
            .iter()
            .map(|g| {
                v_flex()
                    .pb_2()
                    .when(!collapsed, |el| {
                        el.child(div().px_4().pt_2().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(c(theme::FG_FAINT)).child(g.label.to_uppercase()))
                    })
                    .when(collapsed, |el| el.child(div().mx_3().my_1().h(px(1.)).bg(c(theme::LINE))))
                    .children(g.pages.iter().map(|&p| self.nav_item(p, cx).into_any_element()))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w(px(if collapsed { 56. } else { 216. }))
            .h_full()
            .flex_shrink_0()
            .bg(c(theme::BG_1))
            .border_r_1()
            .border_color(c(theme::LINE))
            .child(
                h_flex()
                    .h(px(52.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .when(collapsed, |el| el.justify_center())
                    .border_b_1()
                    .border_color(c(theme::LINE))
                    .child(
                        img(std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, include_bytes!("../assets/corvid-64.png").to_vec())))
                            .size(px(28.))
                            .flex_none(),
                    )
                    .when(!collapsed, |el| {
                        el.child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::BOLD).text_color(c(theme::FG)).child("Corvid"))
                                .child(div().text_xs().text_color(c(theme::FG_FAINT)).child(format!("v{} · AI proxy", corvid_server::VERSION))),
                        )
                    }),
            )
            .child(div().id("nav-scroll").flex_1().min_h_0().overflow_y_scroll().pt_1().children(groups))
            .child(
                h_flex()
                    .id("collapse")
                    .h(px(34.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .when(collapsed, |el| el.justify_center())
                    .border_t_1()
                    .border_color(c(theme::LINE))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(theme::BG_2)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_collapsed = !this.sidebar_collapsed;
                        cx.notify();
                    }))
                    .child(ui::icon(if collapsed { IconName::PanelLeftOpen } else { IconName::PanelLeftClose }, 15., theme::FG_DIM))
                    .when(!collapsed, |el| el.child(div().flex_1().text_xs().text_color(c(theme::FG_DIM)).child("Collapse")).child(ui::kbd("Ctrl B"))),
            )
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page;
        let on = self.intercept_on;
        h_flex()
            .h(px(52.))
            .px_4()
            .gap_3()
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(c(theme::LINE))
            .bg(c(theme::BG_1))
            .child(ui::icon_box(page.icon(), theme::ACCENT, 30.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(self.project_name.clone())
                            .child(ui::icon(IconName::ChevronRight, 11., theme::FG_FAINT))
                            .child(page.group())
                            .child(ui::icon(IconName::ChevronRight, 11., theme::FG_FAINT))
                            .child(div().text_color(c(theme::FG)).font_weight(FontWeight::SEMIBOLD).text_sm().child(page.label())),
                    )
                    .child(div().text_xs().text_color(c(theme::FG_DIM)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(page.description())),
            )
            .child(
                h_flex()
                    .id("intercept-pill")
                    .h(px(28.))
                    .px_2()
                    .gap(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if on { ca(theme::ACCENT, 0.6) } else { c(theme::LINE) })
                    .bg(if on { ca(theme::ACCENT, 0.12) } else { c(theme::BG_2) })
                    .hover(|s| s.bg(c(theme::BG_3)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_intercept(cx)))
                    .child(ui::icon(if on { IconName::Hand } else { IconName::Play }, 13., if on { theme::ACCENT } else { theme::OK }))
                    .child(div().text_xs().text_color(c(theme::FG)).child(if on { "Intercept on" } else { "Passthrough" }))
                    .when(self.held > 0, |el| el.child(div().px_1().text_xs().text_color(c(theme::ACCENT_FG)).bg(c(theme::ACCENT)).child(self.held.to_string()))),
            )
            .child(
                h_flex()
                    .id("palette-btn")
                    .h(px(28.))
                    .w(px(210.))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(c(theme::LINE))
                    .bg(c(theme::BG))
                    .hover(|s| s.border_color(c(theme::FG_FAINT)))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
                    .child(ui::icon(IconName::Search, 13., theme::FG_FAINT))
                    .child(div().flex_1().text_xs().text_color(c(theme::FG_FAINT)).child("Jump to or run…"))
                    .child(ui::kbd("Ctrl K")),
            )
            .child(
                div()
                    .id("help-btn")
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(c(theme::LINE))
                    .hover(|s| s.bg(c(theme::BG_3)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.shortcuts_open = !this.shortcuts_open;
                        cx.notify();
                    }))
                    .child(ui::icon(IconName::Keyboard, 14., theme::FG_DIM)),
            )
    }

    fn status_bar(&self) -> impl IntoElement {
        let addr = self.backend.listen();
        let values: Vec<u32> = self.traffic.iter().copied().collect();
        let rate: u32 = values.iter().rev().take(5).sum();
        let sep = || div().w(px(1.)).h(px(12.)).bg(c(theme::LINE));
        h_flex()
            .h(px(26.))
            .px_3()
            .gap_3()
            .flex_shrink_0()
            .items_center()
            .text_xs()
            .bg(c(theme::BG_1))
            .border_t_1()
            .border_color(c(theme::LINE))
            .text_color(c(theme::FG_DIM))
            .child(h_flex().gap(px(6.)).items_center().child(div().size(px(7.)).bg(c(theme::OK))).child(div().text_color(c(theme::FG)).child(format!("Proxy {addr}"))))
            .child(sep())
            .child(div().w(px(120.)).child(ui::sparkline(&values, theme::ACCENT, 14.)))
            .child(div().child(format!("{:.1} req/s", rate as f32 / 5.0)))
            .child(sep())
            .child(div().child(format!("{} this session", self.proxied)))
            .when(self.held > 0, |el| el.child(sep()).child(div().text_color(c(theme::ACCENT)).child(format!("{} held", self.held))))
            .when(self.findings_count > 0, |el| el.child(sep()).child(div().text_color(c(theme::ERR)).child(format!("{} findings", self.findings_count))))
            .child(div().flex_1())
            .child(h_flex().gap_1().items_center().child(ui::icon(IconName::FolderKanban, 11., theme::FG_FAINT)).child(self.project_name.clone()))
            .child(sep())
            .child(div().text_color(c(theme::FG_FAINT)).child(format!("Corvid {}", corvid_server::VERSION)))
    }

    fn content(&self) -> AnyElement {
        match self.page {
            Page::Dashboard => self.dashboard.clone().into_any_element(),
            Page::History => self.history.clone().into_any_element(),
            Page::Projects => self.projects.clone().into_any_element(),
            Page::Settings => self.settings.clone().into_any_element(),
            Page::Scopes => self.scopes.clone().into_any_element(),
            Page::Filters => self.filters.clone().into_any_element(),
            Page::Findings => self.findings.clone().into_any_element(),
            Page::Environment => self.environment.clone().into_any_element(),
            Page::Decoder => self.decoder.clone().into_any_element(),
            Page::Comparer => self.comparer.clone().into_any_element(),
            Page::Sequencer => self.sequencer.clone().into_any_element(),
            Page::ParamDiscovery => self.paramdiscovery.clone().into_any_element(),
            Page::Oob => self.oob.clone().into_any_element(),
            Page::Assistant => self.assistant.clone().into_any_element(),
            Page::Intel => self.intel.clone().into_any_element(),
            Page::Intercept => self.intercept.clone().into_any_element(),
            Page::Replay => self.replay.clone().into_any_element(),
            Page::Sitemap => self.sitemap.clone().into_any_element(),
            Page::WsHistory => self.ws_history.clone().into_any_element(),
            Page::Files => self.files.clone().into_any_element(),
            Page::Workflows => self.workflows.clone().into_any_element(),
            Page::Plugins => self.plugins.clone().into_any_element(),
            Page::MatchReplace => self.matchreplace.clone().into_any_element(),
            Page::Automate => self.automate.clone().into_any_element(),
            Page::Search => self.search.clone().into_any_element(),
            Page::Exports => self.exports.clone().into_any_element(),
        }
    }

    /// Route the right-clicked history request to another page or the clipboard.
    fn send_to(&mut self, dest: SendDest, cx: &mut Context<Self>) {
        let Some(id) = self.history.read(cx).context_target(cx) else { return };
        if matches!(dest, SendDest::Replay) {
            self.replay_request(id, cx);
            return;
        }
        self.send_raw(id, dest, cx);
    }

    /// Clone a history request into a new Replay session and show it.
    fn replay_request(&mut self, id: i64, cx: &mut Context<Self>) {
        {
            let svc = self.backend.service();
            let fut = self.backend.call(async move {
                svc.create_replay_session(corvid_service::replay::RequestSource::History(id), None, None).await.map_err(|e| e.to_string())
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(_)) = fut.await {
                    let _ = this.update(cx, |this, cx| {
                        this.page = Page::Replay;
                        this.toast(format!("Request {id} sent to Replay"), IconName::Repeat, theme::OK, cx);
                    });
                }
            })
            .detach();
        }
    }

    /// Route a request's raw bytes to Comparer/Decoder or the clipboard.
    fn send_raw(&mut self, id: i64, dest: SendDest, cx: &mut Context<Self>) {
        // These need the request's raw bytes (and metadata for cURL).
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let r = p.request(id).await.ok().flatten()?;
            // Comparing responses needs the response; requests without one send nothing.
            let raw = if matches!(dest, SendDest::ComparerResponse) {
                p.raw(r.response.as_ref()?.raw_id).await.ok()?
            } else {
                p.raw(r.raw_id).await.ok()?
            };
            Some((r.host, r.port as u16, r.is_tls, raw))
        });
        cx.spawn(async move |this, cx| {
            let Some((host, port, tls, raw)) = fut.await.ok().flatten() else { return };
            let _ = this.update(cx, |this, cx| {
                let text = String::from_utf8_lossy(&raw).to_string();
                match dest {
                    SendDest::Replay => {}
                    SendDest::Automate => {
                        let connection = corvid_service::model::Connection { host, port, is_tls: tls, sni: None };
                        this.automate.update(cx, |a, cx| a.new_from_request(raw, connection, cx));
                        this.page = Page::Automate;
                        this.toast(format!("Request {id} sent to Automate"), IconName::Zap, theme::OK, cx);
                    }
                    SendDest::Comparer | SendDest::ComparerResponse => {
                        let (text, _) = corvid_core::http::display_text(&raw, corvid_core::http::MAX_DISPLAY_BODY);
                        this.comparer.update(cx, |c, cx| c.send(text, cx));
                        this.page = Page::Comparer;
                    }
                    SendDest::Decoder => {
                        this.decoder.update(cx, |d, cx| d.send_input(text, cx));
                        this.page = Page::Decoder;
                    }
                    SendDest::CopyCurl => {
                        let curl = corvid_core::http::to_curl(&raw, &host, port, tls);
                        cx.write_to_clipboard(ClipboardItem::new_string(curl));
                        this.toast("Copied as cURL", IconName::Copy, theme::OK, cx);
                    }
                    SendDest::CopyRaw => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        this.toast("Copied the raw request", IconName::Copy, theme::OK, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Send the right-clicked history request to the AI Assistant and analyze it.
    fn analyze_with_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.history.read(cx).context_target(cx) else { return };
        self.page = Page::Assistant;
        self.assistant.update(cx, |a, cx| a.analyze_request_id(id, window, cx));
        cx.notify();
    }

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = !self.palette_open;
        if self.palette_open {
            self.palette.update(cx, |s, cx| s.focus(window, cx));
        } else {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// The Ctrl/Cmd-K command palette: pages first, then actions.
    fn palette_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = all_pages();
        let page_items = pages.iter().map(|p| CommandItem::new().label(p.label()).icon(ui::icon(p.icon(), 14., theme::FG_DIM)).keywords([p.group(), p.description()]));
        let on = self.intercept_on;
        let actions = vec![
            CommandItem::new().label(if on { "Turn intercept off" } else { "Turn intercept on" }).icon(ui::icon(IconName::Hand, 14., theme::ACCENT)).action(Box::new(ToggleIntercept)),
            CommandItem::new()
                .label(if self.sidebar_collapsed { "Expand sidebar" } else { "Collapse sidebar" })
                .icon(ui::icon(IconName::PanelLeftClose, 14., theme::FG_DIM))
                .action(Box::new(ToggleSidebar)),
            CommandItem::new().label("Send selected request to Replay").icon(ui::icon(IconName::Repeat, 14., theme::FG_DIM)).action(Box::new(SendSelectedToReplay)),
            CommandItem::new().label("Send selected request to Automate").icon(ui::icon(IconName::Zap, 14., theme::FG_DIM)).action(Box::new(SendSelectedToAutomate)),
            CommandItem::new().label("Copy selected request as cURL").icon(ui::icon(IconName::Copy, 14., theme::FG_DIM)).action(Box::new(CopySelectedCurl)),
            CommandItem::new().label("Keyboard shortcuts").icon(ui::icon(IconName::Keyboard, 14., theme::FG_DIM)).action(Box::new(ShowShortcuts)),
        ];
        let view = cx.entity();
        let nav_pages = pages.clone();
        let cancel_view = view.clone();
        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(110.))
            .bg(hsla(0., 0., 0., 0.6))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_palette(window, cx)))
            .child(
                v_flex()
                    .w(px(600.))
                    .max_h(px(500.))
                    .bg(c(theme::BG_1))
                    .border_1()
                    .border_color(c(theme::LINE))
                    .border_t_2()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Command::new(&self.palette)
                            .placeholder("Jump to a page or run an action…")
                            .searchable(true)
                            .filterable(true)
                            .group(CommandGroup::new().label("Pages").items(page_items))
                            .group(CommandGroup::new().label("Actions").items(actions))
                            .on_confirm(move |path, window, cx| {
                                view.update(cx, |this, cx| {
                                    if path.section == 0 {
                                        if let Some(&page) = nav_pages.get(path.row) {
                                            this.page = page;
                                        }
                                    }
                                    this.palette_open = false;
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                });
                            })
                            .on_cancel(move |window, cx| {
                                cancel_view.update(cx, |this, cx| this.close_palette(window, cx));
                            }),
                    )
                    .child(
                        h_flex()
                            .h(px(28.))
                            .px_3()
                            .gap_3()
                            .items_center()
                            .border_t_1()
                            .border_color(c(theme::LINE))
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(h_flex().gap_1().child(ui::kbd("↑↓")).child("move"))
                            .child(h_flex().gap_1().child(ui::kbd("Enter")).child("open"))
                            .child(h_flex().gap_1().child(ui::kbd("Esc")).child("close")),
                    ),
            )
    }

    /// The keyboard-shortcut help card.
    fn shortcuts_overlay(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.6))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.shortcuts_open = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .w(px(560.))
                    .bg(c(theme::BG_1))
                    .border_1()
                    .border_color(c(theme::LINE))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .gap_3()
                            .items_center()
                            .border_b_1()
                            .border_color(c(theme::LINE))
                            .child(ui::icon_box(IconName::Keyboard, theme::ACCENT, 30.))
                            .child(v_flex().child(div().font_weight(FontWeight::SEMIBOLD).child("Keyboard shortcuts")).child(ui::caption("Work without leaving the keyboard"))),
                    )
                    .child(v_flex().p_2().children(SHORTCUTS.iter().map(|(k, d)| {
                        h_flex()
                            .px_2()
                            .py(px(7.))
                            .gap_3()
                            .items_center()
                            .border_b_1()
                            .border_color(c(theme::LINE_SOFT))
                            .child(div().w(px(90.)).child(ui::kbd(*k)))
                            .child(div().flex_1().text_sm().text_color(c(theme::FG_DIM)).child(*d))
                    }))),
            )
    }

    fn toasts(&self) -> impl IntoElement {
        v_flex().absolute().right(px(16.)).bottom(px(40.)).gap_2().items_end().children(self.toasts.iter().map(|t| {
            h_flex()
                .max_w(px(420.))
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .bg(c(theme::BG_2))
                .border_1()
                .border_color(c(theme::LINE))
                .border_l_2()
                .child(ui::icon(t.icon, 14., t.color))
                .child(div().text_sm().text_color(c(theme::FG)).child(t.text.clone()))
        }))
    }
}

/// 1234 -> "1.2k".
fn compact(n: i64) -> String {
    if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

impl Render for CorvidApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .key_context("corvid")
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| this.toggle_palette(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.sidebar_collapsed = !this.sidebar_collapsed;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleIntercept, _, cx| this.toggle_intercept(cx)))
            .on_action(cx.listener(|this, _: &ShowShortcuts, _, cx| {
                this.shortcuts_open = !this.shortcuts_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &GoFav1, _, cx| this.go(FAVOURITES[0], cx)))
            .on_action(cx.listener(|this, _: &GoFav2, _, cx| this.go(FAVOURITES[1], cx)))
            .on_action(cx.listener(|this, _: &GoFav3, _, cx| this.go(FAVOURITES[2], cx)))
            .on_action(cx.listener(|this, _: &GoFav4, _, cx| this.go(FAVOURITES[3], cx)))
            .on_action(cx.listener(|this, _: &GoFav5, _, cx| this.go(FAVOURITES[4], cx)))
            .on_action(cx.listener(|this, _: &GoFav6, _, cx| this.go(FAVOURITES[5], cx)))
            .on_action(cx.listener(|this, _: &GoFav7, _, cx| this.go(FAVOURITES[6], cx)))
            .on_action(cx.listener(|this, _: &GoFav8, _, cx| this.go(FAVOURITES[7], cx)))
            .on_action(cx.listener(|this, _: &GoFav9, _, cx| this.go(FAVOURITES[8], cx)))
            .on_action(cx.listener(|this, _: &SendToReplay, _, cx| this.send_to(SendDest::Replay, cx)))
            .on_action(cx.listener(|this, _: &SendToAutomate, _, cx| this.send_to(SendDest::Automate, cx)))
            .on_action(cx.listener(|this, _: &NextPage, _, cx| this.cycle_page(true, cx)))
            .on_action(cx.listener(|this, _: &PrevPage, _, cx| this.cycle_page(false, cx)))
            .on_action(cx.listener(|this, _: &SendSelectedToReplay, _, cx| this.send_selected(SendDest::Replay, cx)))
            .on_action(cx.listener(|this, _: &SendSelectedToAutomate, _, cx| this.send_selected(SendDest::Automate, cx)))
            .on_action(cx.listener(|this, _: &SendSelectedToComparer, _, cx| this.send_selected(SendDest::Comparer, cx)))
            .on_action(cx.listener(|this, _: &SendSelectedToDecoder, _, cx| this.send_selected(SendDest::Decoder, cx)))
            .on_action(cx.listener(|this, _: &CopySelectedCurl, _, cx| this.send_selected(SendDest::CopyCurl, cx)))
            .on_action(cx.listener(|this, _: &SendToComparer, _, cx| this.send_to(SendDest::Comparer, cx)))
            .on_action(cx.listener(|this, _: &SendResponseToComparer, _, cx| this.send_to(SendDest::ComparerResponse, cx)))
            .on_action(cx.listener(|this, _: &SendToDecoder, _, cx| this.send_to(SendDest::Decoder, cx)))
            .on_action(cx.listener(|this, _: &AnalyzeWithAi, window, cx| this.analyze_with_ai(window, cx)))
            .on_action(cx.listener(|this, _: &CopyAsCurl, _, cx| this.send_to(SendDest::CopyCurl, cx)))
            .on_action(cx.listener(|this, _: &CopyRaw, _, cx| this.send_to(SendDest::CopyRaw, cx)))
            .size_full()
            .relative()
            .child(
                h_flex()
                    .size_full()
                    .bg(c(theme::BG))
                    .text_color(c(theme::FG))
                    .child(self.sidebar(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .child(self.top_bar(cx))
                            .child(div().flex_1().min_h_0().child(self.content()))
                            .child(self.status_bar()),
                    ),
            )
            .child(self.toasts())
            .when(self.shortcuts_open, |el| el.child(self.shortcuts_overlay(cx)))
            .when(self.palette_open, |el| el.child(self.palette_overlay(cx)))
    }
}

/// Receive from a broadcast channel, skipping over lag.
pub async fn recv<T: Clone>(rx: &mut tokio::sync::broadcast::Receiver<T>) -> Result<T, ()> {
    loop {
        match rx.recv().await {
            Ok(v) => return Ok(v),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return Err(()),
        }
    }
}
