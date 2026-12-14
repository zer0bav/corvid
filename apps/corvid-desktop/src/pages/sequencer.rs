//! Sequencer: paste a sample of tokens (one per line) and estimate their randomness.
//! The analysis runs locally via `corvid_service::sequencer`.

use corvid_service::sequencer::{self, SequencerReport, Verdict};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::EditorState;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::*;

use crate::backend::BackendHandle;
use crate::theme::{self, c};
use crate::ui;

pub struct SequencerPage {
    #[allow(dead_code)]
    backend: BackendHandle,
    tokens: Entity<EditorState>,
    report: Option<SequencerReport>,
}

const SAMPLE: &str = "# paste one token per line (session ids, CSRF tokens, …)\n";

impl SequencerPage {
    pub fn new(backend: BackendHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tokens = ui::code_editor(window, cx, SAMPLE);
        SequencerPage {
            backend,
            tokens,
            report: None,
        }
    }

    fn analyze(&mut self, cx: &mut Context<Self>) {
        let text = self.tokens.read(cx).value().to_string();
        let lines: Vec<String> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .map(|l| l.to_string())
            .collect();
        self.report = Some(sequencer::analyze(&lines));
        cx.notify();
    }

    fn verdict_color(v: Verdict) -> u32 {
        match v {
            Verdict::Strong => theme::OK,
            Verdict::Moderate => theme::ACCENT,
            Verdict::Weak => theme::ERR,
            Verdict::Insufficient => theme::FG_FAINT,
        }
    }

    fn metric(label: &'static str, value: String) -> impl IntoElement {
        v_flex()
            .px_3()
            .py_2()
            .min_w(px(120.))
            .border_1()
            .border_color(c(theme::LINE))
            .bg(c(theme::BG_1))
            .child(div().text_xs().text_color(c(theme::FG_DIM)).child(label))
            .child(div().text_color(c(theme::FG)).child(value))
    }

    fn report_view(&self, r: &SequencerReport) -> AnyElement {
        if r.sample_count == 0 {
            return ui::empty_state(
                IconName::Activity,
                "No tokens to analyze",
                "Every line was empty or a comment.",
            )
            .into_any_element();
        }
        let ceiling = (r.sample_count as f64).log2().max(1.0);
        let bars = r.positions.iter().map(|p| {
            let frac = (p.entropy_bits / ceiling).clamp(0.0, 1.0);
            let col = if frac >= 0.8 {
                theme::OK
            } else if frac >= 0.5 {
                theme::ACCENT
            } else {
                theme::ERR
            };
            h_flex()
                .gap_2()
                .items_center()
                .py(px(1.))
                .child(
                    div()
                        .w(px(40.))
                        .text_xs()
                        .text_color(c(theme::FG_DIM))
                        .child(format!("#{}", p.index)),
                )
                .child(
                    div()
                        .w(px(260.))
                        .h(px(10.))
                        .bg(c(theme::SEL))
                        .child(div().h_full().w(relative(frac as f32)).bg(c(col))),
                )
                .child(div().text_xs().text_color(c(theme::FG_DIM)).child(format!(
                    "{:.2} bits · {} distinct",
                    p.entropy_bits, p.distinct
                )))
        });
        v_flex()
            .gap_3()
            .p_3()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().font_weight(FontWeight::MEDIUM).child("Verdict"))
                    .child(ui::tag(
                        r.verdict.as_str(),
                        c(Self::verdict_color(r.verdict)),
                    ))
                    .child(div().text_xs().text_color(c(theme::FG_DIM)).child(format!(
                        "{:.1} bits total across the common prefix",
                        r.total_entropy_bits
                    ))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(Self::metric("Samples", r.sample_count.to_string()))
                    .child(Self::metric("Distinct", r.distinct_tokens.to_string()))
                    .child(Self::metric(
                        "Length",
                        format!("{}–{} (avg {:.1})", r.min_len, r.max_len, r.mean_len),
                    ))
                    .child(Self::metric("Charset", r.charset_size.to_string())),
            )
            .child(ui::section("Per-position entropy"))
            .child(
                div()
                    .id("seq-bars")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(v_flex().children(bars)),
            )
            .into_any_element()
    }
}

impl Render for SequencerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::page_split(
            "sequencer",
            360.,
            true,
                v_flex()
                    .size_full()
                    .child(
                        ui::toolbar()
                            .child(ui::icon(IconName::Activity, 14., theme::ACCENT))
                            .child(ui::caption(format!("{} tokens", self.tokens.read(cx).value().lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).count())))
                            .child(div().flex_1())
                            .child(Button::new("analyze").icon(IconName::Play).label("Analyze").small().primary().on_click(cx.listener(|this, _, _, cx| this.analyze(cx)))),
                    )
                    .child(v_flex().flex_1().min_h_0().child(ui::editor(&self.tokens, false))),
                div().size_full().child(match &self.report {
                    Some(r) => self.report_view(r),
                    None => v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .child(ui::empty_state(IconName::Activity, "No analysis yet", "Paste a sample of tokens, one per line (20+ works best), then press Analyze. Entropy is estimated per character position."))
                        .into_any_element(),
                }),
            cx,
        )
    }
}
