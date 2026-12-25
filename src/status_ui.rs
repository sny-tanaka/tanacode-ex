//! 状態の部品（デザインシステムの Indicator・Gauge・Notification・Banner・EmptyState・Avatar の重ね方）。
//!
//! 正本は `docs/design/system/components/` の同じ名前の文書です。色の意味は README の「状態の色」の表
//! （人の対応待ち = `WARN`・未読とメンション = `BLUE`・失敗 = `DANGER`・待機 = `OK`・選択 = `IDE`）に従います。
//! 画面の数字は `tokens` の段、色は `theme` と `tokens` の定数だけを使います。部品の中だけの寸法
//! （数の印の高さ・ゲージの太さなど）は、ここに名前を付けて置きます。

use crate::avatar::Shape;
use crate::fx;
use crate::icons::{Button, ButtonStyle, ButtonTone, Icon, IconSize, icon_button};
use crate::prose::{Prose, wrapped};
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{
    self, Align, Color32, FontId, Frame, Layout, Margin, Pos2, Rect, Response, RichText, Role,
    Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo,
};

/// 役割の字で 1 行のラベルを作ります（選べない字）。
fn text(role: TextRole, value: impl Into<String>, color: Color32) -> egui::Label {
    egui::Label::new(RichText::new(value).font(role.font()).color(color)).selectable(false)
}

// ==================== Indicator: 点 ====================

/// 状態の点の大きさ。
pub(crate) const DOT: f32 = 8.0;
/// ファイルツリー・アイコンバーの「何かある」の小さな点。
pub(crate) const DOT_SMALL: f32 = 6.0;
/// 離席の白抜きの点の線の太さ。
const AWAY_STROKE: f32 = 1.5;

/// 点 8 の種類。色の意味は Indicator の表のとおりです。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dot {
    /// 未読（`BLUE`）。一覧の行の未読は `list::Mark::Dot` が描くので、文字の並びに置く所はまだ無い。
    #[allow(dead_code)]
    Unread,
    /// 待機・アクティブ（`OK`）。
    Idle,
    /// 確認待ち（`WARN`・外へ広がる輪）。
    Waiting,
    /// 失敗・取り込み中（`DANGER`）。
    Danger,
    /// 離席（白抜き 1.5px `TEXT_SECONDARY`）。
    Away,
}

/// 点を `center` に描きます（場所は取りません）。
pub(crate) fn paint_dot(ui: &Ui, center: Pos2, dot: Dot) {
    paint_dot_sized(ui, center, dot, DOT);
}

fn paint_dot_sized(ui: &Ui, center: Pos2, dot: Dot, size: f32) {
    let painter = ui.painter();
    let radius = size / 2.0;
    match dot {
        Dot::Unread => {
            painter.circle_filled(center, radius, theme::BLUE);
        }
        Dot::Idle => {
            painter.circle_filled(center, radius, theme::OK);
        }
        Dot::Waiting => fx::paint_pulse(ui, center, size, theme::WARN),
        Dot::Danger => {
            painter.circle_filled(center, radius, theme::DANGER);
        }
        Dot::Away => {
            painter.circle_stroke(
                center,
                radius - AWAY_STROKE / 2.0,
                Stroke::new(AWAY_STROKE, theme::TEXT_SECONDARY),
            );
        }
    }
}

/// 文字の並びの中に置く点 8。
pub(crate) fn dot(ui: &mut Ui, dot: Dot) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(DOT), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_dot(ui, rect.center(), dot);
    }
    response
}

/// 小さな点 6（ファイルツリーの読んだ `BLUE`・書いた `AGENT`、アイコンバーの「何かある」）。
/// まわりの地の色 `ground` で 2px 縁取り、ボタンやアイコンの角に重ねても形が分かるようにします。
pub(crate) fn paint_small_dot(ui: &Ui, center: Pos2, color: Color32, ground: Color32) {
    let painter = ui.painter();
    painter.circle_filled(center, DOT_SMALL / 2.0 + CORNER_RIM, ground);
    painter.circle_filled(center, DOT_SMALL / 2.0, color);
}

// ==================== Indicator: ぐるぐる ====================

/// ぐるぐるの大きさ（アイコンと同じ 14・18・20 の 3 段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpinnerSize {
    Small,
    Medium,
    /// 仕様の 3 段目。いまは 20 のぐるぐるを置く所が無い。
    #[allow(dead_code)]
    Large,
}

impl SpinnerSize {
    pub(crate) fn px(self) -> f32 {
        match self {
            Self::Small => IconSize::Small.px(),
            Self::Medium => IconSize::Medium.px(),
            Self::Large => IconSize::Large.px(),
        }
    }
}

/// ぐるぐるを `center` に描きます（場所は取りません）。
pub(crate) fn paint_spinner(ui: &Ui, center: Pos2, size: SpinnerSize) {
    fx::paint_spinner(ui, center, size.px());
}

