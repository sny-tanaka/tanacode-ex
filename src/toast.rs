//! 操作の結果を数秒だけ出す知らせ（トースト）。正本は `docs/design/system/components/Toast`。
//!
//! 窓の下の真ん中（ステータスバーの 16 上）に、新しいものを下にして上へ最大 3 つ積みます。
//! 押せる所を隠さないよう、浮いている面（ダイアログ・メニュー・補完・右下の知らせ）と、その場で [`keep_out`] に
//! 渡された所（入力欄・ダイアログの下の帯のボタン）とは重ならない、いちばん下の空いた所に置きます。
//! 入らないとき（窓が低く、ダイアログが上下いっぱい）は、ダイアログの上の空きに入るだけ出し、それも無ければ
//! 新しいもの 1 つだけをダイアログの下の端に重ねて出します（下の帯のボタンを避ける。入らなければ上の端に、× を避けて）。
//! どの場合もトーストは前の層に出して押せるようにし、押しても後ろの暗幕を押した扱いにはしません。
//! 取り消しのトーストは 3 つの枠に数えず、いつでもすぐ出します（期限は出たときから）。
//! ほかのトーストが 3 つを超えたら、成功と知らせの古いものから消します。失敗・注意は消さず、
//! 出ている古いものを出し続け、新しいものは前のものが消えるまで出すのを待たせます（待っている間は時間を数えない）。
//! 一度出たトーストは、期限まで出し続けます（「元に戻す」を押す間を奪わない）。
//! 成功は 4 秒、取り消しできる操作は `UNDO_TOAST` 秒で消え、失敗と注意は閉じるまで残します。乗せている間は消しません。
//! 取り消しできる操作は、トーストが消えたとき（`ToastEvent::Expired`）に本当に行い、「元に戻す」で
//! `ToastEvent::Undo` を返します。中身（`U`）は使う側が決めます。

use crate::fx;
use crate::icons::{
    ButtonStyle, ButtonTone, Icon, IconSize, icon_button, text_button, text_button_width,
};
use crate::overlay::appear;
use crate::theme;
use crate::tokens::{self, TextRole};
use eframe::egui::{self, Align, Frame, Id, Layout, Margin, Pos2, Rect, RichText, Stroke};

/// 一度に出すトーストの数。
const MAX_TOASTS: usize = 3;
/// 成功のトーストを出しておく秒数。
const SUCCESS_SECS: f32 = 4.0;
/// 面の幅の下限と上限・高さの下限。
const MIN_WIDTH: f32 = 280.0;
const MAX_WIDTH: f32 = 480.0;
const MIN_HEIGHT: f32 = 44.0;
/// 出るときに下から上がる長さ。
const DROP: f32 = 8.0;
/// トーストの並びの下端と、ステータスバーの間。
const BOTTOM_GAP: f32 = tokens::SP_16;
/// 浮いている層のうち、窓のこの割合以上を覆うものは、面ではなくダイアログの後ろの暗幕とみなして避けない。
/// 暗幕は窓いっぱい（1.0）で、いちばん大きいダイアログ（特大 760×560 や、窓の高さの 8 割まで伸びるもの）でも
/// 窓の 6 割ほどなので、その間で余裕を持たせた値。
const BACKDROP_SHARE: f32 = 0.9;
/// 面の内側（左・右・上下）。描く所と、大きさの見積もりで同じ値を使う。
const PAD_LEFT: f32 = tokens::SP_12;
const PAD_RIGHT: f32 = tokens::SP_8;
const PAD_Y: f32 = tokens::SP_8;
/// 状態のアイコンと、その右の間。
const ICON_SIZE: IconSize = IconSize::Large;
const ICON_GAP: f32 = tokens::SP_8;
/// 右のボタン（× と「元に戻す」）と文の間。
const BUTTON_GAP: f32 = tokens::SP_4;
/// 乗せているあいだ、消えるまでの時間をこれより短くしない（秒）。
const HOVER_HOLD: f64 = 1.0;

/// トーストを重ねない、浮いていない所（入力欄など）。フレームごとに作り直す。
#[derive(Clone, Default)]
struct KeepOut {
    pass: u64,
    rects: Vec<Rect>,
}

fn keep_out_id() -> Id {
    Id::unique("toast_keep_out")
}

