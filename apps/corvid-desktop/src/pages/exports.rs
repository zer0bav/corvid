//! Exports: render matched traffic as cURL, Python, HAR, JSON or CSV.

use corvid_core::http;
use corvid_store::{PageArgs, RequestRow};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{json, Value};

use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Curl,
    Python,
    Har,
    Json,
    Csv,
}

impl Format {
    fn label(self) -> &'static str {
        match self {
            Format::Curl => "cURL",
            Format::Python => "Python",
            Format::Har => "HAR",
            Format::Json => "JSON",
            Format::Csv => "CSV",
        }
    }
    fn lang(self) -> &'static str {
        match self {
            Format::Curl => "bash",
            Format::Python => "python",
            Format::Har | Format::Json => "json",
            Format::Csv => "",
        }
    }
    const ALL: [Format; 5] = [
        Format::Curl,
        Format::Python,
        Format::Har,
        Format::Json,
        Format::Csv,
    ];
}

fn presets(_: &str) -> Option<String> {
    None
}

pub struct ExportsPage {
    backend: BackendHandle,
    filter: Entity<InputState>,
    applied: String,
    format: Format,
    output: Entity<EditorState>,
    count: usize,
    status: Option<SharedString>,
    pending: Option<String>,
    _subs: Vec<Subscription>,
}

impl ExportsPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("HTTPQL filter (blank = everything)")
        });
        let output = ui::code_editor(window, cx, "json");
        let subs = vec![
            cx.subscribe_in(&filter, window, |this, state, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.applied = state.read(cx).value().to_string();
                    this.generate(cx);
                }
            }),
        ];
        ExportsPage {
            backend,
            filter,
            applied: String::new(),
            format: Format::Curl,
            output,
            count: 0,
            status: None,
            pending: None,
            _subs: subs,
        }
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let filter = self.applied.clone();
        let format = self.format;
        self.status = Some("Generating…".into());
        cx.notify();
        let fut = self.backend.call(async move {
            let p = ws
                .current()
                .await
                .ok_or_else(|| "No project selected".to_string())?;
            let args = PageArgs {
                last: Some(500),
                filter: (!filter.trim().is_empty()).then_some(filter),
                ..Default::default()
            };
            let page = p
                .requests(&args, &presets)
                .await
                .map_err(|e| e.to_string())?;
            let mut rows: Vec<RequestRow> = page.items.into_iter().map(|(_, r)| r).collect();
            rows.reverse();
            // Pull raw bytes for each row.
            let mut items = Vec::new();
            for r in &rows {
                let req = p.raw(r.raw_id).await.unwrap_or_default();
                let resp = match &r.response {
                    Some(s) => p.raw(s.raw_id).await.ok(),
                    None => None,
                };
                items.push((r.clone(), req, resp));
            }
            Ok::<_, String>(render(format, &items))
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                match r {
                    Ok((text, count)) => {
                        this.count = count;
                        this.status = Some(format!("{count} request(s) exported").into());
                        this.pending = Some(text);
                    }
                    Err(e) => this.status = Some(format!("Error: {e}").into()),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

type Item = (RequestRow, Vec<u8>, Option<Vec<u8>>);

fn render(format: Format, items: &[Item]) -> (String, usize) {
    let text = match format {
        Format::Curl => items
            .iter()
            .map(|(r, raw, _)| http::to_curl(raw, &r.host, r.port as u16, r.is_tls))
            .collect::<Vec<_>>()
            .join("\n\n"),
        Format::Python => items
            .iter()
            .map(|(r, raw, _)| http::to_python(raw, &r.host, r.port as u16, r.is_tls))
            .collect::<Vec<_>>()
            .join("\n\n"),
        Format::Har => serde_json::to_string_pretty(&har(items)).unwrap_or_default(),
        Format::Json => serde_json::to_string_pretty(&json_rows(items)).unwrap_or_default(),
        Format::Csv => csv(items),
    };
    (text, items.len())
}

fn headers_json(head: &http::Head) -> Value {
    Value::Array(
        head.headers
            .iter()
            .map(|h| json!({"name": h.name, "value": h.value}))
            .collect(),
    )
}

fn har(items: &[Item]) -> Value {
    let entries: Vec<Value> = items
        .iter()
        .map(|(r, raw, resp)| {
            let scheme = if r.is_tls { "https" } else { "http" };
            let url = format!("{scheme}://{}{}", r.host, r.path);
            let req_head = http::parse_head(raw);
            let request = match &req_head {
                Some(h) => json!({"method": h.method(), "url": url, "httpVersion": h.start[2], "headers": headers_json(h), "queryString": [], "headersSize": -1, "bodySize": -1}),
                None => json!({"method": r.method, "url": url, "httpVersion": "HTTP/1.1", "headers": [], "queryString": [], "headersSize": -1, "bodySize": -1}),
            };
            let response = match resp.as_ref().and_then(|b| http::parse_head(b)) {
                Some(h) => json!({"status": h.status(), "statusText": h.start[2], "httpVersion": h.start[0], "headers": headers_json(&h), "content": {"size": -1, "mimeType": h.header("content-type").unwrap_or("")}, "headersSize": -1, "bodySize": -1, "redirectURL": ""}),
                None => json!({"status": 0, "statusText": "", "httpVersion": "", "headers": [], "content": {"size": 0, "mimeType": ""}, "headersSize": -1, "bodySize": -1, "redirectURL": ""}),
            };
            json!({"startedDateTime": r.created_at, "time": r.response.as_ref().map(|s| s.roundtrip_time).unwrap_or(0), "request": request, "response": response, "cache": {}, "timings": {"send": 0, "wait": 0, "receive": 0}})
        })
        .collect();
    json!({"log": {"version": "1.2", "creator": {"name": "corvid", "version": env!("CARGO_PKG_VERSION")}, "entries": entries}})
}

fn json_rows(items: &[Item]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|(r, _, _)| {
                json!({
                    "id": r.id,
                    "method": r.method,
                    "host": r.host,
                    "port": r.port,
                    "tls": r.is_tls,
                    "path": r.path,
                    "query": r.query,
                    "status": r.response.as_ref().map(|s| s.status_code),
                    "length": r.response.as_ref().map(|s| s.length),
                    "created_at": r.created_at,
                })
            })
            .collect(),
    )
}

fn csv(items: &[Item]) -> String {
    let mut out = String::from("id,method,host,port,tls,path,status,length,created_at\n");
    let esc = |s: &str| {
        if s.contains([',', '"', '\n']) {
            format!("\"{}\"", s.replace('"', "\"\""))
        } else {
            s.to_string()
        }
    };
    for (r, _, _) in items {
        let status = r
            .response
            .as_ref()
            .map(|s| s.status_code.to_string())
            .unwrap_or_default();
        let length = r
            .response
            .as_ref()
            .map(|s| s.length.to_string())
            .unwrap_or_default();
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{}\n",
            r.id,
            esc(&r.method),
            esc(&r.host),
            r.port,
            r.is_tls,
            esc(&r.path),
            status,
            length,
            esc(&r.created_at),
        ));
    }
    out
}

