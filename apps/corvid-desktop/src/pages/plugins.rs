//! Plugins: installed plugin packages and their backend/frontend plugins.
//!
//! Corvid manages plugin *packages* (parse a manifest, record the package and its
//! declared plugins, track enabled/running state) without executing third-party code —
//! it is a pure-Rust, clean-room project with no embedded JavaScript engine. Install a
//! package by pasting its manifest JSON; toggle individual plugins; uninstall a package.

use corvid_store::{PluginPackageRow, PluginRow};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::EditorState;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct PluginsPage {
    backend: BackendHandle,
    packages: Vec<PluginPackageRow>,
    /// Plugins of the selected package.
    plugins: Vec<PluginRow>,
    selected: Option<i64>,
    /// When true, the right pane shows the install form instead of a package.
    installing: bool,
    manifest: Entity<EditorState>,
    error: Option<SharedString>,
    status: Option<SharedString>,
}

const SAMPLE_MANIFEST: &str = r#"{
  "id": "com.example.my-plugin",
  "name": "My Plugin",
  "description": "What this package does.",
  "version": "1.0.0",
  "author": { "name": "You", "email": "you@example.com" },
  "sponsor": "https://example.com/sponsor",
  "plugins": [
    { "id": "backend", "name": "Backend", "kind": "backend" },
    { "id": "panel", "name": "Panel", "kind": "frontend", "entrypoint": "index.js", "backend": "backend" }
  ]
}
"#;