/// このフレームで、トーストを重ねてはいけない所（押せる部品がある、浮いていない面）を知らせます。
/// 浮いている面（ダイアログ・メニューなど）は自動で避けるので、知らせなくてよい。トーストより前に描く所で呼びます。
pub(crate) fn keep_out(ctx: &egui::Context, rect: Rect) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| {
        let keep = data.get_temp_mut_or_default::<KeepOut>(keep_out_id());
        if keep.pass != pass {
            *keep = KeepOut {
                pass,
                rects: Vec::new(),
            };
        }
        keep.rects.push(rect);
    });
}

/// 重ねない所: このフレームで [`keep_out`] に知らされた所と、浮いている面（ダイアログ・メニュー・ポップオーバー・
/// 補完・セレクトの一覧・右下の知らせ。egui の `Order::Foreground` の層）。ダイアログの後ろの暗幕のように
/// 窓のほとんどを覆う層は、面ではないので除きます。
fn kept_out(ctx: &egui::Context) -> Vec<Rect> {
    let pass = ctx.cumulative_pass_nr();
    let mut rects: Vec<Rect> = ctx
        .data(|data| data.get_temp::<KeepOut>(keep_out_id()))
        .filter(|keep| keep.pass == pass)
        .map(|keep| keep.rects)
        .unwrap_or_default();
    let screen = ctx.content_rect();
    ctx.memory(|memory| {
        for layer in memory.areas().visible_layer_ids() {
            if layer.order != egui::Order::Foreground {
                continue;
            }
            if let Some(rect) = memory.area_rect(layer.id)
                && rect.area() < screen.area() * BACKDROP_SHARE
            {
                rects.push(rect);
            }
        }
    });
    rects
}

/// 高さ `height`・横の幅 `span` の並びを置く、下端の y を選びます。`top`〜`bottom` の中で、`blocked` のうち
/// 横が重なるものと縦で重ならない（間を 8 空ける）、いちばん下の空き。どこにも入らなければ `None`。
fn place_stack(
    top: f32,
    bottom: f32,
    span: egui::Rangef,
    height: f32,
    blocked: &[Rect],
) -> Option<f32> {
    let mut walls: Vec<egui::Rangef> = blocked
        .iter()
        .map(|rect| rect.expand(tokens::SP_8))
        .filter(|rect| rect.x_range().intersects(span))
        .map(|rect| rect.y_range())
        .collect();
    walls.sort_by(|a, b| a.min.total_cmp(&b.min));
    // 上から壁を除いた空きを並べ、下の空きから入るものを選ぶ。
    let mut gaps = Vec::new();
    let mut cursor = top;
    for wall in walls {
        if wall.min > cursor {
            gaps.push(egui::Rangef::new(cursor, wall.min.min(bottom)));
        }
        cursor = cursor.max(wall.max);
    }
    if cursor < bottom {
        gaps.push(egui::Rangef::new(cursor, bottom));
    }
    gaps.iter()
        .rev()
        .find(|gap| gap.max - gap.min >= height)
        .map(|gap| gap.max)
}

/// トーストを置く所。並びの下端 `floor` から上へ、先頭（新しいもの）から `count` 個を積みます。横の真ん中は `x`。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Plan {
    count: usize,
    floor: f32,
    x: f32,
}

