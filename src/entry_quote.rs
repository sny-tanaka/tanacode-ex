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
use crate::handover::Quoted;
use crate::part::{Cited, Fit};
use crate::store::EntryMarks;

/// 引用できる行なら、その文。
pub(super) fn quotable(item: &ChatItem) -> Option<&str> {
    match item {
        ChatItem::User(text) | ChatItem::Assistant { text, .. } if !text.trim().is_empty() => {
            Some(text)
        }
        _ => None,
    }
}

/// ID `id` を振った行の位置。
pub(super) fn place(marks: &EntryMarks, id: &str) -> Option<usize> {
    marks
        .iter()
        .find(|(_, mark)| mark.id.as_deref() == Some(id))
        .map(|(at, _)| *at)
}

/// スマホの画面に渡す行の名前: ID か、まだ無ければその候補。
pub(super) fn row_name(mark: &store::EntryMark) -> Option<&str> {
    mark.id.as_deref().or(mark.candidate.as_deref())
}

/// 引用した行を、スマホの画面に渡す形（箱と札で同じ）。`text` は読み上げの 1 行（前の版の画面は、これを札に出す）。
/// `part` は引用した所で、スマホは中を見ずに、送るときにそのまま返す。一部だけの引用なら、`tag`（「一部」）と `cited`（その所の
/// 書き出し）を分けて渡す。`head` は、この 2 つを知らない前の版の画面のための、つないだ形。
pub(super) fn for_phone(
    l: &L10n,
    (id, part): (&str, Option<Part>),
    view: &quote::QuoteView,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "part": part.map(Part::to_value),
        "text": truncate_chars(&view.boxed_label(l), 200),
        "who": view.name,
        "clock": view.clock,
        "head": truncate_chars(&view.tagged_head(), 200),
        "tag": view.tag,
        "cited": view.tag.as_ref().map(|_| truncate_chars(&view.head, 200)),
        "code": view.icon == Some(Icon::Code),
        // 会話に残っていない（押しても飛ばない）。
        "gone": view.clock.is_none(),
    })
}

/// 会話の行と、その印と時刻。
#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub items: &'a [ChatItem],
    pub marks: &'a EntryMarks,
    pub times: &'a [u64],
}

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

    /// 引用した行の、出す中身。会話に残っていなければ、そのことだけを出します（消した投稿とは言わない）。
    pub(super) fn quote_view(
        &self,
        l: &L10n,
        people: &People,
        (id, part): (&str, Option<Part>),
        now: u64,
    ) -> quote::QuoteView {
        let found = place(self.marks, id)
            .and_then(|at| Some((at, self.items.get(at)?)))
            .and_then(|(at, item)| Some((at, item, quotable(item)?)));
        let Some((at, item, text)) = found else {
            return quote::QuoteView {
                author: Member::User,
                name: String::new(),
                icon: None,
                tag: None,
                head: l.t("quote_entry_gone"),
                clock: None,
            };
        };
        let mine = matches!(item, ChatItem::User(_));
        let (author, name) = if mine { &people.user } else { &people.agent };
        // 時刻の分からない古い行は、時刻を空にする（飛べることは変わらない）。
        let clock = self.times.get(at).filter(|at| **at > 0);
        quote::QuoteView {
            author: author.clone(),
            name: name.clone(),
            icon: text.trim_start().starts_with("```").then_some(Icon::Code),
            tag: None,
            head: body_preview(text),
            clock: Some(clock.map_or_else(String::new, |at| post_clock(*at, now))),
        }
        .cite(l, &crate::part::cited(text, mine, part))
    }
}

/// 1 対 1 の会話の 2 人と、その名前（`@coder`）。
pub(super) struct People {
    pub user: (Member, String),
    pub agent: (Member, String),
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
    /// 行の ID。無ければ、ここで振ります（スマホに渡した候補があれば、それを使う）。
    pub(super) fn item_id(&mut self, at: usize) -> String {
        let mark = self.item_marks.entry(at).or_default();
        let candidate = mark.candidate.take();
        mark.id
            .get_or_insert_with(|| candidate.unwrap_or_else(store::new_id))
            .clone()
    }

