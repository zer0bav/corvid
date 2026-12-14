//! Environments: named variable sets substituted into Replay/Automate requests.

use corvid_service::model::{Environment, Variable, VariableKind};
use corvid_store::Stored;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct EnvironmentPage {
    backend: BackendHandle,
    envs: Vec<Stored<Environment>>,
    active: Option<i64>,
    selected: Option<i64>,
    name: Entity<InputState>,
    vars: Entity<EditorState>,
    version: i32,
    dirty: bool,
    error: Option<SharedString>,
    search: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl EnvironmentPage {
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    /// Environments shown in the list (matching the search box by name or variable name).
    fn visible(&self, cx: &App) -> Vec<&Stored<Environment>> {
        let q = self.search.read(cx).value().to_string();
        self.envs
            .iter()
            .filter(|e| {
                let vars: Vec<&str> = e.variables.iter().map(|v| v.name.as_str()).collect();
                ui::matches_query(&q, &[&e.name, &vars.join(" ")])
            })
            .collect()
    }

    pub fn select_step(&mut self, delta: i32, _: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.visible(cx).iter().map(|s| s.id).collect();
        if let Some(id) = ui::step_id(&ids, self.selected, delta) {
            self.selected = Some(id);
            self.dirty = true;
            cx.notify();
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Environment name"));
        let vars = ui::code_editor(window, cx, "");
        let (search, sub) = ui::search_input("Search environments", window, cx);
        let mut this = EnvironmentPage {
            backend,
            envs: Vec::new(),
            active: None,
            selected: None,
            name,
            vars,
            version: 0,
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
        let fut = self.backend.call(async move {
            let envs = svc.environments().await.map_err(|e| e.to_string())?;
            let (active, _global) = svc.environment_context().await.map_err(|e| e.to_string())?;
            Ok::<_, String>((envs, active.map(|s| s.id)))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((envs, active)) => {
                        this.active = active;
                        if this.selected.is_none()
                            || !envs.iter().any(|s| Some(s.id) == this.selected)
                        {
                            this.selected = envs.first().map(|s| s.id);
                        }
                        this.envs = envs;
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
                if matches!(ev, corvid_service::ServiceEvent::EnvironmentsChanged)
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn current(&self) -> Option<&Stored<Environment>> {
        self.selected
            .and_then(|id| self.envs.iter().find(|s| s.id == id))
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (name, vars, version) = match self.current() {
            Some(s) => (
                s.name.clone(),
                s.variables
                    .iter()
                    .map(|v| format!("{}={}", v.name, v.value))
                    .collect::<Vec<_>>()
                    .join("\n"),
                s.version,
            ),
            None => (String::new(), String::new(), 0),
        };
        self.version = version;
        self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        self.vars.update(cx, |s, cx| s.set_value(vars, window, cx));
    }

    fn parse_vars(text: &str) -> Vec<Variable> {
        text.lines()
            .filter_map(|l| {
                let l = l.trim();
                if l.is_empty() {
                    return None;
                }
                let (name, value) = l.split_once('=').unwrap_or((l, ""));
                Some(Variable {
                    name: name.trim().to_string(),
                    value: value.trim().to_string(),
                    kind: VariableKind::Plain,
                })
            })
            .collect()
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_environment("New environment", vec![])
                .await
                .map_err(|e| e.to_string())
        });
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
        let name = self.name.read(cx).value().trim().to_string();
        let vars = Self::parse_vars(&self.vars.read(cx).value());
        let version = self.version;
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.update_environment(id, &name, version, vars)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.error = r.err().map(Into::into);
                this.reload(cx);
            });
        })
        .detach();
    }

    fn activate(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.select_environment(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| this.reload(cx));
        })
        .detach();
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.delete_environment(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.selected = None;
                        }
                    }
                    Err(e) => {
                        this.error = Some(format!("Could not delete the environment: {e}").into())
                    }
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible(cx);
        if visible.is_empty() && !self.envs.is_empty() {
            return v_flex()
                .size_full()
                .child(ui::empty_state(
                    IconName::Search,
                    "No matching environments",
                    "",
                ))
                .into_any_element();
        }
        let rows = visible.into_iter().map(|s| {
            let id = s.id;
            let active = self.selected == Some(id);
            let is_active_env = self.active == Some(id);
            ui::list_row(
                ("env", id as usize),
                IconName::Variable,
                s.name.clone(),
                None,
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id);
                this.dirty = true;
                cx.notify();
            }))
            .when(s.global, |e| e.child(ui::tag("global", c(theme::FG_DIM))))
            .when(is_active_env, |e| e.child(ui::tag("active", c(theme::OK))))
        });
        v_flex().size_full().children(rows).into_any_element()
    }

    fn editor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = self.selected else {
            return ui::empty_state(IconName::Variable, "No environment selected", "Variables are substituted into requests as {{NAME}} in Replay, Automate and workflows.").into_any_element();
        };
        let is_global = self.current().map(|s| s.global).unwrap_or(false);
        let is_active = self.active == Some(id);
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(240.)).child(Input::new(&self.name)))
                    .child(div().flex_1())
                    .child(
                        Button::new("activate")
                            .label(if is_active { "Active" } else { "Set active" })
                            .small()
                            .when(is_active, |b| b.primary())
                            .when(!is_active, |b| b.ghost())
                            .on_click(cx.listener(move |this, _, _, cx| this.activate(Some(id), cx))),
                    )
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .when(!is_global, |el| {
                        el.child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, window, cx| {
                            let name = this.current().map(|s| s.name.clone()).unwrap_or_default();
                            ui::confirm(window, cx, "Delete environment?", format!("\"{name}\" and all its variables will be removed. Requests that use them will no longer be substituted."), "Delete environment", move |this, _, cx| this.delete(id, cx));
                        })))
                    }),
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section("Variables — one NAME=value per line"))
            .child(ui::editor(&self.vars, false))
            .into_any_element()
    }
}

impl Render for EnvironmentPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            self.dirty = false;
            self.sync(window, cx);
        }
        let side = v_flex()
            .size_full()
            .child(ui::list_toolbar(
                &self.search,
                self.envs.len().to_string(),
                Some(
                    ui::new_button("add", "New environment")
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
        ui::page_split("environment", 260., true, side, self.editor_panel(cx), cx)
    }
}
