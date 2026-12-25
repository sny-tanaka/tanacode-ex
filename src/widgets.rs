//! 入力と選択の部品。正本は `docs/design/system/components/` の TextField・Select・ModelPicker・
//! Choice・Segmented・Stepper・GridPicker です。
//!
//! 数字は `tokens.rs` の段、色は `theme.rs` と `tokens.rs` の定数だけを使います。
//! 選んでいる印は紫（`IDE`・`BG_SELECTED_IDE`）にそろえ、選ぶ項目にはアイコンを付けます。

use crate::fx;
use crate::icons::{ButtonStyle, Icon, IconSize, icon_button};
use crate::overlay::Tip;
use crate::prose::{self, Prose};
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{
    self, Align, Color32, Frame, Id, Key, Layout, Margin, Pos2, Rect, Response, RichText, Role,
    Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetInfo,
    epaint::RectShape,
    text::{LayoutJob, TextWrapping},
};
use std::sync::Arc;

// ---- 共通 ----

/// 1 行に収まるよう、あふれた分を末尾の「…」で切った文字。
fn elided(ui: &Ui, text: &str, role: TextRole, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), role.font(), color);
    job.wrap = TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// 真ん中を「…」で省いた文字（パスの表示。頭と終わりのファイル名を残す）。
fn elided_middle(
    ui: &Ui,
    text: &str,
    role: TextRole,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let layout = |text: String| ui.painter().layout_no_wrap(text, role.font(), color);
    let full = layout(text.to_owned());
    if full.size().x <= width {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 1 {
        keep -= 1;
        let head = keep / 2;
        let tail = keep - head;
        let candidate: String = chars[..head]
            .iter()
            .chain(std::iter::once(&'…'))
            .chain(&chars[chars.len() - tail..])
            .collect();
        let galley = layout(candidate);
        if galley.size().x <= width {
            return galley;
        }
    }
    layout("…".to_owned())
}

/// 欄の箱の枠の色（エラー・乗せた／フォーカス・ふだん）。無効なら薄くします。
fn field_border(error: bool, active: bool, enabled: bool) -> Color32 {
    let color = if error {
        theme::DANGER
    } else if active {
        theme::BORDER_FOCUS
    } else {
        theme::BORDER_STRONG
    };
    if enabled { color } else { fx::disabled(color) }
}

/// 無効なら薄くした色。
fn dim(color: Color32, enabled: bool) -> Color32 {
    if enabled { color } else { fx::disabled(color) }
}

/// 浮いた面（Select の一覧・ModelPicker の 3 列）。メニューと同じ面（`overlay::menu_frame`）。
fn float_frame() -> Frame {
    crate::overlay::menu_frame()
}

/// 開閉の山形（ChevronDown 14）。開くと 180° 回します（`DUR_BASE`）。
fn paint_chevron(ui: &Ui, id: Id, center: Pos2, open: bool, color: Color32) {
    let turn = ui
        .ctx()
        .animate_bool_with_time(id.with("chevron"), open, tokens::DUR_BASE);
    let size = IconSize::Small;
    let rect = Rect::from_center_size(center, Vec2::splat(size.px()));
    Icon::ChevronDown
        .image(size, color)
        .rotate(std::f32::consts::PI * fx::ease_out(turn), Vec2::splat(0.5))
        .paint_at(ui, rect);
}

// ---- TextField ----

/// 入力欄の型。どれも同じ箱（高さ 32・`BG_INPUT`・`BORDER_STRONG`・`R_SM`）で作ります。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldKind {
    /// 1 行。
    Single,
    /// 複数行（最小 72・内側 8×8）。`rows` は最初の行数。
    Multi { rows: usize },
    /// 検索。前に Search、文字があれば右に ×。トグルは `show_with` で欄の中の右端に置く。
    Search,
    /// パス（等幅・前に Folder）。読むだけの表示は `path_field` を使う。
    Path,
    /// URL（等幅・前に Globe）。
    Url,
    /// コマンド（等幅・前に Terminal）。
    Command,
    /// 数値（等幅）。「自動に戻す」は欄の横の枠付きのアイコンボタン（Undo）にする。
    Number,
    /// その場の名前（行の高さのまま欄に変わる。✓ と × は呼ぶ側が横に置く）。
    Rename,
}

impl FieldKind {
    fn icon(self) -> Option<Icon> {
        match self {
            Self::Search => Some(Icon::Search),
            Self::Path => Some(Icon::Folder),
            Self::Url => Some(Icon::Globe),
            Self::Command => Some(Icon::Terminal),
            _ => None,
        }
    }

    fn role(self) -> TextRole {
        match self {
            Self::Path | Self::Url | Self::Command | Self::Number => TextRole::Mono,
            _ => TextRole::Body,
        }
    }
}

/// 入力欄（TextField）。`ui.add(egui::TextEdit…)` の代わりに使います。
pub(crate) struct TextField<'a> {
    text: &'a mut String,
    kind: FieldKind,
    hint: Option<String>,
    width: Option<f32>,
    id_salt: Option<Id>,
    id: Option<Id>,
    password: bool,
    error: bool,
    prefix: Option<&'a str>,
    clear_label: Option<&'a str>,
    mono: bool,
}

impl<'a> TextField<'a> {
    pub(crate) fn new(text: &'a mut String, kind: FieldKind) -> Self {
        Self {
            text,
            kind,
            hint: None,
            width: None,
            id_salt: None,
            id: None,
            password: false,
            error: false,
            prefix: None,
            clear_label: None,
            mono: false,
        }
    }

    /// 1 行の欄。
    pub(crate) fn single(text: &'a mut String) -> Self {
        Self::new(text, FieldKind::Single)
    }

    /// 複数行の欄。
    pub(crate) fn multi(text: &'a mut String, rows: usize) -> Self {
        Self::new(text, FieldKind::Multi { rows })
    }

    /// 検索の欄。`clear_label` は × のツールチップ。
    pub(crate) fn search(text: &'a mut String, clear_label: &'a str) -> Self {
        let mut field = Self::new(text, FieldKind::Search);
        field.clear_label = Some(clear_label);
        field
    }

    /// プレースホルダー（`TEXT_SECONDARY`）。
    pub(crate) fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// 幅（無ければ残りの幅いっぱい）。
    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub(crate) fn id_salt(mut self, salt: impl egui::AsIdSalt) -> Self {
        self.id_salt = Some(Id::unique(salt));
        self
    }

    /// 欄の Id（外からフォーカスを動かすとき）。
    pub(crate) fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    pub(crate) fn password(mut self, password: bool) -> Self {
        self.password = password;
        self
    }

    /// エラーの枠（`DANGER`）。文は欄の下に `form_error` で出します。
    pub(crate) fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    /// 消せない前置き（`#`・`@`）。欄の中の左に `TEXT_SECONDARY` で置きます。
    pub(crate) fn prefix(mut self, prefix: &'a str) -> Self {
        self.prefix = Some(prefix);
        self
    }

    /// 等幅で書く（日時・ブランチ名のように、桁をそろえて読むもの）。
    pub(crate) fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// 欄の字の役（等幅で書く欄は `Mono`）。
    fn edit_role(&self) -> TextRole {
        if self.mono {
            TextRole::Mono
        } else {
            self.kind.role()
        }
    }