    /// スマホに出す行（終わりから `count` 件に入りうる物）のうち、引用できて ID の無い行に、候補を振ります。候補は保存せず、
    /// 会話をメモリから外すと消えます。
    pub(super) fn offer_rows(&mut self, count: usize) {
        let shown = self.items.iter().enumerate().rev();
        // 考えと補足と、文の無い依頼（ファイルだけ）は、スマホの件数に数えない。
        let uncounted = |item: &ChatItem| {
            is_aside_like(item) || matches!(item, ChatItem::User(text) if text.is_empty())
        };
        let counted = shown.filter(|(_, item)| !uncounted(item)).take(count);
        for (at, _) in counted.filter(|(_, item)| quotable(item).is_some()) {
            let mark = self.item_marks.entry(at).or_default();
            if row_name(mark).is_none() {
                mark.candidate = Some(store::new_id());
            }
        }
    }

    /// スマホの画面が `row`（`row_name`）と呼ぶ行の位置と文。
    pub(super) fn named_row(&self, row: &str) -> Option<(usize, &str)> {
        let (at, _) = self
            .item_marks
            .iter()
            .find(|(_, mark)| row_name(mark) == Some(row))?;
        Some((*at, quotable(self.items.get(*at)?)?))
    }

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

    pub(super) fn rows(&self) -> Rows<'_> {
        Rows {
            items: &self.items,
            marks: &self.item_marks,
            times: &self.item_times,
        }
    }

    /// 行を 1 つ外します（後ろの行の印の位置も詰める）。外した行と、その印を返します。
    pub(super) fn remove_item(&mut self, at: usize) -> (ChatItem, Option<store::EntryMark>) {
        let item = self.items.remove(at);
        let mark = self.item_marks.remove(&at);
        self.item_marks = std::mem::take(&mut self.item_marks)
            .into_iter()
            .map(|(place, mark)| (if place > at { place - 1 } else { place }, mark))
            .collect();
        (item, mark)
    }
}

impl TanacodeApp {
    /// 1 対 1 の会話の 2 人。
    pub(super) fn people(&self, index: usize) -> People {
        let agent = Member::Agent(self.agents[index].key.clone());
        People {
            user: (Member::User, self.member_name(&Member::User)),
            agent: (agent.clone(), self.member_name(&agent)),
        }
    }

    /// 入力欄の札に出す中身。
    pub(super) fn entry_quote_view(&self, index: usize, quote: &PostQuote) -> quote::QuoteView {
        let people = self.people(index);
        self.agents[index].rows().quote_view(
            &self.l,
            &people,
            (&quote.post, quote.part),
            store::now_secs(),
        )
    }

    /// 会話の行を引用します（行の中の字を選んでいれば、その所だけ）。行に ID が無ければ、ここで振って保存します。書いた文と
    /// 添付は残し、引用だけを入れ替えます。
    pub(super) fn quote_entry(&mut self, ui: &Ui, index: usize, at: usize) {
        self.shield_click(ui);
        let agent = &mut self.agents[index];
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
            let agent = &self.agents[index];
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
        if self.agents[index]
            .item_marks
            .get(&at)
            .is_none_or(|mark| mark.id.is_none())
        {
            self.agents[index].item_id(at);
            self.save_agent(index);
        }
        let part = fit.part();
        let quote = PostQuote {
            post: row.to_owned(),
            part,
        };
        let view = self.entry_quote_view(index, &quote);
        let quote = for_phone(&self.l, (row, part), &view);
        // `fit` は、全体の引用になったのが、選んだとおりか、当てられなかったからか（前の版の画面は読み飛ばす）。
        serde_json::json!({ "state": "quoted", "quote": quote, "fit": fit.name() })
    }

    /// スマホの画面で行 `row` の全文をコピーする: 切っていない文を返します。
    pub(super) fn phone_row_text(&mut self, index: usize, row: &str) -> serde_json::Value {
        let text = self
            .read_conversation(index)
            .then(|| self.agents[index].named_row(row).map(|(_, text)| text));
        match text.flatten() {
            Some(text) => serde_json::json!({ "state": "text", "text": text }),
            None => serde_json::json!({ "state": "gone" }),
        }
    }

    /// 引用の箱を押した: 元の行へ送ります。
    pub(super) fn open_quoted_entry(&mut self, ui: &Ui, index: usize, id: String) {
        self.shield_click(ui);
        let latest = self.agents[index].latest;
        let view = self.agent_view_mut(index);
        view.seen_latest = latest;
        view.scroll_to_item = Some(id);
    }

    /// 依頼を始める直前に文へ入れる、引用の中身（`handover::open_quotes`）。
    pub(super) fn quoted_for_agent(
        &self,
        index: usize,
        channel: &str,
        quote: &Quoted,
    ) -> (String, bool) {
        if quote.direct {
            self.entry_for_agent(index, quote)
        } else {
            self.quote_for_agent(channel, quote)
        }
    }