/// トーストの置き場所を決めます。どの場合も、トーストは前の層（ダイアログより上）に出し、押せるようにします。
///
/// 1. `top`〜`bottom` で、浮いている面・入力欄と重ならない、いちばん下の空きに全部を積む。
/// 2. 入らなければ（窓が低く、ダイアログが上下いっぱいのとき）、真ん中の面（ダイアログ）の上の空き
///    （タイトルバーの下からダイアログまで）に、入るだけ新しいものから積む。
/// 3. それも 1 つも入らなければ、新しいもの 1 つだけを、ダイアログの下の端に重ねて出す。ダイアログの中の
///    押せる所（`blocked` のうちダイアログの中にあるもの: 下の帯のボタン・× ）に重ならない横の位置を、
///    真ん中から左へ、だめなら右へ探す。
/// 4. 下の端のどこにも入らなければ、ダイアログの上の端（見出しの帯）に重ね、× を避けた位置に出す。
fn plan_toasts(
    content: Rect,
    top: f32,
    bottom: f32,
    sizes: &[egui::Vec2],
    blocked: &[Rect],
) -> Plan {
    let center_x = content.center().x;
    let width = sizes.iter().map(|size| size.x).fold(MIN_WIDTH, f32::max);
    let span = egui::Rangef::new(center_x - width / 2.0, center_x + width / 2.0);
    let height = sizes.iter().map(|size| size.y + tokens::SP_8).sum::<f32>();
    if let Some(floor) = place_stack(top, bottom, span, height, blocked) {
        return Plan {
            count: sizes.len(),
            floor,
            x: center_x,
        };
    }
    // 真ん中の面: 横が重なるうち、いちばん大きいもの。
    let Some(dialog) = blocked
        .iter()
        .filter(|rect| rect.x_range().intersects(span))
        .max_by(|a, b| a.area().total_cmp(&b.area()))
        .copied()
    else {
        return Plan {
            count: sizes.len(),
            floor: bottom,
            x: center_x,
        };
    };
    let floor = dialog.top() - tokens::SP_8;
    let room = floor - top;
    let mut used = 0.0;
    let count = sizes
        .iter()
        .take_while(|size| {
            used += size.y + tokens::SP_8;
            used - tokens::SP_8 <= room
        })
        .count();
    if count > 0 {
        return Plan {
            count,
            floor,
            x: center_x,
        };
    }
    let Some(first) = sizes.first().copied() else {
        return Plan {
            count: 0,
            floor: bottom,
            x: center_x,
        };
    };
    let inside: Vec<Rect> = blocked
        .iter()
        .filter(|rect| **rect != dialog && dialog.contains_rect(**rect))
        .copied()
        .collect();
    let lowest = content.bottom() - tokens::SP_8;
    let highest = content.top() + tokens::SP_8 + first.y;
    // 下の端を真ん中にして重ねる（窓の外には出さない）。
    let edges = [
        (dialog.bottom() + first.y / 2.0).clamp(highest, lowest),
        (dialog.top() + first.y / 2.0).clamp(highest, lowest),
    ];
    for floor in edges {
        if let Some(x) = clear_x(content, center_x, floor, first, &inside) {
            return Plan { count: 1, floor, x };
        }
    }
    // どこにも入らない（ボタンだらけの狭い窓）: 上の端の真ん中に出す。
    Plan {
        count: 1,
        floor: edges[1],
        x: center_x,
    }
}

/// 下端 `floor`・大きさ `size` のトーストを、`buttons` のどれにも重ならない横の位置に置きます。
/// 真ん中から始め、重なるボタンの左へ寄せ直すのを、重ならなくなるまで繰り返します。左の端まで行ったら、
/// 真ん中から右へ同じように探します。どちらも窓の外に出るなら `None`。
fn clear_x(
    content: Rect,
    center_x: f32,
    floor: f32,
    size: egui::Vec2,
    buttons: &[Rect],
) -> Option<f32> {
    let half = size.x / 2.0;
    let (min_x, max_x) = (
        content.left() + tokens::SP_8 + half,
        content.right() - tokens::SP_8 - half,
    );
    let hit = |x: f32| {
        let toast = Rect::from_min_max(
            Pos2::new(x - half, floor - size.y),
            Pos2::new(x + half, floor),
        );
        buttons
            .iter()
            .filter(move |button| button.intersects(toast))
    };
    for left in [true, false] {
        let mut x = center_x.clamp(min_x, max_x);
        // 寄せるたびに 1 つ以上のボタンを越えるので、ボタンの数より多くは回らない。
        for _ in 0..=buttons.len() {
            let next = if left {
                hit(x)
                    .map(|button| button.left() - tokens::SP_8 - half)
                    .reduce(f32::min)
            } else {
                hit(x)
                    .map(|button| button.right() + tokens::SP_8 + half)
                    .reduce(f32::max)
            };
            let Some(next) = next else {
                return Some(x);
            };
            if next < min_x || next > max_x {
                break;
            }
            x = next;
        }
    }
    None
}

/// トーストの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    /// 成功（CheckCircle `OK`・4 秒）。
    Success,
    /// 知らせ（InfoCircle `TEXT_SECONDARY`・4 秒）。成功でも失敗でもない、操作への答え。
    Info,
    /// 取り消しできる操作（操作のアイコン `TEXT_SECONDARY`・「元に戻す」・6 秒）。
    Undo(Icon),
    /// 注意（Warning `WARN`・閉じるまで）。失敗ではないが、知っておいてほしいこと。
    Warning,
    /// 失敗（ErrorCircle `DANGER`・閉じるまで）。
    Error,
}

