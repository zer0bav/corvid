//! Comparer: diff two blobs (paste or send-to from elsewhere) line by line.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::input::EditorState;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, c};
use crate::ui;

pub struct ComparerPage {
    left: Entity<EditorState>,
    right: Entity<EditorState>,
    diff: Option<Entity<DiffState>>,
    unified: bool,
    ignore_ws: bool,
    ignore_case: bool,
    stats: Option<(usize, usize, usize)>,
    status: Option<SharedString>,
    pending: Option<(bool, String)>,
    swap: bool,
    clear: bool,
}

fn normalize(s: &str, ws: bool, case: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for line in s.lines() {
        let l = if ws { line.split_whitespace().collect::<Vec<_>>().join(" ") } else { line.to_string() };
        out.push_str(&if case { l.to_lowercase() } else { l });
        out.push('\n');
    }
    out
}

impl ComparerPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        ComparerPage {
            left: ui::code_editor(window, cx, ""),
            right: ui::code_editor(window, cx, ""),
            diff: None,
            unified: false,
            ignore_ws: false,
            ignore_case: false,
            stats: None,
            status: None,
            pending: None,
            swap: false,
            clear: false,
        }
    }

    pub fn send_side(&mut self, right: bool, text: String, cx: &mut Context<Self>) {
        self.pending = Some((right, text));
        self.diff = None;
        self.stats = None;
        cx.notify();
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        let a = normalize(&self.left.read(cx).value(), self.ignore_ws, self.ignore_case);
        let b = normalize(&self.right.read(cx).value(), self.ignore_ws, self.ignore_case);
        if a.trim().is_empty() && b.trim().is_empty() {
            self.status = Some("Paste something on both sides first".into());
            cx.notify();
            return;
        }
        if a == b {
            self.diff = None;
            self.stats = Some((0, 0, a.lines().count()));
            self.status = Some("Both sides are identical".into());
            cx.notify();
            return;
        }
        let (patch, added, removed, same) = unified_diff("original", "modified", &a, &b);
        match DiffFile::parse(&patch) {
            Ok(files) => {
                let diff = cx.new(|cx| DiffState::new(files, cx));
                self.diff = Some(diff);
                self.stats = Some((added, removed, same));
                self.status = None;
            }
            Err(e) => self.status = Some(format!("Diff error: {e}").into()),
        }
        cx.notify();
    }

    fn side(&self, id: &'static str, title: &'static str, ed: &Entity<EditorState>, color: u32, cx: &App) -> impl IntoElement {
        let text = ed.read(cx).value().to_string();
        let meta = format!("{} lines · {}", text.lines().count(), ui::human_bytes(text.len() as i64));
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                ui::section_with(
                    title,
                    h_flex().gap_2().child(div().text_xs().text_color(c(theme::FG_DIM)).child(meta)).child(
                        Button::new(id)
                            .icon(IconName::Copy)
                            .xsmall()
                            .ghost()
                            .tooltip("Copy")
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
                    ),
                )
                .border_l_2()
                .border_color(c(color)),
            )
            .child(ui::editor(ed, false))
    }

    fn inputs(&self, cx: &App) -> impl IntoElement {
        h_flex()
            .items_stretch()
            .flex_1()
            .min_h_0()
            .child(div().flex_1().min_w_0().flex().border_r_1().border_color(c(theme::LINE)).child(self.side("copy-l", "Original", &self.left, theme::ERR, cx)))
            .child(div().flex_1().min_w_0().flex().child(self.side("copy-r", "Modified", &self.right, theme::OK, cx)))
    }
}

