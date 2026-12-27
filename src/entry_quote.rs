//! エージェントとの 1 対 1 の会話の引用返信。`app` の子のモジュールで、見た目（箱と札）は
//! チャンネルと同じ `quote` の部品を使います。
//!
//! - 引用できるのは、人の発言（`ChatItem::User`）とエージェントの返事（`ChatItem::Assistant`）の 1 行です。返事がツールの行で
//!   分かれていれば、ツールとツールの間のひと続きの文を 1 つと数えます。書き出しもモデルに渡す文も、その行の文から作ります。
//! - 会話の行には ID が無いので、引用したとき（か、右クリックのメニューを開いたとき）に初めて振り、行の印（`store::EntryMark`）として保存します。並びの位置は、行を下げて
//!   足し直すとき（`Agent::lower_run_item`）に変わるので、引用の正本にはしません。
//! - 中身は写さず、出すとき・モデルに渡すときに ID で引きます。書いている途中の返事を引用しても、渡るのは書き終えた文です。
//! - スマホの画面には、出している行に ID の候補を手元だけで振って渡します（`Agent::offer_rows`）。スマホで引用したとき、その候補が
//!   そのまま行の ID になって保存されます。どの画面から引用しても同じ行は同じ ID で、見ただけの行は保存の形が変わりません。

use super::*;
pub(super) use crate::core::{People, Rows, for_phone, of_delivery, place, quotable, row_name};
use crate::part::Fit;

impl Rows<'_> {
    /// 字を選んだ行の名前（`agent` はエージェントの画面の番号）。
    pub(super) fn owner(&self, agent: u64, at: usize) -> picked::Owner {
        picked::Owner::Entry(agent, at, self.times.get(at).copied().unwrap_or_default())
    }

    /// `at` 行目の中で選んでいる所（`picked::Picked::part`）。
    pub(super) fn picked(&self, agent: u64, at: usize, picked: &picked::Picked) -> Option<Part> {
        let item = self.items.get(at)?;
        let plain = matches!(item, ChatItem::User(_));
        picked.part(&self.owner(agent, at), quotable(item)?, plain)
    }
}

/// 会話を描くときに、引用の出し方に使う物。
pub(super) struct Look<'a> {
    pub people: &'a People,
    pub avatar: &'a dyn Fn(&Ui, Rect, &Member),
    pub picked: &'a picked::Picked,
}

/// 飛んで着いてからの光の濃さ（0〜1）。消えていれば `None`。
pub(super) fn flash_strength(since: f64, now: f64) -> Option<f32> {
    let left = FLASH_SECS - (now - since);
    let strength = left / (FLASH_SECS - FLASH_HOLD_SECS);
    (left > 0.0).then(|| strength.min(1.0) as f32)
}

/// 引用のボタンのために、発言と返事の右にいつも空けておく幅。
const ACTION_WIDTH: f32 = tokens::CTL_SM + tokens::SP_8;

/// 発言と返事の文に使う幅（引用のボタンの場所を除いた残り）。
pub(super) fn text_width(ui: &Ui) -> f32 {
    (ui.available_width() - ACTION_WIDTH).max(0.0)
}

/// 引用のボタンとメニューの名前の鍵。`picked` なら、選んだ所だけの引用になる。
fn entry_label(picked: bool) -> &'static str {
    if picked {
        "quote_reply_part"
    } else {
        "quote_reply_entry"
    }
}

/// 会話の行の上でしたこと。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowAction {
    /// 引用のボタンを押した。
    Quote,
    /// 右クリックした。
    Menu,
}

/// 会話の行 `rect` に乗せている間、右に空けた所（`ACTION_WIDTH`）に引用のボタンを出します。`inset` は、行の上の端から
/// ボタンまで。`shown` なら（この行のメニューを開いている間）、乗せていなくても出します。
///
/// ボタンは行の外へはみ出さないので、前の行の押せる物（ツールのカードの › など）や時間、行の字、翻訳の操作のどれにも重ならず、
/// 「乗せているか」も今のポインタの場所だけで決まります。`picked` は、この行の字の一部を選んでいるか（出すときだけ聞く）。
pub(super) fn row_actions(
    ui: &mut Ui,
    l: &L10n,
    (rect, inset): (Rect, f32),
    shown: bool,
    picked: impl FnOnce() -> bool,
) -> Option<RowAction> {
    let over = ui.rect_contains_pointer(rect);
    // 高さを測るだけのときは出さない。
    if !ui.is_visible() || !(over || shown) {
        // 出したとき（`new_child`）と同じだけ番号を進める。後ろの行の部品の ID がずれると、選んだ字が消える。
        ui.skip_ahead_auto_ids(1);
        return None;
    }
    let size = Vec2::splat(tokens::CTL_SM);
    // 長い返事を途中まで送っていても、見えている所の頭に出す（行の下の端は越えない）。
    let top = (rect.top() + inset)
        .max(ui.clip_rect().top() + tokens::SP_2)
        .min((rect.bottom() - size.y).max(rect.top()));
    let button = Rect::from_min_size(Pos2::new(rect.right() - tokens::SP_4 - size.x, top), size);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(button)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let label = l.t(entry_label(picked()));
    if icon_button(&mut child, Icon::Quote, ButtonStyle::Small, &label, true).clicked() {
        return Some(RowAction::Quote);
    }
    (over && ui.input(|input| input.pointer.secondary_clicked())).then_some(RowAction::Menu)
}