impl ToastKind {
    fn icon(self) -> (Icon, egui::Color32) {
        match self {
            Self::Success => (Icon::CheckCircle, theme::OK),
            Self::Info => (Icon::InfoCircle, theme::TEXT_SECONDARY),
            Self::Undo(icon) => (icon, theme::TEXT_SECONDARY),
            Self::Warning => (Icon::Warning, theme::WARN),
            Self::Error => (Icon::ErrorCircle, theme::DANGER),
        }
    }

    /// 出しておく秒数（`None` は閉じるまで）。
    fn life(self) -> Option<f32> {
        match self {
            Self::Success | Self::Info => Some(SUCCESS_SECS),
            Self::Undo(_) => Some(tokens::UNDO_TOAST),
            Self::Warning | Self::Error => None,
        }
    }
}

/// トーストで起きたこと。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ToastEvent<U> {
    /// 「元に戻す」が押された。
    Undo(U),
    /// 取り消しできる操作のトーストが消えた（時間切れ・×・押し出された）。ここで本当に行う。
    Expired(U),
}

struct Toast<U> {
    id: u64,
    kind: ToastKind,
    text: String,
    detail: Option<String>,
    undo: Option<U>,
    /// 消える時刻（画面の時刻）。閉じるまで残すものは `None`。出した最初のフレームで決める。
    deadline: Option<f64>,
    /// 消え始めた時刻。
    leaving: Option<f64>,
}

/// 初めて出るトーストの大きさを、文の大きさから見積もります（描いたあとは、描いた大きさを使う）。
/// 文の左右にある物（内側・アイコン・× ・「元に戻す」）の幅は、描く所と同じ値から測ります。
fn estimate_size<U>(ctx: &egui::Context, toast: &Toast<U>, labels: &ToastLabels) -> egui::Vec2 {
    let mut chrome =
        PAD_LEFT + ICON_SIZE.px() + ICON_GAP + ButtonStyle::Small.side() + BUTTON_GAP + PAD_RIGHT;
    if toast.undo.is_some() {
        chrome += text_button_width(ctx, &labels.undo) + BUTTON_GAP;
    }
    let wrap = MAX_WIDTH - chrome;
    let (text_width, text_height) = ctx.fonts_mut(|fonts| {
        let mut width: f32 = 0.0;
        let mut height = 0.0;
        let mut add = |text: &str, font: egui::FontId| {
            let galley = fonts.layout(text.to_owned(), font, theme::TEXT_PRIMARY, wrap);
            width = width.max(galley.size().x);
            height += galley.size().y;
        };
        add(&toast.text, TextRole::Body.font());
        if let Some(detail) = &toast.detail {
            add(detail, TextRole::Label.font());
        }
        (width, height)
    });
    egui::vec2(
        (text_width + chrome).clamp(MIN_WIDTH, MAX_WIDTH),
        (text_height + PAD_Y * 2.0).max(MIN_HEIGHT),
    )
}

/// トーストの並び（新しいものが先頭）。
pub(crate) struct Toasts<U> {
    items: Vec<Toast<U>>,
    next_id: u64,
}

impl<U> Default for Toasts<U> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next_id: 0,
        }
    }
}

impl<U: Clone> Toasts<U> {
    /// 成功を知らせます。
    pub(crate) fn success(&mut self, text: impl Into<String>) {
        self.push(ToastKind::Success, text.into(), None, None);
    }

    /// 成功でも失敗でもない答えを知らせます（4 秒）。
    pub(crate) fn info(&mut self, text: impl Into<String>) {
        self.push(ToastKind::Info, text.into(), None, None);
    }

    /// 失敗を知らせます（閉じるまで残す）。
    pub(crate) fn error(&mut self, text: impl Into<String>) {
        self.push(ToastKind::Error, text.into(), None, None);
    }

    /// 失敗を、補足（エラーの中身）つきで知らせます（閉じるまで残す）。
    pub(crate) fn error_detail(&mut self, text: impl Into<String>, detail: impl Into<String>) {
        self.push(ToastKind::Error, text.into(), Some(detail.into()), None);
    }

    /// 注意を知らせます（閉じるまで残す）。
    pub(crate) fn warning(&mut self, text: impl Into<String>) {
        self.push(ToastKind::Warning, text.into(), None, None);
    }

