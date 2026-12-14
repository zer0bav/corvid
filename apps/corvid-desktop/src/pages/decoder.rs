//! Decoder: encode/decode text through a chain of codecs, with smart-decode,
//! a live mode and output→input chaining.

use corvid_service::decoder::{self, Codec};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{EditorState, InputEvent};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, c};
use crate::ui;

/// Codec groups for the picker.
const GROUPS: [(&str, &[Codec]); 3] = [
    (
        "Encoding",
        &[
            Codec::Base64,
            Codec::Base64Url,
            Codec::Url,
            Codec::UrlAll,
            Codec::Html,
            Codec::Hex,
            Codec::Unicode,
            Codec::Gzip,
        ],
    ),
    ("Tokens", &[Codec::Jwt]),
    (
        "Hashes",
        &[Codec::Md5, Codec::Sha1, Codec::Sha256, Codec::Sha512],
    ),
];

pub struct DecoderPage {
    input: Entity<EditorState>,
    output: Entity<EditorState>,
    codec: Codec,
    status: Option<(SharedString, u32)>,
    /// Text queued from elsewhere, applied in `render` where a window exists.
    pending: Option<String>,
    /// Re-run the last operation whenever the input changes.
    live: bool,
    /// Direction of the last operation (true = encode).
    last_encode: bool,
    /// Steps applied so far, e.g. "Base64 decode", reset when the input is edited by hand.
    chain: Vec<String>,
    in_len: usize,
    out_len: usize,
    /// Set while we write the input ourselves, so the change handler ignores it.
    writing: bool,
    /// The step that produced the current output, added to `chain` on "Use as input".
    pending_step: Option<String>,
    _subs: Vec<Subscription>,
}

impl DecoderPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = ui::code_editor(window, cx, "");
        let output = ui::code_editor(window, cx, "");
        let subs = vec![cx.subscribe_in(
            &input,
            window,
            |this, state, ev: &InputEvent, window, cx| {
                if let InputEvent::Change = ev {
                    this.in_len = state.read(cx).value().len();
                    if this.writing {
                        return;
                    }
                    this.chain.clear();
                    if this.live {
                        let enc = this.last_encode || this.codec.is_hash();
                        this.run(enc, window, cx);
                    }
                    cx.notify();
                }
            },
        )];
        DecoderPage {
            input,
            output,
            codec: Codec::Base64,
            status: None,
            pending: None,
            live: false,
            last_encode: false,
            chain: Vec::new(),
            in_len: 0,
            out_len: 0,
            writing: false,
            pending_step: None,
            _subs: subs,
        }
    }

    /// Queue text for the input pane (applied in `render`, which has a window).
    pub fn send_input(&mut self, text: String, cx: &mut Context<Self>) {
        self.pending = Some(text);
        cx.notify();
    }

    fn run(&mut self, encode: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self.last_encode = encode;
        let result = if encode {
            decoder::encode(self.codec, text.as_bytes())
        } else {
            decoder::decode(self.codec, text.as_bytes())
        };
        match result {
            Ok(out) => {
                let verb = if self.codec.is_hash() {
                    "hash"
                } else if encode {
                    "encode"
                } else {
                    "decode"
                };
                self.status = Some((
                    format!(
                        "{} {verb}: {} → {} bytes",
                        self.codec.label(),
                        text.len(),
                        out.len()
                    )
                    .into(),
                    theme::OK,
                ));
                self.out_len = out.len();
                self.set_output(&String::from_utf8_lossy(&out), window, cx);
                self.pending_step = Some(format!("{} {verb}", self.codec.label()));
            }
            Err(e) => {
                self.status = Some((
                    format!("{} failed: {e}", self.codec.label()).into(),
                    theme::ERR,
                ))
            }
        }
        cx.notify();
    }

    fn smart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let steps = decoder::smart_decode(text.as_bytes());
        if steps.is_empty() {
            self.status = Some((
                "Nothing to decode: no known encoding layer found".into(),
                theme::WARN,
            ));
            cx.notify();
            return;
        }
        let mut report = String::new();
        for (c, out) in &steps {
            report.push_str(&format!(
                "── {} ──\n{}\n\n",
                c.label(),
                String::from_utf8_lossy(out)
            ));
        }
        let names: Vec<&str> = steps.iter().map(|(c, _)| c.label()).collect();
        self.status = Some((
            format!("{} layer(s) peeled: {}", steps.len(), names.join(" → ")).into(),
            theme::OK,
        ));
        self.out_len = steps.last().map(|(_, o)| o.len()).unwrap_or(0);
        self.set_output(report.trim_end(), window, cx);
        cx.notify();
    }

    fn set_output(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let t = text.to_string();
        self.output.update(cx, |e, cx| e.set_value(t, window, cx));
    }

    /// Move the output into the input so the next codec applies on top of it.
    fn chain_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let out = self.output.read(cx).value().to_string();
        if out.is_empty() {
            return;
        }
        if let Some(step) = self.pending_step.take() {
            self.chain.push(step);
        }
        let chain = std::mem::take(&mut self.chain);
        self.writing = true;
        self.input.update(cx, |e, cx| e.set_value(out, window, cx));
        self.writing = false;
        self.chain = chain;
        self.set_output("", window, cx);
        self.out_len = 0;
        cx.notify();
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.writing = true;
        self.input.update(cx, |e, cx| e.set_value("", window, cx));
        self.writing = false;
        self.set_output("", window, cx);
        self.chain.clear();
        self.pending_step = None;
        self.status = None;
        self.in_len = 0;
        self.out_len = 0;
        cx.notify();
    }

    fn codec_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.codec;
        let mut groups = Vec::new();
        for (g, (name, codecs)) in GROUPS.iter().enumerate() {
            let mut chips = Vec::new();
            for (i, &codec) in codecs.iter().enumerate() {
                chips.push(
                    ui::chip(("codec", g * 100 + i), codec.label(), codec == current).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.codec = codec;
                            if this.live {
                                let enc = this.last_encode || codec.is_hash();
                                this.run(enc, window, cx);
                            }
                            cx.notify();
                        }),
                    ),
                );
            }
            groups.push(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .pr_1()
                            .text_xs()
                            .text_color(c(theme::FG_FAINT))
                            .child(name.to_uppercase()),
                    )
                    .children(chips),
            );
        }
        h_flex()
            .flex_wrap()
            .gap_4()
            .px_3()
            .py_2()
            .bg(c(theme::BG_1))
            .border_b_1()
            .border_color(c(theme::LINE))
            .children(groups)
    }
}

