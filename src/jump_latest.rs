//! 一覧の「最新へ戻る ↓」。
//!
//! 下に付く一覧（会話・チャンネル・スレッド）を上へ戻して読んでいる間だけ、一覧の右下に浮かぶ
//! IconButton（`ButtonStyle::Floating`・`Icon::ArrowDown`）を出し、押すと一番下へスクロールします。
//! 下にいない間に増えた件数は、ボタンの右上に数の印（`CountTone::Blue`）で出します。
//! 正本は `docs/design/system/components/IconButton/README.md` の「浮かぶボタン」です。
//!
//! 「下に付いているか」は egui の `stick_to_bottom` だけに任せず、ここで覚えます（`Follow`）。
//! egui は一番下に完全に一致したときしか下に付き直さず、`scroll_to_cursor` で動いている間も下に付きません。
//! そのため、一番下から `SCROLL_END_SLACK` の内側に入ったら下に付いた扱いにし、利用者が上へ戻すまでは
//! 下に付いたままと見なします。下に付いているのに一番下から離れたら（動いている途中に中身が伸びた・
//! 許しの内側で止まった）、次の描画で一番下まで追いかけます。
//!
//! 一覧の中の物を人が開いた・閉じたとき（`toggled`）は、次の 1 回だけ下に付けずに描きます。一番下まで動かすと
//! 押した見出しが上へ消えるなら、そのまま下に付くのをやめ（見出しは押した場所に残る）、消えないなら一番下まで
//! 追いかけます。
//!
//! 引用の箱や受信箱から一覧の中の物へ飛んだとき（`park`）は、飛んだ先が一番下の近くでも、下に付き直しません。人が自分で
//! 下まで動かす・「最新へ戻る」を押す・頼みや投稿を送るまで、飛んだ先に留まります。
//!
//! 使い方: 一覧を描く前に `JumpToLatest::new`、`ScrollArea` は `stick_to_bottom` に `sticks` を渡し、
//! 中身の最後で `scroll_if_asked`、`ScrollArea` を描いたあとで `show` を呼びます。

use crate::icons::{ButtonStyle, Icon, icon_button};
use crate::status_ui::{COUNT_HEIGHT, CountTone, count_width, paint_count};
use crate::tokens;
use eframe::egui::{self, Align, Id, Rect, Ui, UiBuilder, Vec2, scroll_area::ScrollAreaOutput};
use std::hash::Hash;

/// 下に付いているかの覚え（一覧ごと）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Follow {
    /// 下に付いている（ボタンを出さず、増えた分を見たことにする）。
    following: bool,
    /// 前の描画のスクロールの位置（利用者が上へ戻したかを見る）。
    last_offset: Option<f32>,
    /// 一覧の中の物へ飛んで、そこに留まっている（`JumpToLatest::park`）。
    parked: bool,
}

impl Default for Follow {
    /// 開いたばかりの一覧は下に付いている（`stick_to_bottom` と同じ）。
    fn default() -> Self {
        Self {
            following: true,
            last_offset: None,
            parked: false,
        }
    }
}

/// このフレームに、人が一覧を下へ動かそうとしたか。飛ぶ動きも下へ動くことがあるので、位置だけでは決めない。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Hand {
    /// ホイールを下へ回した・下へ送るキーを押した。
    down: bool,
    /// 押している（つまみを引いていれば、位置が下がる）。
    pressed: bool,
    /// 一覧の上でホイールを回した。
    wheel: bool,
}

impl Hand {
    /// `ScrollArea` がホイールを受け取る前に見ます。
    fn of(ui: &Ui) -> Self {
        let over = ui.rect_contains_pointer(ui.max_rect());
        ui.input(|input| Self {
            down: over
                && (input.smooth_scroll_delta.y < 0.0
                    || input.key_pressed(egui::Key::PageDown)
                    || input.key_pressed(egui::Key::End)),
            pressed: input.pointer.primary_down(),
            wheel: over && input.smooth_scroll_delta.y != 0.0,
        })
    }
}

impl Follow {
    /// 今の位置 `offset` と一番下の位置 `max` から、下に付いているかを決め直します。
    /// 返り値は「一番下まで追いかける」か。
    fn update(&mut self, offset: f32, max: f32) -> bool {
        let at_end = max <= 0.0 || offset >= max;
        let near_end = near_end(offset, max);
        // 許しは「一番下とみなす」ことだけに使い、上へ戻したかは少しでも上がったかで見る
        // （トラックパッドのゆっくりのスクロールは 1 回に数 px も動かない）。
        let moved_up = self.last_offset.is_some_and(|last| offset < last);
        self.last_offset = Some(offset);
        if moved_up && !at_end {
            // 一番下でない所で上へ動いたのは、利用者が戻したとき（下へ付く動きは下へしか動かない）。
            // 一番下ちょうどで下がったのは、中身が縮んで位置が詰まっただけなので外さない。
            self.following = false;
        } else if near_end {
            self.following = true;
        }
        self.following && !near_end
    }