    /// 取り消しできる操作を知らせます。消えたら `Expired(undo)`、「元に戻す」で `Undo(undo)` を返します。
    pub(crate) fn undoable(&mut self, icon: Icon, text: impl Into<String>, undo: U) {
        self.push(ToastKind::Undo(icon), text.into(), None, Some(undo));
    }

    fn push(&mut self, kind: ToastKind, text: String, detail: Option<String>, undo: Option<U>) {
        // 種類・文・補足がすべて同じ知らせが続いたら、前のものを消して 1 つにする
        // （補足が違えば別の失敗なので残す。取り消しのトーストはまとめない）。
        if undo.is_none() {
            self.items.retain(|toast| {
                toast.undo.is_some()
                    || toast.kind != kind
                    || toast.text != text
                    || toast.detail != detail
            });
        }
        self.next_id += 1;
        self.items.insert(
            0,
            Toast {
                id: self.next_id,
                kind,
                text,
                detail,
                undo,
                deadline: None,
                leaving: None,
            },
        );
        // 取り消しのほかが多すぎたら、すぐ消える種類（成功・知らせ）の古いものから消す
        // （いま足したものは消さない）。ほかは待たせる。取り消しのトーストは 3 つの枠に数えないので、
        // 足しても枠は埋まらず、待っているものを押し出さない。
        if matches!(kind, ToastKind::Undo(_)) {
            return;
        }
        while self.counted() > MAX_TOASTS {
            let Some(oldest) = self.items[1..]
                .iter()
                .rposition(|toast| matches!(toast.kind, ToastKind::Success | ToastKind::Info))
            else {
                break;
            };
            self.items.remove(oldest + 1);
        }
    }

    /// 3 つの枠に数えるトースト（取り消しのほか）の数。
    fn counted(&self) -> usize {
        self.items
            .iter()
            .filter(|toast| !matches!(toast.kind, ToastKind::Undo(_)))
            .count()
    }

    /// まだ消えていない、取り消しできる操作をすべて取り出します（アプリを閉じるときに本当に行う）。
    pub(crate) fn drain_pending(&mut self) -> Vec<U> {
        self.items
            .drain(..)
            .filter_map(|toast| toast.undo)
            .collect()
    }

    /// 取り消しできる操作のうち `matches` に合うものを、トーストを消して取り出します
    /// （同じものに次の操作が来たので、待たずに本当に行うとき）。
    pub(crate) fn take_pending(&mut self, matches: impl Fn(&U) -> bool) -> Vec<U> {
        let mut taken = Vec::new();
        self.items.retain_mut(|toast| match toast.undo.take() {
            Some(undo) if matches(&undo) => {
                taken.push(undo);
                false
            }
            other => {
                toast.undo = other;
                true
            }
        });
        taken
    }

    /// 取り消しできる操作のうち、まだ消えていないもの（消すまでの間、画面から隠すのに使う）。
    pub(crate) fn pending(&self) -> impl Iterator<Item = &U> {
        self.items.iter().filter_map(|toast| toast.undo.as_ref())
    }

    /// 出ている知らせの文（新しい順）。テストで確かめるのに使います。
    #[cfg(test)]
    pub(crate) fn texts(&self) -> Vec<&str> {
        self.items.iter().map(|toast| toast.text.as_str()).collect()
    }

    /// 出ているトーストの面（前のフレームで描いた所）。テストで重なりを確かめるのに使います。
    #[cfg(test)]
    pub(crate) fn rects(&self, ctx: &egui::Context) -> Vec<Rect> {
        self.items
            .iter()
            .filter_map(|toast| {
                ctx.memory(|memory| memory.area_rect(Id::unique(("toast", toast.id))))
            })
            .collect()
    }

