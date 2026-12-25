//! ウォークスルーの画面（tanacode の renderer/walkthrough の移植）。エディタの下に出す説明の吹き出しと、
//! 利用者が別のファイルを見ているときの帯。

use crate::overlay::Tip;
use crate::{
    diff::Patch,
    icons::{ButtonStyle, ButtonTone, Icon, icon_button, text_button},
    prose::ProseUi,
    theme, tokens,
    walkthrough::{Step, View, Walkthrough},
};
use eframe::egui::{self, Frame, RichText, Ui};
use std::{collections::HashMap, path::Path};

/// 吹き出しが、エディタの高さのうち取ってよい割合（残りはコードを見せる）。
const CALLOUT_SHARE: f32 = 0.7;
/// 説明の欄（差分も含む）の高さの上限。高い窓でも、説明しているコードの見える所を減らさない。
const CALLOUT_BODY_MAX: f32 = 260.0;
/// 低い窓でも見せたい説明の高さ（本文の 2 行）。
const CALLOUT_BODY_MIN: f32 = 2.0 * tokens::TextRole::Body.line_height();

/// 画面の状態。
#[derive(Default)]
pub(crate) struct WalkView {
    /// 最後に読んだ変わり目の数。
    pub revision: u64,
    /// エージェントごとの、画面が扱った最後の `seq`。
    pub handled: HashMap<String, u64>,
    /// 別のエージェントを見ていた間に示されたもの（そのエージェントに戻ったら開く）。
    pub unseen: Vec<String>,
    /// 利用者が示している場所を見ているか（エージェントが次を示したときにエディタを動かすか）。
    pub following: bool,
    pub question: String,
    /// 差分の表示の取り置き（場所と `seq`）。
    diff: Option<((String, usize, usize), Option<Patch>)>,
}

/// 点で並べるステップの数の上限。超えたら点の代わりに「12/34」を出します。
const MAX_DOTS: usize = 12;

/// 吹き出しでの操作。
pub(crate) enum Action {
    Go(usize),
    Close,
    Ask(String),
}

/// 文言。
pub(crate) struct Texts {
    /// `{title}`
    pub header: String,
    /// `{step}` `{total}`
    pub count: String,
    pub aside: String,
    pub previous: String,
    pub next: String,
    pub finish: String,
    /// `{step}` `{total}`
    pub back_to: String,
    pub close: String,
    pub ask_placeholder: String,
    pub ask: String,
    pub no_diff: String,
}

impl Texts {
    /// `t` は、文言の鍵から今の言葉を引く口。
    pub(crate) fn new(t: &dyn Fn(&str) -> String) -> Self {
        Self {
            header: t("walkthrough_header"),
            count: t("walkthrough_count"),
            aside: t("walkthrough_aside"),
            previous: t("walkthrough_previous"),
            next: t("walkthrough_next"),
            finish: t("walkthrough_finish"),
            back_to: t("walkthrough_back_to"),
            close: t("walkthrough_close"),
            ask_placeholder: t("walkthrough_ask_placeholder"),
            ask: t("walkthrough_ask"),
            no_diff: t("walkthrough_no_diff"),
        }
    }
}

/// 吹き出しの見出し: 題・何番目か（`count`。寄り道のときは無し）・示しているファイルの場所・閉じる ×。× を押したら真。
/// 幅が足りないときは、場所を次の段に送り、題だけを「…」で切ります（何番目かは、いつも全部見せる）。切った字は、
/// 乗せると全部が出ます。
fn header(ui: &mut Ui, title: &str, count: Option<&str>, place: &str, close: &str) -> bool {
    let caption = tokens::TextRole::Caption.font();
    let mono = tokens::TextRole::MonoSmall.font();
    let label = |text: &str, font: &egui::FontId, color| {
        egui::Label::new(RichText::new(text).font(font.clone()).color(color))
    };
    let location = || label(place, &mono, theme::TEXT_TERTIARY).truncate();
    let mut closed = false;
    let mut below = false;
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            closed = icon_button(ui, Icon::Close, ButtonStyle::Small, close, true).clicked();
            let gap = ui.spacing().item_spacing.x;
            let width = |text: &str, font: &egui::FontId| {
                ui.painter()
                    .layout_no_wrap(text.to_owned(), font.clone(), theme::IDE)
                    .size()
                    .x
            };
            // 何番目かの字と、その前の間。
            let count_width = count.map_or(0.0, |count| width(count, &caption) + gap);
            below = width(title, &caption) + count_width + gap + width(place, &mono)
                > ui.available_width();
            if !below {
                ui.add(location());
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let room = (ui.available_width() - count_width).max(0.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(label(title, &caption, theme::TEXT_SECONDARY).truncate());
                });
                if let Some(count) = count {
                    ui.add(label(count, &caption, theme::TEXT_SECONDARY).extend());
                }
            });
        });
    });
    if below {
        ui.add(location());
    }
    closed
}

