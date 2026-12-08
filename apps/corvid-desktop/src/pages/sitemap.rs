//! Sitemap: the tree of hosts, directories and endpoints seen in traffic.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;
use corvid_service::sitemap::{Entry, EntryKind};

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

pub struct SitemapPage {
    backend: BackendHandle,
    roots: Vec<Entry>,
    children: HashMap<String, Vec<Entry>>,
    expanded: HashSet<String>,
    selected: Option<String>,
    req_detail: Entity<MessageDetail>,
    resp_detail: Entity<MessageDetail>,
}

impl SitemapPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let req_detail = cx.new(|cx| MessageDetail::new(true, window, cx));
        let resp_detail = cx.new(|cx| MessageDetail::new(false, window, cx));
        let mut this = SitemapPage {
            backend,
            roots: Vec::new(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: None,
            req_detail,
            resp_detail,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.sitemap_roots(None).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(roots)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.roots = roots;
                    this.children.clear();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                if matches!(ev, corvid_proxy::Event::ResponseCreated { .. }) {
                    // Only refresh the collapsed root view; expanded nodes stay as cached.
                    let alive = this.update(cx, |this, cx| {
                        if this.expanded.is_empty() {
                            this.reload(cx);
                        }
                    });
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
            let fut = self.backend.call(async move { svc.sitemap_children(&key, false).await.map_err(|e| e.to_string()) });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(kids)) = fut.await {
                    let _ = this.update(cx, |this, cx| {
                        this.children.insert(id, kids);
                        cx.notify();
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

    fn flatten<'a>(&'a self, out: &mut Vec<(usize, &'a Entry)>, entries: &'a [Entry], depth: usize) {
        for e in entries {
            out.push((depth, e));
            if self.expanded.contains(&e.id) {
                if let Some(kids) = self.children.get(&e.id) {
                    self.flatten(out, kids, depth + 1);
                }
            }
        }
    }

    fn tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut flat: Vec<(usize, &Entry)> = Vec::new();
        self.flatten(&mut flat, &self.roots, 0);
        let rows = flat.into_iter().map(|(depth, e)| {
            let entry = e.clone();
            let is_req = e.kind == EntryKind::Request;
            let expandable = e.has_descendants && !is_req;
            let open = self.expanded.contains(&e.id);
            let selected = self.selected.as_deref() == Some(e.id.as_str());
            let kind_icon = match e.kind {
                EntryKind::Domain => IconName::Globe,
                EntryKind::Directory if open => IconName::FolderOpen,
                EntryKind::Directory => IconName::Folder,
                EntryKind::Request => IconName::FileText,
            };
            let chevron = if is_req {
                None
            } else if open {
                Some(IconName::ChevronDown)
            } else {
                Some(IconName::ChevronRight)
            };
            let status = e.status;
            h_flex()
                .px_2()
                .py(px(3.))
                .gap_2()
                .items_center()
                .cursor_pointer()
                .when(selected, |x| x.bg(ca(theme::ACCENT, 0.10)))
                .hover(|x| x.bg(c(theme::BG_2)))
                .pl(px(8. + depth as f32 * 14.))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.selected = Some(entry.id.clone());
                    if expandable {
                        this.toggle(&entry, cx);
                    } else if let Some(rid) = entry.request_id {
                        this.show_request(rid, cx);
                    }
                    cx.notify();
                }))
                .child(div().w(px(12.)).flex_shrink_0().when_some(chevron, |d, ch| d.child(ui::icon(ch, 12., theme::FG_FAINT))))
                .child(ui::icon(kind_icon, 13., if is_req { theme::FG_FAINT } else { theme::FG_DIM }))
                .when_some(e.method.clone(), |x, m| x.child(ui::method_badge(&m)))
                .child(div().flex_1().overflow_hidden().text_ellipsis().whitespace_nowrap().child(e.label.clone()))
                .when(is_req, |x| x.child(ui::status_badge(status)))
                .when(!is_req, |x| x.child(ui::caption(e.count.to_string())))
        });
        v_flex().size_full().children(rows)
    }
}

impl Render for SitemapPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_resizable("sitemap-split")
            .child(resizable_panel().size(px(360.)).child(
                v_flex()
                    .size_full()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(ui::section_with("Sitemap", ui::caption(format!("{} hosts", self.roots.len()))))
                    .child(if self.roots.is_empty() {
                        ui::empty_state(IconName::Network, "No traffic yet", "Hosts, directories and endpoints appear here as requests pass through the proxy.").into_any_element()
                    } else {
                        div().id("tree").flex_1().min_h_0().overflow_y_scroll().child(self.tree(cx)).into_any_element()
                    }),
            ))
            .child(resizable_panel().child(
                h_flex().items_stretch()
                    .size_full()
                    .child(v_flex().flex_1().min_w_0().border_r_1().border_color(c(theme::LINE)).child(ui::section("Request")).child(v_flex().flex_1().min_h_0().child(self.req_detail.clone())))
                    .child(v_flex().flex_1().min_w_0().child(ui::section("Response")).child(v_flex().flex_1().min_h_0().child(self.resp_detail.clone()))),
            ))
    }
}