    fn edit(&mut self, multiline: bool) -> egui::TextEdit<'_> {
        let role = self.edit_role();
        let mut edit = if multiline {
            egui::TextEdit::multiline(self.text)
        } else {
            egui::TextEdit::singleline(self.text)
        };
        edit = edit
            .frame(Frame::NONE)
            .font(role.font())
            .text_color(theme::TEXT_PRIMARY)
            .password(self.password);
        if let Some(hint) = &self.hint {
            let hint = RichText::new(hint.clone())
                .font(role.font())
                .color(theme::TEXT_SECONDARY);
            edit = edit.hint_text(if multiline {
                hint.line_height(Some(role.line_height()))
            } else {
                hint
            });
        }
        if let Some(salt) = self.id_salt {
            edit = edit.id_salt(salt);
        }
        if let Some(id) = self.id {
            edit = edit.id(id);
        }
        edit
    }

    pub(crate) fn show(self, ui: &mut Ui) -> Response {
        self.show_with(ui, |_| {})
    }

    /// 欄の中の右端に部品（検索のトグルなど）を置いて出します。
    /// `trailing` は右から左へ並ぶ中で呼ぶので、右端に置くものから順に足します。
    pub(crate) fn show_with(mut self, ui: &mut Ui, trailing: impl FnOnce(&mut Ui)) -> Response {
        if let FieldKind::Multi { rows } = self.kind {
            return self.show_multi(ui, rows);
        }
        let enabled = ui.is_enabled();
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, tokens::CTL_MD), Sense::hover());
        let background = ui.painter().add(Shape::Noop);
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(tokens::SP_8, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        child.spacing_mut().item_spacing.x = tokens::SP_8;
        child.visuals_mut().text_cursor.stroke.color = theme::TEXT_HEADING;
        if let Some(icon) = self.kind.icon() {
            icon.show(
                &mut child,
                IconSize::Medium,
                dim(theme::TEXT_SECONDARY, enabled),
            );
        }
        if let Some(prefix) = self.prefix {
            child.add(
                egui::Label::new(
                    RichText::new(prefix)
                        .font(self.kind.role().font())
                        .color(dim(theme::TEXT_SECONDARY, enabled)),
                )
                .selectable(false),
            );
        }
        let search = self.kind == FieldKind::Search;
        let clear_label = self.clear_label;
        let mut cleared = false;
        let mut response = child
            .with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_2;
                trailing(ui);
                if search
                    && !self.text.is_empty()
                    && let Some(label) = clear_label
                    && icon_button(ui, Icon::Close, ButtonStyle::Small, label, enabled).clicked()
                {
                    self.text.clear();
                    cleared = true;
                }
                let width = ui.available_width();
                // 欄の高さいっぱいに置き、余りを上下に等しく分ける（何もしないと、字が上に寄る）。
                let font = self.edit_role().font();
                let row = ui.fonts_mut(|fonts| fonts.row_height(&font));
                let pad = ((tokens::CTL_MD - row) / 2.0).max(0.0).round() as i8;
                ui.add(
                    self.edit(false)
                        .desired_width(width)
                        .margin(Margin::symmetric(0, pad)),
                )
            })
            .inner;
        if cleared {
            response.mark_changed();
            response.request_focus();
        }
        let own_enter = matches!(self.kind, FieldKind::Search | FieldKind::Rename);
        crate::dialog::field_drawn(&response, false, own_enter);
        let active = enabled && (response.has_focus() || ui.rect_contains_pointer(rect));
        ui.painter().set(
            background,
            RectShape::new(
                rect,
                tokens::radius(tokens::R_SM),
                theme::BG_INPUT,
                Stroke::new(1.0, field_border(self.error, active, enabled)),
                StrokeKind::Inside,
            ),
        );
        response
    }

    fn show_multi(mut self, ui: &mut Ui, rows: usize) -> Response {
        const MIN_HEIGHT: f32 = 72.0;
        let enabled = ui.is_enabled();
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let margin = Margin::symmetric(tokens::SP_8 as i8, tokens::SP_8 as i8);
        let inner_width = width - margin.sum().x;
        let error = self.error;
        let shown = Frame::NONE
            .fill(theme::BG_INPUT)
            .corner_radius(tokens::radius(tokens::R_SM))
            .inner_margin(margin)
            .show(ui, |ui| {
                ui.visuals_mut().text_cursor.stroke.color = theme::TEXT_HEADING;
                let role = self.edit_role();
                prose::with_line_spacing(ui, role, |ui| {
                    ui.add(
                        self.edit(true)
                            .desired_width(inner_width)
                            .desired_rows(rows.max(1))
                            .min_size(Vec2::new(inner_width, MIN_HEIGHT - margin.sum().y)),
                    )
                })
            });
        let rect = shown.response.rect;
        let response = shown.inner;
        crate::dialog::field_drawn(&response, true, false);
        let active = enabled && (response.has_focus() || ui.rect_contains_pointer(rect));
        ui.painter().rect_stroke(
            rect,
            tokens::radius(tokens::R_SM),
            Stroke::new(1.0, field_border(error, active, enabled)),
            StrokeKind::Inside,
        );
        response
    }
}

/// 読むだけのパスの欄（地なし・枠 `BORDER_STRONG`・Folder・等幅・長いときは真ん中を「…」で省く）。
/// 「変える」「フォルダを選ぶ…」のボタンは呼ぶ側が横に置きます。`path` が無ければ `empty` を `WARN` で出します。
pub(crate) fn path_field(ui: &mut Ui, path: Option<&str>, empty: &str, width: f32) -> Response {
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, tokens::CTL_MD), Sense::hover());
    let label = path.unwrap_or(empty).to_owned();
    response.widget_info(|| WidgetInfo::labeled(Role::Label, enabled, &label));
    if ui.is_rect_visible(rect) {
        ui.painter().rect_stroke(
            rect,
            tokens::radius(tokens::R_SM),
            Stroke::new(1.0, dim(theme::BORDER_STRONG, enabled)),
            StrokeKind::Inside,
        );
        let icon_center = Pos2::new(
            rect.left() + tokens::SP_8 + IconSize::Medium.px() / 2.0,
            rect.center().y,
        );
        Icon::Folder.paint(
            ui,
            icon_center,
            IconSize::Medium,
            dim(theme::TEXT_SECONDARY, enabled),
        );
        let left = rect.left() + tokens::SP_8 + IconSize::Medium.px() + tokens::SP_8;
        let room = rect.right() - tokens::SP_8 - left;
        let (role, color) = match path {
            Some(_) => (TextRole::Mono, theme::TEXT_PRIMARY),
            // まだ選んでいないことは、注意の色で示す。
            None => (TextRole::Body, theme::WARN),
        };
        let galley = elided_middle(ui, &label, role, dim(color, enabled), room);
        let pos = Pos2::new(left, rect.center().y - galley.size().y / 2.0);
        ui.painter().galley(pos, galley, color);
    }
    match path {
        Some(path) => response.tip(path),
        None => response,
    }
}

// ---- フォームの 1 項目（ラベル＋欄＋補足＋エラー） ----

/// フォームのラベル（欄の上・13 `TEXT_PRIMARY`）。`note` は「（任意）」「（トークン）」など。
/// 項目と項目の間が `SP_20` になるよう、上を空けます。
pub(crate) fn form_label(ui: &mut Ui, text: &str, note: Option<&str>) {
    ui.add_space(tokens::SP_20 - 2.0 * ui.spacing().item_spacing.y);
    let mut job = LayoutJob::default();
    let format = |color| egui::TextFormat {
        font_id: TextRole::Label.font(),
        color,
        ..Default::default()
    };
    job.append(text, 0.0, format(theme::TEXT_PRIMARY));
    if let Some(note) = note {
        job.append(note, 0.0, format(theme::TEXT_SECONDARY));
    }
    ui.add(Prose::new(job).selectable(false));
}

/// 欄の下の補足（13 `TEXT_SECONDARY`）。エラーが出ているときは出さず、`form_error` に替えます。
pub(crate) fn form_help(ui: &mut Ui, text: &str) {
    ui.add(Prose::new(
        RichText::new(text)
            .font(TextRole::Label.font())
            .color(theme::TEXT_SECONDARY),
    ));
}

/// 欄の下のエラー（13 `DANGER`・左に AlertCircle 14）。直し方を書きます。
pub(crate) fn form_error(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = tokens::SP_4;
        let line = TextRole::Label.line_height();
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(IconSize::Small.px(), line), Sense::hover());
        Icon::AlertCircle.paint(ui, rect.center(), IconSize::Small, theme::DANGER);
        ui.add(Prose::new(
            RichText::new(text)
                .font(TextRole::Label.font())
                .color(theme::DANGER),
        ));
    });
}

// ---- Select ----

/// `Mark::Paint` に渡す絵の描き手を、持っておくための箱。
pub(crate) type MarkPainter<'a> = Box<dyn Fn(&Ui, Rect) + 'a>;

/// 選ぶ項目の印。文字だけの項目は作りません。
#[derive(Clone, Copy)]
pub(crate) enum Mark<'a> {
    /// 付けない。どの項目も同じアイコンになり、見分けに使えないとき（時間・割合の一覧など）。
    None,
    Icon(Icon),
    /// エフォートの段の棒（5 本のうち満ちた本数。0 はモデルの既定）。
    Effort(usize),
    /// アバターなど、呼ぶ側が 16 の四角に描くもの。
    Paint(&'a dyn Fn(&Ui, Rect)),
}

impl Mark<'_> {
    /// 名前の前に取る幅（印と、その後ろの間）。
    fn lead(&self) -> f32 {
        match self {
            Self::None => 0.0,
            _ => IconSize::Medium.px() + tokens::SP_8,
        }
    }

    fn paint(&self, ui: &Ui, center: Pos2, color: Color32) {
        match self {
            Self::None => {}
            Self::Icon(icon) => icon.paint(ui, center, IconSize::Medium, color),
            Self::Effort(level) => paint_effort_bars(ui, center, *level, color),
            Self::Paint(paint) => paint(
                ui,
                Rect::from_center_size(center, Vec2::splat(tokens::AV_16)),
            ),
        }
    }
}

/// エフォートの段の棒。14×14 に 5 本（幅 2・間 1、左から高くなる）。満ちた本数が強さです。
fn paint_effort_bars(ui: &Ui, center: Pos2, level: usize, color: Color32) {
    /// 棒の本数・幅・間・いちばん低い棒の高さ・1 本ごとに高くなる分。
    const BARS: usize = 5;
    const BAR_WIDTH: f32 = 2.0;
    const BAR_GAP: f32 = 1.0;
    const BAR_MIN: f32 = 4.0;
    const BAR_STEP: f32 = 2.0;
    let tallest = BAR_MIN + BAR_STEP * (BARS - 1) as f32;
    let bottom = center.y + tallest / 2.0;
    let mut left = center.x - IconSize::Medium.px() / 2.0;
    for index in 0..BARS {
        let height = BAR_MIN + BAR_STEP * index as f32;
        let bar = Rect::from_min_max(
            Pos2::new(left, bottom - height),
            Pos2::new(left + BAR_WIDTH, bottom),
        );
        let fill = if index < level {
            color
        } else {
            theme::BORDER_FOCUS
        };
        ui.painter().rect_filled(bar, 0.0, fill);
        left += BAR_WIDTH + BAR_GAP;
    }
}

/// エフォートの段（`efforts` の中の何番目か）を、5 本の棒の満ちた本数にします。
pub(crate) fn effort_level(index: usize, count: usize) -> usize {
    ((index + 1) * 5).div_ceil(count.max(1)).min(5)
}

/// Select・ModelPicker の 1 項目。
pub(crate) struct SelectItem<'a, T> {
    pub(crate) value: T,
    pub(crate) mark: Mark<'a>,
    pub(crate) label: String,
    /// 閉じた ModelPicker に出す短い名前（無ければ `label`）。
    pub(crate) short: Option<String>,
    /// 一覧の 2 段目の説明（13 `TEXT_SECONDARY`）。
    pub(crate) detail: Option<String>,
    /// 乗せたときの説明。
    pub(crate) tip: Option<String>,
    /// 名前のすぐ右に置く色の点（接続の色）と、読み上げに足す色の名前。
    pub(crate) dot: Option<(Color32, String)>,
}