/// 文字の並びの中に置くぐるぐる。
pub(crate) fn spinner(ui: &mut Ui, size: SpinnerSize) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size.px()), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_spinner(ui, rect.center(), size);
    }
    response
}

// ==================== Indicator: 数の印 ====================

/// 数の印の高さ（最小の幅も同じ）。
pub(crate) const COUNT_HEIGHT: f32 = tokens::COUNT_H;
/// 数の印の数字の大きさ（12/600）。
const COUNT_FONT_SIZE: f32 = tokens::TextRole::Caption.size();

/// 数の印の色合い。点は「何かある」、数の印は「数えて意味があるもの」に使います。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CountTone {
    /// 枠だけ（`BORDER_STRONG`・`TEXT_SECONDARY`）。ただの件数（区切りの見出し・アーカイブの数）。
    Outline,
    /// `BLUE` の地。メンション・未読の件数。
    Blue,
    /// `WARN` の地。あなたの対応待ちの件数。
    Warn,
    /// `DANGER` の地。エラーの件数（ブラウザのツールバーの「エラー N 件」）。
    Danger,
}

/// 数の印の文字（99 を超えたら「99+」）。
pub(crate) fn count_text(count: usize) -> String {
    if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    }
}

fn count_font() -> FontId {
    FontId::new(COUNT_FONT_SIZE, crate::fonts::bold())
}

/// 数の印の幅（最小は高さと同じ 18・内側 左右 4）。
pub(crate) fn count_width(ui: &Ui, count: usize) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(count_text(count), count_font(), Color32::PLACEHOLDER);
    (galley.size().x + 2.0 * tokens::SP_4).max(COUNT_HEIGHT)
}

/// 数の印を `rect` に描きます（高さ 18・`r-full`・12/600）。
pub(crate) fn paint_count(ui: &Ui, rect: Rect, count: usize, tone: CountTone) {
    let painter = ui.painter();
    let filled = |color: Color32| {
        painter.rect_filled(rect, tokens::R_FULL, color);
        theme::TEXT_ON_FILL
    };
    let text_color = match tone {
        CountTone::Outline => {
            painter.rect_stroke(
                rect,
                tokens::R_FULL,
                Stroke::new(1.0, theme::BORDER_STRONG),
                egui::StrokeKind::Inside,
            );
            theme::TEXT_SECONDARY
        }
        CountTone::Blue => filled(theme::BLUE),
        CountTone::Warn => filled(theme::WARN),
        CountTone::Danger => filled(theme::DANGER),
    };
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        count_text(count),
        count_font(),
        text_color,
    );
}

// ==================== Indicator: タグ ====================

/// タグの高さ。
const TAG_HEIGHT: f32 = tokens::COUNT_H;

/// タグの色合い。色付きの枠はその色の 40%。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagTone {
    /// マスター（役割なので選択の紫は使わず、王冠と `TEXT_SECONDARY` の文字だけ）。
    Master,
    /// ただの印（枠なし・地 `BG_PANEL`・字 `TEXT_SECONDARY`。デザインシステムの「読むだけ」の形。設定の「既定」）。
    Plain,
}

impl TagTone {
    /// 地・枠・字の色。
    fn colors(self) -> (Color32, Color32, Color32) {
        match self {
            Self::Master => (
                Color32::TRANSPARENT,
                Color32::TRANSPARENT,
                theme::TEXT_SECONDARY,
            ),
            Self::Plain => (theme::BG_PANEL, Color32::TRANSPARENT, theme::TEXT_SECONDARY),
        }
    }
}

/// タグ（高さ 18・`r-xs`・枠 1px・12/600。中にアイコン 14）。
pub(crate) fn tag(ui: &mut Ui, icon: Option<Icon>, label: &str, tone: TagTone) -> Response {
    let (fill, border, color) = tone.colors();
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(tokens::radius(tokens::R_XS))
        .inner_margin(Margin::symmetric(tokens::SP_4 as i8, 0))
        .show(ui, |ui| {
            ui.set_height(TAG_HEIGHT - 2.0);
            ui.spacing_mut().item_spacing.x = tokens::SP_4;
            if let Some(icon) = icon {
                icon.show(ui, IconSize::Small, color);
            }
            ui.add(text(TextRole::CaptionStrong, label, color));
        })
        .response
}

// ==================== Indicator: アバターの角 ====================

/// 在席の丸の大きさ。
const PRESENCE: f32 = 12.0;
/// マスターの王冠の丸の大きさと、中の王冠の大きさ。
const MASTER_CORNER: f32 = 14.0;
const MASTER_CROWN: f32 = 8.0;
/// 取り込み中の横線の長さの半分（丸の半径に対する割合）。
const BUSY_BAR: f32 = 0.5;
/// 角の印の縁（まわりの地の色）の太さ。
const CORNER_RIM: f32 = 2.0;

/// 人の在席。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    /// アクティブ（`OK`）。
    Active,
    /// 取り込み中（`DANGER` の丸に Busy の横線）。
    Busy,
    /// 離席（白抜き）。
    Away,
}