    /// 描いて、起きたことを返します。毎フレーム呼びます。
    pub(crate) fn show(&mut self, ctx: &egui::Context, labels: &ToastLabels) -> Vec<ToastEvent<U>> {
        let mut events: Vec<ToastEvent<U>> = Vec::new();
        let now = ctx.input(|input| input.time);
        let content = ctx.content_rect();
        let mut remove = Vec::new();
        let mut wake: Option<f64> = None;
        // 取り消しのトーストはいつでも出す。ほかは古いものから MAX_TOASTS まで出し、
        // それより新しいもの（並びは新しい順なので前のほう）は、前のものが消えるまで待たせる（時間を数えない）。
        let mut waiting = self.counted().saturating_sub(MAX_TOASTS);
        let shown_ids: Vec<u64> = self
            .items
            .iter()
            .filter(|toast| {
                if waiting > 0 && !matches!(toast.kind, ToastKind::Undo(_)) {
                    waiting -= 1;
                    return false;
                }
                true
            })
            .map(|toast| toast.id)
            .collect();
        // 並びの大きさは、前のフレームで描いた大きさを使う（初めてなら文の大きさから見積もる）。
        let sizes: Vec<egui::Vec2> = shown_ids
            .iter()
            .filter_map(|id| self.items.iter().find(|toast| toast.id == *id))
            .map(|toast| {
                ctx.memory(|memory| memory.area_rect(Id::unique(("toast", toast.id))))
                    .map_or_else(|| estimate_size(ctx, toast, labels), |rect| rect.size())
            })
            .collect();
        let top = content.top() + tokens::BAR_TITLE + tokens::SP_8;
        let bottom = content.bottom() - tokens::BAR_STATUS - BOTTOM_GAP;
        // ダイアログを出している間はビューが隠れるので、いつもの真ん中に出す。
        let area = if ctx.memory(|memory| memory.top_modal_layer().is_some()) {
            content
        } else {
            let width = sizes.iter().map(|size| size.x).fold(MIN_WIDTH, f32::max);
            crate::overlay::beside_views(ctx, content, width + tokens::SP_8 * 2.0)
        };
        let plan = plan_toasts(area, top, bottom, &sizes, &kept_out(ctx));
        // 入らないものは、このフレームは出さない（入る所ができたら出す）。
        let shown_ids = &shown_ids[..plan.count.min(shown_ids.len())];
        let center_x = plan.x;
        let mut y = plan.floor;
        for toast in &mut self.items {
            if !shown_ids.contains(&toast.id) {
                continue;
            }
            if toast.deadline.is_none()
                && let Some(life) = toast.kind.life()
            {
                toast.deadline = Some(now + f64::from(life));
            }
            let id = Id::unique(("toast", toast.id));
            let shown = fx::ease_out(appear(ctx, id, tokens::DUR_SLOW));
            let gone = toast.leaving.map_or(0.0, |start| {
                ((now - start) as f32 / tokens::leaving(tokens::DUR_SLOW)).clamp(0.0, 1.0)
            });
            if gone >= 1.0 {
                remove.push(toast.id);
                continue;
            }
            let opacity = shown * (1.0 - fx::ease_in(gone));
            let mut undo_clicked = false;
            let mut close_clicked = false;
            // いつも前の層に出す（ダイアログを開いていても押せる）。面の全体で押されたことを受け、
            // 後ろの暗幕を押した扱い（ダイアログが閉じる）にしない。
            let area = egui::Area::new(id)
                .order(egui::Order::Tooltip)
                .sense(egui::Sense::click())
                .pivot(egui::Align2::CENTER_BOTTOM)
                .fixed_pos(Pos2::new(center_x, y + DROP * (1.0 - shown)))
                .show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    Frame::new()
                        .fill(theme::BG_SURFACE)
                        .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                        .corner_radius(tokens::radius(tokens::R_MD))
                        .shadow(tokens::SHADOW_FLOAT)
                        .inner_margin(Margin {
                            left: PAD_LEFT as i8,
                            right: PAD_RIGHT as i8,
                            top: PAD_Y as i8,
                            bottom: PAD_Y as i8,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(MIN_WIDTH);
                            ui.set_max_width(MAX_WIDTH);
                            ui.set_min_height(MIN_HEIGHT - PAD_Y * 2.0);
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = ICON_GAP;
                                let (icon, color) = toast.kind.icon();
                                icon.show(ui, ICON_SIZE, color);
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = BUTTON_GAP;
                                    close_clicked = icon_button(
                                        ui,
                                        Icon::Close,
                                        ButtonStyle::Small,
                                        &labels.close,
                                        true,
                                    )
                                    .clicked();
                                    if toast.undo.is_some() {
                                        undo_clicked = text_button(
                                            ui,
                                            Icon::Undo,
                                            &labels.undo,
                                            ButtonTone::Quiet,
                                        )
                                        .clicked();
                                    }
                                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&toast.text)
                                                    .font(TextRole::Body.font())
                                                    .color(theme::TEXT_PRIMARY),
                                            )
                                            .wrap(),
                                        );
                                        if let Some(detail) = &toast.detail {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(detail)
                                                        .font(TextRole::Label.font())
                                                        .color(theme::TEXT_SECONDARY),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    });
                                });
                            });
                        });
                });
            y -= area.response.rect.height() + tokens::SP_8;
            if toast.leaving.is_some() {
                ctx.request_repaint();
                continue;
            }
            if undo_clicked {
                if let Some(undo) = toast.undo.take() {
                    events.push(ToastEvent::Undo(undo));
                }
                toast.leaving = Some(now);
                continue;
            }
            if close_clicked {
                if let Some(undo) = toast.undo.take() {
                    events.push(ToastEvent::Expired(undo));
                }
                toast.leaving = Some(now);
                continue;
            }
            // 乗せている間は消さない。
            let hovered = area.response.contains_pointer();
            if let Some(deadline) = toast.deadline.as_mut() {
                if hovered {
                    *deadline = deadline.max(now + HOVER_HOLD);
                }
                if now >= *deadline {
                    if let Some(undo) = toast.undo.take() {
                        events.push(ToastEvent::Expired(undo));
                    }
                    toast.leaving = Some(now);
                    ctx.request_repaint();
                } else {
                    let left = *deadline - now;
                    wake = Some(wake.map_or(left, |wake| wake.min(left)));
                }
            }
        }
        self.items.retain(|toast| !remove.contains(&toast.id));
        if let Some(left) = wake {
            ctx.request_repaint_after_secs(left as f32);
        }
        events
    }
}

