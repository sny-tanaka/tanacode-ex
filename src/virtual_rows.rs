//! 長い一覧（チャンネル・スレッド・会話）の、見えている行だけを描く道具。
//!
//! 行ごとの高さを覚えておき、見えている所（とその前後の少し）の行だけを本当に描きます。見えない行は、覚えた高さの
//! ぶんだけ場所を空けるので、スクロールの長さ・一番下の位置・スクロールの戻りは、全部描いていたときと同じです。
//!
//! - 高さは、行の見た目を決める物のハッシュ（`key`）ごとに覚えます。中身が変われば鍵が変わり、測り直します。
//!   描いた行は毎回測り直すので、見えている行の高さはいつも正しい。
//! - まだ測っていない行は、1 フレームに [`MEASURE_PER_FRAME`] 行まで、見えない所（描かない ui）で測ります。
//!   測り終えるまでは見積もりの高さで場所を空け、描き直しを頼み続けます（[`VirtualRows::settled`]）。
//!   遠い投稿へ飛ぶ・「ここから未読」の線へ送るときは、測り終えるまで送り直します（呼ぶ側）。
//! - 一覧の幅が変わったときと、どの行の見た目も変わったとき（[`Registry::clear`]）は全部の行を測り直します。測り直すまでは
//!   前の高さを見積もりに使います。一覧の長さが大きく縮むと、スクロールの位置が一番下へ詰められるためです。
//! - 覚えは画面が持つ [`Registry`] に一覧（[`List`]）ごとに置くので、チャンネルを行き来しても残ります
//!   （スクロールの戻りが同じ）。一覧を閉じたり消したりしたら、画面が [`Registry::retain`] で外します。
//! - 送る先の行（`force`）は、見えていなくても描きます（`scroll_to_rect` で送れるように）。
//! - 行の中の部品の ID は、行の ID（投稿の ID など）だけで決めます。egui の部品の番号は「何番目に描いたか」で決まるので、
//!   そのままだと、描く行が入れ替わるたびに後ろの行の部品の ID がずれ、選んだ字が消えたり、別の行へ移ったりします。
//! - 字の選びは、全部描いていたときと同じに動きます。egui は、選びの始まりか終わりの字が窓（クリップ）の外へ
//!   出ると選びを消し（`Label` は窓の外では選びを調べない）、写す字は窓の中の字から集めます。窓に少しでも
//!   掛かる行はいつも描くので、窓の中の字の選び・⌘C は前と同じです。窓の外へ出たときに選びが消えるのも、
//!   全部描いていたときと同じです（全部の行を描く形で同じテストを流して確かめた）。

#[cfg(test)]
use eframe::egui;
use eframe::egui::{AsIdSalt, Rangef, Ui, UiBuilder};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

/// まだ測っていない行の、見積もりの高さ（チャンネルの 1 行の投稿くらい）。
const ESTIMATE: f32 = 56.0;
/// 一覧の幅がこれより変わったら、高さを全部忘れて測り直す。
pub(crate) const WIDTH_SLACK: f32 = 0.5;
/// 1 フレームに、見えない所で測る行の数の上限。
pub(crate) const MEASURE_PER_FRAME: usize = 400;

/// 高さを覚える一覧。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum List {
    /// チャンネル直下の投稿（チャンネルの ID）。
    Channel(String),
    /// スレッドの返信（チャンネルの ID と、根の投稿の ID）。
    Thread(String, String),
    /// エージェントの会話（エージェントの画面の番号）。
    Conversation(u64),
    /// テストの一覧。
    #[cfg(test)]
    Test(&'static str),
}

/// 一覧ごとの、行の高さの覚え。
#[derive(Clone, Default)]
struct Heights {
    /// 測ったときの一覧の幅（変わったら測り直す）。
    width: f32,
    rows: HashMap<u64, f32>,
    /// 測り直す前の高さ。まだ測り直していない行の見積もりに使う。
    stale: HashMap<u64, f32>,
    /// 全部の行を測り直す（[`Registry::clear`]）。
    reset: bool,
}

