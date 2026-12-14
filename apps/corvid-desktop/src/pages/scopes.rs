//! Scopes: named allow/deny glob sets that gate what counts as in-scope.

use corvid_service::model::Scope;
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{v_flex, Sizable as _};
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::ui;

pub struct ScopesPage {
    backend: BackendHandle,
    scopes: Vec<Stored<Scope>>,
    selected: Option<i64>,
    name: Entity<InputState>,
    allow: Entity<EditorState>,
    deny: Entity<EditorState>,
    dirty: bool,
    error: Option<SharedString>,
    search: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl ScopesPage {
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    /// Scopes shown in the list (matching the search box).
    fn visible(&self, cx: &App) -> Vec<&Stored<Scope>> {
        let q = self.search.read(cx).value().to_string();
        self.scopes
            .iter()
            .filter(|s| {
                ui::matches_query(
                    &q,
                    &[&s.name, &s.allowlist.join(" "), &s.denylist.join(" ")],
                )
            })
            .collect()
    }

    pub fn select_step(&mut self, delta: i32, _: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.visible(cx).iter().map(|s| s.id).collect();
        if let Some(id) = ui::step_id(&ids, self.selected, delta) {
            self.select(id, cx);
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Scope name"));
        let allow = ui::code_editor(window, cx, "");
        let deny = ui::code_editor(window, cx, "");
        let (search, sub) = ui::search_input("Search scopes", window, cx);
        let mut this = ScopesPage {
            backend,
            scopes: Vec::new(),
            selected: None,
            name,
            allow,
            deny,
            dirty: false,
            error: None,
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
            .call(async move { svc.scopes().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(scopes) => {
                        if this.selected.is_none()
                            || !scopes.iter().any(|s| Some(s.id) == this.selected)
                        {
                            this.selected = scopes.first().map(|s| s.id);
                        }
                        this.scopes = scopes;
                        this.dirty = true;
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
                if matches!(ev, corvid_service::ServiceEvent::ScopesChanged)
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn current(&self) -> Option<&Stored<Scope>> {
        self.selected
            .and_then(|id| self.scopes.iter().find(|s| s.id == id))
    }

    fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, allow, deny) = match self.current() {
            Some(s) => (
                s.name.clone(),
                s.allowlist.join("\n"),
                s.denylist.join("\n"),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.allow
            .update(cx, |s, cx| s.set_value(allow, window, cx));
        self.deny.update(cx, |s, cx| s.set_value(deny, window, cx));
    }

    fn select(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.dirty = true;
        cx.notify();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let scope = Scope {
            name: "New scope".into(),
            allowlist: vec![],
            denylist: vec![],
        };
        let fut = self
            .backend
            .call(async move { svc.save_scope(None, scope).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(s)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.selected = Some(s.id);
                    this.reload(cx);
                });
            }
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let lines = |text: String| {
            text.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
        };
        let scope = Scope {
            name: self.name.read(cx).value().trim().to_string(),
            allowlist: lines(self.allow.read(cx).value().to_string()),
            denylist: lines(self.deny.read(cx).value().to_string()),
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.save_scope(Some(id), scope)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = r {
                    this.error = Some(e.into());
                } else {
                    this.error = None;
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
            .call(async move { svc.delete_scope(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.selected = None;
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not delete the scope: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible(cx);
        if visible.is_empty() && !self.scopes.is_empty() {
            return v_flex()
                .size_full()
                .child(ui::empty_state(IconName::Search, "No matching scopes", ""))
                .into_any_element();
        }
        let rows = visible.into_iter().map(|s| {
            let id = s.id;
            let active = self.selected == Some(id);
            let count = s.allowlist.len() + s.denylist.len();
            ui::list_row(
                ("scope", id as usize),
                IconName::Crosshair,
                s.name.clone(),
                Some(format!("{count} globs").into()),
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
        });
        v_flex().size_full().children(rows).into_any_element()
    }

    fn editor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.selected else {
            return ui::empty_state(IconName::Crosshair, "No scope selected", "A scope is an allow list and a deny list of host globs. Intercept, the scanner and HTTP History can be limited to it.").into_any_element();
        };
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(260.)).child(Input::new(&self.name)))
                    .child(div().flex_1())
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, window, cx| {
                        let name = this.current().map(|s| s.name.clone()).unwrap_or_default();
                        ui::confirm(window, cx, "Delete scope?", format!("\"{name}\" and its allow/deny lists will be removed. Pages limited to it fall back to all traffic."), "Delete scope", move |this, _, cx| this.delete(id, cx));
                    }))),
            )
            .child(ui::error_banner(&self.error))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(ui::section("Allowlist — one glob per line"))
                    .child(ui::editor(&self.allow, false))
                    .child(ui::section("Denylist — one glob per line"))
                    .child(ui::editor(&self.deny, false)),
            )
            .into_any_element()
    }
}

impl Render for ScopesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            self.dirty = false;
            self.sync_editors(window, cx);
        }
        let side = v_flex()
            .size_full()
            .child(ui::list_toolbar(
                &self.search,
                self.scopes.len().to_string(),
                Some(
                    ui::new_button("add", "New scope")
                        .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                ),
            ))
            .child(
                div()
                    .id("list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.list(cx)),
            );
        ui::page_split("scopes", 260., true, side, self.editor_panel(cx), cx)
    }
}