/// トーストの文言（言葉の切り替えに合わせて渡す）。
pub(crate) struct ToastLabels {
    pub(crate) undo: String,
    pub(crate) close: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 並びは下の空いた所に置き_面と重ねず_入らなければ置かない() {
        let span = egui::Rangef::new(400.0, 800.0);
        let rect = |x: [f32; 2], y: [f32; 2]| Rect::from_x_y_ranges(x[0]..=x[1], y[0]..=y[1]);
        // 何も無ければ、いちばん下。
        assert_eq!(place_stack(50.0, 850.0, span, 150.0, &[]), Some(850.0));
        // 下の入力欄（横が重なる）の 8 上に置く。横が重ならない右下の知らせは気にしない。
        let composer = rect([300.0, 900.0], [740.0, 840.0]);
        let notices = rect([1000.0, 1300.0], [600.0, 840.0]);
        assert_eq!(
            place_stack(50.0, 850.0, span, 150.0, &[composer, notices]),
            Some(732.0)
        );
        // 真ん中のダイアログの下に入らなければ、その上の空きに置く。
        let dialog = rect([380.0, 940.0], [300.0, 760.0]);
        assert_eq!(
            place_stack(50.0, 850.0, span, 150.0, &[dialog]),
            Some(292.0)
        );
        // どこにも入らなければ置かない（後ろの層に回す）。
        let tall = rect([380.0, 940.0], [100.0, 800.0]);
        assert_eq!(place_stack(50.0, 850.0, span, 150.0, &[tall]), None);
    }

    #[test]
    fn 入らないときは_ダイアログの上の空き_それも無ければ端に1つだけ_ボタンを避けて出す() {
        let content = Rect::from_min_max(Pos2::ZERO, Pos2::new(1200.0, 700.0));
        let size = egui::vec2(400.0, 44.0);
        let sizes = [size; 3];
        let (top, bottom) = (52.0, 660.0);
        let rect = |x: [f32; 2], y: [f32; 2]| Rect::from_x_y_ranges(x[0]..=x[1], y[0]..=y[1]);
        let plan = |blocked: &[Rect]| plan_toasts(content, top, bottom, &sizes, blocked);
        // 上に 2 つ分だけ空いたダイアログ: タイトルバーの下からダイアログまでに、新しいものから 2 つ。
        let dialog = rect([220.0, 980.0], [170.0, 680.0]);
        assert_eq!(
            plan(&[dialog]),
            Plan {
                count: 2,
                floor: 162.0,
                x: 600.0
            }
        );
        // タイトルバーに入り込む分は数えない（1 つ分しか空いていなければ 1 つ）。
        let lower = rect([220.0, 980.0], [120.0, 680.0]);
        assert_eq!(plan(&[lower]).count, 1);
        // 上にも入らない: ダイアログの下の端に重ねて 1 つ（窓の外には出さない）。
        let tall = rect([220.0, 980.0], [30.0, 680.0]);
        assert_eq!(
            plan(&[tall]),
            Plan {
                count: 1,
                floor: 692.0,
                x: 600.0
            }
        );
        // 右下の決定のボタンに重なるなら、その左に寄せる。
        let confirm = rect([700.0, 968.0], [640.0, 668.0]);
        assert_eq!(plan(&[tall, confirm]).x, 492.0);
        // 寄せた先の左下のボタン（「戻る」）にも重なるなら、もう一度その左へ寄せる。
        let back = rect([420.0, 470.0], [640.0, 668.0]);
        assert_eq!(plan(&[tall, confirm, back]).x, 212.0);
        // 左にも右にも入らなければ、ダイアログの上の端（見出しの帯）に、× を避けて出す。
        let wide_back = rect([230.0, 330.0], [640.0, 668.0]);
        let close = rect([940.0, 968.0], [38.0, 66.0]);
        assert_eq!(
            plan(&[tall, confirm, wide_back, close]),
            Plan {
                count: 1,
                floor: 52.0,
                x: 600.0
            }
        );
    }

