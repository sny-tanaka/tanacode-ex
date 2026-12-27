//! 引用返信の中身。投稿の引用と、1 対 1 の会話の行の引用を、同じ形（`QuoteView`）にします。
//!
//! 中身は、出すたびに元の投稿と会話の行から作ります。Mac の画面に描くのは `quote.rs` と `entry_quote.rs` です。

use super::{
    Agent, ChatItem, Core, body_preview, first_line, inline_images, is_aside_like, one_line, place,
    post_clock, quotable,
};
use crate::{
    channel::{Attached, Channel, Member, Post, PostQuote},
    icon_id::Icon,
    l10n::L10n,
    part::{Cited, Part},
    store::{self, EntryMarks},
    tools::truncate_chars,
};
use std::sync::Arc;

/// 引用した投稿の、出す中身。
pub(crate) struct QuoteView {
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
    /// 引用した投稿の、出す中身。今の元の投稿から作ります（直せば今の中身、消せば消したことだけ）。元が読み込んだ範囲より前でも、
    /// DB を読むのは初めての 1 度だけです（`Channel::find_any`）。
    pub(crate) fn of_post(
        l: &L10n,
        channel: &Channel,
        quote: &PostQuote,
        now: u64,
        name_of: impl Fn(&Member) -> String,
    ) -> Self {
        let gone = |icon: Option<Icon>, head: String| Self {
            author: Member::User,
            name: String::new(),
            icon,
            tag: None,
            head,
            clock: None,
        };
        let Some(post) = channel.find_any(&quote.post) else {
            return gone(None, l.t("quote_unreadable"));
        };
        if post.deleted() {
            return gone(Some(Icon::Trash), l.t("quote_deleted"));
        }
        let (icon, head) = quote_head(l, &post);
        Self {
            author: post.author.clone(),
            name: name_of(&post.author),
            icon,
            tag: None,
            head,
            clock: Some(post_clock(post.created_at, now)),
        }
        .cite(l, &crate::part::cited(&post.text, false, quote.part))
    }

    /// 押して元の投稿へ飛べるか。
    pub(crate) fn live(&self) -> bool {
        self.clock.is_some()
    }