impl Agent {
    /// 右クリックのメニュー（引用して返信・本文をコピー）。開いたときの行の ID に結ぶので、開いている間に並びが動いても
    /// 別の行には効かず、その行（今の位置は `at`）が会話から無くなれば閉じます。引用を選んだら、その行の位置を返します。
    pub(super) fn row_menu(
        &self,
        view: &mut AgentView,
        ui: &Ui,
        l: &L10n,
        at: Option<usize>,
        picked: &picked::Picked,
    ) -> Option<usize> {
        let (_, opening) = view.menu_item.as_mut()?;
        let opening = std::mem::take(opening);
        let menu = egui::Id::unique("entry_context").with(self.id);
        let row = at.and_then(|at| Some((at, quotable(self.items.get(at)?)?)));
        let Some((at, text)) = row else {
            egui::Popup::close_id(ui.ctx(), menu);
            view.menu_item = None;
            return None;
        };
        let mut quoted = None;
        let picked = self.rows().picked(self.id, at, picked);
        let shown = overlay::context_menu_by_id(ui, menu, opening, |ui| {
            let label = l.t(entry_label(picked.is_some()));
            if MenuRow::new(Icon::Quote, &label).show(ui).clicked() {
                quoted = Some(at);
            }
            if MenuRow::new(Icon::Copy, &l.t("copy_text"))
                .show(ui)
                .clicked()
            {
                ui.ctx().copy_text(text.to_owned());
            }
        });
        if shown.is_none() {
            view.menu_item = None;
        }
        quoted
    }
}

impl TanacodeApp {
    /// 会話の行を引用します（行の中の字を選んでいれば、その所だけ）。行に ID が無ければ、ここで振って保存します。書いた文と
    /// 添付は残し、引用だけを入れ替えます。
    pub(super) fn quote_entry(&mut self, ui: &Ui, index: usize, at: usize) {
        self.shield_click(ui);
        let agent = &mut self.core.agents[index];
        if agent.items.get(at).and_then(quotable).is_none() {
            return;
        }
        let part = agent.rows().picked(agent.id, at, &self.picked);
        let post = agent.item_id(at);
        let key = ComposerKey::Agent(agent.key.clone());
        // ID は、右クリックのメニューを開いたときに振って、まだ書いていないこともある。
        self.save_agent(index);
        self.quotes.insert(key.clone(), PostQuote { post, part });
        self.focus_composer(key);
    }

    /// スマホの画面で行 `row` を引用した: 候補を行の ID にして保存し、札に出す中身を返します（Mac の入力欄には触らない）。
    /// Mac を起動し直した・行が無くなったあとに古い画面から届いた物は、別の行に当てずに `gone` と答えます。`pick` は、選んだ所
    /// だけの引用（今の行の文に当てられなければ、全体の引用になる）。
    pub(super) fn quote_phone_row(
        &mut self,
        index: usize,
        row: &str,
        pick: crate::remote_app::Pick,
    ) -> serde_json::Value {
        use crate::remote_app::{Pick, clip};
        let named = self.read_conversation(index).then(|| {
            let agent = &self.core.agents[index];
            let (at, text) = agent.named_row(row)?;
            let fit = match pick {
                Pick::Whole => Fit::All,
                Pick::Spot(spot) => {
                    let plain = matches!(agent.items[at], ChatItem::User(_));
                    spot.fit(text, &clip(text), plain)
                }
                Pick::Kept(part) => Fit::Part(part),
            };
            Some((at, fit))
        });
        let Some((at, fit)) = named.flatten() else {
            return serde_json::json!({ "state": "gone" });
        };
        if self.core.agents[index]
            .item_marks
            .get(&at)
            .is_none_or(|mark| mark.id.is_none())
        {
            self.core.agents[index].item_id(at);
            self.save_agent(index);
        }
        let part = fit.part();
        let quote = PostQuote {
            post: row.to_owned(),
            part,
        };
        let view = self.core.entry_quote_view(index, &quote);
        let quote = for_phone(&self.core.l, (row, part), &view);
        // `fit` は、全体の引用になったのが、選んだとおりか、当てられなかったからか（前の版の画面は読み飛ばす）。
        serde_json::json!({ "state": "quoted", "quote": quote, "fit": fit.name() })
    }

    /// スマホの画面で行 `row` の全文をコピーする: 切っていない文を返します。
    pub(super) fn phone_row_text(&mut self, index: usize, row: &str) -> serde_json::Value {
        let text = self
            .read_conversation(index)
            .then(|| self.core.agents[index].named_row(row).map(|(_, text)| text));
        match text.flatten() {
            Some(text) => serde_json::json!({ "state": "text", "text": text }),
            None => serde_json::json!({ "state": "gone" }),
        }
    }

    /// 引用の箱を押した: 元の行へ送ります。
    pub(super) fn open_quoted_entry(&mut self, ui: &Ui, index: usize, id: String) {
        self.shield_click(ui);
        let latest = self.core.agents[index].latest;
        let view = self.agent_view_mut(index);
        view.seen_latest = latest;
        view.scroll_to_item = Some(id);
    }

    /// 取り消した依頼・予約の引用を、入力欄に戻します。欄に別の引用が付いていれば、そちらを残します。
    pub(super) fn restore_entry_quote(&mut self, index: usize, quote: Option<PostQuote>) {
        if let Some(quote) = quote {
            let key = ComposerKey::Agent(self.core.agents[index].key.clone());
            self.quotes.entry(key).or_insert(quote);
        }
    }
}