/// アバターの角の印。角は 1 つだけ（人は在席、エージェントはマスターの王冠）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Corner {
    Presence(Presence),
    Master,
    /// Remote Control でつながっている（スマホのアイコン。左下の角）。
    Remote,
}

impl Corner {
    fn size(self) -> f32 {
        match self {
            Self::Presence(_) => PRESENCE,
            Self::Master | Self::Remote => MASTER_CORNER,
        }
    }
}

/// アバター `face` の角に印を描きます（Remote Control は左下、ほかは右下）。縁は `ground`（アバターの置かれた地の色）で 2px。
pub(crate) fn paint_corner(ui: &Ui, face: Rect, corner: Corner, ground: Color32) {
    let size = corner.size();
    let radius = size / 2.0;
    // 角の印は、アバターの角から縁の太さぶんだけはみ出す。
    let center = match corner {
        Corner::Remote => {
            face.left_bottom() + Vec2::new(radius - CORNER_RIM, -(radius - CORNER_RIM))
        }
        _ => face.right_bottom() - Vec2::splat(radius - CORNER_RIM),
    };
    let painter = ui.painter();
    painter.circle_filled(center, radius + CORNER_RIM, ground);
    match corner {
        Corner::Presence(Presence::Active) => {
            painter.circle_filled(center, radius, theme::OK);
        }
        Corner::Presence(Presence::Busy) => {
            // Busy のアイコン（丸に横線）を、塗った丸と地の色の横線で描く。
            painter.circle_filled(center, radius, theme::DANGER);
            let half = radius * BUSY_BAR;
            painter.line_segment(
                [center - Vec2::new(half, 0.0), center + Vec2::new(half, 0.0)],
                Stroke::new(AWAY_STROKE, ground),
            );
        }
        Corner::Presence(Presence::Away) => {
            painter.circle_filled(center, radius, ground);
            painter.circle_stroke(
                center,
                radius - AWAY_STROKE / 2.0,
                Stroke::new(AWAY_STROKE, theme::TEXT_SECONDARY),
            );
        }
        Corner::Master => {
            painter.circle_filled(center, radius, theme::TEXT_SECONDARY);
            Icon::Crown
                .image(IconSize::Small, theme::BG_CHROME)
                .paint_at(
                    ui,
                    Rect::from_center_size(center, Vec2::splat(MASTER_CROWN)),
                );
        }
        // 色だけで分けず、スマホの形で見せる。
        Corner::Remote => {
            painter.circle_filled(center, radius, theme::TEXT_SECONDARY);
            Icon::Phone
                .image(IconSize::Small, theme::BG_CHROME)
                .paint_at(
                    ui,
                    Rect::from_center_size(center, Vec2::splat(MASTER_CROWN)),
                );
        }
    }
}

// ==================== Avatar: 束 ====================

/// 束に出すアバターの数の上限。
pub(crate) const STACK_MAX: usize = 4;
/// 束で重ねる量（顔が見分けられるよう、浅く重ねる）。
const STACK_OVERLAP: f32 = tokens::SP_4;

/// 束の幅（アバター 20 を最大 4 つ、4 ずつ重ねる）。
pub(crate) fn stack_width(count: usize) -> f32 {
    let shown = count.min(STACK_MAX);
    if shown == 0 {
        0.0
    } else {
        tokens::AV_20 + (shown - 1) as f32 * (tokens::AV_20 - STACK_OVERLAP)
    }
}

/// アバターの束を、`rect` の左端から描きます（高さの真ん中にそろえる）。縁は `ground` で 2px、左のアバターを上に重ねます。
pub(crate) fn paint_stack(
    ui: &Ui,
    rect: Rect,
    members: &[crate::channel::Member],
    ground: Color32,
    avatar: &dyn Fn(&Ui, Rect, &crate::channel::Member),
) {
    let step = tokens::AV_20 - STACK_OVERLAP;
    // 右のアバターを先に描き、左のアバターが上に重なるようにする。
    for (index, member) in members.iter().take(STACK_MAX).enumerate().rev() {
        let at = Rect::from_min_size(
            Pos2::new(
                rect.left() + index as f32 * step,
                rect.center().y - tokens::AV_20 / 2.0,
            ),
            Vec2::splat(tokens::AV_20),
        );
        let shape = Shape::of(member);
        let rim = at.expand(CORNER_RIM);
        ui.painter()
            .rect_filled(rim, shape.radius(rim.width()), ground);
        avatar(ui, at, member);
    }
}

// ==================== Gauge ====================

/// ゲージの棒の太さ。
pub(crate) const GAUGE_HEIGHT: f32 = 4.0;
/// ステータスバーの CPU・メモリの棒の幅。
pub(crate) const GAUGE_SM: f32 = 28.0;
/// エージェントの見出しのコンテキストの棒の幅。
pub(crate) const GAUGE_MD: f32 = 40.0;
/// 利用枠の輪の外の直径（中に太字 12 の「100%」が入る）。
pub(crate) const GAUGE_RING: f32 = 44.0;

