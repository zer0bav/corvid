//! Projects: create, select, rename and delete.

use corvid_store::ProjectInfo;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

/// Emitted after the selected project changes.
pub struct ProjectChanged;

pub struct ProjectsPage {
    backend: BackendHandle,
    projects: Vec<(ProjectInfo, u64)>,
    current: Option<String>,
    new_name: Entity<InputState>,
    rename: Entity<InputState>,
    renaming: Option<String>,
    error: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ProjectChanged> for ProjectsPage {}

fn dir_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

impl ProjectsPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let new_name = cx.new(|cx| InputState::new(window, cx).placeholder("New project name"));
        let rename = cx.new(|cx| InputState::new(window, cx));
        let subs = vec![
            cx.subscribe_in(&new_name, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.create(window, cx);
                }
            }),
            cx.subscribe_in(&rename, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.commit_rename(cx);
                }
            }),
        ];
        let mut this = ProjectsPage {
            backend,
            projects: vec![],
            current: None,
            new_name,
            rename,
            renaming: None,
            error: None,
            _subs: subs,
        };
        this.load(cx);
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let current = ws.current().await.map(|p| p.id.clone());
            let list = ws.projects().await.unwrap_or_default();
            let sized = list.into_iter().map(|p| {
                let size = dir_size(&ws.data_dir.join("projects").join(&p.id));
                (p, size)
            });
            (sized.collect::<Vec<_>>(), current)
        });
        cx.spawn(async move |this, cx| {
            if let Ok((list, current)) = fut.await {
                let _ = this.update(cx, |this, cx| {
                    this.projects = list;
                    this.current = current;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Run a workspace operation, then reload; `changed` emits ProjectChanged.
    fn run<F>(&mut self, op: F, changed: bool, cx: &mut Context<Self>)
    where
        F: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        let fut = self.backend.call(op);
        cx.spawn(async move |this, cx| {
            let result = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.error = result.as_ref().err().map(|e| e.clone().into());
                if result.is_ok() && changed {
                    cx.emit(ProjectChanged);
                }
                this.load(cx);
            });
        })
        .detach();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        self.new_name
            .update(cx, |s, cx| s.set_value("", window, cx));
        let ws = self.backend.server.workspace.clone();
        self.run(
            async move {
                ws.create_project(&name, false)
                    .await
                    .map(|_| ())
                    .map_err(|e| match e {
                        corvid_store::Error::Conflict(_) => {
                            format!("A project named \"{name}\" already exists")
                        }
                        e => e.to_string(),
                    })
            },
            false,
            cx,
        );
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        self.run(
            async move {
                ws.select_project(&id)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
            true,
            cx,
        );
    }

    fn delete(&mut self, id: String, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        self.run(
            async move { ws.delete_project(&id).await.map_err(|e| e.to_string()) },
            false,
            cx,
        );
    }

    fn start_rename(&mut self, p: &ProjectInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = Some(p.id.clone());
        let name = p.name.clone();
        self.rename
            .update(cx, |s, cx| s.set_value(name, window, cx));
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming.take() else {
            return;
        };
        let name = self.rename.read(cx).value().trim().to_string();
        let ws = self.backend.server.workspace.clone();
        self.run(
            async move {
                ws.rename_project(&id, &name)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
            true,
            cx,
        );
    }
}

impl Render for ProjectsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.projects.iter().enumerate().map(|(i, (p, size))| {
            let is_current = self.current.as_deref() == Some(p.id.as_str());
            let (id1, id2, id3) = (p.id.clone(), p.id.clone(), p.clone());
            h_flex()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(c(theme::LINE_SOFT))
                .when(is_current, |d| d.bg(theme::selection()))
                .child(ui::icon(IconName::FolderKanban, 14., if is_current { theme::ACCENT } else { theme::FG_DIM }))
                .child(
                    div().flex_1().child(if self.renaming.as_deref() == Some(p.id.as_str()) {
                        Input::new(&self.rename).small().into_any_element()
                    } else {
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(p.name.clone())
                            .when(is_current, |d| d.child(ui::tag("current", c(theme::ACCENT))))
                            .into_any_element()
                    }),
                )
                .child(div().w(px(100.)).text_color(c(theme::FG_DIM)).child(format!("{:.1} MB", *size as f64 / 1048576.)))
                .child(div().w(px(180.)).text_color(c(theme::FG_DIM)).child(p.created_at.get(..19).unwrap_or("").replace('T', " ")))
                .child(
                    h_flex()
                        .gap_1()
                        .when(!is_current, |d| {
                            d.child(Button::new(("select", i)).small().icon(IconName::Check).label("Select").on_click(cx.listener(move |this, _, _, cx| this.select(id1.clone(), cx))))
                        })
                        .child(Button::new(("rename", i)).small().ghost().icon(IconName::Pencil).label("Rename").on_click(cx.listener(move |this, _, window, cx| this.start_rename(&id3, window, cx))))
                        .when(!is_current, |d| {
                            d.child(Button::new(("delete", i)).xsmall().ghost().icon(IconName::Trash).tooltip("Delete project").on_click(cx.listener(move |this, _, window, cx| {
                                let id = id2.clone();
                                let name = this.projects.iter().find(|(p, _)| p.id == id).map(|(p, _)| p.name.clone()).unwrap_or_default();
                                ui::confirm(
                                    window,
                                    cx,
                                    "Delete project?",
                                    format!("\"{name}\" will be deleted with all of its history, replay sessions, findings and settings. This cannot be undone."),
                                    "Delete project",
                                    move |this, _, cx| this.delete(id.clone(), cx),
                                );
                            })))
                        }),
                )
        });
        let empty = self.projects.is_empty();
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(280.)).child(Input::new(&self.new_name).small()))
                    .child(Button::new("create").primary().small().icon(IconName::Plus).label("Create").on_click(cx.listener(|this, _, window, cx| this.create(window, cx)))),
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section_with("Projects", ui::caption(format!("{}", self.projects.len()))))
            .when(empty, |d| d.child(div().flex_1().child(ui::empty_state(IconName::FolderKanban, "No projects yet", "Name a project above and press Create. Each project keeps its own history, replay sessions and findings."))))
            .child(div().id("projects-list").flex_1().min_h_0().overflow_y_scroll().child(v_flex().children(rows)))
    }
}