    #[test]
    fn 取り消しと失敗は押し出さず_成功の古いものから消す() {
        let mut toasts: Toasts<u32> = Toasts::default();
        toasts.success("保存しました");
        toasts.error("失敗");
        for n in 0..3 {
            toasts.undoable(Icon::Archive, format!("{n}"), n);
        }
        // 取り消しは枠に数えないので、成功も失敗も残る。
        assert_eq!(toasts.texts(), ["2", "1", "0", "失敗", "保存しました"]);
        // 取り消しのほかが 3 つを超えたら、成功の古いものだけを消す。失敗は消さない。
        toasts.error("失敗 2");
        toasts.error("失敗 3");
        assert_eq!(toasts.texts(), ["失敗 3", "失敗 2", "2", "1", "0", "失敗"]);
        toasts.error("失敗 4");
        assert_eq!(toasts.counted(), 4);
        let pending: Vec<u32> = toasts.pending().copied().collect();
        assert_eq!(pending, [2, 1, 0]);
        assert_eq!(toasts.take_pending(|&n| n == 1), [1]);
        assert_eq!(toasts.drain_pending(), [2, 0]);
    }

    #[test]
    fn 補足の違う失敗はまとめない() {
        let mut toasts: Toasts<u32> = Toasts::default();
        toasts.error_detail("保存できませんでした", "a");
        toasts.error_detail("保存できませんでした", "b");
        assert_eq!(toasts.texts().len(), 2);
        toasts.error_detail("保存できませんでした", "b");
        assert_eq!(toasts.texts().len(), 2);
    }

    /// 画面の時刻 `time` で 1 フレーム描き、起きたことを返す。
    fn frame(ctx: &egui::Context, toasts: &mut Toasts<u32>, time: f64) -> Vec<ToastEvent<u32>> {
        let labels = ToastLabels {
            undo: "元に戻す".to_owned(),
            close: "知らせを閉じる".to_owned(),
        };
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        let mut events = Vec::new();
        let mut output = ctx.run_ui(input, |ui| events = toasts.show(ui.ctx(), &labels));
        // 描く先が無いので、文字の絵の更新は使わずに捨てる（そのまま捨てると epaint が止める）。
        output.textures_delta.clear();
        events
    }

    #[test]
    fn 失敗が3つ出ていても取り消しはすぐ出し_新しい失敗は待たせて時間を数えない() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut toasts: Toasts<u32> = Toasts::default();
        for n in 1..=3 {
            toasts.error(format!("失敗 {n}"));
        }
        toasts.success("保存しました");
        assert!(frame(&ctx, &mut toasts, 0.0).is_empty());
        // 失敗が 3 つ出ていても、取り消しのトーストは待たずに出て、出たときから時間を数える。
        toasts.undoable(Icon::Archive, "アーカイブしました", 7);
        let life = f64::from(tokens::UNDO_TOAST);
        assert!(frame(&ctx, &mut toasts, 1.0).is_empty());
        assert!(frame(&ctx, &mut toasts, 1.0 + life - 0.5).is_empty());
        assert_eq!(
            frame(&ctx, &mut toasts, 1.0 + life + 0.5),
            [ToastEvent::Expired(7)]
        );
        // 待っていた成功は、失敗が出ている間は出ず、消えもしない。
        assert!(toasts.texts().contains(&"保存しました"));
    }
}