    /// `update` と同じ。飛んだ先に留まっている間は、人が自分で一番下まで動かしたときだけ、下に付き直します。
    fn settle(&mut self, offset: f32, max: f32, hand: Hand) -> bool {
        if self.parked {
            let dragged = hand.pressed && self.last_offset.is_some_and(|last| offset > last);
            if !(near_end(offset, max) && (hand.down || dragged)) {
                self.last_offset = Some(offset);
                return false;
            }
            self.parked = false;
        }
        self.update(offset, max)
    }
}

/// 一番下から `SCROLL_END_SLACK` の内側にいるか（中身が窓に収まるときも含む）。
/// この内側にいる間は、下に付いていなくてもボタンを出さない（少しだけ上へ動いたフレームで出たり消えたりさせない）。
fn near_end(offset: f32, max: f32) -> bool {
    max <= 0.0 || offset >= max - tokens::SCROLL_END_SLACK
}

/// 一覧ごとに覚えておくこと（egui の一時データに置く）。
#[derive(Clone, Copy, Default)]
struct Memo {
    follow: Follow,
    /// 最後に下に付いていたときの件数。これより増えた分が「下にいない間に届いた件数」。
    seen: Option<usize>,
    /// 次の描画で一番下へスクロールする（押された・追いかける）。
    jump: bool,
    /// 前の描画で人が開け閉めした物の、見出しの上の端（一覧の中身の頭からの位置）。
    toggled: Option<f32>,
    /// 前の描画で、一番下から許しの内側にいたか。
    near: bool,
    /// 最後に描いたフレーム（`cumulative_pass_nr`）。
    drawn: u64,
    /// 一覧の中の物へ動かしている間の、始めた時刻と、最後に狙ったフレーム（`JumpToLatest::aim`）。
    aim: Option<(f64, u64)>,
    /// 次に描く位置（見えている所より上が伸びた分を足した物）。
    place: Option<f32>,
}

/// いま描いている一覧で、見えている所より上の物が伸びた高さの合計を置く所。
fn grown_id() -> Id {
    Id::unique("jump_to_latest_grown")
}

/// 一覧の中の、見えている所より上の物が `height` だけ伸びた（負なら縮んだ）とき、一覧の中身を描く間に呼びます。描き終えたときに
/// 同じ分だけスクロールするので、読んでいる所は動きません。
pub(crate) fn grew_above(ui: &Ui, height: f32) {
    ui.data_mut(|data| *data.get_temp_mut_or_default::<f32>(grown_id()) += height);
}

/// いま描いている一覧の中で開け閉めされた物の、見出しの上の端（画面の位置）を置く所。
fn toggled_id() -> Id {
    Id::unique("jump_to_latest_toggled")
}

/// 会話や投稿の並びの中の物を、人が押して開いた・閉じたときに呼びます（`header` は押した見出し）。
/// 並びが下に付いていても、開いた物の見出しが上へ消えないようにします。並びの外で呼んでも何も起きません。
pub(crate) fn toggled(ui: &Ui, header: Rect) {
    ui.data_mut(|data| data.insert_temp(toggled_id(), header.top()));
}

/// 「最新へ戻る」のボタンを重ねない場所（確認のカードの下の操作）と、置いた描画の番号。
type KeptOut = (u64, Vec<Rect>);

fn kept_out_id() -> Id {
    Id::unique("jump_latest_keep_out")
}

/// カードの下の操作の場所を伝えます。どちらも列の右下に置く決まりなので、重なるときはボタンのほうを上へずらします。
pub(crate) fn keep_out(ui: &Ui, rect: Rect) {
    let rect = rect.intersect(ui.clip_rect());
    if !rect.is_positive() {
        return;
    }
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data_mut(|data| {
        let kept: &mut KeptOut = data.get_temp_mut_or_default(kept_out_id());
        if kept.0 != pass {
            *kept = (pass, Vec::new());
        }
        kept.1.push(rect);
    });
}