impl Heights {
    /// 測った高さを、見積もりに下げます。
    fn expire(&mut self) {
        self.stale.extend(self.rows.drain());
    }
}

/// 画面が持つ、一覧ごとの高さの覚え。
#[derive(Default)]
pub(crate) struct Registry {
    lists: RefCell<HashMap<List, Heights>>,
}

impl Registry {
    /// `keep` が偽を返した一覧の覚えを外します（閉じた・消した一覧）。
    pub(crate) fn retain(&self, mut keep: impl FnMut(&List) -> bool) {
        self.lists.borrow_mut().retain(|list, _| keep(list));
    }

    /// 全部の一覧を測り直します（言語など、どの行の見た目も変わるとき）。前の高さは、測り直すまでの見積もりに残します。
    pub(crate) fn clear(&self) {
        for heights in self.lists.borrow_mut().values_mut() {
            heights.expire();
            heights.reset = true;
        }
    }

    /// 一覧の、測った行の平均の高さ（まだ測っていなければ見積もりの高さ）。窓より前の空け場所の高さに使います。
    pub(crate) fn average(&self, list: &List) -> f32 {
        self.lists
            .borrow()
            .get(list)
            .filter(|heights| !heights.rows.is_empty())
            .map_or(ESTIMATE, |heights| {
                heights.rows.values().sum::<f32>() / heights.rows.len() as f32
            })
    }

    /// 一覧の、覚えた高さの和（テストで、測り直した物と比べる）。
    #[cfg(test)]
    pub(crate) fn total(&self, list: &List) -> f32 {
        self.lists
            .borrow()
            .get(list)
            .map_or(0.0, |heights| heights.rows.values().sum())
    }

    /// 一覧の高さを、幅 `width` で測って覚えているか（全部を捨てた・閉じて外した・幅が変わってまだ測り直して
    /// いないときは偽。窓より前の空け場所の高さを、今の幅で測った平均で決めるのに使う）。
    pub(crate) fn measured_at(&self, list: &List, width: f32) -> bool {
        self.lists
            .borrow()
            .get(list)
            .is_some_and(|heights| !heights.reset && (heights.width - width).abs() <= WIDTH_SLACK)
    }

    /// 覚えている一覧（テスト用）。
    #[cfg(test)]
    pub(crate) fn has(&self, list: &List) -> bool {
        self.lists.borrow().contains_key(list)
    }
}

/// 行の見た目を決める物から、高さの覚えの鍵を作ります。
pub(crate) fn key(parts: impl Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// 長い本文を、中身を全部読まずに見分ける値（置き場所・長さ・頭と終わりの数バイト）。
///
/// 会話の本文は、書き換えると長さか置き場所が変わります。見分け損ねても、見えている行は描くたびに測り直すので、
/// 見えていない行の高さが次に見えるまで前のままになるだけです。
pub(crate) fn body_mark(text: &str) -> (usize, usize, &[u8], &[u8]) {
    const SAMPLE: usize = 32;
    let bytes = text.as_bytes();
    let sample = bytes.len().min(SAMPLE);
    (
        bytes.as_ptr() as usize,
        bytes.len(),
        &bytes[..sample],
        &bytes[bytes.len() - sample..],
    )
}

/// 1 行が、一覧の部品の番号を進める数（`new_child` と `advance_cursor_after_rect` で 1 つずつ）。描かない行も同じだけ
/// 進めて、一覧の後ろに続く部品の ID もずらさない。
const ROW_IDS: usize = 2;

/// 1 行を、ID を決めた入れ物（`builder`）の中に描きます。何も置かなかった行は、間も空けません。
/// 列からはみ出した行があっても一覧の幅は広げません（広げると、続く行が広い幅で折り返し、高さを低く測る）。
fn framed<R>(ui: &mut Ui, builder: UiBuilder, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut child = ui.new_child(builder);
    let top = child.cursor().min.y;
    let result = add(&mut child);
    if child.cursor().min.y > top {
        let mut rect = child.min_rect();
        rect.max.x = rect.max.x.min(ui.max_rect().max.x);
        ui.advance_cursor_after_rect(rect);
    } else {
        ui.skip_ahead_auto_ids(1);
    }
    result
}

/// 1 回の描画の、見えている行だけを描く道具。`ScrollArea` の中身の頭で `begin`、行ごとに `row`、最後に `end`。
pub(crate) struct VirtualRows<'a> {
    registry: &'a Registry,
    list: List,
    width: f32,
    /// 前のフレームまでに覚えた高さ。
    known: HashMap<u64, f32>,
    /// 測り直す前の高さ（見積もりに使う）。
    stale: HashMap<u64, f32>,
    /// このフレームから全部の行を測り直しているか。
    restarted: bool,
    /// このフレームで通った行の高さ（`end` で覚え直す。通らなかった行の覚えは捨てる）。
    seen: HashMap<u64, f32>,
    /// 本当に描く範囲（見えている所と、その上下に見えている高さぶん）。
    view: Rangef,
    /// このフレームに、まだ見えない所で測れる行の数。
    budget: usize,
    /// 見積もりの高さで場所を空けた行があるか。
    estimated: bool,
}

