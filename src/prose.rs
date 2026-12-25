//! 折り返す文。デザインシステムの行の高さ（`TextRole::line_height`）を当てる場所は、ここだけです。
//!
//! egui は行の高さを渡さないと書体の値（Lato は 1.2 倍）で並べるので、日本語が 2 行以上になると詰まります。
//! 折り返す文は `egui::Label::wrap` ではなく [`Prose`] か [`ProseUi::prose`] で描きます（`tokens::tests` が見つけます）。
//! 行の高さは文字の大きさから決まるため、呼ぶ側では渡しません。1 行だけのラベルには使いません。

use crate::tokens::TextRole;
use eframe::egui::{
    self, FontSelection, Response, Ui, Widget, WidgetText,
    text::{LayoutJob, TextWrapping},
};

/// 最後の行がこの文字数より短ければ、[`Prose::no_orphan`] が前の行から文字を送ります。
const ORPHAN_CHARS: f32 = 4.0;

/// 行の高さが決まっていない文に、文字の段の行の高さを当てます。
/// 大きさの違う文字が混ざる文は、いちばん高い段にそろえます（行ごとに高さが変わらないように）。
pub(crate) fn space_lines(job: &mut LayoutJob) {
    let height = job
        .sections
        .iter()
        .filter_map(|section| TextRole::line_height_of(&section.format.font_id))
        .reduce(f32::max);
    for section in &mut job.sections {
        section.format.line_height = section.format.line_height.or(height);
    }
}

/// 複数行の入力欄の行の高さを、`role` の段にそろえて `add` を呼びます。
/// `TextEdit` は行の高さを受け取らないため、書体の行の高さとの差を行間として渡します。
pub(crate) fn with_line_spacing<R>(
    ui: &mut Ui,
    role: TextRole,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let natural = ui.fonts_mut(|fonts| fonts.row_height(&role.font()));
    let before = ui.spacing().extra_text_line_spacing;
    ui.spacing_mut().extra_text_line_spacing = role.line_height() - natural;
    let inner = add(ui);
    ui.spacing_mut().extra_text_line_spacing = before;
    inner
}

/// 幅で折り返す文。
#[must_use = "`ui.add` で描く"]
pub(crate) struct Prose {
    text: WidgetText,
    selectable: Option<bool>,
    no_orphan: bool,
}

impl Prose {
    pub(crate) fn new(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            selectable: None,
            no_orphan: false,
        }
    }

    /// 文を選べるようにするか（決めなければ egui の既定）。
    pub(crate) fn selectable(mut self, selectable: bool) -> Self {
        self.selectable = Some(selectable);
        self
    }

    /// 最後の行に 1〜3 文字だけ残るとき、行数を変えずに折り返す幅を狭めます。
    pub(crate) fn no_orphan(mut self) -> Self {
        self.no_orphan = true;
        self
    }
}

impl Widget for Prose {
    fn ui(self, ui: &mut Ui) -> Response {
        let job = self
            .text
            .into_layout_job(ui.style(), FontSelection::Default, ui.text_valign());
        let mut job = std::sync::Arc::unwrap_or_clone(job);
        space_lines(&mut job);
        let label = if self.no_orphan {
            egui::Label::new(without_orphan(ui, job))
        } else {
            egui::Label::new(job)
        };
        let label = match self.selectable {
            Some(selectable) => label.selectable(selectable),
            None => label,
        };
        ui.add(label.wrap())
    }
}

/// 最後の行が短すぎれば、同じ行数に収まる範囲で折り返す幅を半文字ずつ狭めます。
fn without_orphan(ui: &Ui, mut job: LayoutJob) -> std::sync::Arc<egui::Galley> {
    let full = ui.available_width();
    job.wrap = TextWrapping::wrap_at_width(full);
    let size = job
        .sections
        .first()
        .map_or(0.0, |section| section.format.font_id.size);
    let usual = ui.painter().layout_job(job.clone());
    let last = |galley: &egui::Galley| galley.rows.last().map_or(0.0, |row| row.size.x);
    if usual.rows.len() < 2 || last(&usual) >= ORPHAN_CHARS * size {
        return usual;
    }
    (1..=2 * ORPHAN_CHARS as usize)
        .map(|step| {
            job.wrap.max_width = full - step as f32 * size / 2.0;
            ui.painter().layout_job(job.clone())
        })
        .take_while(|galley| galley.rows.len() == usual.rows.len())
        .find(|galley| last(galley) >= ORPHAN_CHARS * size)
        .unwrap_or(usual)
}