/// この描画で伝えられた場所。
fn kept_out(ui: &Ui) -> Vec<Rect> {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data(|data| data.get_temp::<KeptOut>(kept_out_id()))
        .filter(|kept| kept.0 == pass)
        .map(|kept| kept.1)
        .unwrap_or_default()
}

/// 一覧の縦のスクロールバーを、いま押しているか（押した最初のフレームから真）。
fn bar_grabbed<R>(ui: &Ui, output: &ScrollAreaOutput<R>) -> bool {
    ui.ctx()
        .read_response(output.id.with(1_usize))
        .is_some_and(|bar| bar.is_pointer_button_down_on())
}

/// `kept` のどれとも重ならない所まで、`button` を上へずらします。上端（`top`）を越えるなら元の場所のままにします。
fn clear_of(button: Rect, top: f32, kept: &[Rect]) -> Rect {
    let mut rect = button;
    // ずらした先で別のカードに当たることがあるので、当たらなくなるまで上のカードへ順にずらす。
    while let Some(hit) = kept
        .iter()
        .filter(|kept| kept.intersects(rect))
        .min_by(|a, b| a.top().total_cmp(&b.top()))
    {
        let moved = hit.top() - tokens::SP_8 - rect.height();
        if moved < top {
            return button;
        }
        rect = Rect::from_min_size(egui::pos2(rect.left(), moved), rect.size());
    }
    rect
}

/// 1 つの一覧の「最新へ戻る」。描くたびに作り直します。
pub(crate) struct JumpToLatest {
    key: Id,
    jump: bool,
    /// 直前に開け閉めした見出し（`Memo::toggled`）。あれば、この描画では下に付けない。
    toggled: Option<f32>,
    /// 飛んだ先に留まっている（`Follow::parked`）。下に付けない。
    parked: bool,
    /// この描画の位置（`Memo::place`）。
    place: Option<f32>,
    hand: Hand,
}

/// `show` の結果（テストと呼び出し元が状態を見るため）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    /// 下に付いているか、一番下から許しの内側にいるか（ボタンを出していないか）。
    pub(crate) at_bottom: bool,
    /// 下にいない間に増えた件数。
    pub(crate) unseen: usize,
    /// ボタンが押されたか。
    pub(crate) clicked: bool,
}

impl JumpToLatest {
    /// `salt` は一覧を見分ける値（`ScrollArea` の `id_salt` と同じものでよい）。
    pub(crate) fn new(ui: &Ui, salt: impl Hash + std::fmt::Debug) -> Self {
        let key = ui.make_persistent_id(("jump_to_latest", salt));
        let pass = ui.ctx().cumulative_pass_nr();
        let (jump, toggled, parked, place) = ui.data_mut(|data| {
            // この一覧の外（入力欄の上のカードなど）で開け閉めした物は、この一覧では見ない。
            data.remove_temp::<f32>(toggled_id());
            data.remove_temp::<f32>(grown_id());
            let memo = data.get_temp_mut_or_default::<Memo>(key);
            // ほかの一覧を見て戻って来たら、前に飛んだことは忘れる。
            if pass.saturating_sub(memo.drawn) > 1 {
                memo.follow.parked = false;
                memo.place = None;
            }
            memo.drawn = pass;
            let jump = std::mem::take(&mut memo.jump);
            let place = memo.place.take();
            (jump, memo.toggled.take(), memo.follow.parked, place)
        });
        Self {
            key,
            jump: jump && toggled.is_none(),
            toggled,
            parked,
            place,
            hand: Hand::of(ui),
        }
    }

    /// 上を見ていても下に付き直し、この描画から一番下へ動かします（会話を開いた・人が頼みを送ったとき。
    /// `ScrollArea` を描く前に呼ぶ）。
    pub(crate) fn follow(&mut self, ui: &Ui) {
        self.jump = true;
        self.toggled = None;
        self.parked = false;
        ui.data_mut(|data| {
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            memo.follow.following = true;
            memo.follow.parked = false;
        });
    }

    /// 一覧の中の物へ飛んだので、そこに留まります。`release` に加えて、飛んだ先が一番下の近くでも、人が自分で下まで
    /// 動かすまでは付き直しません。
    pub(crate) fn park(&mut self, ui: &Ui) {
        self.release(ui);
        self.parked = true;
        ui.data_mut(|data| {
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            memo.follow.parked = true;
        });
    }

