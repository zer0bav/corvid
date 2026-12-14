//! WS History: WebSocket streams and the messages that flowed through them.

use corvid_service::streamql::{self, MsgView};
use corvid_store::{StreamMessageRow, StreamRow};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::recv;
use crate::backend::BackendHandle;
use crate::pages::detail::MessageDetail;
use crate::theme::{self, c, ca};
use crate::ui;

pub struct WsHistoryPage {
    backend: BackendHandle,
    streams: Vec<StreamRow>,
    selected_stream: Option<i64>,
    /// Messages of the selected stream, each with its payload (for StreamQL filtering).
    messages: Vec<(StreamMessageRow, Vec<u8>)>,
    selected_msg: Option<i64>,
    detail: Entity<MessageDetail>,
    // StreamQL filter.
    filter: Entity<InputState>,
    filter_str: String,
    query: Option<streamql::Query>,
    filter_error: Option<SharedString>,
    /// Streams whose relay is still running (accept injected messages).
    live: std::collections::HashSet<i64>,
    // Composer: inject a message into the selected live stream.
    compose: Entity<EditorState>,
    compose_to_server: bool,
    compose_binary: bool,
    sending: bool,
    compose_status: Option<(bool, SharedString)>,
}

impl WsHistoryPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let detail = cx.new(|cx| MessageDetail::new(false, window, cx));
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "StreamQL: dir:c2s AND contains:token  ·  regex:\"id=\\d+\"  ·  len:>100",
            )
        });
        let mut this = WsHistoryPage {
            backend,
            streams: Vec::new(),
            selected_stream: None,
            messages: Vec::new(),
            selected_msg: None,
            detail,
            filter,
            filter_str: String::new(),
            query: None,
            filter_error: None,
            live: Default::default(),
            compose: cx.new(|cx| EditorState::new(window, cx).soft_wrap(true)),
            compose_to_server: true,
            compose_binary: false,
            sending: false,
            compose_status: None,
        };
        this.reload_streams(cx);
        this.listen(cx);
        this
    }

    fn reload_streams(&mut self, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            let live = svc.live_ws_stream_ids().await;
            let p = ws.current().await?;
            let args = corvid_store::PageArgs {
                first: Some(2000),
                last: None,
                after: None,
                before: None,
                filter: None,
            };
            p.streams(&args).await.ok().map(|page| {
                (
                    page.items.into_iter().map(|(_, s)| s).collect::<Vec<_>>(),
                    live,
                )
            })
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some((streams, live)) = got {
                    this.streams = streams;
                    this.live = live.into_iter().collect();
                    // Dev aid (like CORVID_PAGE): preselect a stream by id.
                    if this.selected_stream.is_none() {
                        if let Some(id) = std::env::var("CORVID_WS_STREAM")
                            .ok()
                            .and_then(|v| v.parse::<i64>().ok())
                        {
                            if this.streams.iter().any(|s| s.id == id) {
                                this.select_stream(id, cx);
                            }
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn select_stream(&mut self, id: i64, cx: &mut Context<Self>) {
        self.selected_stream = Some(id);
        self.selected_msg = None;
        self.compose_status = None;
        self.detail.update(cx, |d, cx| d.clear(cx));
        self.reload_messages(id, cx);
        cx.notify();
    }

    fn reload_messages(&mut self, stream_id: i64, cx: &mut Context<Self>) {
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            p.stream_messages_with_payloads(stream_id, 20000).await.ok()
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                // Ignore late results for a stream the user already moved on from.
                if this.selected_stream == Some(stream_id) {
                    if let Some(messages) = got {
                        this.messages = messages;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn show_message(&mut self, msg: &StreamMessageRow, cx: &mut Context<Self>) {
        self.selected_msg = Some(msg.id);
        let raw_id = msg.raw_id;
        let ws = self.backend.server.workspace.clone();
        let fut = self.backend.call(async move {
            let p = ws.current().await?;
            p.raw(raw_id).await.ok()
        });
        cx.spawn(async move |this, cx| {
            let got = fut.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                if let Some(bytes) = got {
                    this.detail.update(cx, |d, cx| d.set_raw(bytes, cx));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        let mut rx = self.backend.service_events();
        cx.spawn(async move |this, cx| {
            while let Ok(ev) = recv(&mut rx).await {
                let alive = this.update(cx, |this, cx| match ev {
                    corvid_service::ServiceEvent::WsStreamsChanged => this.reload_streams(cx),
                    corvid_service::ServiceEvent::WsMessage { stream_id, .. }
                        if this.selected_stream == Some(stream_id) =>
                    {
                        this.reload_messages(stream_id, cx);
                    }
                    _ => {}
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn stream_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.streams.iter().rev().map(|s| {
            let id = s.id;
            let selected = self.selected_stream == Some(id);
            let scheme = if s.is_tls { "wss" } else { "ws" };
            let label = format!("{scheme}://{}:{}{}", s.host, s.port, s.path);
            let open = self.live.contains(&id);
            // The upgrade request, when recorded: right-click sends it anywhere.
            let request_id = s.request_id;
            ui::list_row(
                ("stream", id as usize),
                IconName::Cable,
                label,
                None,
                selected,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select_stream(id, cx)))
            .child(ui::tag(s.protocol.clone(), c(theme::ACCENT)))
            .child(ui::tag(
                if open { "live" } else { "closed" },
                c(if open { theme::OK } else { theme::FG_FAINT }),
            ))
            .context_menu(move |menu, _, _| match request_id {
                Some(rid) => ui::request_menu(menu.label("Upgrade request"), rid),
                None => menu.label("No upgrade request recorded"),
            })
        });
        v_flex().size_full().children(rows)
    }

    /// True when message `(m, payload)` passes the active StreamQL filter.
    fn passes(&self, m: &StreamMessageRow, payload: &[u8]) -> bool {
        match &self.query {
            None => true,
            Some(q) => q.matches(&MsgView {
                direction: &m.direction,
                format: &m.format,
                length: m.length as usize,
                payload,
            }),
        }
    }

    /// Re-parse the filter box when its text changed (live filtering, cheap on change).
    fn sync_filter(&mut self, cx: &mut Context<Self>) {
        let cur = self.filter.read(cx).value().to_string();
        if cur == self.filter_str {
            return;
        }
        self.filter_str = cur.clone();
        match streamql::parse(&cur) {
            Ok(q) => {
                self.query = if cur.trim().is_empty() { None } else { Some(q) };
                self.filter_error = None;
            }
            Err(e) => self.filter_error = Some(e.into()),
        }
    }

    fn message_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.selected_stream.is_none() {
            return v_flex().size_full().child(ui::empty_state(
                IconName::Cable,
                "Select a stream",
                "WebSocket connections that pass through the proxy are listed on the left.",
            ));
        }
        if self.messages.is_empty() {
            return v_flex().size_full().child(ui::empty("No messages yet"));
        }
        let visible: Vec<&(StreamMessageRow, Vec<u8>)> = self
            .messages
            .iter()
            .filter(|(m, p)| self.passes(m, p))
            .collect();
        if visible.is_empty() {
            return v_flex().size_full().child(ui::empty_state(
                IconName::SearchX,
                "No messages match the filter",
                "",
            ));
        }
        let rows = visible.into_iter().map(|(m, _)| {
            let msg = m.clone();
            let selected = self.selected_msg == Some(m.id);
            let to_server = m.direction == "CLIENT_TO_SERVER";
            let arrow = if to_server {
                IconName::ArrowUp
            } else {
                IconName::ArrowDown
            };
            let arrow_color = if to_server { theme::ACCENT } else { theme::OK };
            h_flex()
                .px_2()
                .py(px(3.))
                .gap_2()
                .items_center()
                .cursor_pointer()
                .id(("ws-msg", m.id as usize))
                .when(selected, |x| x.bg(ca(theme::ACCENT, 0.10)))
                .hover(|x| x.bg(c(theme::BG_2)))
                .on_click(cx.listener(move |this, _, _, cx| this.show_message(&msg, cx)))
                .child(ui::icon(arrow, 13., arrow_color))
                .child(ui::tag(m.format.clone(), c(theme::FG_DIM)))
                .child(div().flex_1())
                .child(ui::caption(format!("{} B", m.length)))
        });
        v_flex().size_full().children(rows)
    }
}

impl WsHistoryPage {
    /// Copy the selected message (payload, direction, format) into the composer.
    fn load_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_msg else { return };
        let Some((m, payload)) = self.messages.iter().find(|(m, _)| m.id == id) else {
            return;
        };
        self.compose_to_server = m.direction == "CLIENT_TO_SERVER";
        self.compose_binary = m.format != "TEXT";
        let text = if self.compose_binary {
            to_hex(payload)
        } else {
            String::from_utf8_lossy(payload).into_owned()
        };
        self.compose
            .update(cx, |e, cx| e.set_value(text, window, cx));
        self.compose_status = None;
        cx.notify();
    }

    fn send_compose(&mut self, cx: &mut Context<Self>) {
        let Some(stream_id) = self.selected_stream else {
            return;
        };
        if self.sending {
            return;
        }
        let value = self.compose.read(cx).value().to_string();
        let payload = if self.compose_binary {
            match from_hex(&value) {
                Ok(b) => b,
                Err(e) => {
                    self.compose_status = Some((false, e.into()));
                    cx.notify();
                    return;
                }
            }
        } else {
            value.into_bytes()
        };
        let (to_server, text) = (self.compose_to_server, !self.compose_binary);
        self.sending = true;
        self.compose_status = None;
        cx.notify();
        let svc = self.backend.service();
        let fut = self.backend.call(async move {
            svc.replay_ws_message(stream_id, to_server, text, payload)
                .await
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let r = fut.await.and_then(|r| r);
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                this.compose_status = Some(match r {
                    Ok(()) => (
                        true,
                        if to_server {
                            "Sent to server".into()
                        } else {
                            "Sent to client".into()
                        },
                    ),
                    Err(e) => (false, e.into()),
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Switch between Text and Binary, converting the editor between UTF-8 and hex.
    fn set_binary(&mut self, binary: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.compose_binary == binary {
            return;
        }
        let value = self.compose.read(cx).value().to_string();
        let converted = if binary {
            Some(to_hex(value.as_bytes()))
        } else {
            match from_hex(&value) {
                Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                Err(e) => {
                    self.compose_status = Some((false, e.into()));
                    None
                }
            }
        };
        if let Some(v) = converted {
            self.compose_binary = binary;
            self.compose_status = None;
            self.compose.update(cx, |e, cx| e.set_value(v, window, cx));
        }
        cx.notify();
    }

    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self
            .selected_stream
            .is_some_and(|id| self.live.contains(&id));
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            let b = Button::new(id).small().label(label);
            if on {
                b.primary()
            } else {
                b.ghost()
            }
        };
        v_flex()
            .flex_none()
            .border_t_1()
            .border_color(c(theme::LINE))
            .bg(c(theme::BG_1))
            .child(ui::section("Send to stream"))
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_1()
                            .items_center()
                            .child(
                                toggle("ws-to-server", "To server", self.compose_to_server)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.compose_to_server = true;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                toggle("ws-to-client", "To client", !self.compose_to_server)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.compose_to_server = false;
                                        cx.notify();
                                    })),
                            )
                            .child(div().w(px(8.)))
                            .child(
                                toggle("ws-fmt-text", "Text", !self.compose_binary).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.set_binary(false, window, cx)
                                    }),
                                ),
                            )
                            .child(
                                toggle("ws-fmt-bin", "Binary (hex)", self.compose_binary).on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.set_binary(true, window, cx)
                                    }),
                                ),
                            )
                            .child(div().flex_1().min_w(px(8.)))
                            .child(
                                Button::new("ws-load")
                                    .ghost()
                                    .small()
                                    .label("Load selected")
                                    .disabled(self.selected_msg.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.load_selected(window, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h(px(96.))
                            .border_1()
                            .border_color(c(theme::LINE))
                            .child(Editor::new(&self.compose).h_full().bordered(false)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(match (&self.compose_status, live) {
                                (Some((ok, msg)), _) => div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(c(if *ok { theme::OK } else { theme::ERR }))
                                    .child(msg.clone()),
                                (None, true) => div().flex_1().child(ui::caption(
                                    "The message is injected into the live connection and recorded",
                                )),
                                (None, false) => div().flex_1().child(ui::caption(
                                    "This stream is closed; only live streams accept messages",
                                )),
                            })
                            .child(
                                Button::new("ws-send")
                                    .primary()
                                    .small()
                                    .icon(IconName::Send)
                                    .label("Send")
                                    .disabled(!live || self.sending)
                                    .on_click(cx.listener(|this, _, _, cx| this.send_compose(cx))),
                            ),
                    ),
            )
    }
}

impl Render for WsHistoryPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_filter(cx);
        let total = self.messages.len();
        let shown = if self.query.is_some() {
            self.messages
                .iter()
                .filter(|(m, p)| self.passes(m, p))
                .count()
        } else {
            total
        };
        h_resizable("ws-split")
            .child(resizable_panel().size(px(360.)).child(
                v_flex()
                    .size_full()
                    .bg(c(theme::BG_1))
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(ui::section_with("Streams", ui::caption(format!("{} streams", self.streams.len()))))
                    .child(if self.streams.is_empty() {
                        ui::empty_state(IconName::Cable, "No streams yet", "WebSocket connections that pass through the proxy are listed here.").into_any_element()
                    } else {
                        div().id("streams").flex_1().min_h_0().overflow_y_scroll().child(self.stream_list(cx)).into_any_element()
                    }),
            ))
            .child(resizable_panel().size(px(320.)).child(
                v_flex()
                    .size_full()
                    .border_r_1()
                    .border_color(c(theme::LINE))
                    .child(ui::section(if self.query.is_some() { format!("Messages ({shown}/{total})") } else { format!("Messages ({total})") }))
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1()
                            .border_b_1()
                            .border_color(c(theme::LINE))
                            .child(Input::new(&self.filter))
                            .when_some(self.filter_error.clone(), |d, e| d.child(div().text_xs().text_color(c(theme::ERR)).child(e))),
                    )
                    .child(div().id("ws-messages").flex_1().min_h_0().overflow_y_scroll().child(self.message_list(cx))),
            ))
            .child(resizable_panel().child(
                v_flex()
                    .size_full()
                    .child(ui::section("Message"))
                    .child(div().flex_1().min_h_0().child(self.detail.clone()))
                    .when(self.selected_stream.is_some(), |d| d.child(self.composer(cx))),
            ))
    }
}

/// Bytes as space-separated hex pairs, 16 per line.
fn to_hex(b: &[u8]) -> String {
    b.chunks(16)
        .map(|row| {
            row.iter()
                .map(|x| format!("{x:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parse hex, ignoring whitespace and an optional `0x` prefix per byte group.
fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    let digits: String = s
        .split_whitespace()
        .map(|w| w.trim_start_matches("0x"))
        .collect();
    if !digits.len().is_multiple_of(2) {
        return Err("Hex needs an even number of digits".into());
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&digits[i..i + 2], 16)
                .map_err(|_| format!("Not hex: {}", &digits[i..i + 2]))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{from_hex, to_hex};

    #[test]
    fn hex_round_trip() {
        let b: Vec<u8> = (0..=40).collect();
        assert_eq!(from_hex(&to_hex(&b)).unwrap(), b);
        assert_eq!(from_hex("0x48 0x69").unwrap(), b"Hi");
        assert!(from_hex("abc").is_err());
        assert!(from_hex("zz").is_err());
    }
}
