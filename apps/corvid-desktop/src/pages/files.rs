//! Files: small blobs hosted by the proxy, served at `/files/<name>`.

use corvid_store::HostedFileRow;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct FilesPage {
    backend: BackendHandle,
    files: Vec<HostedFileRow>,
    selected: Option<i64>,
    name: Entity<InputState>,
    content: Entity<EditorState>,
    /// (name, content) queued for the form, applied in `render` where a window exists.
    load: Option<(String, String)>,
    /// The selected file as loaded, when its content is shown abbreviated
    /// (binary or very large): (shown text, original bytes).
    original: Option<(String, Vec<u8>)>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    search: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl FilesPage {
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    /// Files shown in the list (matching the search box).
    fn visible(&self, cx: &App) -> Vec<&HostedFileRow> {
        let q = self.search.read(cx).value().to_string();
        self.files
            .iter()
            .filter(|f| ui::matches_query(&q, &[&f.name]))
            .collect()
    }

    pub fn select_step(&mut self, delta: i32, _: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.visible(cx).iter().map(|f| f.id).collect();
        if let Some(id) = ui::step_id(&ids, self.selected, delta) {
            if Some(id) != self.selected {
                self.select(id, cx);
            }
        }
    }

    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder("file name, e.g. payload.js"));
        let content = ui::code_editor(window, cx, "");
        let (search, sub) = ui::search_input("Search files", window, cx);
        let mut this = FilesPage {
            backend,
            files: Vec::new(),
            selected: None,
            name,
            content,
            load: Some((String::new(), String::new())),
            original: None,
            error: None,
            status: None,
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
            .call(async move { svc.hosted_files().await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(files) => {
                        this.files = files;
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
                if matches!(ev, corvid_service::ServiceEvent::HostedFilesChanged)
                    && this.update(cx, |this, cx| this.reload(cx)).is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn new_file(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.status = None;
        self.error = None;
        self.original = None;
        self.load = Some((String::new(), String::new()));
        cx.notify();
    }

    fn select(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.status = None;
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            let f = p.hosted_file(id).await.ok().flatten()?;
            let content = p.raw(f.content_id).await.ok()?;
            let (shown, abbreviated) =
                corvid_core::http::display_text(&content, corvid_core::http::MAX_DISPLAY_BODY);
            Some((f.name, shown, abbreviated.then_some(content)))
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) {
                    if let Some((name, content, original)) = got {
                        this.original = original.map(|bytes| (content.clone(), bytes));
                        this.load = Some((name, content));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("File name is required".into());
            cx.notify();
            return;
        }
        let text = self.content.read(cx).value().to_string();
        // A binary or very large file is shown abbreviated: keep its real bytes
        // unless the text was changed (which would replace the file with that text).
        let content = match &self.original {
            Some((shown, bytes)) if *shown == text => bytes.clone(),
            _ => text.into_bytes(),
        };
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.create_hosted_file(&name, &content)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(f) => {
                        this.selected = Some(f.id);
                        this.error = None;
                        this.status = Some(format!("Saved · {} bytes", f.size).into());
                    }
                    Err(e) => this.error = Some(e.into()),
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
            .call(async move { svc.delete_hosted_file(id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok(_) => {
                        if this.selected == Some(id) {
                            this.new_file(cx);
                        }
                    }
                    Err(e) => this.error = Some(format!("Could not delete the file: {e}").into()),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn url_for(&self, name: &str) -> String {
        format!("http://{}/files/{}", self.backend.listen(), name)
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible(cx);
        if visible.is_empty() && !self.files.is_empty() {
            return v_flex()
                .size_full()
                .child(ui::empty_state(IconName::Search, "No matching files", ""))
                .into_any_element();
        }
        let rows = visible.into_iter().map(|f| {
            let id = f.id;
            let active = self.selected == Some(id);
            ui::list_row(
                ("file", id as usize),
                IconName::File,
                f.name.clone(),
                Some(ui::human_bytes(f.size).into()),
                active,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
        });
        v_flex().size_full().children(rows).into_any_element()
    }

    fn editor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected;
        let url = self
            .selected
            .and_then(|id| self.files.iter().find(|f| f.id == id))
            .map(|f| self.url_for(&f.name));
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(div().w(px(260.)).child(Input::new(&self.name)))
                    .child(div().flex_1())
                    .when_some(self.status.clone(), |el, s| el.child(div().text_xs().text_color(c(theme::OK)).child(s)))
                    .when_some(url.clone(), |el, u| {
                        el.child(Button::new("copy-url").icon(IconName::Copy).label("Copy URL").small().ghost().on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(u.clone()));
                        })))
                    })
                    .child(Button::new("save").icon(IconName::Save).label("Save").small().primary().on_click(cx.listener(|this, _, _, cx| this.save(cx))))
                    .when_some(selected, |el, id| {
                        el.child(Button::new("del").icon(IconName::Trash).label("Delete").small().danger().on_click(cx.listener(move |this, _, window, cx| {
                            let name = this.files.iter().find(|f| f.id == id).map(|f| f.name.clone()).unwrap_or_default();
                            ui::confirm(window, cx, "Delete hosted file?", format!("\"{name}\" will be removed and /files/{name} will stop being served."), "Delete file", move |this, _, cx| this.delete(id, cx));
                        })))
                    }),
            )
            .child(ui::error_banner(&self.error))
            .when_some(url, |el, u| el.child(h_flex().px_3().py_1().gap_2().items_center().child(ui::caption("Served at")).child(div().text_xs().text_color(c(theme::ACCENT)).child(u))))
            .child(ui::section("Content"))
            .child(ui::editor(&self.content, false))
            .into_any_element()
    }
}

impl Render for FilesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((name, content)) = self.load.take() {
            self.name.update(cx, |s, cx| s.set_value(name, window, cx));
            self.content
                .update(cx, |s, cx| s.set_value(content, window, cx));
        }
        let side = v_flex()
            .size_full()
            .child(ui::list_toolbar(
                &self.search,
                self.files.len().to_string(),
                Some(
                    ui::new_button("new", "New file")
                        .on_click(cx.listener(|this, _, _, cx| this.new_file(cx))),
                ),
            ))
            .child(
                div()
                    .id("files-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(self.list(cx)),
            );
        ui::page_split("files", 260., true, side, self.editor_panel(cx), cx)
    }
}