    /// 人がこの一覧に投稿したので、飛んだ先に留まるのをやめます。一番下の近くにいれば、また下に付きます（離れていれば
    /// 動かさない。`ScrollArea` を描く前に呼ぶ）。
    pub(crate) fn unpark(&mut self, ui: &Ui) {
        if !std::mem::take(&mut self.parked) {
            return;
        }
        ui.data_mut(|data| {
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            memo.follow.parked = false;
            memo.follow.following = memo.near;
        });
    }

    /// 一覧の `ScrollArea` の `stick_to_bottom` に渡す値。人が中の物を開け閉めした直後の 1 回と、飛んだ先に留まっている
    /// 間は、偽になります。
    pub(crate) fn sticks(&self) -> bool {
        self.toggled.is_none() && !self.parked
    }

    /// 下に付いているか（利用者が上を見ている・開いた物の見出しを残している間は偽）。
    pub(crate) fn following(&self, ui: &Ui) -> bool {
        self.sticks()
            && ui
                .data(|data| data.get_temp::<Memo>(self.key))
                .unwrap_or_default()
                .follow
                .following
    }

    /// 下に付いて追いかけるのをやめます（開いたときに「ここから未読」の線まで動かすとき。`ScrollArea` を描く前に
    /// 呼ぶ）。この描画で一番下へ動かす頼みも取り下げます。利用者が一番下まで戻せば、また下に付きます。
    pub(crate) fn release(&mut self, ui: &Ui) {
        self.jump = false;
        ui.data_mut(|data| {
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            memo.follow.following = false;
            memo.jump = false;
        });
    }

    /// 見えている所より上が伸びた分だけ動かした位置から、一覧を描き始めます。
    pub(crate) fn placed(&self, area: egui::ScrollArea) -> egui::ScrollArea {
        match self.place {
            Some(offset) => area.vertical_scroll_offset(offset),
            None => area,
        }
    }

    /// 一覧の中の `rect` へ、動きを付けて移ります。着くまで（`arrived`）、描くたびに呼び直します。途中で画像の縦横が分かるなどして
    /// 目的の物の場所が変わっても、新しい場所へ着きます。
    pub(crate) fn aim(&self, ui: &Ui, rect: Rect, align: Align) {
        ui.scroll_to_rect(rect, Some(align));
        let pass = ui.ctx().cumulative_pass_nr();
        let now = ui.input(|input| input.time);
        ui.data_mut(|data| {
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            let since = memo
                .aim
                .filter(|(_, last)| pass.saturating_sub(*last) <= 1)
                .map_or(now, |(since, _)| since);
            memo.aim = Some((since, pass));
        });
        ui.ctx().request_repaint();
    }

    /// `aim` で動かし終えたか（`ScrollArea` を描いたあとで呼ぶ）。途中で人がホイールを回すか、スクロールバーをつかんだら、そこで
    /// やめるので真です。
    pub(crate) fn arrived<R>(&self, ui: &Ui, output: &ScrollAreaOutput<R>) -> bool {
        let grabbed = bar_grabbed(ui, output);
        let longest = f64::from(ui.style().scroll_animation.duration.max);
        let now = ui.input(|input| input.time);
        ui.data(|data| data.get_temp::<Memo>(self.key))
            .and_then(|memo| memo.aim)
            .is_none_or(|(since, _)| {
                now - since >= longest || ((self.hand.wheel || grabbed) && now > since)
            })
    }

    /// この描画で一番下へ動かすか（押された直後・追いかける間）。動かすフレームの見えている所は、まだ動かす前の
    /// 位置なので、見えている物で決める事（窓より前を読み足すなど）はしない。
    pub(crate) fn jumping(&self) -> bool {
        self.jump
    }

    /// `ScrollArea` の中身の最後（余白の枠の外）で呼びます。押された直後・追いかける間は一番下へスクロールします。
    pub(crate) fn scroll_if_asked(&self, ui: &mut Ui) {
        if self.jump {
            ui.scroll_to_cursor(Some(Align::BOTTOM));
        }
    }