impl<'a, T> SelectItem<'a, T> {
    pub(crate) fn new(value: T, mark: Mark<'a>, label: impl Into<String>) -> Self {
        Self {
            value,
            mark,
            label: label.into(),
            short: None,
            detail: None,
            tip: None,
            dot: None,
        }
    }

    /// 名前のすぐ右に色の点を置きます（`name` は読み上げに足す色の名前。色だけで分けない）。
    pub(crate) fn dot(mut self, color: Option<(Color32, String)>) -> Self {
        self.dot = color;
        self
    }

    /// 閉じた ModelPicker に出す短い名前。接続とモデルの名前に幅を残します（全文は開いた一覧と読み上げに出す）。
    pub(crate) fn short(mut self, short: impl Into<String>) -> Self {
        self.short = Some(short.into());
        self
    }

    pub(crate) fn detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.is_empty() {
            self.detail = Some(detail);
        }
        self
    }

    pub(crate) fn tip(mut self, tip: impl Into<String>) -> Self {
        let tip = tip.into();
        if !tip.is_empty() {
            self.tip = Some(tip);
        }
        self
    }
}

/// 接続の色の点（直径 `tokens::PROFILE_DOT` の丸）。いつも接続の名前と並べて置きます。読み上げとツールチップは
/// 色の名前（`name`）。選んでいる状態の紫の枠や地とは別の、小さな丸だけを描きます。
pub(crate) fn profile_dot(ui: &mut Ui, color: Color32, name: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(tokens::PROFILE_DOT), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Image, true, name));
    if ui.is_rect_visible(rect) {
        ui.painter()
            .circle_filled(rect.center(), tokens::PROFILE_DOT / 2.0, color);
    }
    response.tip(name)
}

/// 接続の色を選ぶ丸の列（tanacode の ColorPicker と同じ、直径 `tokens::PROFILE_SWATCH` の丸）。読み上げは
/// ラジオボタンで、名前は色の名前（`names`）。選んでいる丸は、丸に沿った細い紫の輪と丸の中のチェックで示し、
/// キーボードのフォーカスは共通のフォーカスの輪（`fx::focus_ring_round`）で示します（2 つを見分けられるように）。
/// 色の点そのものは塗り替えません。押した色を返します。
pub(crate) fn color_choices<T: Copy + PartialEq>(
    ui: &mut Ui,
    choices: &[(T, Color32, String)],
    current: T,
) -> Option<T> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x =
            tokens::PROFILE_SWATCH_GAP + tokens::FOCUS_RING_OFFSET * 2.0;
        for (value, color, name) in choices {
            let on = *value == current;
            let (rect, response) =
                ui.allocate_exact_size(Vec2::splat(tokens::PROFILE_SWATCH), Sense::click());
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, name));
            if ui.is_rect_visible(rect) {
                let painter = ui.painter();
                painter.circle_filled(rect.center(), tokens::PROFILE_SWATCH / 2.0, *color);
                // 選んでいる印: 丸に沿った細い紫の輪と、丸の中のチェック（フォーカスの輪と見分けられるように）。
                if on {
                    painter.circle_stroke(
                        rect.center(),
                        tokens::PROFILE_SWATCH / 2.0 + tokens::PROFILE_SWATCH_RING / 2.0,
                        Stroke::new(tokens::PROFILE_SWATCH_RING, theme::IDE),
                    );
                    Icon::Check.paint(ui, rect.center(), IconSize::Small, theme::BG_CHROME);
                }
                // キーボードのフォーカスは、ほかの部品と同じ共通のフォーカスの輪（外側に離した丸）。
                if response.has_focus() {
                    crate::fx::focus_ring_round(ui, rect);
                }
            }
            let response = response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .tip(name);
            if response.clicked() {
                chosen = Some(*value);
            }
        }
    });
    chosen
}

/// 浮いた一覧の 1 行（Menu の行と同じ 28・アイコン 18・名前 15。説明付きは 2 段）。
/// 選んでいる項目は右端に Check 18 `IDE`、乗せた行とキーボードの行は `BG_SELECTED_IDE`。
fn option_row<T>(ui: &mut Ui, item: &SelectItem<'_, T>, selected: bool, focus: bool) -> Response {
    option_row_with(ui, item, selected, focus, false)
}

/// [`option_row`] に、右端の ChevronRight 14（隣の列へ続く印）を足せるもの。`leads` なら山形の分を先に空けてから
/// 名前を切るので、長い名前や Check と重なりません。
fn option_row_with<T>(
    ui: &mut Ui,
    item: &SelectItem<'_, T>,
    selected: bool,
    focus: bool,
    leads: bool,
) -> Response {
    let width = ui.available_width();
    let height = if item.detail.is_some() {
        tokens::SP_8 * 2.0 + TextRole::Body.line_height() + TextRole::Label.line_height()
    } else {
        tokens::ROW_SM
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    if focus {
        response.request_focus();
    }
    let speak = match &item.dot {
        Some((_, name)) => format!("{} · {name}", item.label),
        None => item.label.clone(),
    };
    response.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, selected, &speak));
    if ui.is_rect_visible(rect) {
        let lit = response.hovered() || response.has_focus();
        if lit {
            ui.painter()
                .rect_filled(rect, tokens::radius(tokens::R_SM), theme::BG_SELECTED_IDE);
        }
        let first_line = if item.detail.is_some() {
            rect.top() + tokens::SP_8 + TextRole::Body.line_height() / 2.0
        } else {
            rect.center().y
        };
        let icon_color = if lit {
            theme::IDE
        } else {
            theme::TEXT_SECONDARY
        };
        item.mark.paint(
            ui,
            Pos2::new(
                rect.left() + tokens::SP_8 + IconSize::Medium.px() / 2.0,
                first_line,
            ),
            icon_color,
        );
        let left = rect.left() + tokens::SP_8 + item.mark.lead();
        let mut right = rect.right() - tokens::SP_8;
        if leads {
            Icon::ChevronRight.paint(
                ui,
                Pos2::new(right - IconSize::Small.px() / 2.0, rect.center().y),
                IconSize::Small,
                theme::TEXT_TERTIARY,
            );
            right -= IconSize::Small.px() + tokens::SP_8;
        }
        if selected {
            Icon::Check.paint(
                ui,
                Pos2::new(right - IconSize::Medium.px() / 2.0, first_line),
                IconSize::Medium,
                theme::IDE,
            );
            right -= IconSize::Medium.px() + tokens::SP_8;
        }
        let color = if lit || selected {
            theme::TEXT_HEADING
        } else {
            theme::TEXT_PRIMARY
        };
        // 色の点は名前のすぐ右（選んでいる印の Check や地の紫とは別の、小さな丸）。
        let dot_room = if item.dot.is_some() {
            tokens::SP_8 + tokens::PROFILE_DOT
        } else {
            0.0
        };
        let galley = elided(
            ui,
            &item.label,
            TextRole::Body,
            color,
            right - left - dot_room,
        );
        let label_right = left + galley.size().x;
        ui.painter().galley(
            Pos2::new(left, first_line - galley.size().y / 2.0),
            galley,
            color,
        );
        if let Some((dot, _)) = &item.dot {
            ui.painter().circle_filled(
                Pos2::new(
                    label_right + tokens::SP_8 + tokens::PROFILE_DOT / 2.0,
                    first_line,
                ),
                tokens::PROFILE_DOT / 2.0,
                *dot,
            );
        }
        if let Some(detail) = &item.detail {
            let galley = elided(
                ui,
                detail,
                TextRole::Label,
                theme::TEXT_SECONDARY,
                right - left,
            );
            ui.painter().galley(
                Pos2::new(left, rect.bottom() - tokens::SP_8 - galley.size().y),
                galley,
                theme::TEXT_SECONDARY,
            );
        }
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    match &item.tip {
        Some(tip) => response.tip(tip),
        None => response,
    }
}

/// 一覧を出す前に絞り込みの欄を置く項目の数（これを超えたら置く）。
const FILTER_OVER: usize = 8;
/// 浮いた一覧の高さの上限。
const LIST_MAX_HEIGHT: f32 = 320.0;
/// 浮いた一覧の幅の下限（細い欄から開いても名前が読める幅）。
const LIST_MIN_WIDTH: f32 = 160.0;

/// 項目を絞り込みの言葉で選びます（名前か説明に含まれるもの）。
fn matches<T>(item: &SelectItem<'_, T>, needle: &str) -> bool {
    needle.is_empty()
        || item.label.to_lowercase().contains(needle)
        || item
            .detail
            .as_ref()
            .is_some_and(|detail| detail.to_lowercase().contains(needle))
}

/// ドロップダウン（Select）。閉じた形は入力欄と同じ箱で、開くと真下に浮いた一覧を出します。
/// 今の値に合う項目が無ければ、プレースホルダー（「…を選ぶ」）を `TEXT_SECONDARY` で出します。
pub(crate) struct Select<'a, T> {
    id_salt: Id,
    items: Vec<SelectItem<'a, T>>,
    width: Option<f32>,
    placeholder: String,
    current_label: Option<String>,
    filter_hint: String,
}