    /// 一部だけの引用なら、書き出しを引用した所 `cited` の物にします（全体の引用なら、そのまま）。
    pub(crate) fn cite(mut self, l: &L10n, cited: &Cited) -> Self {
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
    pub(crate) fn tagged_head(&self) -> String {
        match &self.tag {
            Some(tag) => format!("{tag}: {}", self.head),
            None => self.head.clone(),
        }
    }

    /// 箱の読み上げの名前（「引用: …」）。
    pub(crate) fn boxed_label(&self, l: &L10n) -> String {
        l.t("quote_box").replace("{quote}", &self.label())
    }

    /// 読み上げの名前とツールチップに使う 1 行。
    pub(crate) fn label(&self) -> String {
        let clock = self.clock.as_deref().unwrap_or_default();
        [self.name.as_str(), clock, &self.tagged_head()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// スマホの画面に渡す行の名前: ID か、まだ無ければその候補。
pub(crate) fn row_name(mark: &store::EntryMark) -> Option<&str> {
    mark.id.as_deref().or(mark.candidate.as_deref())
}

/// 引用した行を、スマホの画面に渡す形（箱と札で同じ）。`text` は読み上げの 1 行（以前のバージョンの画面は、これを札に出す）。
/// `part` は引用した所で、スマホは中を見ずに、送るときにそのまま返す。一部だけの引用なら、`tag`（「一部」）と `cited`（その所の
/// 書き出し）を分けて渡す。`head` は、この 2 つを知らない以前のバージョンの画面のための、つないだ形。
pub(crate) fn for_phone(
    l: &L10n,
    (id, part): (&str, Option<Part>),
    view: &QuoteView,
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
pub(crate) struct Rows<'a> {
    pub items: &'a [Arc<ChatItem>],
    pub marks: &'a EntryMarks,
    pub times: &'a [u64],
}

impl Rows<'_> {
    /// 引用した行の、出す中身。会話に残っていなければ、そのことだけを出します（消した投稿とは言わない）。
    pub(crate) fn quote_view(
        &self,
        l: &L10n,
        people: &People,
        (id, part): (&str, Option<Part>),
        now: u64,
    ) -> QuoteView {
        let found = place(self.marks, id)
            .and_then(|at| Some((at, &**self.items.get(at)?)))
            .and_then(|(at, item)| Some((at, item, quotable(item)?)));
        let Some((at, item, text)) = found else {
            return QuoteView {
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
        QuoteView {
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
pub(crate) struct People {
    pub user: (Member, String),
    pub agent: (Member, String),
}

impl Agent {
    /// スマホに出す行（終わりから `count` 件に入りうる物）のうち、引用できて ID の無い行に、候補を振ります。候補は保存せず、
    /// 会話をメモリから外すと消えます。
    pub(crate) fn offer_rows(&mut self, count: usize) {
        let shown = self.items.iter().enumerate().rev();
        // 考えと補足と、文の無い依頼（ファイルだけ）は、スマホの件数に数えない。
        let uncounted = |item: &ChatItem| {
            is_aside_like(item) || matches!(item, ChatItem::User(text) if text.is_empty())
        };
        let counted = shown.filter(|(_, item)| !uncounted(item)).take(count);
        for (at, _) in counted.filter(|(_, item)| quotable(item).is_some()) {
            // スマホへの公開のたびに通るので、名前の無い行があるときだけ書き換える。
            if self.item_marks.get(&at).and_then(row_name).is_none() {
                self.item_marks.entry(at).or_default().candidate = Some(store::new_id());
            }
        }
    }

    /// スマホの画面が `row`（`row_name`）と呼ぶ行の位置と文。
    pub(crate) fn named_row(&self, row: &str) -> Option<(usize, &str)> {
        let (at, _) = self
            .item_marks
            .iter()
            .find(|(_, mark)| row_name(mark) == Some(row))?;
        Some((*at, quotable(self.items.get(*at)?)?))
    }

    pub(crate) fn rows(&self) -> Rows<'_> {
        Rows {
            items: self.items.rows(),
            marks: &self.item_marks,
            times: &self.item_times,
        }
    }
}

impl Core {
    /// 1 対 1 の会話の 2 人。
    pub(crate) fn people(&self, index: usize) -> People {
        let agent = Member::Agent(self.agents[index].key.clone());
        People {
            user: (Member::User, self.member_name(&Member::User)),
            agent: (agent.clone(), self.member_name(&agent)),
        }
    }

    /// 入力欄の札に出す中身。
    pub(crate) fn entry_quote_view(&self, index: usize, quote: &PostQuote) -> QuoteView {
        let people = self.people(index);
        self.agents[index].rows().quote_view(
            &self.l,
            &people,
            (&quote.post, quote.part),
            store::now_secs(),
        )
    }

    /// 引用した投稿の、出す中身（[`QuoteView::of_post`]）。
    pub(crate) fn quote_view(&self, index: usize, quote: &PostQuote, now: u64) -> QuoteView {
        let channel = &self.channels[index];
        QuoteView::of_post(&self.l, channel, quote, now, |member| {
            self.member_name(member)
        })
    }
}

/// 引用に出す、投稿の種類のアイコンと書き出し。
fn quote_head(l: &L10n, post: &Post) -> (Option<Icon>, String) {
    use crate::card::CardKind;
    let text = body_preview(&post.text);
    if let Some(card) = &post.card {
        let answer = card
            .answered
            .as_ref()
            .map(|answered| format!(" → {}", first_line(&answered.text)))
            .unwrap_or_default();
        let (icon, title) = match &card.kind {
            CardKind::Question { questions } => (
                Icon::Question,
                questions.first().map(|asked| asked.question.clone()),
            ),
            CardKind::Permission { description, .. } => (Icon::Lock, description.clone()),
            _ => return (None, text),
        };
        let title = title.map_or(text, |title| body_preview(&title));
        return (Some(icon), format!("{title}{answer}"));
    }
    if !text.is_empty() {
        let code = post.text.trim_start().starts_with("```");
        return (code.then_some(Icon::Code), text);
    }
    let files: Vec<String> = post
        .attached()
        .filter(|item| match item {
            Attached::Stored(name) => crate::post_file::is_file(name),
            Attached::Linked(_) => true,
        })
        .map(|item| item.name())
        .collect();
    match (inline_images(&post.images), files.is_empty()) {
        (0, true) => (None, String::new()),
        (0, false) => (Some(Icon::File), files.join(", ")),
        (count, _) => (Some(Icon::Image), l.tn("quote_images", count)),
    }
}
