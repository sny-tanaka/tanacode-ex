//! 引用返信の見た目。`app` の子のモジュールで、投稿の中の引用の箱（`quote_box`）と、入力欄の
//! 引用の札（`quote_strip`）を描きます。どちらも同じ中身（`QuoteView`）から描き、左の縦線と面で見せます（枠は付けない）。
//!
//! 中身は、描く行だけ、そのときの元の投稿から作ります（`TanacodeApp::quote_view`）。元が窓より前でも、`PostArchive` が
//! 覚えるので、DB を読むのは初めての 1 度だけです。高さは列の幅だけで決まるので、元を読めたあと・直したあと・消したあとも、
//! 行の高さは変わりません。

use super::*;
use crate::part::Cited;
use crate::tokens::TextRole;

/// 引用した投稿の、出す中身。
pub(super) struct QuoteView {
    pub author: Member,
    /// 書いた人の名前（`@coder`）。
    pub name: String,
    /// 書き出しの前の印（画像・ファイル・コード・質問・確認・削除）。
    pub icon: Option<Icon>,
    /// 書き出しの前に出す「一部」（一部だけの引用のとき）。
    pub tag: Option<String>,
    /// 書き出し（1 行。はみ出す分は描くときに「…」で省く）。
    pub head: String,
    /// 元の投稿の時刻。消した・読めないなら無い（押しても飛ばない）。
    pub clock: Option<String>,
}

impl QuoteView {
    /// 押して元の投稿へ飛べるか。
    fn live(&self) -> bool {
        self.clock.is_some()
    }

    /// 一部だけの引用なら、書き出しを引用した所 `cited` の物にします（全体の引用なら、そのまま）。
    pub(super) fn cite(mut self, l: &L10n, cited: &Cited) -> Self {
        match cited {
            Cited::Whole => return self,
            Cited::Part(text) => {
                self.tag = Some(l.t("quote_part"));
                // 印はもう外してあるので、残った記号は中身の字。
                self.head = one_line(text);
            }
            Cited::Lost => self.head = l.t("quote_part_lost"),
        }
        self.icon = None;
        self
    }

    /// 1 行の字にした書き出し（「一部」も付ける）。
    pub(super) fn tagged_head(&self) -> String {
        match &self.tag {
            Some(tag) => format!("{tag}: {}", self.head),
            None => self.head.clone(),
        }
    }

    /// 箱の読み上げの名前（「引用: …」）。
    pub(super) fn boxed_label(&self, l: &L10n) -> String {
        l.t("quote_box").replace("{quote}", &self.label())
    }

    /// 読み上げの名前とツールチップに使う 1 行。
    fn label(&self) -> String {
        let clock = self.clock.as_deref().unwrap_or_default();
        [self.name.as_str(), clock, &self.tagged_head()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// 左の縦線の太さ。
const BAR_W: f32 = tokens::SP_2;
/// これより狭い列では、名前と時刻の段と、書き出しの段に分ける（1 段では書き出しがほとんど出ない）。
const ONE_LINE_MIN: f32 = 360.0;
/// 札の「スレッドで返す」を、これより狭い列ではアイコンだけにする。
const THREAD_LABEL_MIN: f32 = 320.0;
/// 名前に使う幅の上限（列の幅に対する割合）。
const NAME_MAX_SHARE: f32 = 0.5;

type Avatar<'a> = &'a dyn Fn(&Ui, Rect, &Member);

/// 面と左の縦線を描きます。縦線は、メンションやコードの色と紛れない灰色にします。
fn paint_face(ui: &Ui, rect: Rect, fill: Color32) {
    let painter = ui.painter();
    painter.rect_filled(rect, tokens::radius(tokens::R_XS), fill);
    painter.rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(BAR_W, rect.height())),
        CornerRadius::ZERO,
        theme::TEXT_TERTIARY,
    );
}

/// 1 段の字を、`rect` の左端に、上下の真ん中にそろえて描き、右の端の位置を返します。
fn paint_text(ui: &Ui, rect: Rect, role: TextRole, value: &str, color: Color32) -> f32 {
    let galley = composer::one_line(ui, value, role.font(), rect.width().max(0.0));
    let right = rect.left() + galley.size().x;
    let at = Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0);
    // `one_line` の字には色が付いているので、ここで決めた色に替える。
    ui.painter()
        .galley_with_override_text_color(at, galley, color);
    right
}