impl<'a, T: PartialEq + Clone> Select<'a, T> {
    pub(crate) fn new(id_salt: impl egui::AsIdSalt, items: Vec<SelectItem<'a, T>>) -> Self {
        Self {
            id_salt: Id::unique(id_salt),
            items,
            width: None,
            placeholder: String::new(),
            current_label: None,
            filter_hint: String::new(),
        }
    }

    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub(crate) fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// 今の値が項目に無いときに、閉じた形にそのまま出す文（古い設定の値など）。
    pub(crate) fn current_label(mut self, text: impl Into<String>) -> Self {
        self.current_label = Some(text.into());
        self
    }

    /// 項目が 8 を超えたときに一覧の上に出す、絞り込みの欄のプレースホルダー。
    pub(crate) fn filter_hint(mut self, hint: impl Into<String>) -> Self {
        self.filter_hint = hint.into();
        self
    }

    /// 出して、選び直したら `current` を書き換えます（返す `Response` の `changed()` が立つ）。
    pub(crate) fn show(self, ui: &mut Ui, current: &mut T) -> Response {
        let enabled = ui.is_enabled();
        let chosen = self.items.iter().find(|item| item.value == *current);
        // 幅は渡した幅か残りの幅いっぱい。
        // 項目に無い値は `current_label` をそのまま出し、それも無ければプレースホルダー。
        let fallback = self.current_label.as_deref();
        let label = chosen
            .map(|item| item.label.as_str())
            .or(fallback)
            .unwrap_or(self.placeholder.as_str());
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        // 一覧の開閉と絞り込みは、`id_salt` から作る変わらない id に持たせる。
        let id = ui.make_persistent_id(self.id_salt);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, tokens::CTL_MD), Sense::hover());
        let response = ui.interact(rect, id, sense);
        let popup_id = egui::Popup::default_response_id(&response);
        let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        // 色の点は色だけで分けないよう、読み上げに色の名前を足す（一覧の行と同じ）。
        let speak = match chosen.and_then(|item| item.dot.as_ref()) {
            Some((_, name)) => format!("{label} · {name}"),
            None => label.to_owned(),
        };
        response.widget_info(|| WidgetInfo::labeled(Role::ComboBox, enabled, &speak));
        if ui.is_rect_visible(rect) {
            let hovered = enabled && response.hovered();
            let radius = tokens::radius(tokens::R_SM);
            ui.painter().rect(
                rect,
                radius,
                theme::BG_INPUT,
                Stroke::new(1.0, field_border(false, hovered || open, enabled)),
                StrokeKind::Inside,
            );
            let center_y = rect.center().y;
            let left = rect.left() + tokens::SP_8;
            let chevron_x = rect.right() - tokens::SP_8 - IconSize::Small.px() / 2.0;
            paint_chevron(
                ui,
                response.id,
                Pos2::new(chevron_x, center_y),
                open,
                dim(theme::TEXT_SECONDARY, enabled),
            );
            let text_left = left
                + chosen.map_or(IconSize::Medium.px() + tokens::SP_8, |item| {
                    item.mark.lead()
                });
            let room = chevron_x - IconSize::Small.px() / 2.0 - tokens::SP_8 - text_left;
            match chosen {
                Some(item) => {
                    item.mark.paint(
                        ui,
                        Pos2::new(left + IconSize::Medium.px() / 2.0, center_y),
                        dim(theme::TEXT_SECONDARY, enabled),
                    );
                    // 色の点（接続の色）は、一覧の行と同じく名前のすぐ右に置く（閉じた欄でも、選んだ接続が分かる）。
                    let dot_room = if item.dot.is_some() {
                        tokens::SP_8 + tokens::PROFILE_DOT
                    } else {
                        0.0
                    };
                    let galley = elided(
                        ui,
                        &item.label,
                        TextRole::Body,
                        dim(theme::TEXT_PRIMARY, enabled),
                        room - dot_room,
                    );
                    let label_right = text_left + galley.size().x;
                    ui.painter().galley(
                        Pos2::new(text_left, center_y - galley.size().y / 2.0),
                        galley,
                        theme::TEXT_PRIMARY,
                    );
                    if let Some((dot, _)) = &item.dot {
                        ui.painter().circle_filled(
                            Pos2::new(
                                label_right + tokens::SP_8 + tokens::PROFILE_DOT / 2.0,
                                center_y,
                            ),
                            tokens::PROFILE_DOT / 2.0,
                            *dot,
                        );
                    }
                }
                None => {
                    let color = if fallback.is_some() {
                        theme::TEXT_PRIMARY
                    } else {
                        theme::TEXT_SECONDARY
                    };
                    let galley = elided(
                        ui,
                        label,
                        TextRole::Body,
                        dim(color, enabled),
                        room + IconSize::Medium.px() + tokens::SP_8,
                    );
                    ui.painter().galley(
                        Pos2::new(left, center_y - galley.size().y / 2.0),
                        galley,
                        color,
                    );
                }
            }
            fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_SM));
        }
        let response = if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
        let filter = self.items.len() > FILTER_OVER;
        let filter_id = id.with("filter");
        let just_opened = response.clicked() && !open;
        if just_opened {
            ui.data_mut(|data| data.remove::<String>(filter_id));
        }
        let mut picked = None;
        egui::Popup::from_toggle_button_response(&response)
            .gap(tokens::SP_4)
            .frame(float_frame())
            .width(width.max(LIST_MIN_WIDTH))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(width.max(LIST_MIN_WIDTH) - tokens::SP_8);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let mut needle = String::new();
                if filter {
                    let mut query: String =
                        ui.data(|data| data.get_temp(filter_id)).unwrap_or_default();
                    let edit = TextField::new(&mut query, FieldKind::Search)
                        .hint(self.filter_hint.clone())
                        .id_salt(filter_id)
                        .show(ui);
                    if just_opened {
                        edit.request_focus();
                    }
                    ui.add_space(tokens::SP_4);
                    needle = query.trim().to_lowercase();
                    ui.data_mut(|data| data.insert_temp(filter_id, query));
                }
                egui::ScrollArea::vertical()
                    .max_height(LIST_MAX_HEIGHT)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (index, item) in self.items.iter().enumerate() {
                            if !matches(item, &needle) {
                                continue;
                            }
                            let selected = item.value == *current;
                            let focus = just_opened && selected && !filter;
                            if option_row(ui, item, selected, focus).clicked() {
                                picked = Some(index);
                            }
                        }
                    });
                if picked.is_some() {
                    ui.close();
                }
            });
        let mut response = response;
        if let Some(index) = picked
            && self.items[index].value != *current
        {
            *current = self.items[index].value.clone();
            response.mark_changed();
        }
        response
    }
}

// ---- ModelPicker ----

/// ModelPicker のモデルの列の中身。
pub(crate) enum ModelList<'a> {
    /// 選べる一覧。
    Ready(Vec<SelectItem<'a, Option<String>>>),
    /// 読み込み中（ぐるぐる＋文）。
    Loading(String),
    /// 読み込めなかった（`DANGER` の文）。
    Failed(String),
    /// 前の区画に合わせて決まっている（選べない）。文は閉じた形にも出す。
    Fixed(String),
}

/// ModelPicker の見出しと文。
pub(crate) struct PickerTexts<'a> {
    pub(crate) connection: &'a str,
    pub(crate) model: &'a str,
    pub(crate) effort: &'a str,
    pub(crate) pick_connection: &'a str,
    pub(crate) pick_model: &'a str,
    pub(crate) no_models: &'a str,
    /// モデルの列の見出しの「一覧を更新」のツールチップ。
    pub(crate) refresh: &'a str,
}

/// ModelPicker で変わったこと。
#[derive(Default)]
pub(crate) struct PickerOutput {
    pub(crate) connection_changed: bool,
    pub(crate) model_changed: bool,
    pub(crate) effort_changed: bool,
    /// 「一覧を更新」を押した。
    pub(crate) refresh: bool,
}

/// 「接続 → モデル → エフォート」を、1 本の欄と 3 列のポップオーバーで選ぶ（ModelPicker）。
/// 接続を変えたら、モデルとエフォートは選び直す状態（`None`）にします。エフォートの選択肢が空なら、エフォートの区画と
/// 列を出さず「接続 → モデル」の 2 列にします（判定に使うモデルなど、エフォートを選ばない所）。
pub(crate) struct ModelPicker<'a> {
    id_salt: Id,
    connections: Vec<SelectItem<'a, Option<String>>>,
    models: ModelList<'a>,
    efforts: Vec<SelectItem<'a, Option<String>>>,
    texts: PickerTexts<'a>,
}

/// 3 列のポップオーバーの 1 列の幅。
const PICKER_COLUMN: f32 = 200.0;
/// 列の見出しの高さ。
const PICKER_HEADING: f32 = 24.0;
/// 閉じた形で、モデルの区画に少なくとも残す幅（これより狭くなるなら、接続とエフォートの順に「…」で切る）。
const PICKER_MODEL_MIN: f32 = 96.0;
/// 閉じた形の字。3 つを 1 つの欄に並べるので、ふつうの欄の字（`Body`）より 1 段小さくする。
const PICKER_ROLE: TextRole = TextRole::Label;
/// 閉じた形で、接続の名前に残す幅（狭いときは、先にエフォートの字を切る）。
const PICKER_CONNECTION_MIN: f32 = 72.0;

impl<'a> ModelPicker<'a> {
    pub(crate) fn new(
        id_salt: impl egui::AsIdSalt,
        connections: Vec<SelectItem<'a, Option<String>>>,
        models: ModelList<'a>,
        efforts: Vec<SelectItem<'a, Option<String>>>,
        texts: PickerTexts<'a>,
    ) -> Self {
        Self {
            id_salt: Id::unique(id_salt),
            connections,
            models,
            efforts,
            texts,
        }
    }

