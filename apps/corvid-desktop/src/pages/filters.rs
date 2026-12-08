//! Filter presets: named HTTPQL clauses, usable by alias in any filter bar.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit::assets::IconName;
use corvid_service::model::{FilterPreset, QueryKind};
use corvid_store::Stored;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct FiltersPage {
    backend: BackendHandle,
    presets: Vec<Stored<FilterPreset>>,
    selected: Option<i64>,
    name: Entity<InputState>,
    alias: Entity<InputState>,
    clause: Entity<EditorState>,
    global: bool,
    dirty: bool,
    error: Option<SharedString>,
}

impl FiltersPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let alias = cx.new(|cx| InputState::new(window, cx).placeholder("alias (used as preset:alias)"));
        let clause = ui::code_editor(window, cx, "");
        let mut this = FiltersPage { backend, presets: Vec::new(), selected: None, name, alias, clause, global: false, dirty: false, error: None };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.filter_presets().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(list) => {
                        if self_missing(&list, this.selected) {
                            this.selected = list.first().map(|s| s.id);
                        }
                        this.presets = list;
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
                if matches!(ev, corvid_service::ServiceEvent::FilterPresetsChanged) && this.update(cx, |this, cx| this.reload(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn current(&self) -> Option<&Stored<FilterPreset>> {
        self.selected.and_then(|id| self.presets.iter().find(|s| s.id == id))
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, alias, clause, global) = match self.current() {
            Some(s) => (s.name.clone(), s.alias.clone(), s.clause.clone(), s.global),
            None => (String::new(), String::new(), String::new(), false),
        };
        self.global = global;
        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.alias.update(cx, |s, cx| s.set_value(alias, window, cx));
        self.clause.update(cx, |s, cx| s.set_value(clause, window, cx));
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let preset = FilterPreset { name: "New filter".into(), alias: String::new(), clause: String::new(), kind: QueryKind::Httpql, global: false };
        let fut = self.backend.call(async move { svc.save_filter_preset(None, preset).await.map_err(|e| e.to_string()) });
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
        let preset = FilterPreset {
            name: self.name.read(cx).value().trim().to_string(),
            alias: self.alias.read(cx).value().trim().to_string(),
            clause: self.clause.read(cx).value().trim().to_string(),
            kind: QueryKind::Httpql,
            global: self.global,
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.save_filter_preset(Some(id), preset).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.error = r.err().map(Into::into);
                this.reload(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move { svc.delete_filter_preset(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    this.selected = None;
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.presets.iter().map(|s| {
            let id = s.id;
            let active = self.selected == Some(id);
            ui::list_row(("preset", id as usize), IconName::ListFilter, s.name.clone(), Some(s.alias.clone().into()).filter(|a: &SharedString| !a.is_empty()), active)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(id);
                    this.dirty = true;
                    cx.notify();
                }))
                .when(s.global, |e| e.child(ui::tag("global", c(theme::ACCENT))))
        });
        v_flex().size_full().children(rows)
    }

    fn editor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.selected else {
            return ui::empty_state(IconName::ListFilter, "No filter selected", "Save an HTTPQL query as a preset, then use its alias anywhere a filter is accepted. Press New to start.").into_any_element();
        };
        let global = self.global;
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(200.)).child(Input::new(&self.name)))
                    .child(div().w(px(180.)).child(Input::new(&self.alias)))
                    .child(div().flex_1())
                    .child(
                        Button::new("global")
                            .label(if global { "Global: on" } else { "Global: off" })
                            .small()
                            .when(global, |b| b.primary())
                            .when(!global, |b| b.ghost())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.global = !this.global;
                                cx.notify();
                            })),
                    )
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, _, cx| this.delete(id, cx)))),
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section("HTTPQL clause"))
            .child(ui::editor(&self.clause, false))
            .into_any_element()
    }
}

fn self_missing(list: &[Stored<FilterPreset>], sel: Option<i64>) -> bool {
    match sel {
        None => true,
        Some(id) => !list.iter().any(|s| s.id == id),
    }
}

impl Render for FiltersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            self.dirty = false;
            self.sync(window, cx);
        }
        h_flex()
            .size_full()
            .child(
                v_flex()
                    .w(px(240.))
                    .h_full()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(
                        ui::toolbar()
                            .child(ui::caption(format!("{} presets", self.presets.len())))
                            .child(div().flex_1())
                            .child(Button::new("add").icon(IconName::Plus).label("New").small().on_click(cx.listener(|this, _, _, cx| this.add(cx)))),
                    )
                    .child(div().id("list").flex_1().min_h_0().overflow_y_scroll().child(self.list(cx))),
            )
            .child(div().flex_1().min_w_0().h_full().child(self.editor_panel(cx)))
    }
}