/// アバター・名前・時刻を `rect` に描き、次に描ける左の位置を返します。消した投稿は、だれの物かも出しません。
fn paint_who(ui: &Ui, rect: Rect, quote: &QuoteView, avatar: Avatar) -> f32 {
    let Some(clock) = &quote.clock else {
        return rect.left();
    };
    let face = Rect::from_center_size(
        Pos2::new(rect.left() + tokens::AV_16 / 2.0, rect.center().y),
        Vec2::splat(tokens::AV_16),
    );
    avatar(ui, face, &quote.author);
    let clock_width = composer::one_line(ui, clock, TextRole::Caption.font(), f32::INFINITY)
        .size()
        .x;
    let left = face.right() + tokens::SP_8;
    // 長い名前は「…」で省き、時刻は切らない。
    let room = (rect.right() - left - tokens::SP_8 - clock_width)
        .min(rect.width() * NAME_MAX_SHARE)
        .max(0.0);
    let name = Rect::from_min_max(
        Pos2::new(left, rect.top()),
        Pos2::new(left + room, rect.bottom()),
    );
    let right = paint_text(ui, name, TextRole::Label, &quote.name, theme::TEXT_PRIMARY);
    let clock_rect = Rect::from_min_max(Pos2::new(right + tokens::SP_8, rect.top()), rect.max);
    let role = TextRole::Caption;
    paint_text(ui, clock_rect, role, clock, theme::TEXT_SECONDARY) + tokens::SP_8
}

/// 印と書き出しを `rect` に描き、右の端の位置を返します。
fn paint_head(ui: &Ui, rect: Rect, quote: &QuoteView) -> f32 {
    let mut left = rect.left();
    if let Some(icon) = quote.icon {
        let half = IconSize::Small.px() / 2.0;
        let center = Pos2::new(left + half, rect.center().y);
        icon.paint(ui, center, IconSize::Small, theme::TEXT_SECONDARY);
        left += IconSize::Small.px() + tokens::SP_4;
    }
    let role = TextRole::Label;
    if let Some(tag) = &quote.tag {
        let room = Rect::from_min_max(Pos2::new(left, rect.top()), rect.max);
        left = paint_text(ui, room, role, tag, theme::TEXT_PRIMARY) + tokens::SP_8;
    }
    let rect = Rect::from_min_max(Pos2::new(left, rect.top()), rect.max);
    paint_text(ui, rect, role, &quote.head, theme::TEXT_SECONDARY)
}

/// 投稿の中の、引用した投稿の箱。元へ飛べるとき、押されたら真。
pub(super) fn quote_box(ui: &mut Ui, l: &L10n, quote: &QuoteView, avatar: Avatar) -> bool {
    let line = TextRole::Label.line_height();
    let width = ui.available_width();
    let one_line = width >= ONE_LINE_MIN;
    let lines = if one_line { 1.0 } else { 2.0 };
    let sense = if quote.live() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, line * lines + tokens::SP_4 * 2.0), sense);
    let role = if quote.live() {
        Role::Button
    } else {
        Role::Label
    };
    let label = quote.boxed_label(l);
    response.widget_info(|| WidgetInfo::labeled(role, true, &label));
    if ui.is_rect_visible(rect) {
        let hovered = quote.live() && response.hovered();
        let fill = if hovered {
            tokens::WHITE_A08
        } else {
            tokens::WHITE_A04
        };
        paint_face(ui, rect, fill);
        let inner = rect.shrink2(Vec2::new(tokens::SP_12, tokens::SP_4));
        let first = Rect::from_min_size(inner.min, Vec2::new(inner.width(), line));
        let left = paint_who(ui, first, quote, avatar);
        let head = if one_line {
            Rect::from_min_max(Pos2::new(left, first.top()), first.max)
        } else if quote.live() {
            first.translate(Vec2::new(0.0, line))
        } else {
            // 名前の段が空なので、2 段の真ん中に置く。
            first.translate(Vec2::new(0.0, line / 2.0))
        };
        paint_head(ui, head, quote);
        fx::focus_ring_if_focused(ui, &response, f32::from(tokens::R_XS));
    }
    if !quote.live() {
        return false;
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .tip(l.t("quote_box_tip"))
        .clicked()
}

/// 入力欄の札で押されたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StripClick {
    /// × を押した。
    Remove,
    /// 「スレッドで返す」を押した。
    ToThread,
}

/// 入力欄に出す札の中身。
pub(super) struct Strip<'a> {
    pub quote: &'a QuoteView,
    /// 「スレッドで返す」の文（チャンネルの欄だけ）。
    pub to_thread: Option<&'a str>,
    pub avatar: Avatar<'a>,
}

