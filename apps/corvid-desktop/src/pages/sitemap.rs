//! Sitemap: the tree of hosts, directories and endpoints seen in traffic.

use std::collections::{HashMap, HashSet};

use corvid_service::sitemap::{Entry, EntryKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

actions!(corvid_sitemap, [TreeUp, TreeDown, TreeLeft, TreeRight]);

pub struct SitemapPage {
    backend: BackendHandle,
    roots: Vec<Entry>,
    children: HashMap<String, Vec<Entry>>,
    expanded: HashSet<String>,
    selected: Option<String>,
    /// The request shown in the detail panes: the selected node's, if it has one.
    shown_request: Option<i64>,
    req_detail: Entity<MessageDetail>,
    resp_detail: Entity<MessageDetail>,
    /// Filters the loaded tree by label, host or path.
    filter: Entity<InputState>,
    /// The tree's own focus, for arrow-key navigation.
    focus: FocusHandle,
    /// Scopes, for "Add host to scope" in the context menu: (id, name).
    scopes: Vec<(i64, String)>,
    flash: Option<SharedString>,
    /// Bumped when the project changes, so late results for the old one are dropped.
    generation: u64,
    /// A root reload is in flight; `reload_again` queues one more after it.
    reloading: bool,
    reload_again: bool,
    _subs: Vec<Subscription>,
}

/// An arrow key in the tree.
#[derive(Clone, Copy)]
enum Nav {
    Up,
    Down,
    Left,
    Right,
}

impl SitemapPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req_detail = cx.new(|cx| MessageDetail::new(true, window, cx));
        let resp_detail = cx.new(|cx| MessageDetail::new(false, window, cx));
        let (filter, filter_sub) = ui::search_input("Filter hosts and paths", window, cx);
        let mut this = SitemapPage {
            backend,
            roots: Vec::new(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: None,
            shown_request: None,
            req_detail,
            resp_detail,
            filter,
            focus: cx.focus_handle(),
            scopes: Vec::new(),
            flash: None,
            generation: 0,
            reloading: false,
            reload_again: false,
            _subs: vec![filter_sub],
        };
        this.reload(cx);
        this.reload_scopes(cx);
        this.listen(cx);
        this.listen_scopes(cx);
        this
    }

    /// The tree's focus, so the arrow keys work as soon as the page is shown.
    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The filter box, for `/`.
    pub fn search_input(&self) -> Entity<InputState> {
        self.filter.clone()
    }

    fn reload_scopes(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.scopes()
                .await
                .map(|v| {
                    v.into_iter()
                        .map(|s| (s.id, s.data.name))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            if let Ok(list) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.scopes = list;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn listen_scopes(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                use corvid_service::ServiceEvent as E;
                let alive = match ev {
                    E::ScopesChanged => this.update(cx, |this, cx| this.reload_scopes(cx)),
                    E::ProjectChanged => this.update(cx, |this, cx| {
                        this.reload_scopes(cx);
                        this.project_changed(cx);
                    }),
                    _ => Ok(()),
                };
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Add `host` to the allowlist of scope `scope_id`, or create a new scope for it.
    fn add_host_to_scope(&mut self, scope_id: Option<i64>, host: String, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let h = host.clone();
        let fut = self.backend.call(async move {
            match scope_id {
                Some(id) => {
                    let mut scope = match svc.scope(id).await {
                        Ok(Some(s)) => s.data,
                        Ok(None) => return Err("The scope no longer exists".to_string()),
                        Err(e) => return Err(e.to_string()),
                    };
                    if scope.allowlist.iter().any(|t| t.eq_ignore_ascii_case(&h)) {
                        return Ok(format!("{h} is already in \"{}\"", scope.name));
                    }
                    scope.allowlist.push(h.clone());
                    let name = scope.name.clone();
                    svc.save_scope(Some(id), scope)
                        .await
                        .map(|_| format!("Added {h} to \"{name}\""))
                        .map_err(|e| e.to_string())
                }
                None => {
                    let scope = corvid_service::Scope {
                        name: h.clone(),
                        allowlist: vec![h.clone()],
                        denylist: Vec::new(),
                    };
                    svc.save_scope(None, scope)
                        .await
                        .map(|_| format!("Created scope \"{h}\""))
                        .map_err(|e| e.to_string())
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.flash = Some(match r {
                    Ok(msg) => msg.into(),
                    Err(e) => format!("Scope not updated: {e}").into(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Another project was opened: forget the old tree and load the new one.
    fn project_changed(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.roots.clear();
        self.children.clear();
        self.expanded.clear();
        self.selected = None;
        self.clear_detail(cx);
        self.reload(cx);
    }

    fn clear_detail(&mut self, cx: &mut Context<Self>) {
        self.shown_request = None;
        self.req_detail.update(cx, |d, cx| d.clear(cx));
        self.resp_detail.update(cx, |d, cx| d.clear(cx));
        cx.notify();
    }

    /// Reload the roots and the children of every expanded node. Only one reload runs
    /// at a time; calls meanwhile queue a single follow-up.
    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.reloading {
            self.reload_again = true;
            return;
        }
        self.reloading = true;
        let generation = self.generation;
        let open: Vec<String> = self.expanded.iter().cloned().collect();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let roots = svc.sitemap_roots(None).await.map_err(|e| e.to_string())?;
            let mut kids = HashMap::new();
            for id in open {
                if let Ok(list) = svc.sitemap_children(&id, false).await {
                    kids.insert(id, list);
                }
            }
            Ok::<_, String>((roots, kids))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.reloading = false;
                if generation == this.generation {
                    if let Ok((roots, kids)) = r {
                        // Keep expanded only the nodes that still exist.
                        let ids: HashSet<&str> = roots
                            .iter()
                            .chain(kids.values().flatten())
                            .map(|e| e.id.as_str())
                            .collect();
                        this.expanded.retain(|id| ids.contains(id.as_str()));
                        this.roots = roots;
                        this.children = kids;
                        cx.notify();
                    }
                }
                if std::mem::take(&mut this.reload_again) || generation != this.generation {
                    this.reload(cx);
                }
            });
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                if matches!(ev, corvid_proxy::Event::ResponseCreated { .. }) {
                    let alive = this.update(cx, |this, cx| this.reload(cx));
                    if alive.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn toggle(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        let id = entry.id.clone();
        if self.expanded.contains(&id) {
            self.expanded.remove(&id);
            cx.notify();
            return;
        }
        self.expanded.insert(id.clone());
        if !self.children.contains_key(&id) {
            let svc = self.backend.service();
            let key = id.clone();
            let fut = self.backend.call(async move {
                svc.sitemap_children(&key, false)
                    .await
                    .map_err(|e| e.to_string())
            });
            let generation = self.generation;
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(kids)) = fut.await {
                    let _ = this.update(cx, |this, cx| {
                        if generation == this.generation {
                            this.children.insert(id, kids);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn show_request(&mut self, request_id: i64, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let r = p.request(request_id).await.ok().flatten()?;
            let req = p.raw(r.raw_id).await.ok()?;
            let resp = match &r.response {
                Some(s) => p.raw(s.raw_id).await.ok(),
                None => None,
            };
            Some((req, resp))
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                // Ignore a late result for a node the user already left.
                if this.shown_request != Some(request_id) {
                    return;
                }
                if let Some((req, resp)) = got {
                    this.req_detail.update(cx, |d, cx| d.set_raw(req, cx));
                    this.resp_detail.update(cx, |d, cx| match resp {
                        Some(bytes) => d.set_raw(bytes, cx),
                        None => d.clear(cx),
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Whether `e` or any loaded descendant matches the filter query.
    fn subtree_matches(&self, e: &Entry, q: &str) -> bool {
        ui::matches_query(q, &[&e.label, &e.host, &e.path])
            || self
                .children
                .get(&e.id)
                .is_some_and(|kids| kids.iter().any(|k| self.subtree_matches(k, q)))
    }

    fn flatten(&self, out: &mut Vec<(usize, Entry)>, entries: &[Entry], depth: usize, q: &str) {
        for e in entries {
            if !q.is_empty() && !self.subtree_matches(e, q) {
                continue;
            }
            out.push((depth, e.clone()));
            if self.expanded.contains(&e.id) {
                if let Some(kids) = self.children.get(&e.id) {
                    self.flatten(out, kids, depth + 1, q);
                }
            }
        }
    }

    /// The rows as drawn: (depth, entry), filtered and expanded.
    fn visible(&self, cx: &App) -> Vec<(usize, Entry)> {
        let q = self.filter.read(cx).value().trim().to_string();
        let mut flat = Vec::new();
        self.flatten(&mut flat, &self.roots, 0, &q);
        flat
    }

    /// Select a row: show its request, if any, or clear the detail panes.
    fn select_entry(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        self.selected = Some(entry.id.clone());
        match entry.request_id {
            Some(rid) => {
                self.shown_request = Some(rid);
                self.show_request(rid, cx);
            }
            None => self.clear_detail(cx),
        }
        cx.notify();
    }

    /// A click on a row: select it and open or close it.
    fn click(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.select_entry(entry, cx);
        if entry.has_descendants && entry.kind != EntryKind::Request {
            self.toggle(entry, cx);
        }
    }

    /// Arrow keys: ↑/↓ move, → opens (then steps into), ← closes (then goes to the parent).
    fn nav(&mut self, dir: Nav, cx: &mut Context<Self>) {
        let flat = self.visible(cx);
        if flat.is_empty() {
            return;
        }
        let pos = self
            .selected
            .as_ref()
            .and_then(|id| flat.iter().position(|(_, e)| &e.id == id));
        let Some(pos) = pos else {
            let first = flat[0].1.clone();
            self.select_entry(&first, cx);
            return;
        };
        let (depth, cur) = flat[pos].clone();
        let expandable = cur.has_descendants && cur.kind != EntryKind::Request;
        let open = self.expanded.contains(&cur.id);
        match dir {
            Nav::Up => {
                if pos > 0 {
                    let e = flat[pos - 1].1.clone();
                    self.select_entry(&e, cx);
                }
            }
            Nav::Down => {
                if pos + 1 < flat.len() {
                    let e = flat[pos + 1].1.clone();
                    self.select_entry(&e, cx);
                }
            }
            Nav::Right => {
                if expandable && !open {
                    self.toggle(&cur, cx);
                } else if open {
                    if let Some((d, e)) = flat.get(pos + 1) {
                        if *d == depth + 1 {
                            let e = e.clone();
                            self.select_entry(&e, cx);
                        }
                    }
                }
            }
            Nav::Left => {
                if expandable && open {
                    self.toggle(&cur, cx);
                } else if let Some(parent) = cur
                    .parent_id
                    .as_ref()
                    .and_then(|pid| flat.iter().find(|(_, e)| &e.id == pid))
                    .map(|(_, e)| e.clone())
                {
                    self.select_entry(&parent, cx);
                }
            }
        }
    }

    fn tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let flat = self.visible(cx);
        if flat.is_empty() {
            return v_flex().size_full().child(ui::empty_state(
                IconName::SearchX,
                "Nothing matches",
                "Only loaded nodes are searched: expand a host to search inside it.",
            ));
        }
        let weak = cx.entity().downgrade();
        let rows = flat.into_iter().enumerate().map(|(ix, (depth, e))| {
            let is_req = e.kind == EntryKind::Request;
            let open = self.expanded.contains(&e.id);
            let selected = self.selected.as_deref() == Some(e.id.as_str());
            let kind_icon = match e.kind {
                EntryKind::Domain => IconName::Globe,
                EntryKind::Directory if open => IconName::FolderOpen,
                EntryKind::Directory => IconName::Folder,
                EntryKind::Request => IconName::FileText,
            };
            let chevron = if is_req || !e.has_descendants {
                None
            } else if open {
                Some(IconName::ChevronDown)
            } else {
                Some(IconName::ChevronRight)
            };
            let status = e.status;
            let request_id = e.request_id;
            let host = e.host.clone();
            let scopes = self.scopes.clone();
            let weak = weak.clone();
            let entry = e.clone();
            h_flex()
                .id(("sm-node", ix))
                .px_2()
                .py(px(3.))
                .gap_2()
                .items_center()
                .cursor_pointer()
                .when(selected, |x| x.bg(ca(theme::ACCENT, 0.10)))
                .hover(|x| x.bg(c(theme::BG_2)))
                .pl(px(8. + depth as f32 * 14.))
                .on_click(cx.listener(move |this, _, window, cx| this.click(&entry, window, cx)))
                .child(
                    div()
                        .w(px(12.))
                        .flex_shrink_0()
                        .when_some(chevron, |d, ch| d.child(ui::icon(ch, 12., theme::FG_FAINT))),
                )
                .child(ui::icon(
                    kind_icon,
                    13.,
                    if is_req {
                        theme::FG_FAINT
                    } else {
                        theme::FG_DIM
                    },
                ))
                .when_some(e.method.clone(), |x, m| x.child(ui::method_badge(&m)))
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(e.label.clone()),
                )
                .when(is_req, |x| x.child(ui::status_badge(status)))
                .when(!is_req, |x| x.child(ui::caption(e.count.to_string())))
                .context_menu(move |menu, _, _| {
                    let mut menu = match request_id {
                        Some(rid) => ui::request_menu(menu, rid).separator(),
                        None => menu,
                    };
                    for (sid, name) in &scopes {
                        let (sid, weak, host) = (*sid, weak.clone(), host.clone());
                        menu = menu.item(
                            PopupMenuItem::new(format!("Add {host} to scope \"{name}\""))
                                .icon(IconName::ShieldPlus)
                                .on_click(move |_, _, cx: &mut App| {
                                    let host = host.clone();
                                    let _ = weak.update(cx, |this, cx| {
                                        this.add_host_to_scope(Some(sid), host, cx)
                                    });
                                }),
                        );
                    }
                    let (weak, host) = (weak.clone(), host.clone());
                    menu.item(
                        PopupMenuItem::new(format!("New scope for {host}"))
                            .icon(IconName::Target)
                            .on_click(move |_, _, cx: &mut App| {
                                let host = host.clone();
                                let _ = weak
                                    .update(cx, |this, cx| this.add_host_to_scope(None, host, cx));
                            }),
                    )
                })
        });
        v_flex().size_full().children(rows)
    }
}

impl Render for SitemapPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .gap_2()
            .items_center()
            .when_some(self.flash.clone(), |el, f| {
                el.child(div().text_xs().text_color(c(theme::OK)).child(f))
            })
            .child(ui::caption(format!("{} hosts", self.roots.len())));
        div()
            .size_full()
            .track_focus(&self.focus)
            .key_context("Sitemap")
            .on_action(cx.listener(|this, _: &TreeUp, _, cx| this.nav(Nav::Up, cx)))
            .on_action(cx.listener(|this, _: &TreeDown, _, cx| this.nav(Nav::Down, cx)))
            .on_action(cx.listener(|this, _: &TreeLeft, _, cx| this.nav(Nav::Left, cx)))
            .on_action(cx.listener(|this, _: &TreeRight, _, cx| this.nav(Nav::Right, cx)))
            .child(
                h_resizable("sitemap-split")
                    .child(resizable_panel().size(px(360.)).child(
                        v_flex()
                            .size_full()
                            .bg(c(theme::BG_1))
                            .border_r_1()
                            .border_color(c(theme::LINE))
                            .child(ui::section_with("Sitemap", header))
                            .child(
                                ui::toolbar().child(
                                    div().flex_1().min_w_0().child(Input::new(&self.filter).small().prefix(ui::icon(IconName::Search, 12., theme::FG_FAINT)).cleanable(true)),
                                ),
                            )
                            .child(if self.roots.is_empty() {
                                ui::empty_state(IconName::Network, "No traffic yet", "Hosts, directories and endpoints appear here as requests pass through the proxy.").into_any_element()
                            } else {
                                div().id("tree").flex_1().min_h_0().overflow_y_scroll().child(self.tree(cx)).into_any_element()
                            }),
                    ))
                    .child(resizable_panel().child(
                        h_flex()
                            .items_stretch()
                            .size_full()
                            .child(v_flex().flex_1().min_w_0().border_r_1().border_color(c(theme::LINE)).child(ui::section("Request")).child(v_flex().flex_1().min_h_0().child(self.req_detail.clone())))
                            .child(v_flex().flex_1().min_w_0().child(ui::section("Response")).child(v_flex().flex_1().min_h_0().child(self.resp_detail.clone()))),
                    )),
            )
    }
}