    pub(crate) fn show(
        self,
        ui: &mut Ui,
        connection: &mut Option<String>,
        model: &mut Option<String>,
        effort: &mut Option<String>,
    ) -> PickerOutput {
        let mut output = PickerOutput::default();
        let enabled = ui.is_enabled();
        let id = ui.make_persistent_id(self.id_salt);
        let segment_id = id.with("segment");
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, tokens::CTL_MD), Sense::hover());
        let popup_id = id.with("popup");
        let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        let open_segment: Option<usize> = if open {
            ui.data(|data| data.get_temp(segment_id))
        } else {
            None
        };

        // 閉じた形の中身。
        let chosen_connection = self
            .connections
            .iter()
            .find(|item| item.value == *connection);
        let connection_ready = chosen_connection.is_some();
        let (model_text, model_ready) = match (&self.models, model.as_ref()) {
            (ModelList::Fixed(text), _) => (text.clone(), true),
            (_, Some(name)) => (name.clone(), true),
            (ModelList::Loading(text) | ModelList::Failed(text), None) => (text.clone(), false),
            (ModelList::Ready(_), None) => (self.texts.pick_model.to_owned(), false),
        };
        let has_effort = !self.efforts.is_empty();
        let effort_ready = connection_ready && model_ready;
        let chosen_effort = self
            .efforts
            .iter()
            .find(|item| item.value == *effort)
            .or_else(|| self.efforts.first());

        let gap = tokens::SP_8;
        let pad = tokens::SP_8;
        let icon = IconSize::Medium.px();
        let separator = IconSize::Small.px();
        let measure = |text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), PICKER_ROLE.font(), Color32::PLACEHOLDER)
                .size()
                .x
        };
        let connection_text = chosen_connection
            .map_or(self.texts.pick_connection, |item| item.label.as_str())
            .to_owned();
        let effort_text = chosen_effort
            .map(|item| item.label.clone())
            .unwrap_or_default();
        let effort_short = chosen_effort
            .and_then(|item| item.short.clone())
            .unwrap_or_else(|| effort_text.clone());
        // 開閉の山形の分（エフォートの区画が無いときも、右の端に置く）。
        let chevron_width = gap + separator + gap;
        // 接続とモデルの区画の、字のほかの幅。
        let fixed = (pad + icon + gap + pad) + separator + (pad + pad);
        // エフォートの字は、モデルの名前の分を残した幅まで。
        let effort_fixed = separator + pad + icon + gap + chevron_width;
        // 接続の名前も「…」だけにならないよう、短い分を残す。
        let connection_min = measure(&connection_text).min(PICKER_CONNECTION_MIN);
        let effort_room = (width - fixed - effort_fixed - PICKER_MODEL_MIN - connection_min)
            .max(0.0)
            .min(measure(&effort_short));
        let effort_width = if has_effort {
            effort_fixed + effort_room
        } else {
            chevron_width
        };
        let room = (width - fixed - effort_width).max(0.0);
        let mut connection_room = measure(&connection_text);
        let mut model_room = room - connection_room;
        if model_room < PICKER_MODEL_MIN {
            model_room = PICKER_MODEL_MIN.min(room);
            connection_room = (room - model_room).max(0.0);
        }
        let connection_rect = Rect::from_min_size(
            rect.min,
            Vec2::new(pad + icon + gap + connection_room + pad, rect.height()),
        );
        let model_rect = Rect::from_min_size(
            Pos2::new(connection_rect.right() + separator, rect.top()),
            Vec2::new(pad + model_room + pad, rect.height()),
        );
        let effort_rect = Rect::from_min_max(
            Pos2::new(
                model_rect.right() + if has_effort { separator } else { 0.0 },
                rect.top(),
            ),
            rect.max,
        );

        let mut any_hovered = false;
        let mut clicked_segment = None;
        let mut segments = vec![
            (connection_rect, true, &connection_text),
            (model_rect, connection_ready, &model_text),
        ];
        if has_effort {
            segments.push((effort_rect, effort_ready, &effort_text));
        }
        let mut segment_responses = Vec::with_capacity(3);
        for (index, (segment, ready, label)) in segments.iter().enumerate() {
            let usable = enabled && *ready;
            let sense = if usable {
                Sense::click()
            } else {
                Sense::hover()
            };
            let response = ui.interact(*segment, id.with(("segment", index)), sense);
            response.widget_info(|| WidgetInfo::labeled(Role::ComboBox, usable, label.as_str()));
            any_hovered |= usable && response.hovered();
            if response.clicked() {
                clicked_segment = Some(index);
            }
            segment_responses.push(response);
        }

        if ui.is_rect_visible(rect) {
            let painter = ui.painter();
            painter.rect(
                rect,
                tokens::radius(tokens::R_SM),
                theme::BG_INPUT,
                Stroke::new(1.0, field_border(false, any_hovered || open, enabled)),
                StrokeKind::Inside,
            );
            for (index, response) in segment_responses.iter().enumerate() {
                let inner = response.rect.shrink(tokens::SP_2);
                if open_segment == Some(index) {
                    painter.rect_filled(
                        inner,
                        tokens::radius(tokens::R_XS),
                        theme::BG_SELECTED_IDE,
                    );
                } else if response.hovered() && response.sense.senses_click() {
                    painter.rect_filled(inner, tokens::radius(tokens::R_XS), tokens::WHITE_A04);
                }
                fx::focus_ring_if_focused(ui, response, f32::from(tokens::R_XS));
            }
            let center_y = rect.center().y;
            let separators: &[f32] = if has_effort {
                &[connection_rect.right(), model_rect.right()]
            } else {
                &[connection_rect.right()]
            };
            for &x in separators {
                Icon::ChevronRight.paint(
                    ui,
                    Pos2::new(x + separator / 2.0, center_y),
                    IconSize::Small,
                    dim(theme::TEXT_TERTIARY, enabled),
                );
            }
            // 接続。
            let selected_icon = |index: usize| {
                if open_segment == Some(index) {
                    theme::IDE
                } else {
                    theme::TEXT_SECONDARY
                }
            };
            let mark_center = Pos2::new(connection_rect.left() + pad + icon / 2.0, center_y);
            match chosen_connection {
                Some(item) => item
                    .mark
                    .paint(ui, mark_center, dim(selected_icon(0), enabled)),
                None => Icon::Plug.paint(
                    ui,
                    mark_center,
                    IconSize::Medium,
                    dim(theme::TEXT_SECONDARY, enabled),
                ),
            }
            let text_color = |ready: bool, usable: bool| {
                let color = if ready {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                };
                dim(color, enabled && usable)
            };
            let galley = elided(
                ui,
                &connection_text,
                PICKER_ROLE,
                text_color(connection_ready, true),
                connection_room,
            );
            let left = connection_rect.left() + pad + icon + gap;
            painter.galley(
                Pos2::new(left, center_y - galley.size().y / 2.0),
                galley,
                theme::TEXT_PRIMARY,
            );
            // モデル。
            let galley = elided(
                ui,
                &model_text,
                PICKER_ROLE,
                text_color(model_ready && connection_ready, connection_ready),
                model_room,
            );
            painter.galley(
                Pos2::new(model_rect.left() + pad, center_y - galley.size().y / 2.0),
                galley,
                theme::TEXT_PRIMARY,
            );
            // エフォート（モデルの名前の分を残した幅で「…」に切る）。
            let usable = effort_ready;
            if has_effort {
                if let Some(item) = chosen_effort {
                    item.mark.paint(
                        ui,
                        Pos2::new(effort_rect.left() + pad + icon / 2.0, center_y),
                        dim(selected_icon(2), enabled && usable),
                    );
                }
                let galley = elided(
                    ui,
                    &effort_short,
                    PICKER_ROLE,
                    text_color(true, usable),
                    effort_room,
                );
                painter.galley(
                    Pos2::new(
                        effort_rect.left() + pad + icon + gap,
                        center_y - galley.size().y / 2.0,
                    ),
                    galley,
                    theme::TEXT_PRIMARY,
                );
            }
            paint_chevron(
                ui,
                id,
                Pos2::new(effort_rect.right() - gap - separator / 2.0, center_y),
                open,
                dim(theme::TEXT_SECONDARY, enabled),
            );
        }
        for response in &segment_responses {
            if response.sense.senses_click() {
                let _ = response
                    .clone()
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
            }
        }

        // 押した区画の列にフォーカスを置いて、3 列のポップオーバーを開く（同じ区画をもう一度押すと閉じる）。
        // 開閉は egui の記憶に持たせる（Select の `from_toggle_button_response` と同じ）。
        let mut focus_column = None;
        let mut command = None;
        if let Some(index) = clicked_segment {
            if open && open_segment == Some(index) {
                command = Some(egui::SetOpenCommand::Bool(false));
            } else {
                command = Some(egui::SetOpenCommand::Bool(true));
                ui.data_mut(|data| data.insert_temp(segment_id, index));
                focus_column = Some(index);
            }
        }

        let connections = &self.connections;
        let efforts = &self.efforts;
        let texts = &self.texts;
        let models = &self.models;
        // 開いたまま別の区画を押したときは、その押しで閉じず、列のフォーカスだけを移す。
        let close_behavior = if focus_column.is_some() {
            egui::PopupCloseBehavior::IgnoreClicks
        } else {
            egui::PopupCloseBehavior::CloseOnClickOutside
        };
        egui::Popup::new(popup_id, ui.ctx().clone(), rect, ui.layer_id())
            .open_memory(command)
            .gap(tokens::SP_4)
            .frame(float_frame())
            .close_behavior(close_behavior)
            .show(|ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.horizontal_top(|ui| {
                    // 接続。
                    let column = picker_column(ui, texts.connection, None, |ui| {
                        for item in connections {
                            let selected = item.value == *connection;
                            let focus = focus_column == Some(0) && selected;
                            let response = option_row_with(ui, item, selected, focus, true);
                            if response.clicked() && !selected {
                                *connection = item.value.clone();
                                *model = None;
                                *effort = None;
                                output.connection_changed = true;
                            }
                        }
                    });
                    column_line(ui, column);
                    // モデル。
                    let column =
                        picker_column(ui, texts.model, Some(texts.refresh), |ui| match models {
                            ModelList::Ready(list) if list.is_empty() => {
                                column_note(ui, texts.no_models, theme::TEXT_SECONDARY, false);
                            }
                            ModelList::Ready(list) => {
                                for item in list {
                                    let selected = item.value == *model;
                                    let focus = focus_column == Some(1) && selected;
                                    if option_row(ui, item, selected, focus).clicked() && !selected
                                    {
                                        *model = item.value.clone();
                                        output.model_changed = true;
                                    }
                                }
                            }
                            ModelList::Loading(text) => {
                                column_note(ui, text, theme::TEXT_SECONDARY, true);
                            }
                            ModelList::Failed(text) => {
                                column_note(ui, text, theme::DANGER, false);
                            }
                            ModelList::Fixed(text) => {
                                column_note(ui, text, theme::TEXT_SECONDARY, false);
                            }
                        });
                    if column.refresh {
                        output.refresh = true;
                    }
                    if !has_effort {
                        return;
                    }
                    column_line(ui, column);
                    // エフォート（そのモデルで使えるものだけ。「モデルの既定」がいちばん上）。
                    picker_column(ui, texts.effort, None, |ui| {
                        for item in efforts {
                            let selected = item.value == *effort;
                            let focus = focus_column == Some(2) && selected;
                            if option_row(ui, item, selected, focus).clicked() {
                                if !selected {
                                    *effort = item.value.clone();
                                    output.effort_changed = true;
                                }
                                ui.close();
                            }
                        }
                    });
                });
            });
        output
    }
}