/// ゲージの色の段。ふつうは `GAUGE`、手前で `WARN`、達したら `DANGER`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GaugeLevel {
    Normal,
    Near,
    Full,
}

impl GaugeLevel {
    /// 割合（0〜100）を、`near` 以上で手前、`full` 以上で達した、にします。
    pub(crate) fn of(percent: f32, near: f32, full: f32) -> Self {
        if percent >= full {
            Self::Full
        } else if percent >= near {
            Self::Near
        } else {
            Self::Normal
        }
    }

    /// 満ちた所の色。
    pub(crate) fn fill(self) -> Color32 {
        match self {
            Self::Normal => theme::GAUGE,
            Self::Near => theme::WARN,
            Self::Full => theme::DANGER,
        }
    }

    /// 横に添える数の色（ふつうは `TEXT_SECONDARY`、それ以外は棒に合わせる）。
    pub(crate) fn text(self) -> Color32 {
        match self {
            Self::Normal => theme::TEXT_SECONDARY,
            other => other.fill(),
        }
    }
}

/// ゲージの棒を `rect` に描きます（`r-full`・地 `BORDER_STRONG`）。`ratio` は 0〜1。
pub(crate) fn paint_gauge(ui: &Ui, rect: Rect, ratio: f32, level: GaugeLevel) {
    let painter = ui.painter();
    painter.rect_filled(rect, tokens::R_FULL, theme::BORDER_STRONG);
    let ratio = ratio.clamp(0.0, 1.0);
    if ratio > 0.0 {
        // 少しでも使っていれば見えるよう、最小でも棒の太さぶんは塗る。
        let width = (rect.width() * ratio).max(rect.height());
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(width, rect.height())),
            tokens::R_FULL,
            level.fill(),
        );
    }
}

/// ゲージの輪（左下の利用枠）を `center` に描きます。外の直径は `GAUGE_RING`、太さは棒と同じ `GAUGE_HEIGHT`、地は
/// `BORDER_STRONG` です。真上から時計回りに満ちます。いつも見えている所なので、ふつうは中の数と同じ補足の色にし、
/// 色は手前（`WARN`）と達したとき（`DANGER`）だけに使います。動かしません。
pub(crate) fn paint_gauge_ring(ui: &Ui, center: Pos2, ratio: f32, level: GaugeLevel) {
    let radius = (GAUGE_RING - GAUGE_HEIGHT) / 2.0;
    // 地も同じ描き方にして、満ちた所と縁をそろえる。
    fx::paint_arc(ui, center, radius, GAUGE_HEIGHT, 1.0, theme::BORDER_STRONG);
    fx::paint_arc(ui, center, radius, GAUGE_HEIGHT, ratio, level.text());
}

/// 文字の並びの中に置くゲージ（幅 `width`・高さ 4）。
pub(crate) fn gauge(ui: &mut Ui, width: f32, ratio: f32, level: GaugeLevel) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, GAUGE_HEIGHT), Sense::hover());
    if ui.is_rect_visible(rect) {
        paint_gauge(ui, rect, ratio, level);
    }
    response
}

/// ゲージに添える数（等幅 12、色は棒に合わせる）。
pub(crate) fn gauge_value(value: impl Into<String>, level: GaugeLevel) -> egui::Label {
    text(TextRole::MonoSmall, value, level.text())
}

// ==================== Banner ====================

/// 帯の最小の高さ（中のボタンと、上下の内側 8）。
const BANNER_MIN_HEIGHT: f32 = tokens::CTL_MD + 2.0 * tokens::SP_8;
/// 帯の中の欄（ユーザー名・パスワード・できない理由）の幅。
pub(crate) const BANNER_FIELD_WIDTH: f32 = 200.0;

/// 帯の左の印。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BannerMark {
    /// 人の対応待ちの頼み（`WARN` の脈打つ点）。
    Pulse,
    /// 人の対応待ち（アイコン 18 `WARN`）。
    Await(Icon),
    /// 案内（アイコン 18 `TEXT_SECONDARY`）。
    Guide(Icon),
    /// 注意（Warning `WARN`）。
    Caution,
    /// 失敗（ErrorCircle `DANGER`）。
    Error,
    /// エージェントが動かしている（ぐるぐる 18）。内蔵ブラウザの「操作中」。
    Working,
}

impl BannerMark {
    fn paint(self, ui: &mut Ui) {
        let (slot, _) = ui.allocate_exact_size(Vec2::splat(IconSize::Medium.px()), Sense::hover());
        let center = slot.center();
        match self {
            Self::Pulse => paint_dot(ui, center, Dot::Waiting),
            Self::Await(icon) => icon.paint(ui, center, IconSize::Medium, theme::WARN),
            Self::Guide(icon) => {
                icon.paint(ui, center, IconSize::Medium, theme::TEXT_SECONDARY);
            }
            Self::Caution => Icon::Warning.paint(ui, center, IconSize::Medium, theme::WARN),
            Self::Error => Icon::ErrorCircle.paint(ui, center, IconSize::Medium, theme::DANGER),
            Self::Working => paint_spinner(ui, center, SpinnerSize::Medium),
        }
    }
}