/// 役割の文字で、折り返す文を作ります（選べない文字）。
pub(crate) fn wrapped(role: TextRole, value: impl Into<String>, color: egui::Color32) -> Prose {
    Prose::new(egui::RichText::new(value).font(role.font()).color(color)).selectable(false)
}

/// `ui.label` の代わりに、折り返す文を描きます。
pub(crate) trait ProseUi {
    fn prose(&mut self, text: impl Into<WidgetText>) -> Response;
}

impl ProseUi for Ui {
    fn prose(&mut self, text: impl Into<WidgetText>) -> Response {
        self.add(Prose::new(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::RichText;

    /// 幅 `width` の中で `add` を描き、描いた高さと、文字の行の幅を返します。
    fn draw(width: f32, add: impl Fn(&mut Ui) -> Response) -> (f32, Vec<f32>) {
        let mut height = 0.0;
        let mut rows = Vec::new();
        let mut harness = egui_kittest::Harness::builder()
            .with_accessibility_check(false)
            .build_ui(|ui| {
                crate::theme::apply(ui.ctx());
                ui.set_max_width(width);
                height = add(ui).rect.height();
            });
        harness.run_steps(2);
        for shape in &harness.output().shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                rows = text.galley.rows.iter().map(|row| row.size.x).collect();
            }
        }
        drop(harness);
        (height, rows)
    }

    const TEXT: &str = "削除すると元に戻せません。スレッドの返信は残ります。";

    #[test]
    fn 折り返す文の行の高さは段の値になる() {
        for role in [
            TextRole::Title,
            TextRole::Body,
            TextRole::Label,
            TextRole::Caption,
            TextRole::MonoSmall,
        ] {
            let (height, rows) = draw(120.0, |ui| {
                ui.prose(RichText::new(TEXT.repeat(2)).font(role.font()))
            });
            assert!(rows.len() > 2, "{role:?}");
            let expected = role.line_height() * rows.len() as f32;
            assert!((height - expected).abs() <= 0.5, "{role:?}: {height}");
        }
    }

    #[test]
    fn 大きさを書かない文も段の行の高さになる() {
        let (height, rows) = draw(120.0, |ui| ui.prose(TEXT));
        let expected = TextRole::Body.line_height() * rows.len() as f32;
        assert!((height - expected).abs() <= 0.5, "{height}");
    }

    #[test]
    fn 入力欄の行の高さも段の値になり_行間の設定は元に戻る() {
        let role = TextRole::Chat;
        let (height, rows) = draw(300.0, |ui| {
            let before = ui.spacing().extra_text_line_spacing;
            let response = with_line_spacing(ui, role, |ui| {
                let mut text = "1\n2\n3".to_owned();
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .font(role.font())
                        .frame(egui::Frame::NONE)
                        .margin(egui::Margin::ZERO)
                        .desired_rows(1),
                )
            });
            assert_eq!(ui.spacing().extra_text_line_spacing, before);
            response
        });
        assert_eq!(rows.len(), 3);
        assert!((height - 3.0 * role.line_height()).abs() <= 0.5, "{height}");
    }

    #[test]
    fn 最後の行に数文字だけ残さない() {
        let role = TextRole::Label;
        let text = || RichText::new(TEXT).font(role.font());
        // 普通に折り返すと「す。」だけが 2 行目に残る幅。
        let width = role.size() * 24.5;
        let (_, usual) = draw(width, |ui| ui.prose(text()));
        assert_eq!(usual.len(), 2);
        assert!(usual[1] < ORPHAN_CHARS * role.size(), "{usual:?}");
        let (_, kept) = draw(width, |ui| ui.add(Prose::new(text()).no_orphan()));
        assert_eq!(kept.len(), 2);
        assert!(kept[1] >= ORPHAN_CHARS * role.size(), "{kept:?}");
    }
}