impl WalkView {
    /// 差分（view が diff のとき）。範囲に重なるかたまりだけを出します。
    fn diff_of(&mut self, root: &Path, step: &Step) -> Option<&Patch> {
        let key = (step.path.clone(), step.start, step.end);
        if self.diff.as_ref().is_none_or(|(known, _)| *known != key) {
            let patch = step_diff(root, step);
            self.diff = Some((key, patch));
        }
        self.diff.as_ref().and_then(|(_, patch)| patch.as_ref())
    }

    /// エディタの下の吹き出し。
    pub(crate) fn callout(
        &mut self,
        ui: &mut Ui,
        root: &Path,
        walkthrough: &Walkthrough,
        texts: &Texts,
        patch_view: &dyn Fn(&mut Ui, &Patch),
    ) -> Option<Action> {
        let step = walkthrough.shown_step()?.clone();
        let total = walkthrough.steps.len();
        let current = walkthrough.current;
        let mut action = None;
        let frame = Frame::new()
            .fill(theme::BG_SURFACE)
            .stroke(egui::Stroke::new(1.0, theme::BORDER_FOCUS))
            .inner_margin(tokens::pad(tokens::SP_16, tokens::SP_12));
        // 中身に使える高さ（枠を除く）。枠が中身より小さいと、下のボタンが窓の外へ出て押せなくなるので、枠の上限は
        // 使える所いっぱいにし、`CALLOUT_SHARE` までに収めるのは、下で説明の欄の高さを決めて行う。
        let height = ui.available_height();
        // `Panel` は、大きさを変える境の線の太さを、枠の外側に足す。
        let line = ui.visuals().widgets.noninteractive.bg_stroke.width;
        let edges = frame.total_margin().sum().y + line;
        egui::Panel::bottom("walkthrough_callout")
            .resizable(true)
            .max_size(height)
            .frame(frame)
            .show(ui, |ui| {
                let top = ui.cursor().top();
                // 何番目かは、下の点の並び（多くて並べないときだけ文字）で出す。
                let count = texts
                    .count
                    .replace("{step}", &(current + 1).to_string())
                    .replace("{total}", &total.to_string());
                let (title, count) = if walkthrough.aside.is_some() {
                    (texts.aside.clone(), None)
                } else {
                    let title = texts.header.replace("{title}", &walkthrough.title);
                    (title, (total > MAX_DOTS).then_some(count.as_str()))
                };
                if header(ui, &title, count, &step.location(), &texts.close) {
                    action = Some(Action::Close);
                }
                // 説明の欄は、見出しと、下の 2 段（質問の欄・戻ると次へ）を引いた残り。長い説明は、この中で
                // スクロールする。とても低い窓では、枠を `CALLOUT_SHARE` より広げて説明を少しでも見せ、それでも
                // 足りなければ質問の欄を出さない（× と、戻る・次へは、いつも押せる）。
                let gap = ui.spacing().item_spacing.y;
                let header = ui.cursor().top() - top;
                let question = tokens::SP_8 + tokens::CTL_MD + gap;
                let buttons = tokens::SP_4 + tokens::CTL_MD;
                let room = |share: f32| height * share - edges - header - gap - buttons;
                let asks = room(1.0) - question >= 0.0;
                let taken = if asks { question } else { 0.0 };
                let body = (room(CALLOUT_SHARE) - taken)
                    .clamp(CALLOUT_BODY_MIN, CALLOUT_BODY_MAX)
                    .min(room(1.0) - taken)
                    .max(0.0);
                // 枠の今の高さに関わらず、決めた高さまで一度に広げる。
                let area = egui::Rect::from_min_size(
                    ui.cursor().min,
                    egui::vec2(ui.available_width(), body),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("walkthrough_body")
                        .max_height(body)
                        .min_scrolled_height(0.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if !step.title.is_empty() {
                                ui.prose(
                                    RichText::new(&step.title)
                                        .strong()
                                        .color(theme::TEXT_HEADING),
                                );
                            }
                            let options = crate::markdown::Options {
                                on_surface: true,
                                ..Default::default()
                            };
                            let size = tokens::TextRole::Body.size();
                            crate::markdown::show_with(ui, &step.body, size, &options);
                            if step.view == View::Diff {
                                ui.add_space(tokens::SP_8);
                                match self.diff_of(root, &step) {
                                    Some(patch) if !patch.lines.is_empty() => patch_view(ui, patch),
                                    _ => {
                                        ui.prose(
                                            RichText::new(&texts.no_diff)
                                                .small()
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                    }
                                }
                            }
                        });
                });
                if asks {
                    ui.add_space(tokens::SP_8);
                    // 送るボタンを右端に先に置き、残りの幅を質問の欄にする（英語で文字が伸びても切れない）。
                    // 行の高さを欄の高さに決める（決めないと、右から並べる型が残りの高さを全部取り、
                    // 下の「前へ」「次へ」が吹き出しの外に押し出されて押せなくなる）。
                    let row = egui::vec2(ui.available_width(), tokens::CTL_MD);
                    ui.allocate_ui_with_layout(
                        row,
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            let ready = !self.question.trim().is_empty();
                            let send = ui
                                .add_enabled_ui(ready, |ui| {
                                    text_button(ui, Icon::Send, &texts.ask, ButtonTone::Primary)
                                })
                                .inner
                                .tip_keys(&texts.ask, "Enter")
                                .clicked();
                            let id = ui.scope_id().with("walkthrough_question");
                            let response = crate::widgets::TextField::single(&mut self.question)
                                .id(id)
                                .hint(texts.ask_placeholder.clone())
                                .show(ui);
                            let enter = response.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if (enter || send) && ready {
                                action = Some(Action::Ask(std::mem::take(&mut self.question)));
                            }
                        },
                    );
                }
                ui.add_space(tokens::SP_4);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                    if walkthrough.aside.is_some() {
                        let back = texts
                            .back_to
                            .replace("{step}", &(current + 1).to_string())
                            .replace("{total}", &total.to_string());
                        if total > 0
                            && text_button(ui, Icon::ArrowLeft, &back, ButtonTone::Normal).clicked()
                        {
                            action = Some(Action::Go(current));
                        }
                        return;
                    }
                    if ui
                        .add_enabled_ui(current > 0, |ui| {
                            text_button(ui, Icon::ArrowLeft, &texts.previous, ButtonTone::Normal)
                        })
                        .inner
                        .clicked()
                    {
                        action = Some(Action::Go(current - 1));
                    }
                    if current + 1 < total {
                        if text_button(ui, Icon::ArrowRight, &texts.next, ButtonTone::Normal)
                            .clicked()
                        {
                            action = Some(Action::Go(current + 1));
                        }
                    } else if text_button(ui, Icon::Check, &texts.finish, ButtonTone::Normal)
                        .clicked()
                    {
                        action = Some(Action::Close);
                    }
                    // 見たステップの印。
                    for index in 0..if total > MAX_DOTS { 0 } else { total } {
                        let color = if index == current {
                            theme::IDE
                        } else if walkthrough.visited.contains(&index) {
                            theme::TEXT_SECONDARY
                        } else {
                            theme::BORDER_STRONG
                        };
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::click());
                        ui.painter().circle_filled(rect.center(), 3.0, color);
                        if response.tip(&walkthrough.steps[index].title).clicked() {
                            action = Some(Action::Go(index));
                        }
                    }
                });
            });
        action
    }
}