/// 帯の線を引く辺。ふつうは下、入力欄の上に置くときは上。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BannerEdge {
    Bottom,
    Top,
}

/// 帯の右の操作 1 つ。並べた順に左から置き、決定はいちばん右（最後）に置きます。
#[derive(Clone, Copy)]
pub(crate) struct BannerAction<'a> {
    pub(crate) icon: Icon,
    pub(crate) label: &'a str,
    pub(crate) tone: ButtonTone,
}

impl<'a> BannerAction<'a> {
    pub(crate) fn new(icon: Icon, label: &'a str, tone: ButtonTone) -> Self {
        Self { icon, label, tone }
    }
}

/// その場所で答えを待つ帯（Banner）。地はまわりと同じで、線 `BORDER_SUBTLE` を 1 本引きます。
/// 中身は「状態のアイコン 18 → 文 15（補足は `TEXT_SECONDARY`）→ 右に操作」。欄が要るものは文の下に並べます。
pub(crate) struct Banner<'a> {
    mark: BannerMark,
    text: &'a str,
    note: Option<&'a str>,
    edge: BannerEdge,
    flowing: bool,
}

impl<'a> Banner<'a> {
    pub(crate) fn new(mark: BannerMark, text: &'a str) -> Self {
        Self {
            mark,
            text,
            note: None,
            edge: BannerEdge::Bottom,
            flowing: false,
        }
    }

    /// 文を流れる文字（`fx::flow_text`）にします。エージェントが動いている間を知らせる帯だけ
    /// （正本の「エージェントが動いているとき」の決まり。tanacode の Busy と同じ）。
    pub(crate) fn flowing(mut self) -> Self {
        self.flowing = true;
        self
    }

    /// 文のあとに添える補足（`TEXT_SECONDARY`）。
    pub(crate) fn note(mut self, note: &'a str) -> Self {
        self.note = (!note.is_empty()).then_some(note);
        self
    }

    /// 線を引く辺。
    pub(crate) fn edge(mut self, edge: BannerEdge) -> Self {
        self.edge = edge;
        self
    }

    /// 欄の無い帯を出し、押された操作の番号を返します。
    pub(crate) fn show(self, ui: &mut Ui, actions: &[BannerAction<'_>]) -> Option<usize> {
        self.show_with(ui, actions, None)
    }

    /// 文の下に欄を並べた帯を出し、押された操作の番号を返します。
    pub(crate) fn show_with(
        self,
        ui: &mut Ui,
        actions: &[BannerAction<'_>],
        fields: Option<&mut dyn FnMut(&mut Ui)>,
    ) -> Option<usize> {
        let mut clicked = None;
        let response = Frame::new()
            .inner_margin(Margin {
                left: tokens::SP_16 as i8,
                right: tokens::SP_8 as i8,
                top: tokens::SP_8 as i8,
                bottom: tokens::SP_8 as i8,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(BANNER_MIN_HEIGHT - 2.0 * tokens::SP_8);
                let width = ui.available_width();
                ui.allocate_ui_with_layout(
                    Vec2::new(width, tokens::CTL_MD),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        for (index, action) in actions.iter().enumerate().rev() {
                            if Button::new(action.icon, action.label, action.tone)
                                .show(ui)
                                .clicked()
                            {
                                clicked = Some(index);
                            }
                        }
                        ui.add_space(tokens::SP_8);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = tokens::SP_8;
                            self.mark.paint(ui);
                            // 文と補足は別のラベルにして、読み上げの名前を文だけにする。
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                                if self.flowing {
                                    crate::fx::flow_text(ui, self.text, TextRole::Body.size());
                                } else {
                                    ui.add(wrapped(TextRole::Body, self.text, theme::TEXT_PRIMARY));
                                }
                                if let Some(note) = self.note {
                                    ui.add(wrapped(TextRole::Body, note, theme::TEXT_SECONDARY));
                                }
                            });
                        });
                    },
                );
                if let Some(fields) = fields {
                    ui.add_space(tokens::SP_4);
                    ui.horizontal_wrapped(|ui| {
                        // 欄は文の頭にそろえる（アイコン 18 と間 8 のぶん下げる）。
                        ui.add_space(IconSize::Medium.px() + tokens::SP_8);
                        ui.spacing_mut().item_spacing.x = tokens::SP_8;
                        fields(ui);
                    });
                    ui.add_space(tokens::SP_4);
                }
            })
            .response;
        let rect = response.rect;
        let y = match self.edge {
            BannerEdge::Bottom => rect.bottom() - 0.5,
            BannerEdge::Top => rect.top() + 0.5,
        };
        ui.painter()
            .hline(rect.x_range(), y, Stroke::new(1.0, theme::BORDER_SUBTLE));
        clicked
    }
}