    /// 引用した会話の行の文（一部だけの引用なら、その所）と、全文を入れたか。中身は今の行から作り、長い文は頭だけにします。
    fn entry_for_agent(&self, index: usize, quote: &Quoted) -> (String, bool) {
        let agent = &self.agents[index];
        let head = self.l.t(if quote.part.is_some() {
            "quote_entry_part_for_agent"
        } else {
            "quote_entry_for_agent"
        });
        let end = self.l.t("quote_entry_for_agent_end");
        let found = place(&agent.item_marks, &quote.post).and_then(|at| {
            let item = agent.items.get(at)?;
            Some((item, quotable(item)?))
        });
        let Some((item, text)) = found else {
            let gone = self.l.t("quote_entry_gone_for_agent");
            return (format!("{head}\n{gone}\n{end}\n\n"), false);
        };
        let who = match item {
            ChatItem::User(_) => self.member_name(&Member::User),
            _ => self.l.t("quote_entry_yours"),
        };
        let cited = crate::part::cited(text, matches!(item, ChatItem::User(_)), quote.part);
        let text = match &cited {
            Cited::Whole => text,
            Cited::Part(part) => part,
            Cited::Lost => {
                let lost = self.l.t("quote_entry_part_lost_for_agent");
                return (format!("{head}\n{who}\n{lost}\n{end}\n\n"), false);
            }
        };
        let cut = text.chars().count() > MAX_QUOTE_CHARS;
        let shown: String = text.chars().take(MAX_QUOTE_CHARS).collect();
        let mut out = format!("{head}\n{who}\n{}", crate::handover::quoted(&shown));
        if cut {
            out.push_str(&self.l.t("quote_entry_for_agent_cut"));
            out.push('\n');
        }
        out.push_str(&format!("{end}\n\n"));
        (out, !cut && cited == Cited::Whole)
    }

    /// これから始める依頼の文に、引用の中身を入れます（待つ間に変わった分も、今の形で渡る）。渡らなかったときに ID だけの形へ
    /// 戻せるよう、入れた場所を `start_run` に渡します。
    pub(super) fn open_request(
        &mut self,
        index: usize,
        request: &mut Request,
        mut quotes: Vec<Quoted>,
    ) {
        let (Request::Prompt(prompt) | Request::WithImages { prompt, .. }) = request else {
            return;
        };
        // 会話を読めなければ依頼も始まらない（`start_run` が同じわけで断る）。
        if quotes.is_empty() || !self.read_conversation(index) {
            return;
        }
        crate::handover::open_quotes(prompt, &mut quotes, |quote| {
            self.quoted_for_agent(index, "", quote)
        });
        self.agents[index].reading_quotes = Some((prompt.clone(), quotes));
    }

    /// 始めたばかりの依頼の発言に、引用した行を記録します（箱に出す）。
    pub(super) fn mark_run_quote(&mut self, index: usize, quote: Option<PostQuote>) {
        let agent = &mut self.agents[index];
        if let (Some(quote), Some(at)) = (quote, agent.run_item) {
            let mark = agent.item_marks.entry(at).or_default();
            mark.quote = Some(quote.post);
            mark.part = quote.part;
            self.save_agent(index);
        }
    }

    /// 取り消した依頼・予約の引用を、入力欄に戻します。欄に別の引用が付いていれば、そちらを残します。
    pub(super) fn restore_entry_quote(&mut self, index: usize, quote: Option<PostQuote>) {
        if let Some(quote) = quote {
            let key = ComposerKey::Agent(self.agents[index].key.clone());
            self.quotes.entry(key).or_insert(quote);
        }
    }
}

/// 依頼の文の頭に入れる、会話の行の引用（ID だけの形）。
pub(super) fn closed(quote: Option<&PostQuote>) -> Vec<Quoted> {
    quote
        .map(|quote| Quoted::entry(quote.post.clone(), 0).of_part(quote.part))
        .into_iter()
        .collect()
}

/// 待っていた 1 対 1 の依頼の引用。
pub(super) fn of_delivery(delivery: &Delivery) -> Option<PostQuote> {
    delivery
        .quotes
        .iter()
        .find(|quote| quote.direct)
        .map(|quote| PostQuote {
            post: quote.post.clone(),
            part: quote.part,
        })
}