/// ModelPicker の 1 列の結果。
struct PickerColumn {
    rect: Rect,
    refresh: bool,
}

/// ModelPicker の 1 列（幅 200・見出し 24）。`refresh` があれば見出しの右に Reload の小ボタンを置きます。
fn picker_column(
    ui: &mut Ui,
    heading: &str,
    refresh: Option<&str>,
    rows: impl FnOnce(&mut Ui),
) -> PickerColumn {
    let mut pressed = false;
    let inner = ui.vertical(|ui| {
        ui.set_width(PICKER_COLUMN);
        let (head, _) =
            ui.allocate_exact_size(Vec2::new(PICKER_COLUMN, PICKER_HEADING), Sense::hover());
        let galley = ui.painter().layout_no_wrap(
            heading.to_owned(),
            TextRole::CaptionStrong.font(),
            theme::TEXT_SECONDARY,
        );
        ui.painter().galley(
            Pos2::new(
                head.left() + tokens::SP_8,
                head.center().y - galley.size().y / 2.0,
            ),
            galley,
            theme::TEXT_SECONDARY,
        );
        if let Some(label) = refresh {
            let button = Rect::from_center_size(
                Pos2::new(
                    head.right() - tokens::SP_4 - tokens::CTL_SM / 2.0,
                    head.center().y,
                ),
                Vec2::splat(tokens::CTL_SM),
            );
            let mut child = ui.new_child(UiBuilder::new().max_rect(button));
            pressed =
                icon_button(&mut child, Icon::Reload, ButtonStyle::Small, label, true).clicked();
        }
        egui::ScrollArea::vertical()
            .id_salt(heading)
            .max_height(LIST_MAX_HEIGHT)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_width(PICKER_COLUMN);
                rows(ui);
            });
    });
    PickerColumn {
        rect: inner.response.rect,
        refresh: pressed,
    }
}

/// 列と列の間の線（`BORDER_STRONG`）。
fn column_line(ui: &mut Ui, column: PickerColumn) {
    let x = column.rect.right() + tokens::SP_4;
    ui.add_space(tokens::SP_8);
    ui.painter().vline(
        x,
        column.rect.y_range(),
        Stroke::new(1.0, theme::BORDER_STRONG),
    );
}

/// 列の中の 1 行の知らせ（読み込み中・空・失敗）。
fn column_note(ui: &mut Ui, text: &str, color: Color32, spinner: bool) {
    Frame::NONE
        .inner_margin(Margin::symmetric(tokens::SP_8 as i8, tokens::SP_8 as i8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                if spinner {
                    crate::status_ui::spinner(ui, crate::status_ui::SpinnerSize::Small);
                }
                ui.add(Prose::new(
                    RichText::new(text)
                        .font(TextRole::Label.font())
                        .color(color),
                ));
            });
        });
}

// ---- Choice ----

/// チェック（いくつでも選べる）かラジオ（1 つ選ぶ）か。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChoiceKind {
    Check,
    Radio,
}

impl ChoiceKind {
    fn role(self) -> Role {
        match self {
            Self::Check => Role::CheckBox,
            Self::Radio => Role::RadioButton,
        }
    }
}

/// 印の一辺。
const CHOICE_MARK: f32 = 16.0;
/// ラジオの入の中の丸の半径（8×8 の丸）。
const RADIO_DOT_RADIUS: f32 = 4.0;
/// チェックの文を折り返す幅の下限（狭い所でも 1 文字ずつに崩れないように）。
const CHOICE_TEXT_MIN: f32 = 40.0;

/// チェックとラジオの印（16×16）。切は `BG_INPUT` の地と `BORDER_FOCUS` の枠、
/// 入はチェックなら `IDE` の地に Check 14（`BG_CHROME`）、ラジオなら `IDE` の枠と 8×8 の丸。
fn paint_choice_mark(
    ui: &Ui,
    rect: Rect,
    kind: ChoiceKind,
    on: bool,
    hovered: bool,
    enabled: bool,
) {
    let painter = ui.painter();
    let border = dim(
        if on || hovered {
            theme::IDE
        } else {
            theme::BORDER_FOCUS
        },
        enabled,
    );
    match kind {
        ChoiceKind::Check => {
            let radius = tokens::radius(tokens::R_XS);
            if on {
                painter.rect(
                    rect,
                    radius,
                    dim(theme::IDE, enabled),
                    Stroke::NONE,
                    StrokeKind::Inside,
                );
                Icon::Check.paint(ui, rect.center(), IconSize::Small, theme::BG_CHROME);
            } else {
                painter.rect(
                    rect,
                    radius,
                    theme::BG_INPUT,
                    Stroke::new(1.0, border),
                    StrokeKind::Inside,
                );
            }
        }
        ChoiceKind::Radio => {
            let radius = rect.width() / 2.0;
            painter.circle(
                rect.center(),
                radius - 0.5,
                theme::BG_INPUT,
                Stroke::new(1.0, border),
            );
            if on {
                painter.circle_filled(rect.center(), RADIO_DOT_RADIUS, dim(theme::IDE, enabled));
            }
        }
    }
}

/// 一覧の行の頭に置く、チェックの印だけ（16×16。字は呼ぶ側が隣に出す）。`enabled` のときだけ押せます。
pub(crate) fn check_box(ui: &mut Ui, on: bool, enabled: bool, label: &str) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CHOICE_MARK), sense);
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, on, label));
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        // 押せない印（見せるだけの一覧）も、入・切が読めるよう薄くしない。
        paint_choice_mark(ui, rect, ChoiceKind::Check, on, hovered, true);
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_XS));
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// チェックの無い一覧の行の頭の点（[`check_box`] と同じ 16×16 の真ん中に 4）。
pub(crate) fn row_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(CHOICE_MARK), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), tokens::SP_4 / 2.0, color);
}

/// チェックかラジオの 1 行。印と文字の間 `SP_8`、説明は `SP_2` 空けて下に 13 `TEXT_SECONDARY`。行全体を押せます。
/// 押されたら `clicked()` が立ちます（値の切り替えは呼ぶ側か `check`）。
pub(crate) fn choice(
    ui: &mut Ui,
    kind: ChoiceKind,
    on: bool,
    label: &str,
    detail: Option<&str>,
) -> Response {
    let enabled = ui.is_enabled();
    let width = ui.available_width();
    let text_width = (width - CHOICE_MARK - tokens::SP_8).max(CHOICE_TEXT_MIN);
    let wrapped = |text: &str, role: TextRole| {
        let mut job = LayoutJob::simple(
            text.to_owned(),
            role.font(),
            Color32::PLACEHOLDER,
            text_width,
        );
        job.wrap.break_anywhere = false;
        prose::space_lines(&mut job);
        ui.painter().layout_job(job)
    };
    let title = wrapped(label, TextRole::Body);
    let detail = detail
        .filter(|text| !text.is_empty())
        .map(|text| wrapped(text, TextRole::Label));
    let text_height = title.size().y
        + detail
            .as_ref()
            .map_or(0.0, |galley| tokens::SP_2 + galley.size().y);
    let text_size = title
        .size()
        .x
        .max(detail.as_ref().map_or(0.0, |galley| galley.size().x));
    let size = Vec2::new(
        (CHOICE_MARK + tokens::SP_8 + text_size).min(width.max(CHOICE_MARK)),
        text_height.max(TextRole::Body.line_height()),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::selected(kind.role(), enabled, on, label));
    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let first_line = title
            .rows
            .first()
            .map_or(rect.center().y, |row| rect.top() + row.rect().center().y);
        let mark = Rect::from_center_size(
            Pos2::new(rect.left() + CHOICE_MARK / 2.0, first_line),
            Vec2::splat(CHOICE_MARK),
        );
        paint_choice_mark(ui, mark, kind, on, hovered, enabled);
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_XS));
        let left = rect.left() + CHOICE_MARK + tokens::SP_8;
        let color = if hovered {
            theme::TEXT_HEADING
        } else {
            theme::TEXT_PRIMARY
        };
        let title_height = title.size().y;
        ui.painter()
            .galley(Pos2::new(left, rect.top()), title, dim(color, enabled));
        if let Some(detail) = detail {
            ui.painter().galley(
                Pos2::new(left, rect.top() + title_height + tokens::SP_2),
                detail,
                dim(theme::TEXT_SECONDARY, enabled),
            );
        }
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// チェック（入・切）。スイッチは作らず、入・切はすべてこれにします。押すと `on` を切り替えます。
pub(crate) fn check(ui: &mut Ui, on: &mut bool, label: impl Into<String>) -> Response {
    let label: String = label.into();
    let mut response = choice(ui, ChoiceKind::Check, *on, &label, None);
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
}