// ==================== EmptyState ====================

/// 空の状態の最大の幅。
const EMPTY_MAX_WIDTH: f32 = 320.0;

/// 空の状態を置く場所。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmptyPlace {
    /// その場所の真ん中（中央・会話の列）。
    Center,
    /// パネルの上から 1/3。
    Panel,
    /// パネルの中の区切りの空（小さい形: 内側 16×12・説明なし）。
    Section,
}

/// 空・エラーの共通の型（EmptyState）: アイコン・1 文・次にできる操作。
pub(crate) struct EmptyState<'a> {
    icon: Icon,
    title: &'a str,
    body: Option<&'a str>,
    error: bool,
    place: EmptyPlace,
    actions: Vec<BannerAction<'a>>,
}

impl<'a> EmptyState<'a> {
    pub(crate) fn new(icon: Icon, title: &'a str) -> Self {
        Self {
            icon,
            title,
            body: None,
            error: false,
            place: EmptyPlace::Panel,
            actions: Vec::new(),
        }
    }

    /// エラーの形（`DANGER` のアイコン。説明は生のメッセージを等幅 12 で出す）。
    pub(crate) fn error(icon: Icon, title: &'a str, message: &'a str) -> Self {
        Self {
            error: true,
            body: Some(message),
            ..Self::new(icon, title)
        }
    }

    /// 説明（13 `TEXT_SECONDARY`・2 行まで）。次にする操作だけを、2 行で切れない長さで書きます。
    pub(crate) fn body(mut self, body: &'a str) -> Self {
        self.body = Some(body);
        self
    }

    pub(crate) fn place(mut self, place: EmptyPlace) -> Self {
        self.place = place;
        self
    }

    /// 操作のボタン（1〜2 つ。主は 1 つまで）。
    pub(crate) fn action(mut self, icon: Icon, label: &'a str, tone: ButtonTone) -> Self {
        self.actions.push(BannerAction::new(icon, label, tone));
        self
    }

    /// 空の状態を出し、押された操作の番号を返します。
    pub(crate) fn show(self, ui: &mut Ui) -> Option<usize> {
        let small = self.place == EmptyPlace::Section;
        let id = ui.make_persistent_id(("empty_state", self.title));
        // 真ん中・上から 1/3 に置くため、前の描画の高さを覚えておく。
        let last_height: f32 = ui.data(|data| data.get_temp(id)).unwrap_or(0.0);
        // スクロールの中では使える高さが限りなく大きくなるので、窓の高さで止める。
        let available = ui.available_height().min(ui.ctx().content_rect().height());
        let top = match self.place {
            EmptyPlace::Center => ((available - last_height) / 2.0).max(0.0),
            EmptyPlace::Panel => (available / 3.0 - last_height / 2.0).max(0.0),
            EmptyPlace::Section => 0.0,
        };
        ui.add_space(top);
        let (margin_x, margin_y) = if small {
            (tokens::SP_16, tokens::SP_12)
        } else {
            (tokens::SP_24, tokens::SP_32)
        };
        let mut clicked = None;
        let response = ui.vertical_centered(|ui| {
            let width = ui.available_width().min(EMPTY_MAX_WIDTH);
            ui.allocate_ui_with_layout(
                Vec2::new(width, 0.0),
                Layout::top_down(Align::Center),
                |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(margin_x as i8, margin_y as i8))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            // 押せないので枠で囲まず、「何も無い」ことを列でいちばん目立たせない。
                            let (icon, title) = if self.error {
                                (theme::DANGER, theme::TEXT_HEADING)
                            } else {
                                (theme::TEXT_SECONDARY, theme::TEXT_SECONDARY)
                            };
                            self.icon.show(ui, IconSize::Large, icon);
                            ui.add_space(tokens::SP_8);
                            ui.add(
                                text(TextRole::Title, self.title, title)
                                    .wrap_mode(egui::TextWrapMode::Truncate),
                            );
                            if let (Some(body), false) = (self.body, small) {
                                ui.add_space(tokens::SP_4);
                                let font = if self.error {
                                    TextRole::MonoSmall.font()
                                } else {
                                    TextRole::Label.font()
                                };
                                let mut job = egui::text::LayoutJob::simple(
                                    body.to_owned(),
                                    font,
                                    theme::TEXT_SECONDARY,
                                    ui.available_width(),
                                );
                                job.halign = Align::Center;
                                job.wrap.max_rows = 2;
                                ui.add(Prose::new(job).selectable(self.error));
                            }
                            if !self.actions.is_empty() {
                                ui.add_space(tokens::SP_12);
                                // ボタンの並びの幅を先に決めて、題と同じ真ん中に置く（`horizontal` は幅いっぱいを
                                // 取るので、ボタンが左に寄る）。入りきらなければ折り返す。
                                let gaps = tokens::SP_8 * (self.actions.len() - 1) as f32;
                                let buttons: f32 = self
                                    .actions
                                    .iter()
                                    .map(|action| {
                                        crate::icons::text_button_width(ui.ctx(), action.label)
                                    })
                                    .sum();
                                let width = (buttons + gaps).ceil().min(ui.available_width());
                                ui.allocate_ui_with_layout(
                                    Vec2::new(width, tokens::CTL_MD),
                                    Layout::left_to_right(Align::Center).with_main_wrap(true),
                                    |ui| {
                                        ui.spacing_mut().item_spacing = Vec2::splat(tokens::SP_8);
                                        for (index, action) in self.actions.iter().enumerate() {
                                            if Button::new(action.icon, action.label, action.tone)
                                                .show(ui)
                                                .clicked()
                                            {
                                                clicked = Some(index);
                                            }
                                        }
                                    },
                                );
                            }
                        });
                },
            );
        });
        let height = response.response.rect.height();
        ui.data_mut(|data| data.insert_temp(id, height));
        clicked
    }
}