impl Render for ComparerPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((right, text)) = self.pending.take() {
            let target = if right { &self.right } else { &self.left };
            target.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        if std::mem::take(&mut self.swap) {
            let a = self.left.read(cx).value().to_string();
            let b = self.right.read(cx).value().to_string();
            self.left.update(cx, |e, cx| e.set_value(b, window, cx));
            self.right.update(cx, |e, cx| e.set_value(a, window, cx));
        }
        if std::mem::take(&mut self.clear) {
            self.left.update(cx, |e, cx| e.set_value("", window, cx));
            self.right.update(cx, |e, cx| e.set_value("", window, cx));
        }
        let unified = self.unified;
        let showing = self.diff.is_some();
        let stats = self.stats.map(|(a, r, s)| {
            let total = (a + r + s).max(1);
            let sim = s * 100 / total;
            h_flex()
                .gap_1()
                .child(ui::tag(format!("+{a}"), c(theme::OK)))
                .child(ui::tag(format!("−{r}"), c(theme::ERR)))
                .child(ui::tag(format!("{s} same"), c(theme::FG_DIM)))
                .child(ui::tag(format!("{sim}% similar"), c(theme::ACCENT)))
        });
        ui::column()
            .child(
                ui::toolbar()
                    .child(ui::icon(IconName::Replace, 14., theme::ACCENT))
                    .child(ui::caption(if showing { "Differences" } else { "Paste two blobs, or send them from History / Replay" }))
                    .children(stats)
                    .child(div().flex_1())
                    .when_some(self.status.clone(), |el, s| el.child(div().text_xs().text_color(c(theme::FG_DIM)).child(s)))
                    .child(ui::chip("ws", "Ignore whitespace", self.ignore_ws).on_click(cx.listener(|this, _, _, cx| {
                        this.ignore_ws = !this.ignore_ws;
                        if this.diff.is_some() {
                            this.compare(cx);
                        }
                        cx.notify();
                    })))
                    .child(ui::chip("case", "Ignore case", self.ignore_case).on_click(cx.listener(|this, _, _, cx| {
                        this.ignore_case = !this.ignore_case;
                        if this.diff.is_some() {
                            this.compare(cx);
                        }
                        cx.notify();
                    })))
                    .child(
                        Button::new("mode")
                            .icon(if unified { IconName::Menu } else { IconName::PanelLeft })
                            .label(if unified { "Unified" } else { "Split" })
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.unified = !this.unified;
                                cx.notify();
                            })),
                    )
                    .when(!showing, |el| {
                        el.child(Button::new("swap").icon(IconName::ArrowLeftRight).label("Swap").small().ghost().on_click(cx.listener(|this, _, _, cx| {
                            this.swap = true;
                            cx.notify();
                        })))
                        .child(Button::new("clear").icon(IconName::Trash).label("Clear").small().ghost().on_click(cx.listener(|this, _, _, cx| {
                            this.clear = true;
                            this.stats = None;
                            this.status = None;
                            cx.notify();
                        })))
                    })
                    .when(showing, |el| {
                        el.child(Button::new("edit").icon(IconName::Pencil).label("Edit inputs").small().ghost().on_click(cx.listener(|this, _, _, cx| {
                            this.diff = None;
                            cx.notify();
                        })))
                    })
                    .child(Button::new("compare").icon(IconName::Play).label("Compare").small().primary().on_click(cx.listener(|this, _, _, cx| this.compare(cx)))),
            )
            .child(match &self.diff {
                None => self.inputs(cx).into_any_element(),
                Some(state) => div()
                    .flex_1()
                    .min_h_0()
                    .child(Diff::new(state).line_number(true).syntax_highlight(true).split_ratio(if unified { 1.0 } else { 0.5 }))
                    .into_any_element(),
            })
    }
}

fn unified_diff(from: &str, to: &str, a: &str, b: &str) -> (String, usize, usize, usize) {
    let a: Vec<&str> = a.lines().collect();
    let b: Vec<&str> = b.lines().collect();
    let (n, m) = (a.len(), b.len());
    // LCS length table.
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    // Backtrace into a sequence of ops.
    let (mut i, mut j) = (0usize, 0usize);
    let mut ops: Vec<(char, &str)> = Vec::new();
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(('-', a[i]));
        i += 1;
    }
    while j < m {
        ops.push(('+', b[j]));
        j += 1;
    }

    let added = ops.iter().filter(|o| o.0 == '+').count();
    let removed = ops.iter().filter(|o| o.0 == '-').count();
    let same = ops.len() - added - removed;
    let mut out = format!("--- {from}\n+++ {to}\n@@ -1,{} +1,{} @@\n", n.max(1), m.max(1));
    for (sign, line) in ops {
        out.push(sign);
        out.push_str(line);
        out.push('\n');
    }
    (out, added, removed, same)
}