/// 説明付きのチェック。
pub(crate) fn check_with(ui: &mut Ui, on: &mut bool, label: &str, detail: &str) -> Response {
    let mut response = choice(ui, ChoiceKind::Check, *on, label, Some(detail));
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response
}

/// 選択肢の行（質問のカード・MCP の選択）。内側 8×12（左 8）・`R_SM`・枠 `BORDER_STRONG`。
/// 乗せると `WHITE_A04`、選んでいると `BG_SELECTED_IDE` の地・`IDE_A40` の枠・題は `TEXT_HEADING`。
/// `extra` は説明の下に足すもの（選んだときのプレビューのコードなど）。押されたら `clicked()` が立ちます。
pub(crate) fn choice_row(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    kind: ChoiceKind,
    on: bool,
    title: &str,
    detail: &str,
    extra: impl FnOnce(&mut Ui),
) -> Response {
    let enabled = ui.is_enabled();
    let id = ui.make_persistent_id(id_salt);
    let hovered = enabled
        && ui
            .ctx()
            .read_response(id)
            .is_some_and(|response| response.hovered());
    let background = ui.painter().add(Shape::Noop);
    let shown = Frame::NONE
        .inner_margin(Margin {
            left: tokens::SP_8 as i8,
            right: tokens::SP_12 as i8,
            top: tokens::SP_8 as i8,
            bottom: tokens::SP_8 as i8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                let (mark, _) = ui.allocate_exact_size(
                    Vec2::new(CHOICE_MARK, TextRole::Body.line_height()),
                    Sense::hover(),
                );
                paint_choice_mark(
                    ui,
                    Rect::from_center_size(mark.center(), Vec2::splat(CHOICE_MARK)),
                    kind,
                    on,
                    hovered,
                    enabled,
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let color = if on {
                        theme::TEXT_HEADING
                    } else {
                        theme::TEXT_PRIMARY
                    };
                    ui.add(
                        Prose::new(
                            RichText::new(title)
                                .font(TextRole::Body.font())
                                .color(color),
                        )
                        .selectable(false),
                    );
                    if !detail.is_empty() {
                        ui.add(
                            Prose::new(
                                RichText::new(detail)
                                    .font(TextRole::Label.font())
                                    .color(theme::TEXT_SECONDARY),
                            )
                            .selectable(false),
                        );
                    }
                    extra(ui);
                });
            });
        });
    let rect = shown.response.rect;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, id, sense);
    response.widget_info(|| WidgetInfo::selected(kind.role(), enabled, on, title));
    let (fill, border) = if on {
        (theme::BG_SELECTED_IDE, tokens::IDE_A40)
    } else if hovered {
        (tokens::WHITE_A04, theme::BORDER_STRONG)
    } else {
        (Color32::TRANSPARENT, theme::BORDER_STRONG)
    };
    ui.painter().set(
        background,
        RectShape::new(
            rect,
            tokens::radius(tokens::R_SM),
            fill,
            Stroke::new(1.0, dim(border, enabled)),
            StrokeKind::Inside,
        ),
    );
    fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_SM));
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

// ---- Segmented ----

/// Segmented の 1 項目。
pub(crate) struct Segment<'a, T> {
    pub(crate) value: T,
    pub(crate) icon: Icon,
    pub(crate) label: &'a str,
}

/// 2〜4 の中から 1 つをその場で切り替える（Segmented）。`icon_only` ならアイコンだけにし、
/// 名前はツールチップに出します。選び直したら `changed()` が立ちます。
pub(crate) fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    value: &mut T,
    segments: &[Segment<'_, T>],
    icon_only: bool,
) -> Response {
    let enabled = ui.is_enabled();
    let id = ui.make_persistent_id(id_salt);
    // 字を並べると場所からはみ出すときは、切らずにアイコンだけにする（意味はツールチップで出る）。
    let icon_only = icon_only || {
        let label = |segment: &Segment<'_, T>| {
            ui.painter()
                .layout_no_wrap(
                    segment.label.to_owned(),
                    TextRole::Label.font(),
                    Color32::PLACEHOLDER,
                )
                .size()
                .x
        };
        let wide: f32 = segments
            .iter()
            .map(|segment| {
                2.0 * tokens::SP_8 + IconSize::Medium.px() + tokens::SP_8 + label(segment)
            })
            .sum();
        wide + tokens::SP_2 * (segments.len() + 1) as f32 > ui.available_width()
    };
    let pad = tokens::SP_8;
    let galleys: Vec<_> = segments
        .iter()
        .map(|segment| {
            (!icon_only).then(|| {
                ui.painter().layout_no_wrap(
                    segment.label.to_owned(),
                    TextRole::Label.font(),
                    Color32::PLACEHOLDER,
                )
            })
        })
        .collect();
    let widths: Vec<f32> = galleys
        .iter()
        .map(|galley| {
            pad + IconSize::Medium.px()
                + galley
                    .as_ref()
                    .map_or(0.0, |galley| tokens::SP_8 + galley.size().x)
                + pad
        })
        .collect();
    let inset = tokens::SP_2;
    let total = widths.iter().sum::<f32>()
        + tokens::SP_2 * segments.len().saturating_sub(1) as f32
        + inset * 2.0;
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(total, tokens::CTL_MD), Sense::hover());
    ui.painter().rect(
        rect,
        tokens::radius(tokens::R_SM),
        theme::BG_INPUT,
        Stroke::new(1.0, dim(theme::BORDER_STRONG, enabled)),
        StrokeKind::Inside,
    );
    let mut left = rect.left() + inset;
    let mut changed = false;
    for ((segment, galley), width) in segments.iter().zip(galleys).zip(widths) {
        let cell = Rect::from_min_max(
            Pos2::new(left, rect.top() + inset),
            Pos2::new(left + width, rect.bottom() - inset),
        );
        left += width + tokens::SP_2;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let cell_response = ui.interact(cell, id.with(segment.label), sense);
        let on = *value == segment.value;
        cell_response
            .widget_info(|| WidgetInfo::selected(Role::RadioButton, enabled, on, segment.label));
        if cell_response.clicked() && !on {
            *value = segment.value;
            changed = true;
        }
        let hovered = enabled && cell_response.hovered();
        let radius = tokens::radius(tokens::R_XS);
        let (icon_color, text_color) = if on {
            ui.painter().rect(
                cell,
                radius,
                theme::BG_SELECTED_IDE,
                Stroke::new(1.0, tokens::IDE_A40),
                StrokeKind::Inside,
            );
            (theme::IDE, theme::TEXT_HEADING)
        } else if hovered {
            ui.painter().rect_filled(cell, radius, tokens::WHITE_A04);
            (theme::TEXT_PRIMARY, theme::TEXT_PRIMARY)
        } else {
            (theme::TEXT_SECONDARY, theme::TEXT_SECONDARY)
        };
        segment.icon.paint(
            ui,
            Pos2::new(
                cell.left() + pad + IconSize::Medium.px() / 2.0,
                cell.center().y,
            ),
            IconSize::Medium,
            dim(icon_color, enabled),
        );
        if let Some(galley) = galley {
            ui.painter().galley(
                Pos2::new(
                    cell.left() + pad + IconSize::Medium.px() + tokens::SP_8,
                    cell.center().y - galley.size().y / 2.0,
                ),
                galley,
                dim(text_color, enabled),
            );
        }
        fx::focus_ring_if_focused(ui, &cell_response, f32::from(tokens::R_XS));
        let cell_response = if enabled {
            cell_response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            cell_response
        };
        if icon_only {
            cell_response.tip(segment.label);
        }
    }
    if changed {
        response.mark_changed();
    }
    response
}

// ---- Stepper ----

/// Stepper の文。
pub(crate) struct StepperTexts<'a> {
    /// 「1 人減らす」
    pub(crate) decrease: &'a str,
    /// 「1 人足す」
    pub(crate) increase: &'a str,
    /// 上限に来たときの増やすボタンのツールチップ。
    pub(crate) at_max: &'a str,
}