impl<'a> VirtualRows<'a> {
    pub(crate) fn begin(ui: &Ui, registry: &'a Registry, list: List) -> Self {
        let width = ui.available_width();
        let mut heights = registry
            .lists
            .borrow_mut()
            .remove(&list)
            .unwrap_or_default();
        if (heights.width - width).abs() > WIDTH_SLACK {
            heights.expire();
            heights.reset = true;
        }
        let restarted = heights.reset && !heights.stale.is_empty();
        let clip = ui.clip_rect();
        let margin = clip.height().max(ESTIMATE);
        Self {
            registry,
            list,
            width,
            known: heights.rows,
            stale: heights.stale,
            restarted,
            seen: HashMap::new(),
            view: Rangef::new(clip.top() - margin, clip.bottom() + margin),
            budget: MEASURE_PER_FRAME,
            estimated: false,
        }
    }

    /// 1 行。見えていれば（か `force` なら）`add` で描いて、その戻り値を返します。見えていなければ描かずに場所だけ
    /// 空け、`None` を返します（まだ測っていない行は、見えない所で描いて測る）。`id` は一覧の中でその行だけの ID
    /// （行の中の部品の ID の元）、`key` は行の見た目を決める物のハッシュ（[`key`]）。
    pub(crate) fn row<R>(
        &mut self,
        ui: &mut Ui,
        (id, key): (impl AsIdSalt, u64),
        force: bool,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> Option<R> {
        // 一覧の ID も混ぜる（egui の `ScrollArea` の中の ID には、一覧の名前が入らない。混ぜないと、会話を切り替えたときに、
        // 選んだ字が、相手の会話の同じ位置の行へ移る）。
        let builder = UiBuilder::new().scope_id(ui.scope_id().with(("row", &self.list, id)));
        let top = ui.cursor().min.y;
        let known = self.known.get(&key).copied();
        let estimate = self.stale.get(&key).copied().unwrap_or(ESTIMATE);
        let height = known.unwrap_or(estimate);
        let visible = force || (top <= self.view.max && top + height >= self.view.min);
        if visible {
            let result = framed(ui, builder, add);
            self.seen.insert(key, ui.cursor().min.y - top);
            return Some(result);
        }
        match known {
            Some(height) => {
                ui.add_space(height);
                ui.skip_ahead_auto_ids(ROW_IDS);
                self.seen.insert(key, height);
            }
            None if self.budget > 0 => {
                // 見えない所で描いて、高さだけを測る（描いた物は出さず、押せもしない）。
                self.budget -= 1;
                framed(ui, builder.invisible(), add);
                self.seen.insert(key, ui.cursor().min.y - top);
            }
            None => {
                ui.add_space(estimate);
                ui.skip_ahead_auto_ids(ROW_IDS);
                self.estimated = true;
            }
        }
        None
    }

    /// すべての行の高さを測り終えたか（見積もりの高さで空けた行が無いか）。
    pub(crate) fn settled(&self) -> bool {
        !self.estimated
    }

    /// 幅や全部の行の見た目が変わり、このフレームから測り直しているか（見ている行の位置がずれる）。
    pub(crate) fn restarted(&self) -> bool {
        self.restarted
    }

    /// 高さを覚え直します。測り終えていなければ、続きを測るために描き直しを頼みます。
    pub(crate) fn end(self, ui: &Ui) {
        if self.estimated {
            ui.ctx().request_repaint();
        }
        let heights = Heights {
            width: self.width,
            rows: self.seen,
            // 測り終えたら、前の高さはもう使わない。
            stale: if self.estimated {
                self.stale
            } else {
                HashMap::new()
            },
            reset: false,
        };
        self.registry.lists.borrow_mut().insert(self.list, heights);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 高さ `heights` の行を並べた一覧を、高さ `view` の窓で 1 フレーム描き、描いた行の番号を返す。
    fn frame(
        ctx: &egui::Context,
        registry: &Registry,
        heights: &[f32],
        view: f32,
        offset: f32,
        force: Option<usize>,
    ) -> (Vec<usize>, bool, f32) {
        let mut drawn = Vec::new();
        let mut settled = false;
        let mut content = 0.0;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            drawn.clear();
            let output = egui::ScrollArea::vertical()
                .id_salt("list")
                .max_height(view)
                .vertical_scroll_offset(offset)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                    let mut rows = VirtualRows::begin(ui, registry, List::Test("list"));
                    for (index, height) in heights.iter().enumerate() {
                        let row = rows.row(ui, (index, key(index)), force == Some(index), |ui| {
                            ui.allocate_space(egui::vec2(ui.available_width(), *height));
                        });
                        if row.is_some() {
                            drawn.push(index);
                        }
                    }
                    settled = rows.settled();
                    rows.end(ui);
                });
            content = output.content_size.y;
        });
        output.textures_delta.clear();
        (drawn, settled, content)
    }

    /// 幅 `width` の一覧に、幅で高さが変わる行（字が折り返す行の代わり。高さ = 6000 / 幅）を 50 行並べ、
    /// 測り終えたあとの一覧の長さを返す（鍵は幅を入れない。幅が変わったことは一覧が見て測り直す）。
    fn wrapped(ctx: &egui::Context, registry: &Registry, width: f32) -> f32 {
        let mut content = 0.0;
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 300.0));
                ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
                    let output = egui::ScrollArea::vertical()
                        .id_salt("wrapped")
                        .max_height(300.0)
                        .vertical_scroll_offset(0.0)
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                            let mut rows = VirtualRows::begin(ui, registry, List::Test("wrapped"));
                            for index in 0..50 {
                                rows.row(ui, (index, key(index)), false, |ui| {
                                    let width = ui.available_width();
                                    ui.allocate_space(egui::vec2(width, 6000.0 / width));
                                });
                            }
                            rows.end(ui);
                        });
                    content = output.content_size.y;
                });
            });
            output.textures_delta.clear();
        }
        content
    }

    #[test]
    fn 一覧の幅が変わったら_見えない行も測り直す() {
        let ctx = egui::Context::default();
        let registry = Registry::default();
        let wide = wrapped(&ctx, &registry, 300.0);
        // 測った高さを使い回さず、狭くなった幅で測り直す（全部の行が伸びる）
        let narrow = wrapped(&ctx, &registry, 150.0);
        assert!((wide - 50.0 * 6000.0 / 300.0).abs() < 50.0 * 0.5, "{wide}");
        // 中身の幅はスクロールバーぶん狭いので、行の高さは 6000 / (幅 - バー) で、ここでは比べるだけ
        assert!(narrow > wide * 1.9, "{wide} {narrow}");
        // 戻せば、また前と同じ長さ
        let again = wrapped(&ctx, &registry, 300.0);
        assert!((again - wide).abs() < 0.5, "{wide} {again}");
    }

    #[test]
    fn 全部を測り直す間も_前の高さで一覧の長さを保つ() {
        let ctx = egui::Context::default();
        let registry = Registry::default();
        let heights = [120.0; 2_000];
        while !frame(&ctx, &registry, &heights, 400.0, 0.0, None).1 {}
        registry.clear();
        assert!(!registry.measured_at(&List::Test("list"), 0.0));
        let (_, settled, content) = frame(&ctx, &registry, &heights, 400.0, 0.0, None);
        assert!(!settled);
        assert!((content - 2_000.0 * 120.0).abs() < 1.0, "{content}");
    }

    #[test]
    fn 閉じた一覧の覚えは外せる() {
        let ctx = egui::Context::default();
        let registry = Registry::default();
        frame(&ctx, &registry, &[30.0; 10], 100.0, 0.0, None);
        assert!(registry.has(&List::Test("list")));
        registry.retain(|list| *list != List::Test("list"));
        assert!(!registry.has(&List::Test("list")));
    }

    #[test]
    fn 見えている所の行だけを描き_一覧の長さは全部描いたときと同じ() {
        let ctx = egui::Context::default();
        let registry = Registry::default();
        let frame = |heights: &[f32], view, offset, force| {
            frame(&ctx, &registry, heights, view, offset, force)
        };
        let heights: Vec<f32> = (0..1000)
            .map(|index| 20.0 + (index % 7) as f32 * 10.0)
            .collect();
        let total: f32 = heights.iter().sum();
        // 1 フレーム目は、見えない行を測る（上限まで）。測り終えるまで回す
        let mut frames = 0;
        loop {
            let (_, settled, _) = frame(&heights, 400.0, 0.0, None);
            frames += 1;
            if settled {
                break;
            }
            assert!(frames < 10, "測り終わらない");
        }
        assert!(
            frames > 1,
            "1000 行を 1 フレームで全部測った（上限が効いていない）"
        );
        // 測り終えたら、一覧の長さは全部の行の高さの和
        let (drawn, settled, content) = frame(&heights, 400.0, 0.0, None);
        assert!(settled);
        assert!((content - total).abs() < 1.0, "{content} {total}");
        // 描くのは頭の近く（見えている所とその下の 1 窓ぶん）だけ
        assert!(drawn.contains(&0));
        assert!(drawn.len() < 40, "{}", drawn.len());
        // 送る先（`force`）の行は、遠くても描く
        let (drawn, _, _) = frame(&heights, 400.0, 0.0, Some(900));
        assert!(drawn.contains(&900));
        // 真ん中までスクロールすると、そのあたりを描き、頭は描かない
        let middle: f32 = heights[..500].iter().sum();
        let (drawn, _, _) = frame(&heights, 400.0, middle, None);
        assert!(drawn.contains(&500) && !drawn.contains(&0), "{drawn:?}");
    }

    #[test]
    fn 行の中身が変われば_その行は測り直す() {
        let ctx = egui::Context::default();
        let registry = Registry::default();
        let run = |height: f32| {
            let mut content = 0.0;
            let mut full = ctx.run_ui(egui::RawInput::default(), |ui| {
                let output = egui::ScrollArea::vertical()
                    .id_salt("change")
                    .max_height(100.0)
                    .vertical_scroll_offset(0.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                        let mut rows = VirtualRows::begin(ui, &registry, List::Test("change"));
                        for index in 0..50 {
                            // 最後の行だけ中身（高さ）が変わる。鍵にも中身を入れる
                            let height = if index == 49 { height } else { 30.0 };
                            rows.row(ui, (index, key((index, height.to_bits()))), false, |ui| {
                                ui.allocate_space(egui::vec2(10.0, height));
                            });
                        }
                        rows.end(ui);
                    });
                content = output.content_size.y;
            });
            full.textures_delta.clear();
            content
        };
        run(30.0);
        assert!((run(30.0) - 1500.0).abs() < 1.0);
        // 見えていない最後の行が伸びても、鍵が変わるので測り直し、長さに入る
        run(90.0);
        assert!((run(90.0) - 1560.0).abs() < 1.0);
    }
}