// ==================== 読み込み中 ====================

/// これより短い待ちには何も出さない（秒）。
const LOADING_DELAY: f64 = 1.0;
/// 読み込み中の棒の太さと、3 本の幅（パネルの幅に対する割合）。
const LOADING_BAR: f32 = 10.0;
const LOADING_BARS: [f32; 3] = [0.8, 0.6, 0.45];

/// 一覧・パネルの読み込み中: 上にぐるぐる 18＋「…を読み込んでいます…」13、その下に棒を 3 本。
/// 出し始めてから 1 秒たつまでは何も出しません（途切れたら数え直します）。
pub(crate) fn loading(ui: &mut Ui, label: &str) {
    let id = ui.make_persistent_id(("loading", label));
    let now = ui.input(|input| input.time);
    // （出し始めた時刻, 最後に出した時刻）。
    let (since, last): (f64, f64) = ui.data(|data| data.get_temp(id)).unwrap_or((now, now));
    let since = if now - last > LOADING_DELAY / 2.0 {
        now
    } else {
        since
    };
    ui.data_mut(|data| data.insert_temp(id, (since, now)));
    if now - since < LOADING_DELAY {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(LOADING_DELAY / 4.0));
        return;
    }
    Frame::new()
        .inner_margin(Margin::symmetric(tokens::SP_12 as i8, tokens::SP_12 as i8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = tokens::SP_8;
                spinner(ui, SpinnerSize::Medium);
                ui.add(text(TextRole::Label, label, theme::TEXT_SECONDARY));
            });
            ui.add_space(tokens::SP_8);
            let width = ui.available_width();
            for share in LOADING_BARS {
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(width * share, LOADING_BAR), Sense::hover());
                ui.painter()
                    .rect_filled(rect, tokens::R_FULL, theme::BG_SURFACE);
                ui.add_space(tokens::SP_8);
            }
        });
}

// ==================== Notification ====================

/// 右下の知らせの幅。
pub(crate) const NOTIFICATION_WIDTH: f32 = 320.0;
/// 見出しの行の高さ。
const NOTIFICATION_HEAD: f32 = 20.0;

/// 右下の知らせの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationKind {
    /// あなたへのメンション（At）。
    Mention,
    /// あなたの投稿へのスタンプ（AddStamp）。
    Stamp,
    /// あなたの確認待ち（Warning）。
    Await,
    /// 予約した投稿の時刻を大きく過ぎていたので、投稿していない（AlertCircle・`DANGER`）。
    ScheduleMissed,
    /// 「後で見る」の投稿の、知らせる時刻が来た（Bell・`BLUE`）。
    Reminder,
    /// チャンネルで頼んだ作業がエラーで停止した（ErrorCircle・`DANGER`）。
    Failed,
    /// チャンネルで頼んだ作業が利用枠の上限で停止した（Warning・`WARN`）。
    UsageLimit,
    /// 取り込み中か離席の間に、概要の「あなたへの依頼」が増えた（Checklist・`BLUE`）。
    Requests,
}

impl NotificationKind {
    fn icon(self) -> (Icon, Color32) {
        match self {
            Self::Reminder => (Icon::Bell, theme::BLUE),
            Self::Failed => (Icon::ErrorCircle, theme::DANGER),
            Self::UsageLimit => (Icon::Warning, theme::WARN),
            Self::Requests => (Icon::Checklist, theme::BLUE),
            Self::Mention => (Icon::At, theme::MENTION),
            Self::Stamp => (Icon::AddStamp, theme::TEXT_SECONDARY),
            Self::Await => (Icon::Warning, theme::WARN),
            Self::ScheduleMissed => (Icon::AlertCircle, theme::DANGER),
        }
    }
}