/// 小さな数を 1 ずつ増減する（Stepper）。左に Minus、右に Add（30×30・角なし）、真ん中に数（等幅 13・幅 32）。
/// 0 のときは数を `TEXT_SECONDARY` にして減らすを無効に、上限なら増やすを無効にします。
pub(crate) fn stepper(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    value: &mut usize,
    max: usize,
    texts: &StepperTexts<'_>,
) -> Response {
    // 箱の枠 1px の内側いっぱい。
    const BUTTON: f32 = tokens::CTL_MD - 2.0;
    const NUMBER: f32 = 32.0;
    let enabled = ui.is_enabled();
    let id = ui.make_persistent_id(id_salt);
    let width = 1.0 + BUTTON + NUMBER + BUTTON + 1.0;
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(width, tokens::CTL_MD), Sense::hover());
    let painter = ui.painter();
    painter.rect(
        rect,
        tokens::radius(tokens::R_SM),
        theme::BG_INPUT,
        Stroke::new(1.0, dim(theme::BORDER_STRONG, enabled)),
        StrokeKind::Inside,
    );
    let minus = Rect::from_min_size(
        Pos2::new(rect.left() + 1.0, rect.top() + 1.0),
        Vec2::splat(BUTTON),
    );
    let number = Rect::from_min_size(
        Pos2::new(minus.right(), rect.top()),
        Vec2::new(NUMBER, rect.height()),
    );
    let plus = Rect::from_min_size(
        Pos2::new(number.right(), rect.top() + 1.0),
        Vec2::splat(BUTTON),
    );
    for x in [number.left(), number.right()] {
        painter.vline(
            x,
            rect.y_range(),
            Stroke::new(1.0, dim(theme::BORDER_STRONG, enabled)),
        );
    }
    let count = *value;
    let color = if count == 0 {
        theme::TEXT_SECONDARY
    } else {
        theme::TEXT_HEADING
    };
    painter.text(
        number.center(),
        egui::Align2::CENTER_CENTER,
        count.to_string(),
        TextRole::Mono.font(),
        dim(color, enabled),
    );
    // 面の角は、箱の枠 1px の内側の丸みに合わせる（箱の角からはみ出さないように）。
    let inner = tokens::R_SM - 1;
    let step = |ui: &mut Ui, rect: Rect, icon: Icon, usable: bool, tip: &str, salt: &str| {
        let usable = enabled && usable;
        let sense = if usable {
            Sense::click()
        } else {
            Sense::hover()
        };
        let button = ui.interact(rect, id.with(salt), sense);
        button.widget_info(|| WidgetInfo::labeled(Role::Button, usable, tip));
        let hovered = usable && button.hovered();
        if hovered {
            let (west, east) = if salt == "minus" {
                (inner, 0)
            } else {
                (0, inner)
            };
            let corners = egui::CornerRadius {
                nw: west,
                sw: west,
                ne: east,
                se: east,
            };
            ui.painter().rect_filled(rect, corners, tokens::WHITE_A04);
        }
        let color = if hovered {
            theme::TEXT_HEADING
        } else {
            theme::TEXT_SECONDARY
        };
        icon.paint(ui, rect.center(), IconSize::Medium, dim(color, usable));
        fx::focus_ring_if_focused(ui, &button, 0.0);
        let button = if usable {
            button.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            button
        };
        button.tip(tip).clicked()
    };
    if step(ui, minus, Icon::Minus, count > 0, texts.decrease, "minus") {
        *value = count.saturating_sub(1);
        response.mark_changed();
    }
    let plus_tip = if count >= max {
        texts.at_max
    } else {
        texts.increase
    };
    if step(ui, plus, Icon::Add, count < max, plus_tip, "plus") {
        *value = (count + 1).min(max);
        response.mark_changed();
    }
    response
}

// ---- GridPicker ----

/// スタンプの格子のセルの一辺・列の数（ポップオーバーの中）・絵の一辺。
const STAMP_CELL: f32 = 36.0;
const STAMP_COLUMNS: usize = 7;
const STAMP_ART: f32 = 24.0;
/// アバターの格子のセルの一辺・列の数。
const AVATAR_CELL: f32 = 48.0;
const AVATAR_COLUMNS: usize = 5;

/// 格子の型。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GridKind {
    /// スタンプ（ポップオーバーの中。セル 36・7 列・絵 24）。
    Stamp,
    /// アバター（セル 48・5 列・アバター 36）。
    Avatar,
}

impl GridKind {
    /// セルの一辺・列の数・中身の一辺。
    fn metrics(self) -> (f32, usize, f32) {
        match self {
            Self::Stamp => (STAMP_CELL, STAMP_COLUMNS, STAMP_ART),
            Self::Avatar => (AVATAR_CELL, AVATAR_COLUMNS, tokens::AV_36),
        }
    }

    /// 格子の幅。
    pub(crate) fn width(self) -> f32 {
        let (cell, columns, _) = self.metrics();
        cell * columns as f32 + tokens::SP_4 * (columns - 1) as f32
    }
}

/// GridPicker で起きたこと。
#[derive(Default)]
pub(crate) struct GridOutput {
    pub(crate) clicked: Option<usize>,
    pub(crate) hovered: Option<usize>,
}

/// 格子から 1 つ選ぶ（GridPicker）。セル `R_SM`・間 `SP_4`。乗せると `WHITE_A04` の地と `BORDER_STRONG` の枠、
/// 選んでいるものは `BG_SELECTED_IDE` の地と `IDE` の枠。矢印キーでフォーカスを動かせます。
/// `paint` は中身の四角（スタンプ 24・アバター 36）に描きます。
pub(crate) fn grid_picker(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    kind: GridKind,
    count: usize,
    selected: impl Fn(usize) -> bool,
    label: impl Fn(usize) -> String,
    mut paint: impl FnMut(&Ui, Rect, usize),
) -> GridOutput {
    let (cell, columns, content) = kind.metrics();
    let id = ui.make_persistent_id(id_salt);
    let mut output = GridOutput::default();
    let mut move_to: Option<usize> = None;
    let saved = ui.spacing().item_spacing;
    ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_4);
    for row in 0..count.div_ceil(columns) {
        ui.horizontal(|ui| {
            for column in 0..columns {
                let index = row * columns + column;
                if index >= count {
                    break;
                }
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
                let cell_id = response.id;
                ui.data_mut(|data| data.insert_temp(id.with(index), cell_id));
                let on = selected(index);
                response.widget_info(|| WidgetInfo::selected(Role::Button, true, on, label(index)));
                let radius = tokens::radius(tokens::R_SM);
                if on {
                    ui.painter().rect(
                        rect,
                        radius,
                        theme::BG_SELECTED_IDE,
                        Stroke::new(1.0, theme::IDE),
                        StrokeKind::Inside,
                    );
                } else if response.hovered() {
                    ui.painter().rect(
                        rect,
                        radius,
                        tokens::WHITE_A04,
                        Stroke::new(1.0, theme::BORDER_STRONG),
                        StrokeKind::Inside,
                    );
                }
                if response.has_focus() {
                    // 外側に 1 離して輪を描く。
                    ui.painter().rect_stroke(
                        rect.expand(1.0 + tokens::FOCUS_RING_WIDTH / 2.0),
                        f32::from(tokens::R_SM) + 1.0,
                        Stroke::new(tokens::FOCUS_RING_WIDTH, tokens::FOCUS_RING),
                        StrokeKind::Middle,
                    );
                    let step = |key: Key| {
                        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, key))
                    };
                    if step(Key::ArrowRight) && index + 1 < count {
                        move_to = Some(index + 1);
                    } else if step(Key::ArrowLeft) && index > 0 {
                        move_to = Some(index - 1);
                    } else if step(Key::ArrowDown) && index + columns < count {
                        move_to = Some(index + columns);
                    } else if step(Key::ArrowUp) && index >= columns {
                        move_to = Some(index - columns);
                    }
                }
                paint(
                    ui,
                    Rect::from_center_size(rect.center(), Vec2::splat(content)),
                    index,
                );
                if response.hovered() || response.has_focus() {
                    output.hovered = Some(index);
                }
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    output.clicked = Some(index);
                }
            }
        });
    }
    ui.spacing_mut().item_spacing = saved;
    if let Some(index) = move_to
        && let Some(target) = ui.data(|data| data.get_temp::<Id>(id.with(index)))
    {
        ui.memory_mut(|memory| memory.request_focus(target));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 隣の列へ続く行の山形は_長い名前にもチェックにも重ならない() {
        for selected in [true, false] {
            let mut harness = egui_kittest::Harness::builder()
                .with_size(Vec2::new(PICKER_COLUMN + tokens::SP_16, 80.0))
                .allow_missing_glyphs()
                .with_accessibility_check(false)
                .with_context_setup(theme::apply)
                .build_ui(move |ui| {
                    let item =
                        SelectItem::new((), Mark::Icon(Icon::Plug), "長い名前の接続".repeat(8))
                            .dot(Some((theme::BLUE, "青".to_owned())));
                    option_row_with(ui, &item, selected, false, true);
                });
            harness.run_steps(6);
            let shapes: Vec<&Shape> = harness
                .output()
                .shapes
                .iter()
                .map(|clipped| &clipped.shape)
                .collect();
            let name = shapes
                .iter()
                .find_map(|shape| match shape {
                    Shape::Text(text) => Some(text.visual_bounding_rect()),
                    _ => None,
                })
                .expect("名前");
            // 絵（前のアイコン・Check・山形）を左から。
            let mut icons: Vec<Rect> = shapes
                .iter()
                .filter_map(|shape| match shape {
                    Shape::Rect(rect) if rect.brush.is_some() => Some(rect.rect),
                    _ => None,
                })
                .collect();
            icons.sort_by(|a, b| a.left().total_cmp(&b.left()));
            assert_eq!(icons.len(), if selected { 3 } else { 2 }, "{icons:?}");
            assert!(name.left() >= icons[0].right());
            assert!(name.right() <= icons[1].left(), "{name:?} {icons:?}");
            for pair in icons.windows(2) {
                assert!(pair[0].right() <= pair[1].left(), "{pair:?}");
            }
        }
    }
}