impl Render for DecoderPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.pending.take() {
            self.input.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        let is_hash = self.codec.is_hash();
        let live = self.live;
        let has_out = self.out_len > 0;
        let (status, status_col) = self.status.clone().unwrap_or_else(|| {
            (
                "Pick a codec, then encode or decode. Live re-runs on every edit.".into(),
                theme::FG_DIM,
            )
        });
        ui::column()
            .child(
                ui::toolbar()
                    .child(ui::icon_box(IconName::Binary, theme::ACCENT, 26.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.codec.label()),
                    )
                    .child(ui::caption(if is_hash {
                        "one-way hash"
                    } else {
                        "reversible"
                    }))
                    .child(div().flex_1())
                    .child(
                        ui::switch_chip("live", IconName::Zap, "Live", live, theme::ACCENT)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.live = !this.live;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("encode")
                            .icon(if is_hash {
                                IconName::Hash
                            } else {
                                IconName::Lock
                            })
                            .label(if is_hash { "Hash" } else { "Encode" })
                            .small()
                            .primary()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.run(true, window, cx)),
                            ),
                    )
                    .when(!is_hash, |el| {
                        el.child(
                            Button::new("decode")
                                .icon(IconName::LockOpen)
                                .label("Decode")
                                .small()
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.run(false, window, cx)),
                                ),
                        )
                    })
                    .child(
                        Button::new("smart")
                            .icon(IconName::WandSparkles)
                            .label("Smart decode")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| this.smart(window, cx))),
                    )
                    .child(
                        Button::new("clear")
                            .icon(IconName::Eraser)
                            .ghost()
                            .small()
                            .tooltip("Clear both panes")
                            .on_click(cx.listener(|this, _, window, cx| this.clear(window, cx))),
                    ),
            )
            .child(self.codec_picker(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(ui::section_with(
                        "Input",
                        ui::caption(format!("{} bytes", self.in_len)),
                    ))
                    .when(!self.chain.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .px_3()
                                .py_1()
                                .gap_1()
                                .flex_wrap()
                                .items_center()
                                .bg(c(theme::BG))
                                .border_b_1()
                                .border_color(c(theme::LINE_SOFT))
                                .child(ui::icon(IconName::Link, 12., theme::FG_FAINT))
                                .child(ui::caption("Chain"))
                                .children(self.chain.iter().enumerate().flat_map(|(i, s)| {
                                    let arrow =
                                        (i > 0).then(|| ui::caption("→").into_any_element());
                                    arrow.into_iter().chain(std::iter::once(
                                        ui::tag(s.clone(), c(theme::ACCENT)).into_any_element(),
                                    ))
                                })),
                        )
                    })
                    .child(ui::editor(&self.input, false))
                    .child(ui::section_with(
                        "Output",
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(ui::caption(format!("{} bytes", self.out_len)))
                            .child(
                                Button::new("copy-out")
                                    .icon(IconName::Copy)
                                    .label("Copy")
                                    .ghost()
                                    .xsmall()
                                    .disabled(!has_out)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let out = this.output.read(cx).value().to_string();
                                        cx.write_to_clipboard(ClipboardItem::new_string(out));
                                        this.status = Some(("Output copied".into(), theme::OK));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("chain")
                                    .icon(IconName::ArrowUp)
                                    .label("Use as input")
                                    .ghost()
                                    .xsmall()
                                    .disabled(!has_out)
                                    .tooltip("Move the output up to apply another codec on top")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.chain_output(window, cx)
                                    })),
                            ),
                    ))
                    .child(ui::editor(&self.output, true)),
            )
            .child(
                h_flex()
                    .h(px(26.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(c(theme::BG_1))
                    .border_t_1()
                    .border_color(c(theme::LINE))
                    .child(div().size(px(6.)).bg(c(status_col)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(c(if status_col == theme::FG_DIM {
                                theme::FG_DIM
                            } else {
                                status_col
                            }))
                            .child(status),
                    ),
            )
    }
}