impl PluginsPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let manifest = ui::code_editor(window, cx, SAMPLE_MANIFEST);
        let mut this = PluginsPage {
            backend,
            packages: Vec::new(),
            plugins: Vec::new(),
            selected: None,
            installing: false,
            manifest,
            error: None,
            status: None,
        };
        this.reload(cx);
        this.listen(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.plugin_packages().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(pkgs) => {
                        // Keep the selection if it still exists.
                        if let Some(sel) = this.selected {
                            if !pkgs.iter().any(|p| p.id == sel) {
                                this.selected = None;
                                this.plugins.clear();
                            }
                        }
                        this.packages = pkgs;
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                if let Some(id) = this.selected {
                    this.load_plugins(id, cx);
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
                if matches!(ev, corvid_service::ServiceEvent::PluginsChanged)
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn load_plugins(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self
            .backend
            .call(async move { svc.package_plugins(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    if let Ok(p) = r {
                        this.plugins = p;
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.installing = false;
        self.status = None;
        self.error = None;
        self.plugins.clear();
        self.load_plugins(id, cx);
        cx.notify();
    }

    fn show_install(&mut self, cx: &mut Context<Self>) {
        self.installing = true;
        self.selected = None;
        self.status = None;
        self.error = None;
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let json = self.manifest.read(cx).value().to_string();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.install_plugin_package(&json, "FILE")
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(pkg) => {
                        this.installing = false;
                        this.error = None;
                        this.status = Some(
                            format!("Installed {}", pkg.name.unwrap_or(pkg.manifest_id)).into(),
                        );
                        this.selected = Some(pkg.id);
                        this.load_plugins(pkg.id, cx);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn toggle_plugin(&mut self, id: i64, enabled: bool, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.set_plugin_enabled(id, enabled)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let _ = fut.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(sel) = this.selected {
                    this.load_plugins(sel, cx);
                }
            });
        })
        .detach();
    }

    fn uninstall(&mut self, id: i64, cx: &mut Context<Self>) {
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.delete_plugin_package(id)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.selected = None;
                            this.plugins.clear();
                        }
                        this.status = Some("Uninstalled".into());
                    }
                    Err(e) => this.error = Some(format!("Could not uninstall: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.packages.iter().map(|p| {
            let id = p.id;
            let active = self.selected == Some(id);
            let name = p.name.clone().unwrap_or_else(|| p.manifest_id.clone());
            ui::list_row(("pkg", id as usize), IconName::Plug, name, None, active)
                .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
                .child(ui::tag(format!("v{}", p.version), c(theme::FG_DIM)))
        });
        v_flex().size_full().children(rows)
    }

    fn plugin_row(&self, p: &PluginRow, cx: &mut Context<Self>) -> impl IntoElement {
        let id = p.id;
        let enabled = p.enabled;
        let name = p.name.clone().unwrap_or_else(|| p.manifest_id.clone());
        let state = if p.kind == "backend" {
            if p.running {
                ("running", theme::OK)
            } else if enabled {
                ("enabled", theme::FG_DIM)
            } else {
                ("stopped", theme::FG_FAINT)
            }
        } else if enabled {
            ("enabled", theme::OK)
        } else {
            ("disabled", theme::FG_FAINT)
        };
        h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(c(theme::LINE))
            .child(ui::tag(&p.kind, c(theme::FG_DIM)))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(name),
            )
            .when_some(p.entrypoint.clone(), |el, e| el.child(ui::caption(e)))
            .child(ui::tag(state.0, c(state.1)))
            .child(
                Button::new(("tgl", id as usize))
                    .icon(if enabled {
                        IconName::Square
                    } else {
                        IconName::Play
                    })
                    .label(if enabled { "Disable" } else { "Enable" })
                    .small()
                    .when(enabled, |b| b.ghost())
                    .when(!enabled, |b| b.primary())
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_plugin(id, !enabled, cx)),
                    ),
            )
    }

    fn detail(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.installing {
            return self.install_form(cx);
        }
        let Some(id) = self.selected else {
            return ui::empty_state(IconName::Plug, "No package selected", "Select a package to manage its plugins, or press Install to add one from a manifest.").into_any_element();
        };
        let Some(pkg) = self.packages.iter().find(|p| p.id == id) else {
            return div().into_any_element();
        };
        let name = pkg.name.clone().unwrap_or_else(|| pkg.manifest_id.clone());
        let author = pkg.author_name.clone();
        let plugin_rows: Vec<_> = self
            .plugins
            .iter()
            .map(|p| self.plugin_row(p, cx))
            .collect();
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().font_weight(FontWeight::MEDIUM).child(name))
                    .child(ui::tag(format!("v{}", pkg.version), c(theme::FG_DIM)))
                    .child(ui::tag(&pkg.origin, c(theme::FG_FAINT)))
                    .child(div().flex_1())
                    .when_some(self.status.clone(), |el, s| {
                        el.child(div().text_xs().text_color(c(theme::OK)).child(s))
                    })
                    .child(
                        Button::new("uninstall")
                            .icon(IconName::Trash)
                            .label("Uninstall")
                            .small()
                            .danger()
                            .on_click(cx.listener(move |_, _, window, cx| {
                                ui::confirm(
                                    window,
                                    cx,
                                    "Uninstall plugin?",
                                    "The plugin package and its settings will be removed.",
                                    "Uninstall",
                                    move |this, _, cx| this.uninstall(id, cx),
                                );
                            })),
                    ),
            )
            .child(ui::error_banner(&self.error))
            .when_some(pkg.description.clone(), |el, d| {
                el.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(c(theme::FG_DIM))
                        .child(d),
                )
            })
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_3()
                    .child(ui::caption(format!("manifest · {}", pkg.manifest_id)))
                    .when_some(author, |el, a| {
                        el.child(ui::caption(format!("author · {a}")))
                    })
                    .when_some(pkg.sponsor_url.clone(), |el, s| {
                        el.child(div().text_xs().text_color(c(theme::ACCENT)).child(s))
                    }),
            )
            .child(ui::section("Plugins"))
            .child(
                div()
                    .id("plugin-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().children(plugin_rows)),
            )
            .into_any_element()
    }

    fn install_form(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption("Install from manifest"))
                    .child(div().flex_1())
                    .child(
                        Button::new("do-install")
                            .icon(IconName::Download)
                            .label("Install")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.install(cx))),
                    ),
            )
            .child(ui::error_banner(&self.error))
            .child(ui::section("manifest.json"))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(ui::editor(&self.manifest, false)),
            )
            .into_any_element()
    }
}

impl Render for PluginsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let side = v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::caption(format!("{} packages", self.packages.len())))
                    .child(div().flex_1())
                    .child(
                        Button::new("install")
                            .icon(IconName::Download)
                            .label("Install")
                            .small()
                            .tooltip("Install a plugin package")
                            .on_click(cx.listener(|this, _, _, cx| this.show_install(cx))),
                    ),
            )
            .child(
                div()
                    .id("pkg-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.list(cx)),
            );
        ui::page_split("plugins", 240., true, side, self.detail(cx), cx)
    }
}