/// 右下の知らせ 1 つの中身。
pub(crate) struct NotificationView<'a> {
    pub(crate) kind: NotificationKind,
    /// 場所（「#invoice · スレッド」）。
    pub(crate) place: &'a str,
    /// 時刻（「16:45」）。
    pub(crate) time: &'a str,
    /// 書き手の名前と、文。
    pub(crate) name: &'a str,
    pub(crate) text: &'a str,
    /// 書き手のアバター 24 を描く。
    pub(crate) avatar: &'a dyn Fn(&Ui, Rect),
}

/// 右下の知らせで押されたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationAction {
    /// その場所へ移る。
    Open,
    /// × で閉じる。
    Dismiss,
}

/// 右下の知らせ（浮く面・幅 320・内側 8 6 12 12）。乗せると枠 `BORDER_FOCUS`。
pub(crate) fn notification(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    view: &NotificationView<'_>,
    dismiss_label: &str,
) -> Option<NotificationAction> {
    let mut action = None;
    let frame = Frame::new()
        .fill(theme::BG_SURFACE)
        .corner_radius(tokens::radius(tokens::R_MD))
        .shadow(tokens::SHADOW_FLOAT)
        .inner_margin(Margin {
            left: tokens::SP_12 as i8,
            right: tokens::SP_8 as i8,
            top: tokens::SP_8 as i8,
            bottom: tokens::SP_12 as i8,
        });
    let inner = frame.show(ui, |ui| {
        ui.set_width(NOTIFICATION_WIDTH - tokens::SP_12 - tokens::SP_8);
        // 面のどこを押しても移れるよう、先に押せる場所を取る（× のボタンはその上で受ける）。
        let body = ui.scope_builder(
            UiBuilder::new()
                .id_salt(("notification", id_salt))
                .sense(Sense::click()),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(tokens::SP_8, tokens::SP_4);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), NOTIFICATION_HEAD),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let (icon, color) = view.kind.icon();
                        icon.show(ui, IconSize::Small, color);
                        // 長い場所の文が、右の時刻と × の幅まで使わないようにする。
                        let time = view.time.to_owned();
                        let font = TextRole::Caption.font();
                        let time = ui
                            .painter()
                            .layout_no_wrap(time, font, theme::TEXT_SECONDARY);
                        let right = time.size().x + tokens::CTL_SM + tokens::SP_8 * 2.0;
                        ui.scope(|ui| {
                            ui.set_max_width((ui.available_width() - right).max(0.0));
                            let place = text(TextRole::Caption, view.place, theme::TEXT_SECONDARY);
                            ui.add(place.truncate());
                        });
                        ui.add(text(TextRole::Caption, view.time, theme::TEXT_SECONDARY));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_button(ui, Icon::Close, ButtonStyle::Small, dismiss_label, true)
                                .clicked()
                            {
                                action = Some(NotificationAction::Dismiss);
                            }
                        });
                    },
                );
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_8;
                    let (face, _) =
                        ui.allocate_exact_size(Vec2::splat(tokens::AV_24), Sense::hover());
                    (view.avatar)(ui, face);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add(
                            text(TextRole::BodyStrong, view.name, theme::TEXT_HEADING).truncate(),
                        );
                        let mut job = egui::text::LayoutJob::simple(
                            view.text.to_owned(),
                            TextRole::Body.font(),
                            theme::TEXT_PRIMARY,
                            ui.available_width() - tokens::SP_8,
                        );
                        job.wrap.max_rows = 2;
                        ui.add(Prose::new(job).selectable(false));
                    });
                });
            },
        );
        body.response
    });
    let rect = inner.response.rect;
    let body = inner.inner;
    body.widget_info(|| {
        WidgetInfo::labeled(Role::Button, true, format!("{} {}", view.name, view.text))
    });
    let border = if body.hovered() {
        theme::BORDER_FOCUS
    } else {
        theme::BORDER_STRONG
    };
    ui.painter().rect_stroke(
        rect,
        tokens::radius(tokens::R_MD),
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    if action.is_none()
        && body
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    {
        action = Some(NotificationAction::Open);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 通知の場所が長くても_時刻と閉じるボタンは重ならない() {
        use egui_kittest::kittest::Queryable;
        let place = "#invoice › スレッド「とても長い呼び名のスレッドの最初の投稿の文」".repeat(2);
        let mut harness = egui_kittest::Harness::builder()
            .with_size(Vec2::new(600.0, 200.0))
            .with_context_setup(theme::apply)
            .build_ui(move |ui| {
                let view = NotificationView {
                    kind: NotificationKind::Mention,
                    place: &place,
                    time: "23:12",
                    name: "@coder",
                    text: "終わりました",
                    avatar: &|_, _| {},
                };
                notification(ui, "test", &view, "閉じる");
            });
        harness.run_steps(3);
        let time = harness.get_by_label("23:12").rect();
        let close = harness.get_by_label("閉じる").rect();
        assert!(time.right() <= close.left(), "{time:?} {close:?}");
    }
}