impl Render for ExportsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.pending.take() {
            let lang = self.format.lang().to_string();
            self.output.update(cx, |e, cx| {
                e.set_value(text, window, cx);
                if !lang.is_empty() {
                    // Language is set at creation; leave as-is to avoid churn.
                }
            });
        }
        let current = self.format;
        v_flex()
            .size_full()
            .child(
                ui::toolbar()
                    .child(ui::icon(IconName::Download, 14., theme::ACCENT))
                    .child(div().flex_1().child(Input::new(&self.filter)))
                    .children(Format::ALL.iter().map(|&f| {
                        let active = f == current;
                        ui::chip(SharedString::from(f.label()), f.label(), active).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.format = f;
                                this.generate(cx);
                            }),
                        )
                    }))
                    .child({
                        let out = self.output.clone();
                        Button::new("copy")
                            .icon(IconName::Copy)
                            .label("Copy")
                            .small()
                            .ghost()
                            .on_click(move |_, _, cx| {
                                let t = out.read(cx).value().to_string();
                                cx.write_to_clipboard(ClipboardItem::new_string(t));
                            })
                    })
                    .child(
                        Button::new("gen")
                            .icon(IconName::Download)
                            .label("Export")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.generate(cx))),
                    ),
            )
            .when_some(self.status.clone(), |el, s| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(c(theme::FG_DIM))
                        .child(s),
                )
            })
            .child(ui::editor(&self.output, true))
    }
}