    /// `ScrollArea` を描いたあとで呼びます。`count` は一覧の今の件数（自分の投稿は数えない）、
    /// `label` は新しい件数からツールチップと読み上げの名前を作ります（0 件なら「最新へ」、ほかは件数入り）。
    /// 下に付いていないときだけ、一覧の右下にボタンを浮かせて出します。
    pub(crate) fn show<R>(
        self,
        ui: &mut Ui,
        output: &ScrollAreaOutput<R>,
        count: usize,
        label: impl FnOnce(usize) -> String,
    ) -> Shown {
        let max = output.content_size.y - output.inner_rect.height();
        let offset = output.state.clamped_offset().y;
        let dragging = bar_grabbed(ui, output);
        let (at_bottom, unseen, chase, grown) = ui.data_mut(|data| {
            let pressed = data.remove_temp::<f32>(toggled_id());
            let grown = data.remove_temp::<f32>(grown_id()).unwrap_or_default();
            let memo = data.get_temp_mut_or_default::<Memo>(self.key);
            // 押したフレームの中身はまだ開く前の形なので、伸び縮みは次の描画で見る。
            memo.toggled = pressed.map(|top| top - output.inner_rect.top() + offset);
            if self.toggled.is_some_and(|header| header < max) {
                // 一番下まで動かすと、押した見出しが上へ消える。
                memo.follow.following = false;
            }
            let chase = memo.follow.settle(offset, max, self.hand);
            memo.jump |= chase;
            memo.near = near_end(offset, max);
            let at_bottom = memo.follow.following || memo.near;
            // 下に付いている間と、件数が減ったとき（消した）は、今の件数を見た所にする。
            let seen = memo.seen.get_or_insert(count);
            if at_bottom || count < *seen {
                *seen = count;
            }
            // 一番下を追いかけている間は、そのまま追いかける。つまみを引いている間は、つまみの場所で決まる。
            let grown = if memo.follow.following || dragging {
                0.0
            } else {
                grown
            };
            if let Some(last) = &mut memo.follow.last_offset {
                *last += grown;
            }
            (at_bottom, count - *seen, chase, grown)
        });
        if grown != 0.0 {
            // 描いている間に頼むと、同じフレームのホイールで取り消される。描き終えた位置に足して、次に描く位置として渡す。
            let to = output.state.unclamped_offset().y + grown;
            ui.data_mut(|data| data.get_temp_mut_or_default::<Memo>(self.key).place = Some(to));
            ui.ctx().request_repaint();
        }
        if chase {
            ui.ctx().request_repaint();
        }
        let mut shown = Shown {
            at_bottom,
            unseen,
            clicked: false,
        };
        if at_bottom {
            return shown;
        }
        let side = ButtonStyle::Floating.side();
        let inner = output.inner_rect;
        // 右はスクロールバー（一覧の上に重なって出る）の分をよけてから `SP_16`、下は `SP_16` 空ける。
        let scroll = &ui.style().spacing.scroll;
        let bar = scroll.bar_width + scroll.bar_outer_margin;
        let rect = Rect::from_min_size(
            inner.right_bottom() - Vec2::new(bar + tokens::SP_16 + side, tokens::SP_16 + side),
            Vec2::splat(side),
        );
        let rect = clear_of(rect, inner.top(), &kept_out(ui));
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
        let response = icon_button(
            &mut child,
            Icon::ArrowDown,
            ButtonStyle::Floating,
            &label(unseen),
            true,
        );
        if unseen > 0 {
            // 数の印はボタンの右上の角に、右端をそろえて上へ半分だけ出す（Indicator の数の印・`BLUE`）。
            // 右へは食み出さないので、一覧の右端やスクロールバーに掛からない。
            let width = count_width(&child, unseen);
            let badge = Rect::from_min_size(
                egui::pos2(rect.right() - width, rect.top() - COUNT_HEIGHT / 2.0),
                Vec2::new(width, COUNT_HEIGHT),
            );
            paint_count(&child, badge, unseen, CountTone::Blue);
        }
        if response.clicked() {
            shown.clicked = true;
            // 押したら下に付いた扱いにし、一番下に着くまで追いかける（途中で中身が伸びても手前で止まらない）。
            ui.data_mut(|data| {
                let memo = data.get_temp_mut_or_default::<Memo>(self.key);
                memo.follow.following = true;
                memo.follow.parked = false;
                memo.jump = true;
            });
            ui.ctx().request_repaint();
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const LABEL: &str = "latest";

    /// テストの一覧の様子。描くたびに `grow` 行ずつ増やす。
    #[derive(Clone)]
    struct Scene {
        rows: Rc<Cell<usize>>,
        grow: Rc<Cell<usize>>,
        /// 一覧を見分ける値（切り替えを試す）。
        salt: Rc<Cell<&'static str>>,
        /// アプリの `scroll_to_bottom`（返事を書いている間、毎回 `scroll_to_cursor` で下へ動かす）をまねる。
        app_scroll: Rc<Cell<bool>>,
        /// 次の描画で 1 度だけ、この行まで動かす（アプリの「ここから未読」の線をまねる）。
        line: Rc<Cell<Option<usize>>>,
        last: Rc<RefCell<Option<Shown>>>,
    }

    impl Scene {
        fn new(rows: usize) -> Self {
            Self {
                rows: Rc::new(Cell::new(rows)),
                grow: Rc::new(Cell::new(0)),
                salt: Rc::new(Cell::new("a")),
                app_scroll: Rc::new(Cell::new(false)),
                line: Rc::new(Cell::new(None)),
                last: Rc::new(RefCell::new(None)),
            }
        }

        fn shown(&self) -> Shown {
            self.last.borrow().unwrap()
        }

        fn harness(&self) -> egui_kittest::Harness<'static> {
            let scene = self.clone();
            egui_kittest::Harness::builder()
                .with_size(Vec2::new(320.0, 240.0))
                .allow_missing_glyphs()
                .with_accessibility_check(false)
                .with_context_setup(crate::theme::apply)
                .build_ui(move |ui| {
                    scene.rows.set(scene.rows.get() + scene.grow.get());
                    let salt = scene.salt.get();
                    let mut latest = JumpToLatest::new(ui, salt);
                    let line = scene.line.take();
                    if line.is_some() {
                        latest.release(ui);
                    }
                    let count = scene.rows.get();
                    let app_scroll = scene.app_scroll.get();
                    let output = egui::ScrollArea::vertical()
                        .id_salt(salt)
                        .auto_shrink(false)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for index in 0..count {
                                let row = ui.add_sized(
                                    Vec2::new(ui.available_width(), tokens::ROW_SM),
                                    egui::Label::new(format!("row {index}")),
                                );
                                if line == Some(index) {
                                    ui.scroll_to_rect(row.rect, Some(Align::TOP));
                                }
                            }
                            if app_scroll {
                                ui.scroll_to_cursor(Some(Align::BOTTOM));
                            }
                            latest.scroll_if_asked(ui);
                        });
                    *scene.last.borrow_mut() =
                        Some(latest.show(ui, &output, count, |_| LABEL.to_owned()));
                })
        }
    }

    fn scroll_up(harness: &mut egui_kittest::Harness<'static>) {
        harness.hover_at(egui::pos2(100.0, 100.0));
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, 400.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        harness.run_steps(10);
    }

    #[test]
    fn 投稿へ移る途中でスクロールバーをつかんだら_引き戻さない() {
        let target = Rc::new(Cell::new(None::<usize>));
        // 一覧の位置と、見えている所。
        let at = Rc::new(Cell::new((0.0_f32, Rect::ZERO)));
        let (aiming, seen) = (target.clone(), at.clone());
        let mut harness = egui_kittest::Harness::builder()
            .with_size(Vec2::new(320.0, 240.0))
            .with_step_dt(1.0 / 60.0)
            .allow_missing_glyphs()
            .with_accessibility_check(false)
            .with_context_setup(crate::theme::apply)
            .build_ui(move |ui| {
                let mut latest = JumpToLatest::new(ui, "a");
                if aiming.get().is_some() {
                    latest.park(ui);
                }
                let output = egui::ScrollArea::vertical()
                    .id_salt("a")
                    .auto_shrink(false)
                    .stick_to_bottom(latest.sticks())
                    .show(ui, |ui| {
                        for index in 0..200 {
                            let row = ui.add_sized(
                                Vec2::new(ui.available_width(), tokens::ROW_SM),
                                egui::Label::new(format!("row {index}")),
                            );
                            if aiming.get() == Some(index) {
                                latest.aim(ui, row.rect, Align::TOP);
                            }
                        }
                    });
                if latest.arrived(ui, &output) {
                    aiming.set(None);
                }
                seen.set((output.state.clamped_offset().y, output.inner_rect));
                latest.show(ui, &output, 200, |_| LABEL.to_owned());
            });
        // テストの画面では切ってある、移るときの動きを付ける。
        harness.ctx.all_styles_mut(|style| {
            style.scroll_animation = egui::style::ScrollAnimation::default();
        });
        harness.run_steps(3);
        let (_, inner) = at.get();
        let scroll = harness.ctx.global_style().spacing.scroll;
        let bar = inner.right() - scroll.bar_outer_margin - scroll.bar_width / 2.0;
        let bar = egui::pos2(bar, inner.top() + inner.height() * 0.6);
        harness.hover_at(bar);
        harness.run_steps(20);
        target.set(Some(5));
        harness.run_steps(3);
        assert_eq!(
            target.get(),
            Some(5),
            "移り終えるのが早すぎて、途中を試せない"
        );
        let press = |pressed| egui::Event::PointerButton {
            pos: bar,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        harness.event(press(true));
        harness.run_steps(2);
        let (grabbed, _) = at.get();
        // 目的の行（5 行目）ではなく、つかんだ所にいる。
        assert!(grabbed > 20.0 * tokens::ROW_SM, "{grabbed}");
        harness.event(press(false));
        harness.run_steps(40);
        assert!(
            (at.get().0 - grabbed).abs() < 1.0,
            "引き戻された: {}",
            at.get().0
        );
    }

    /// `steps` 回描き、そのたびにボタンを出していない（下に付いている）ことを確かめる。
    fn stays_at_bottom(scene: &Scene, harness: &mut egui_kittest::Harness<'static>, steps: usize) {
        for step in 0..steps {
            harness.step();
            let shown = scene.shown();
            assert!(shown.at_bottom, "{step} 回目でボタンが出た");
            assert_eq!(shown.unseen, 0);
            assert!(harness.query_by_label(LABEL).is_none());
        }
    }

    #[test]
    fn カードの下の操作に重なるときだけ上へずらし_入る所が無ければ元の場所に置く() {
        let at = |top: f32, height: f32| {
            Rect::from_min_size(egui::pos2(0.0, top), Vec2::new(100.0, height))
        };
        let button = Rect::from_min_size(egui::pos2(60.0, 200.0), Vec2::splat(36.0));
        assert_eq!(clear_of(button, 0.0, &[]), button);
        assert_eq!(clear_of(button, 0.0, &[at(20.0, 32.0)]), button);
        let moved = clear_of(button, 0.0, &[at(210.0, 32.0)]);
        assert_eq!(moved.bottom(), 210.0 - tokens::SP_8);
        // ずらした先のカードにも重ねない。
        let kept = [at(150.0, 32.0), at(210.0, 32.0)];
        assert_eq!(clear_of(button, 0.0, &kept).bottom(), 150.0 - tokens::SP_8);
        assert_eq!(clear_of(button, 180.0, &kept), button);
    }

    #[test]
    fn 一番下にいるときは出さず_上へ戻すと出て_押すと一番下へ戻る() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        assert!(scene.shown().at_bottom);
        assert!(harness.query_by_label(LABEL).is_none());

        scroll_up(&mut harness);
        assert!(!scene.shown().at_bottom);
        harness.get_by_label(LABEL).click();
        harness.run();
        assert!(scene.shown().at_bottom);
        assert!(harness.query_by_label(LABEL).is_none());
    }

    #[test]
    fn 下に付くのをやめると_線まで動かした所に留まり_行が増えても下へ追わない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        assert!(scene.shown().at_bottom);
        scene.line.set(Some(5));
        harness.run_steps(10);
        assert!(!scene.shown().at_bottom);
        assert!(harness.query_by_label("row 5").is_some());
        // 増えても、上の所に留まり、増えた数をボタンに出す
        scene.grow.set(1);
        harness.run_steps(5);
        scene.grow.set(0);
        harness.run_steps(2);
        assert!(!scene.shown().at_bottom);
        assert!(harness.query_by_label("row 5").is_some());
        assert_eq!(scene.shown().unseen, 5);
        harness.get_by_label(LABEL).click();
        harness.run();
        assert!(scene.shown().at_bottom);
    }

    #[test]
    fn 毎回行が増えても_下にいる間は出さない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        scene.grow.set(1);
        stays_at_bottom(&scene, &mut harness, 30);
    }

    #[test]
    fn 返事を書いている間の下へ動かす動きの途中でも出さない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        // アプリが毎回 `scroll_to_cursor` で下へ動かす間に、毎回 3 行ずつ伸びる。
        scene.app_scroll.set(true);
        scene.grow.set(3);
        stays_at_bottom(&scene, &mut harness, 30);
    }

    #[test]
    fn 上へ戻した間に増えた件数を数え_押すと下に付き直してボタンと数を消す() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        scroll_up(&mut harness);
        assert_eq!(scene.shown().unseen, 0);

        // 上へ戻している間も毎回増える。
        scene.grow.set(1);
        harness.run_steps(3);
        let shown = scene.shown();
        assert!(!shown.at_bottom);
        assert_eq!(shown.unseen, 3);

        // 押して一番下へ動く間も伸び続けるが、手前で止まらず下に付き直す。
        harness.get_by_label(LABEL).click();
        harness.run_steps(30);
        let shown = scene.shown();
        assert!(shown.at_bottom);
        assert_eq!(shown.unseen, 0);
        assert!(harness.query_by_label(LABEL).is_none());
        // 下に付いたあとは、伸び続けても出ない。
        stays_at_bottom(&scene, &mut harness, 20);
    }

    #[test]
    fn 一覧を切り替えても数が残らない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        scroll_up(&mut harness);
        scene.rows.set(scene.rows.get() + 3);
        harness.run_steps(2);
        assert_eq!(scene.shown().unseen, 3);

        // 別の一覧（別のチャンネル・スレッド・会話）を開くと、その一覧は下に付いていて数も無い。
        scene.salt.set("b");
        harness.run_steps(4);
        let shown = scene.shown();
        assert!(shown.at_bottom);
        assert_eq!(shown.unseen, 0);
        assert!(harness.query_by_label(LABEL).is_none());
    }

    /// 1 回 `step` px ずつ上へ、`times` 回ホイールを送る（トラックパッドのゆっくりのスクロール）。
    fn scroll_up_slowly(harness: &mut egui_kittest::Harness<'static>, step: f32, times: usize) {
        harness.hover_at(egui::pos2(100.0, 100.0));
        for _ in 0..times {
            harness.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, step),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
                source: egui::MouseWheelSource::Wheel,
            });
            harness.step();
        }
        harness.run_steps(4);
    }

    #[test]
    fn 一番下から許しの内側で少し上へ動いたフレームでもボタンを出さない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        assert!(scene.shown().at_bottom);
        // 1px（許しの 2px より小さい）だけ上へ。動いたそのフレームから、どのフレームでも出さない。
        harness.hover_at(egui::pos2(100.0, 100.0));
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(0.0, 1.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        stays_at_bottom(&scene, &mut harness, 10);
    }

    #[test]
    fn ゆっくり上へ戻しても一番下へ引き戻さない() {
        let scene = Scene::new(40);
        let mut harness = scene.harness();
        harness.run();
        let bottom = scene.shown();
        assert!(bottom.at_bottom);
        // 1 回 1.5px（許しの 2px より小さい）ずつ 40 回上へ。
        scroll_up_slowly(&mut harness, 1.5, 40);
        let shown = scene.shown();
        assert!(!shown.at_bottom, "一番下へ引き戻された");
        assert!(harness.query_by_label(LABEL).is_some());
        // 止まったあとに増えても、引き戻さない。
        scene.rows.set(scene.rows.get() + 2);
        harness.run_steps(10);
        assert!(!scene.shown().at_bottom);
        assert_eq!(scene.shown().unseen, 2);
    }

    #[test]
    fn 中身が窓に収まるときは出さない() {
        let scene = Scene::new(2);
        let mut harness = scene.harness();
        harness.run();
        scroll_up(&mut harness);
        assert!(scene.shown().at_bottom);
        assert!(harness.query_by_label(LABEL).is_none());
    }

    #[test]
    fn 一番下から許しの内側で止まったら下に付いた扱いにし_伸びたら追いかける() {
        let slack = tokens::SCROLL_END_SLACK;
        let mut follow = Follow::default();
        // egui は完全に一致したときしか下に付かないが、許しの内側なら下に付いた扱い（追いかけない）。
        assert!(!follow.update(100.0 - slack / 2.0, 100.0));
        assert!(follow.following);
        // 中身が伸びて一番下から離れたら、下に付いたまま一番下まで追いかける。
        assert!(follow.update(100.0 - slack / 2.0, 140.0));
        assert!(follow.following);
        // 下へ動く途中（追いかけている間）も下に付いたまま。
        assert!(follow.update(120.0, 140.0));
        assert!(follow.following);
        // 利用者が上へ戻すと外れ、追いかけない。
        assert!(!follow.update(60.0, 140.0));
        assert!(!follow.following);
        // 外れたあとは、中身が伸びても外れたまま。
        assert!(!follow.update(60.0, 180.0));
        assert!(!follow.following);

        // 一番下から許しより小さく少しずつ上がっても、上へ戻したとして外れる。
        let mut follow = Follow::default();
        assert!(!follow.update(100.0, 100.0));
        assert!(!follow.update(100.0 - slack * 0.75, 100.0));
        assert!(!follow.following);
        // 一番下ちょうどで位置が下がる（中身が縮んだ）のは外さない。
        let mut follow = Follow::default();
        assert!(!follow.update(100.0, 100.0));
        assert!(!follow.update(90.0, 90.0));
        assert!(follow.following);
    }
}