/// 入力欄の中の札: 上の段に引用のアイコン・だれの投稿か・「スレッドで返す」・×、下の段に書き出し。元を消した・読めないときは、
/// だれの投稿かが無いので、上の段に「削除された投稿」などを出して 1 段にします。
pub(super) fn quote_strip(ui: &mut Ui, l: &L10n, strip: &Strip) -> Option<StripClick> {
    let quote = strip.quote;
    let line = TextRole::Label.line_height();
    let width = ui.available_width();
    let second = if quote.live() { line } else { 0.0 };
    let height = tokens::CTL_SM + second + tokens::SP_4 * 2.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let label = l.t("quote_strip").replace("{quote}", &quote.label());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, &label));
    paint_face(ui, rect, theme::BG_SURFACE);
    let inner = Rect::from_min_max(
        rect.min + Vec2::new(tokens::SP_12, tokens::SP_4),
        rect.max - Vec2::splat(tokens::SP_4),
    );
    let first = Rect::from_min_size(inner.min, Vec2::new(inner.width(), tokens::CTL_SM));
    let mut clicked = None;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(first)
            .layout(Layout::right_to_left(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = tokens::SP_4;
    let remove = l.t("quote_remove");
    if icon_button(&mut child, Icon::Close, ButtonStyle::Small, &remove, true).clicked() {
        clicked = Some(StripClick::Remove);
    }
    if let Some(label) = strip.to_thread {
        let pressed = if width >= THREAD_LABEL_MIN {
            Button::new(Icon::Thread, label, ButtonTone::Quiet)
                .small()
                .show(&mut child)
                .tip(l.t("quote_to_thread_tip"))
                .clicked()
        } else {
            icon_button(&mut child, Icon::Thread, ButtonStyle::Small, label, true).clicked()
        };
        if pressed {
            clicked = Some(StripClick::ToThread);
        }
    }
    let half = IconSize::Small.px() / 2.0;
    let mark = Pos2::new(first.left() + half, first.center().y);
    Icon::Quote.paint(ui, mark, IconSize::Small, theme::TEXT_SECONDARY);
    let who = Rect::from_min_max(
        Pos2::new(mark.x + half + tokens::SP_8, first.top()),
        Pos2::new(child.min_rect().left() - tokens::SP_8, first.bottom()),
    );
    if quote.live() {
        paint_who(ui, who, quote, strip.avatar);
        let head = Rect::from_min_size(first.left_bottom(), Vec2::new(inner.width(), line));
        paint_head(ui, head, quote);
    } else {
        paint_head(ui, who, quote);
    }
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    /// 幅 `width` の列に、箱と札を続けて描く（`live` が偽なら、消した投稿）。
    fn drawn(width: f32, is_ja: bool, live: bool) -> Harness<'static> {
        let l = L10n::load(is_ja);
        // kittest は外側に 8 の余白を取る。
        Harness::builder()
            .with_size(Vec2::new(width + 16.0, 200.0))
            .with_accessibility_check(false)
            .allow_missing_glyphs()
            .with_context_setup(|ctx| {
                theme::apply(ctx);
                crate::fonts::install_system_blocking(ctx);
            })
            .build_ui(move |ui| {
                let quote = QuoteView {
                    author: Member::User,
                    name: "@とても長い名前のエージェントです".to_owned(),
                    icon: Some(Icon::Code),
                    tag: live.then(|| l.t("quote_part")),
                    head: "長い書き出し ".repeat(20),
                    clock: live.then(|| "12/22 16:45".to_owned()),
                };
                let avatar = |_: &Ui, _: Rect, _: &Member| {};
                quote_box(ui, &l, &quote, &avatar);
                let to_thread = l.tn("quote_to_thread_count", 120);
                let strip = Strip {
                    quote: &quote,
                    to_thread: Some(&to_thread),
                    avatar: &avatar,
                };
                quote_strip(ui, &l, &strip);
            })
    }

    #[test]
    fn 狭い列でも日英とも札の操作と箱が列に収まり_箱の高さは元の様子で変わらない() {
        // スレッドを開いた 260 の列の中の本文の幅と、入力欄の中の幅。広い列も見る。
        for width in [164.0, 200.0, 320.0, 480.0] {
            for is_ja in [true, false] {
                let mut heights = Vec::new();
                for live in [true, false] {
                    let mut harness = drawn(width, is_ja, live);
                    harness.run_steps(2);
                    let l = L10n::load(is_ja);
                    let remove = harness.get_by_label(&l.t("quote_remove")).rect();
                    let thread = l.tn("quote_to_thread_count", 120);
                    let thread = harness.get_by_label(&thread).rect();
                    let limit = width + 8.0 + 0.5;
                    assert!(remove.right() <= limit, "{width} {is_ja}: {remove:?}");
                    assert!(thread.left() >= 8.0 && thread.right() <= remove.left());
                    let head = l.t("quote_box").replace("{quote}", "");
                    let found = harness
                        .get_all_by(|node| {
                            // 押せない箱は、読み上げでは字（値）になる。
                            [node.label(), node.value()]
                                .into_iter()
                                .flatten()
                                .any(|label| label.starts_with(&head))
                        })
                        .next()
                        .unwrap()
                        .rect();
                    assert!(found.right() <= limit, "{width} {is_ja}: {found:?}");
                    heights.push(found.height());
                }
                assert_eq!(heights[0], heights[1], "{width} {is_ja}");
            }
        }
    }
}