/// 帯（エージェントが示している場所を利用者が見ていないとき・閉じたウォークスルー）。案内の Banner
/// （Walkthrough）で、押すと開くかを返します。
pub(crate) fn band(ui: &mut Ui, text: &str, open: &str) -> bool {
    crate::status_ui::Banner::new(crate::status_ui::BannerMark::Guide(Icon::Walkthrough), text)
        .show(
            ui,
            &[crate::status_ui::BannerAction::new(
                Icon::ArrowRight,
                open,
                ButtonTone::Normal,
            )],
        )
        .is_some()
}

/// ステップの範囲に重なる、ブランチの差分（基点が無ければ `None`）。Mac の吹き出しと、スマホの画面で使います。
pub(crate) fn step_diff(root: &Path, step: &Step) -> Option<Patch> {
    let info = crate::git::repo_info(root);
    crate::git::branch_base(root, &info).map(|base| {
        let (before, after) = crate::git::branch_diff_sides(root, &base.merge_base, &step.path);
        hunks_in(&crate::diff::unified(&before, &after), step.start, step.end)
    })
}

/// 差分のうち、作業ツリーの側で `start`〜`end` 行に重なるかたまりだけ。
fn hunks_in(patch: &Patch, start: usize, end: usize) -> Patch {
    let mut kept = Patch::default();
    let mut hunk: Vec<String> = Vec::new();
    let mut overlaps = false;
    let mut line = 0;
    let flush = |hunk: &mut Vec<String>, overlaps: bool, kept: &mut Patch| {
        if overlaps {
            for text in hunk.iter() {
                if text.starts_with('+') {
                    kept.added += 1;
                } else if text.starts_with('-') {
                    kept.removed += 1;
                }
            }
            kept.lines.append(hunk);
        }
        hunk.clear();
    };
    for text in &patch.lines {
        if let Some(header) = text.strip_prefix("@@") {
            flush(&mut hunk, overlaps, &mut kept);
            overlaps = false;
            // 「@@ -a,b +c,d @@」の c。
            line = header
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|part| part.split(',').next())
                .and_then(|number| number.parse::<usize>().ok())
                .unwrap_or(1);
            hunk.push(text.clone());
            continue;
        }
        if text.starts_with('-') {
            if (start..=end).contains(&line) {
                overlaps = true;
            }
        } else {
            if (start..=end).contains(&line) && text.starts_with('+') {
                overlaps = true;
            }
            line += 1;
        }
        hunk.push(text.clone());
    }
    flush(&mut hunk, overlaps, &mut kept);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 窓いっぱいの大きさのエディタに吹き出しを出した画面と、押された操作。
    fn callout_harness(
        size: egui::Vec2,
        walk: Walkthrough,
    ) -> egui_kittest::Harness<'static, Vec<&'static str>> {
        let english: HashMap<String, String> =
            serde_json::from_str(include_str!("../assets/locales/en.json")).unwrap();
        let texts = Texts::new(&|key| english[key].clone());
        // 差分のステップには、git を読まずに、欄よりずっと長い差分を渡す。
        let diff = walk
            .shown_step()
            .filter(|step| step.view == View::Diff)
            .map(|step| {
                let patch = Patch {
                    lines: (0..200).map(|line| format!("+line {line}")).collect(),
                    ..Patch::default()
                };
                ((step.path.clone(), step.start, step.end), Some(patch))
            });
        let mut view = WalkView {
            question: "Why?".to_owned(),
            diff,
            ..WalkView::default()
        };
        let draw_patch = |ui: &mut Ui, patch: &Patch| {
            for line in &patch.lines {
                ui.label(line);
            }
        };
        let mut harness = egui_kittest::Harness::builder()
            .with_size(size)
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui_state(
                move |ui, done: &mut Vec<&'static str>| {
                    let rect = ui.ctx().content_rect();
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    child.set_clip_rect(rect);
                    let action =
                        view.callout(&mut child, Path::new("/"), &walk, &texts, &draw_patch);
                    done.extend(action.map(|action| match action {
                        Action::Go(0) => "back",
                        Action::Go(_) => "next",
                        Action::Close => "close",
                        Action::Ask(_) => "ask",
                    }));
                },
                Vec::new(),
            );
        harness.run_steps(6);
        harness
    }

    fn walk(body: &str, steps: usize, current: usize, aside: bool) -> Walkthrough {
        let step = Step {
            path: "src/invoice/tax_rate.ts".to_owned(),
            start: 120,
            end: 148,
            title: "How the rate is read".to_owned(),
            body: body.to_owned(),
            view: View::File,
        };
        Walkthrough {
            title: "Move the tax rate into the settings".to_owned(),
            steps: vec![step.clone(); steps],
            open: true,
            current,
            aside: aside.then_some(step),
            visited: vec![0],
            moved_by: crate::walkthrough::Mover::Agent,
            seq: 1,
            shown: None,
        }
    }

    #[test]
    fn 吹き出しのボタンは_説明が長くても窓が低くても_枠の中に収まって押せる() {
        use egui_kittest::kittest::Queryable;
        const CLOSE: &str = "Close the walkthrough";
        let long = "A long paragraph about the change and why it was made this way. ".repeat(40);
        // 枠の線と内側の余白。
        let edge = 1.0 + tokens::SP_12;
        for width in [260.0, 350.0, 700.0] {
            for height in [150.0, 200.0, 260.0, 500.0, 900.0] {
                for body in ["Short.", long.as_str()] {
                    for (current, aside) in [(0, false), (1, false), (0, true)] {
                        let case = format!("{width}x{height} {} {current} {aside}", body.len());
                        let size = egui::vec2(width, height);
                        // 見る物: × と、下の段のボタン（出る文字と、押した結果）。
                        let buttons: &[(&str, &str)] = match (current, aside) {
                            (_, true) => {
                                &[(CLOSE, "close"), ("Back to the walkthrough (1/3)", "back")]
                            }
                            (0, _) => &[(CLOSE, "close"), ("Next", "next")],
                            _ => &[(CLOSE, "close"), ("Back", "back"), ("Next", "next")],
                        };
                        let mut harness = callout_harness(size, walk(body, 3, current, aside));
                        for (label, wanted) in buttons {
                            let button = harness
                                .query_by_role_and_label(egui::accesskit::Role::Button, label)
                                .unwrap_or_else(|| panic!("{case}: {label} が無い"));
                            let rect = button.rect();
                            assert!(rect.top() >= edge - 0.6, "{case} {label}: {rect:?}");
                            assert!(
                                rect.bottom() <= height - edge + 0.6
                                    && rect.right() <= width - edge + 0.6,
                                "{case} {label}: {rect:?}"
                            );
                            button.click();
                            harness.run_steps(2);
                            assert_eq!(
                                std::mem::take(harness.state_mut()),
                                [*wanted],
                                "{case} {label}"
                            );
                        }
                        // 質問の欄は、下のボタンの上に収まる（とても低い窓では出さない）。
                        let below = harness
                            .get_by_role_and_label(
                                egui::accesskit::Role::Button,
                                buttons.last().unwrap().0,
                            )
                            .rect();
                        let ask = harness
                            .query_by_role_and_label(egui::accesskit::Role::Button, "Ask")
                            .map(|node| node.rect());
                        assert!(ask.is_some() || height < 260.0, "{case}: 質問の欄が無い");
                        if let Some(ask) = ask {
                            assert!(ask.bottom() <= below.top(), "{case}: {ask:?} {below:?}");
                        }
                        // ふつうの高さでは、長い説明でもコードを見せる分（3 割）を残す。
                        let close = harness.get_by_label(CLOSE).rect();
                        if height >= 500.0 {
                            assert!(close.top() >= height * 0.3, "{case}: {close:?}");
                        }
                        // 高い窓の長い説明も、欄は 260 まで（説明しているコードの見える所を減らさない）。
                        if height >= 900.0 && body.len() > 100 {
                            let space = body_space(&harness);
                            assert!((250.0..=261.0).contains(&space), "{case}: {space}");
                        }
                    }
                }
            }
        }
    }

    /// 説明の欄の高さ（見出しの下から、質問の欄の上まで。間を除く）。
    fn body_space(harness: &egui_kittest::Harness<'static, Vec<&'static str>>) -> f32 {
        use egui_kittest::kittest::Queryable;
        let close = harness.get_by_label("Close the walkthrough").rect();
        let place = harness
            .get_by_label("src/invoice/tax_rate.ts:120-148")
            .rect();
        let ask = harness
            .get_by_role_and_label(egui::accesskit::Role::Button, "Ask")
            .rect();
        let gap = harness.ctx.global_style().spacing.item_spacing.y;
        ask.top() - close.bottom().max(place.bottom()) - 2.0 * gap - tokens::SP_8
    }

    #[test]
    fn 差分を添えた吹き出しも_低い窓でボタンが枠の中に収まる() {
        use egui_kittest::kittest::Queryable;
        for width in [260.0, 350.0, 700.0] {
            let mut walk = walk("Short.", 3, 1, false);
            walk.steps[1].view = View::Diff;
            let mut harness = callout_harness(egui::vec2(width, 500.0), walk);
            assert!(
                harness.query_by_label("+line 0").is_some(),
                "{width}: 差分が無い"
            );
            let space = body_space(&harness);
            assert!((40.0..=261.0).contains(&space), "{width}: {space}");
            for (label, wanted) in [
                ("Close the walkthrough", "close"),
                ("Back", "back"),
                ("Next", "next"),
            ] {
                let button = harness.get_by_role_and_label(egui::accesskit::Role::Button, label);
                let rect = button.rect();
                assert!(
                    rect.top() >= 150.0 && rect.bottom() <= 500.0 - tokens::SP_12 - 0.4,
                    "{width} {label}: {rect:?}"
                );
                button.click();
                harness.run_steps(2);
                assert_eq!(std::mem::take(harness.state_mut()), [wanted], "{width}");
            }
        }
    }

    #[test]
    fn 吹き出しの見出しは_狭くても何番目かを全部見せ_字を重ねない() {
        use egui_kittest::kittest::Queryable;
        let titles = [
            "Tax",
            "Move the tax rate into the settings and keep the old value",
        ];
        let place = "src/invoice/tax_rate.ts:120-148";
        for title in titles {
            for count in [Some("12/34"), None] {
                for width in (200..=900).step_by(30) {
                    let width = width as f32;
                    let mut harness = egui_kittest::Harness::builder()
                        // kittest は外側に 8 の余白を取る。
                        .with_size(egui::vec2(width + 16.0, 80.0))
                        .with_accessibility_check(false)
                        .with_context_setup(theme::apply)
                        .build_ui(move |ui| {
                            header(ui, title, count, place, "Close");
                        });
                    harness.run_steps(2);
                    let rect = |text: &str| harness.get_by_label(text).rect();
                    let mut row = vec![rect(title)];
                    if let Some(count) = count {
                        let full = harness.ctx.fonts_mut(|fonts| {
                            fonts
                                .layout_no_wrap(
                                    count.to_owned(),
                                    tokens::TextRole::Caption.font(),
                                    theme::IDE,
                                )
                                .size()
                                .x
                        });
                        let shown = rect(count);
                        assert!(shown.width() >= full - 0.5, "{width}: {shown:?} < {full}");
                        row.push(shown);
                    }
                    let place = rect(place);
                    if place.center().y < row[0].bottom() {
                        row.push(place);
                    }
                    row.push(rect("Close"));
                    for pair in row.windows(2) {
                        assert!(pair[0].right() <= pair[1].left() + 0.1, "{width}: {row:?}");
                    }
                    assert!(place.right() <= width + 8.1, "{width}: {place:?}");
                    assert!(
                        row.last().unwrap().right() <= width + 8.1,
                        "{width}: {row:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn 範囲に重なるかたまりだけを残す() {
        let before = (1..=30)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let after = before.replace("l3\n", "L3\n").replace("l25\n", "L25\n");
        let patch = crate::diff::unified(&before, &after);
        let near = hunks_in(&patch, 24, 26);
        assert!(near.lines.iter().any(|line| line == "+L25"));
        assert!(!near.lines.iter().any(|line| line == "+L3"));
        assert_eq!((near.added, near.removed), (1, 1));
        assert!(hunks_in(&patch, 12, 14).lines.is_empty());
    }
}
