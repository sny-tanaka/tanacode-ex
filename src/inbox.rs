//! 受信箱。人に向いた物を 1 か所に並べます。
//!
//! - あなたの対応待ち: 人が答えるのを待っている物すべて。チャンネルの投稿の答えていないカード（許可・計画・質問）と、
//!   エージェントの会話で待っている物（1 対 1 の会話の許可・計画・質問、子エージェントの物、MCP のログイン・キー・
//!   質問、ブラウザでの操作の頼み）。エージェントの側の判定は画面の正本（`Agent::waits_for_human`）を使い、ここでは
//!   持ちません（画面が `agent_await` で渡す）。アーカイブしたエージェントの物は入れません。
//! - 人へのメンション。
//! - 人の投稿にエージェントが付けたスタンプ（アプリが自動で付ける既読は入れない）。
//!
//! 表は持ちません。どれも描くたびに集めますが、全部の投稿はなめず、チャンネルが覚えた位置（`Channel::counts`）
//! だけを見ます。メンションの未読は既読の位置（`channel::ReadMarks`）で決めます。押すとその
//! 場所（チャンネルかスレッドのその投稿、エージェントの会話）を開くので、そこで読めば既読が進み、未読も消えます。
//! スタンプには付いた時刻と既読の印が無いので、時刻は付いた投稿の時刻を出し、未読にはせず「すべて」にだけ出します。

use crate::channel::{Channel, Member, Post};
use std::borrow::Borrow;

/// 受信箱の 1 件の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// あなたの対応待ち（答えるまで、いつも未読）。並びでは上に固める。
    Await,
    /// あなたへのメンション。
    Mention,
    /// あなたの投稿に付いたスタンプ（エージェントが付けたもの）。
    Stamp,
}

/// 押したときに開く所。
#[derive(Clone, Debug, PartialEq, Hash)]
pub(crate) enum Place {
    /// チャンネルの投稿（`root` はスレッドの根。チャンネル直下なら `None`）。
    Post {
        channel: String,
        root: Option<String>,
        post: String,
    },
    /// エージェント（保存用 ID）の会話。対応待ちのカードは会話の下にある。
    Agent(String),
}

/// 受信箱に並べる 1 件。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub kind: Kind,
    pub place: Place,
    /// 書いた人（スタンプなら、付けた人の最初の 1 人。エージェントの対応待ちなら、そのエージェント）。
    pub from: Member,
    /// 本文（スタンプなら、付いた投稿の本文。エージェントの対応待ちなら、画面が決めた待っている物の説明）。
    pub text: String,
    /// スタンプの名前（スタンプのときだけ）。
    pub stamp: Option<String>,
    /// 時刻（投稿の時刻。スタンプは付いた投稿の時刻）。エージェントの対応待ちは時刻を持たない。
    pub at: Option<u64>,
    /// まだ読んでいない（対応待ちは答えるまでいつも真、スタンプはいつも偽）。
    pub unread: bool,
    /// 窓より前の投稿で、本文をまだ読んでいる（裏の糸）。行は隠さず、読み込み中で出す（書いた人・本文・時刻は
    /// まだ分からない）。
    pub loading: bool,
}

impl Item {
    /// エージェントの会話で人の答えを待っている物（画面が `waits_for_human` で決めて渡す）。
    pub(crate) fn agent_await(key: &str, text: String) -> Self {
        Self {
            kind: Kind::Await,
            place: Place::Agent(key.to_owned()),
            from: Member::Agent(key.to_owned()),
            text,
            stamp: None,
            at: None,
            unread: true,
            loading: false,
        }
    }
}

/// 見せ方（「未読だけ」か「すべて」か、人が印を付けた「後で」（`crate::saved`））。保存しない表示の切り替えです。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Filter {
    #[default]
    Unread,
    All,
    /// 後で見る投稿（集めた物ではなく、`crate::saved` の印を並べる）。
    Saved,
}

impl Filter {
    pub(crate) fn shows(self, item: &Item) -> bool {
        match self {
            Self::Unread => item.unread,
            Self::All => true,
            Self::Saved => false,
        }
    }
}

/// チャンネルの投稿に付いたカードが人の答えを待っているなら、カードを出したエージェント（保存用 ID）。
pub(crate) fn waiting_card(post: &crate::channel::Post) -> Option<&str> {
    post.card
        .as_ref()
        .filter(|card| card.waits_for_human())
        .map(|card| card.agent.as_str())
}

/// 並びの鍵: 対応待ちを先に、その中とほかは新しい順（時刻の無いエージェントの対応待ちをいちばん上）。
/// 読み込み中の行（時刻がまだ分からない、窓より前の投稿）は、その組の下に置きます（窓より前は古いので）。
fn order(a: &Item, b: &Item) -> std::cmp::Ordering {
    let group = |item: &Item| item.kind == Kind::Await;
    let at = |item: &Item| item.at.unwrap_or(u64::MAX);
    group(b)
        .cmp(&group(a))
        .then(a.loading.cmp(&b.loading))
        .then(at(b).cmp(&at(a)))
}

/// 受信箱の行の本文を、画面の糸のまとめ読みで 1 度に読む件数の上限（チャンネルごと）。超えたら裏の糸で読みます。
pub(crate) const INBOX_BATCH_LIMIT: usize = 100;

/// 受信箱の行の投稿の本文の引き当て。
enum Body<'a> {
    Post(&'a Post),
    /// 窓より前で、本文をまだ読んでいる（行は読み込み中で出す）。
    Loading,
    /// 無い（消えた・読めない）。行は出さない。
    Gone,
}

/// 集めた受信箱の行と、裏の糸で読む本文（チャンネルの ID と、窓より前の投稿の ID）。
pub(crate) struct Collected {
    pub items: Vec<Item>,
    /// 件数が `INBOX_BATCH_LIMIT` を超え、画面の糸では読まない本文。画面は、これを裏の糸に頼みます
    /// （`Core::send_inbox_bodies`）。
    pub wanted: Vec<(String, Vec<String>)>,
}

/// アーカイブしていないチャンネルから集め、エージェントの対応待ち（`agent_awaits`）と合わせて並べます。
/// 並びは、対応待ちが先（時刻の無いエージェントの物をいちばん上）、ほかは新しい順です（テストで行だけを見る）。
#[cfg(test)]
pub(crate) fn collect(
    channels: &[Channel],
    live: &dyn Fn(&str) -> bool,
    agent_awaits: Vec<Item>,
) -> Vec<Item> {
    collect_all(channels, live, agent_awaits).items
}

/// `collect` と同じに集め、裏の糸で読む本文も返します（受信箱を描く道。窓より前の覚えは 1 度だけ引く）。
pub(crate) fn collect_all<C: Borrow<Channel>>(
    channels: &[C],
    live: &dyn Fn(&str) -> bool,
    agent_awaits: Vec<Item>,
) -> Collected {
    let mut items = agent_awaits;
    let mut wanted = Vec::new();
    let open = channels.iter().map(Borrow::borrow);
    for channel in open.filter(|channel: &&Channel| !channel.archived) {
        // 全部の投稿はなめず、覚えた位置（対応待ち・メンション・スタンプの付いた投稿）だけを見る。
        let counts = channel.counts();
        // 位置は全体の位置。窓の中の投稿は手元から、窓より前の投稿は読む口の覚えから引く（覚えは、チャンネルごとに
        // 1 度の鍵でまとめて引く）。まだ覚えていない物が `INBOX_BATCH_LIMIT` 件までなら、覚えのまとめ読みで 1 度に
        // 読む。超えたら、ここでは読まず、裏の糸で読む（読み終えるまで、その行は隠さず読み込み中で出す）。
        let first = channel.posts.first();
        let far_spots: Vec<&crate::channel_summary::Spot> = counts
            .stamped()
            .map(|(spot, _)| spot)
            .chain(counts.awaits().map(|(spot, _)| spot))
            .chain(counts.mentions())
            .filter(|spot| spot.at < first)
            .collect();
        let mut known = channel
            .archive
            .peek_all(&channel.id, far_spots.iter().map(|spot| spot.id.as_str()));
        let unknown: Vec<&str> = far_spots
            .iter()
            .filter(|spot| !known.contains_key(&spot.id))
            .map(|spot| spot.id.as_str())
            .collect();
        // 読み直しを待っている間は、読まず・頼まない（読み直しの時刻に描き直す）。
        if !unknown.is_empty() && !channel.archive.waiting() {
            if unknown.len() <= INBOX_BATCH_LIMIT {
                channel
                    .archive
                    .prefetch(&channel.id, unknown.iter().copied());
                known = channel
                    .archive
                    .peek_all(&channel.id, far_spots.iter().map(|spot| spot.id.as_str()));
            } else {
                wanted.push((
                    channel.id.clone(),
                    unknown.iter().map(|id| (*id).to_owned()).collect(),
                ));
            }
        }
        let body = |spot: &crate::channel_summary::Spot| -> Body<'_> {
            match spot.at.checked_sub(first) {
                Some(index) => {
                    (channel.posts.get(index)).map_or(Body::Gone, |post| Body::Post(post))
                }
                None => match known.get(&spot.id) {
                    Some(Some(post)) => Body::Post(post),
                    Some(None) => Body::Gone,
                    // 読み直しを待っている間（読めなかった）は、前と同じく行を出さない。
                    None if channel.archive.waiting() => Body::Gone,
                    None => Body::Loading,
                },
            }
        };
        // 時刻が同じ物の並びを前と同じにするため、チャンネルの中では投稿の並びの順に置いてから並べる。
        let mut found: Vec<(usize, Item)> = Vec::new();
        let item = |post: &Post, kind, from: &Member, stamp: Option<&str>, unread| Item {
            kind,
            place: Place::Post {
                channel: channel.id.clone(),
                root: post.parent.clone(),
                post: post.id.clone(),
            },
            from: from.clone(),
            text: post.text.clone(),
            stamp: stamp.map(str::to_owned),
            at: Some(post.created_at),
            unread,
            loading: false,
        };
        // 本文を読んでいる行（書いた人・本文・時刻はまだ分からない。場所と種類と未読は、位置から分かる）。
        let loading = |spot: &crate::channel_summary::Spot, kind, unread| Item {
            kind,
            place: Place::Post {
                channel: channel.id.clone(),
                root: spot.root.clone(),
                post: spot.id.clone(),
            },
            from: Member::User,
            text: String::new(),
            stamp: None,
            at: None,
            unread,
            loading: true,
        };
        for (spot, rows) in counts.stamped() {
            let post = match body(spot) {
                Body::Post(post) => post,
                // 読み終えたときと同じ行の数（付いたスタンプの種類ごとに 1 行）で出す（読み終えても並びが動かない）。
                Body::Loading => {
                    for _ in 0..*rows {
                        found.push((spot.at, loading(spot, Kind::Stamp, false)));
                    }
                    continue;
                }
                Body::Gone => continue,
            };
            // エージェントが付けたスタンプだけ（自分で付けたものと既読は知らせない）。
            for reaction in &post.reactions {
                if let Some(from) = reaction.news_from() {
                    let stamp = item(post, Kind::Stamp, from, Some(&reaction.stamp), false);
                    found.push((spot.at, stamp));
                }
            }
        }
        for (spot, agent) in counts.awaits() {
            // アーカイブしたエージェントの答えていないカードは出さない。
            if !live(agent) {
                continue;
            }
            match body(spot) {
                Body::Post(post) => {
                    found.push((spot.at, item(post, Kind::Await, &post.author, None, true)));
                }
                Body::Loading => found.push((spot.at, loading(spot, Kind::Await, true))),
                Body::Gone => {}
            }
        }
        for spot in counts.mentions() {
            match body(spot) {
                Body::Post(post) => {
                    let unread = counts.tally.is_unread(spot.at, post);
                    found.push((
                        spot.at,
                        item(post, Kind::Mention, &post.author, None, unread),
                    ));
                }
                Body::Loading => {
                    let unread = counts.tally.is_unread_at(spot.at, spot.root.as_deref());
                    found.push((spot.at, loading(spot, Kind::Mention, unread)));
                }
                Body::Gone => {}
            }
        }
        found.sort_by_key(|(index, _)| *index);
        items.extend(found.into_iter().map(|(_, item)| item));
    }
    items.sort_by(order);
    Collected { items, wanted }
}

/// 受信箱の行の本文のうち、裏の糸で読む物（テストで、受信箱を描かずに頼むため）。
#[cfg(test)]
pub(crate) fn far_wanted(channels: &[Channel]) -> Vec<(String, Vec<String>)> {
    collect_all(channels, &|_| true, Vec::new()).wanted
}

/// 一覧の左の「受信箱」の行に出す数。対応待ちがあればその数（`WARN`）、無ければ未読のメンションの数（`BLUE`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub awaits: usize,
    pub mentions: usize,
}

/// `collect` と同じ決まりで数だけを数えます（一覧の行は描くたびに呼ぶので、本文を写さない）。
/// 全部の投稿はなめず、チャンネルごとに覚えた位置（`Channel::counts`）だけを見ます。
/// `agent_awaits` は人の答えを待っているエージェントの数（アーカイブしていないもの）。
pub(crate) fn counts<C: Borrow<Channel>>(
    channels: &[C],
    live: &dyn Fn(&str) -> bool,
    agent_awaits: usize,
) -> Counts {
    let mut counts = Counts {
        awaits: agent_awaits,
        mentions: 0,
    };
    let open = channels.iter().map(Borrow::borrow);
    for channel in open.filter(|channel: &&Channel| !channel.archived) {
        let found = channel.counts();
        counts.awaits += found.awaits().filter(|(_, agent)| live(agent)).count();
        // 投稿は読まず、位置と場所と印で決める（毎フレームの道）。
        counts.mentions += found.unread_mentions();
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::ReadPlace;

    /// 投稿が未読か。新しい作り（`ChannelCounts`・`UnreadTally`）を使わず、場所の未読の投稿を並べ直す
    /// `unread_posts` の集合に入っているかで決める（新しい側の誤りを、同じ作りで見逃さないため）。
    fn unread_by_scan(channel: &Channel, post: &Post) -> bool {
        channel
            .unread_posts(ReadPlace::of(post.parent.as_deref()))
            .iter()
            .any(|unread| unread.id == post.id)
    }

    /// 前の数え方（描くたびに全部の投稿をなめる）。覚えた物から数えた結果と突き合わせる。
    /// 新しい作りは使わない（既読は `unread_by_scan` で決める）。
    pub(crate) fn collect_by_scan(
        channels: &[Channel],
        live: &dyn Fn(&str) -> bool,
        agent_awaits: Vec<Item>,
    ) -> Vec<Item> {
        let mut items = agent_awaits;
        for channel in channels.iter().filter(|channel| !channel.archived) {
            for post in channel.posts.iter() {
                if post.deleted() {
                    continue;
                }
                let item = |kind, from: &Member, stamp: Option<&str>, unread| Item {
                    kind,
                    place: Place::Post {
                        channel: channel.id.clone(),
                        root: post.parent.clone(),
                        post: post.id.clone(),
                    },
                    from: from.clone(),
                    text: post.text.clone(),
                    stamp: stamp.map(str::to_owned),
                    at: Some(post.created_at),
                    unread,
                    loading: false,
                };
                if post.author == Member::User {
                    for reaction in &post.reactions {
                        if reaction.stamp == crate::stamp::SEEN {
                            continue;
                        }
                        if let Some(from) = reaction.by.iter().find(|by| **by != Member::User) {
                            items.push(item(Kind::Stamp, from, Some(&reaction.stamp), false));
                        }
                    }
                    continue;
                }
                if let Some(agent) = waiting_card(post) {
                    if live(agent) {
                        items.push(item(Kind::Await, &post.author, None, true));
                    }
                } else if post.mentions.contains(&Member::User) {
                    let unread = unread_by_scan(channel, post);
                    items.push(item(Kind::Mention, &post.author, None, unread));
                }
            }
        }
        items.sort_by(order);
        items
    }

    /// 前の数え方の `counts`（全部の投稿をなめる。新しい作りは使わない）。
    pub(crate) fn counts_by_scan(
        channels: &[Channel],
        live: &dyn Fn(&str) -> bool,
        agent_awaits: usize,
    ) -> Counts {
        let mut counts = Counts {
            awaits: agent_awaits,
            mentions: 0,
        };
        for channel in channels.iter().filter(|channel| !channel.archived) {
            for post in channel.posts.iter() {
                if post.deleted() || post.author == Member::User {
                    continue;
                }
                if let Some(agent) = waiting_card(post) {
                    if live(agent) {
                        counts.awaits += 1;
                    }
                } else if post.mentions.contains(&Member::User) && unread_by_scan(channel, post) {
                    counts.mentions += 1;
                }
            }
        }
        counts
    }

    fn agent() -> Member {
        Member::Agent("s-a".to_owned())
    }

    fn card(agent: &str) -> crate::card::Card {
        crate::card::Card {
            to_master: false,
            agent: agent.to_owned(),
            label: String::new(),
            origin: None,
            kind: crate::card::CardKind::Question {
                questions: Vec::new(),
            },
            answered: None,
        }
    }

    fn all_live(_: &str) -> bool {
        true
    }

    fn counts_of(channels: &[Channel], live: &dyn Fn(&str) -> bool, agents: usize) -> Counts {
        let found = counts(channels, live, agents);
        // 覚えた物から数えた数は、前の数え方（全部なめる）と同じ
        assert_eq!(found, counts_by_scan(channels, live, agents));
        found
    }

    /// 決まった種から決まった並びを出す、小さな乱数（テストを毎回同じにする）。
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) as usize) % sides.max(1)
        }
    }

    /// 覚えた物（`Channel::counts` と、それから作る受信箱）が、全部なめて数え直した物と同じか。
    fn assert_same_as_scan(channels: &[Channel], live: &dyn Fn(&str) -> bool, step: &str) {
        assert_eq!(
            counts(channels, live, 0),
            counts_by_scan(channels, live, 0),
            "{step}"
        );
        assert_eq!(
            collect(channels, live, Vec::new()),
            collect_by_scan(channels, live, Vec::new()),
            "{step}"
        );
        for channel in channels {
            let cached = channel.counts();
            let scanned = crate::channel::ChannelCounts::scan(&channel.posts, &channel.read);
            assert_eq!(*cached, scanned, "{step}");
            // 投稿ごとの未読（受信箱のメンションの既読・未読）は、`unread_posts` の集合と同じ
            for (index, post) in channel.posts.iter().enumerate() {
                assert_eq!(
                    cached.tally.is_unread(index, post),
                    unread_by_scan(channel, post),
                    "{step} post {index}"
                );
            }
            // 場所ごとの未読は、別の数え方（`unread_posts`。場所の投稿を並べ直して数える）とも同じ
            let mut places = vec![ReadPlace::Top];
            let roots: Vec<String> = channel
                .posts
                .iter()
                .filter_map(|post| post.parent.clone())
                .collect();
            places.extend(roots.iter().map(|root| ReadPlace::Thread(root)));
            for place in places {
                let root = match place {
                    ReadPlace::Top => None,
                    ReadPlace::Thread(root) => Some(root),
                };
                let unread = cached.tally.place(root);
                assert_eq!(
                    unread.posts,
                    channel.unread_posts(place).len(),
                    "{step} {place:?}"
                );
                assert_eq!(
                    unread.mentions,
                    channel.unread_mentions(place),
                    "{step} {place:?}"
                );
                if let Some(root) = root {
                    assert_eq!(
                        cached.tally.participates(root),
                        channel.participates(root),
                        "{step} {root}"
                    );
                }
            }
        }
    }

    #[test]
    fn 覚えた未読と受信箱は_どんな操作の並びのあとも_全部なめて数えた物と同じ() {
        // アーカイブしたエージェント（`s-gone` は初めから、`s-a` は操作で出入りする）。
        let gone = std::cell::RefCell::new(std::collections::HashSet::from(["s-gone".to_owned()]));
        let live = |agent: &str| !gone.borrow().contains(agent);
        for seed in 0..60 {
            gone.borrow_mut().remove("s-a");
            let mut dice = Dice(seed);
            let mut channels = vec![
                Channel::new("a".to_owned(), "s-a".to_owned()),
                Channel::new("b".to_owned(), "s-b".to_owned()),
            ];
            for step in 0..80 {
                let which = dice.roll(channels.len());
                let channel = &mut channels[which];
                let ids: Vec<String> = channel.posts.iter().map(|post| post.id.clone()).collect();
                let pick = |dice: &mut Dice| ids.get(dice.roll(ids.len())).cloned();
                let roots: Vec<String> = channel
                    .posts
                    .iter()
                    .filter(|post| post.parent.is_none())
                    .map(|post| post.id.clone())
                    .collect();
                let root = |dice: &mut Dice| {
                    (dice.roll(2) == 0)
                        .then(|| roots.get(dice.roll(roots.len())).cloned())
                        .flatten()
                };
                let mention = |dice: &mut Dice| {
                    if dice.roll(3) == 0 {
                        vec![Member::User]
                    } else {
                        Vec::new()
                    }
                };
                let op = dice.roll(16);
                match op {
                    // エージェントか人が、チャンネル直下かスレッドに書く
                    0..=2 => {
                        let parent = root(&mut dice);
                        let mentions = mention(&mut dice);
                        channel.post(agent(), "x".to_owned(), parent, mentions);
                    }
                    3 => {
                        let parent = root(&mut dice);
                        channel.post(Member::User, "y".to_owned(), parent, Vec::new());
                    }
                    // 答えを待つカード（アーカイブしたエージェントの物も）
                    4 => {
                        let parent = root(&mut dice);
                        let who = ["s-a", "s-gone"][dice.roll(2)];
                        channel.post_card(agent(), "?".to_owned(), parent, Vec::new(), card(who));
                    }
                    // カードに答える（並びを直に書き換える）
                    5 => {
                        let waiting: Vec<usize> = (0..channel.posts.len())
                            .filter(|&index| waiting_card(&channel.posts[index]).is_some())
                            .collect();
                        if let Some(&index) = waiting.get(dice.roll(waiting.len())) {
                            channel.posts[index].card.as_mut().unwrap().answered =
                                Some(crate::card::CardAnswer {
                                    at: 1,
                                    text: String::new(),
                                    answers: Vec::new(),
                                    declined: false,
                                    closed: false,
                                    delivered: None,
                                    reason: None,
                                    by_master: false,
                                });
                        }
                    }
                    // 書き手が消す・直す
                    6 => {
                        if let Some(id) = pick(&mut dice) {
                            let by = channel.find(&id).unwrap().author.clone();
                            let _ = channel.delete(&id, &by);
                        }
                    }
                    7 => {
                        if let Some(id) = pick(&mut dice) {
                            let by = channel.find(&id).unwrap().author.clone();
                            let _ = channel.edit(&id, &by, format!("edited {step}"));
                        }
                    }
                    // エージェントがスタンプを付ける・外す
                    8 => {
                        if let Some(id) = pick(&mut dice) {
                            let on = dice.roll(3) != 0;
                            channel.react(&id, "eyes", &agent(), on);
                        }
                    }
                    // 読む（チャンネル直下かスレッド）
                    9 => {
                        let place = match roots.get(dice.roll(roots.len())) {
                            Some(root) if dice.roll(2) == 0 => ReadPlace::Thread(root),
                            _ => ReadPlace::Top,
                        };
                        channel.mark_read(place);
                    }
                    // 印を、途中の投稿か見つからない投稿に動かす
                    10 => {
                        let to = pick(&mut dice).unwrap_or_else(|| "gone".to_owned());
                        match roots.get(dice.roll(roots.len())) {
                            Some(root) if dice.roll(2) == 0 => {
                                channel.read.set(ReadPlace::Thread(root), to);
                            }
                            _ => channel.read.set(ReadPlace::Top, to),
                        }
                    }
                    // 印を丸ごと入れ替える（保存から読み直したときなど）
                    11 => channel.read = crate::channel::ReadMarks::default(),
                    // チャンネルを複製して置き換える（覚えも写る）。複製したあと、元と複製の両方に足す
                    12 => {
                        let mut copy = channel.clone();
                        channel.post(agent(), "orig".to_owned(), None, vec![Member::User]);
                        copy.post(Member::User, "copy".to_owned(), None, Vec::new());
                        if dice.roll(2) == 0 {
                            *channel = copy;
                        }
                    }
                    // チャンネルをアーカイブする・戻す
                    13 => channel.archived = !channel.archived,
                    // エージェントをアーカイブする・戻す（答えを待つカードを数えるかが変わる）
                    14 => {
                        let mut gone = gone.borrow_mut();
                        if !gone.remove("s-a") {
                            gone.insert("s-a".to_owned());
                        }
                    }
                    // 投稿の並びを丸ごと入れ替える（1 件抜いた並びにする）
                    _ => {
                        let skip = dice.roll(channel.posts.len() + 1);
                        channel.posts = crate::channel::Posts::from(
                            channel
                                .posts
                                .iter()
                                .enumerate()
                                .filter(|(index, _)| *index != skip)
                                .map(|(_, post)| post.clone())
                                .collect::<Vec<_>>(),
                        );
                    }
                }
                assert_same_as_scan(
                    &channels,
                    &live,
                    &format!("seed {seed} step {step} op {op}"),
                );
            }
        }
    }

    #[test]
    fn 足しただけなら_数え直さずに足した分だけ数え足す() {
        use crate::channel_counts::SCANS;
        let scans = || SCANS.with(std::cell::Cell::get);
        let mut channel = Channel::new("a".to_owned(), "s-a".to_owned());
        let root = channel.post(agent(), "x".to_owned(), None, vec![Member::User]);
        channel.counts();
        let before = scans();
        // 足す（投稿・返信・カード）だけなら、頭から数え直さない
        channel.post(agent(), "y".to_owned(), Some(root.clone()), Vec::new());
        channel.post_card(agent(), "?".to_owned(), None, Vec::new(), card("s-a"));
        let counts = channel.counts();
        assert_eq!(scans(), before);
        assert_eq!(counts.awaits().count(), 1);
        assert_eq!(counts.thread(&root).map(|thread| thread.count), Some(1));
        // 何も変えなければ、同じ物を返す
        assert!(std::sync::Arc::ptr_eq(&counts, &channel.counts()));
        // 読む（印が動く）と数え直す
        channel.mark_read(ReadPlace::Top);
        channel.counts();
        assert_eq!(scans(), before + 1);
        // 足したこと以外（消す）でも数え直す
        channel.delete(&root, &agent()).unwrap();
        channel.counts();
        assert_eq!(scans(), before + 2);
    }

    #[test]
    fn 対応待ちを上に_メンションとスタンプを新しい順に集め_読んだメンションは未読にしない() {
        let mut channel = Channel::new("general".to_owned(), "s-master".to_owned());
        let mine = channel.post(Member::User, "頼みます".to_owned(), None, vec![]);
        channel.react(&mine, "LGTM", &agent(), true);
        // 自分で付けたスタンプは知らせない
        channel.react(&mine, "No", &Member::User, true);
        // エージェントの既読は並べない
        channel.react(&mine, crate::stamp::SEEN, &agent(), true);
        let old = channel.post(
            agent(),
            "@user 前の報告".to_owned(),
            None,
            vec![Member::User],
        );
        channel.mark_read(ReadPlace::Top);
        let reply = channel.post(
            agent(),
            "@user 見て".to_owned(),
            Some(mine.clone()),
            vec![Member::User],
        );
        // メンションの無い投稿と、消したメンションは入れない
        channel.post(agent(), "メモ".to_owned(), None, vec![]);
        let gone = channel.post(
            agent(),
            "@user 取り消し".to_owned(),
            None,
            vec![Member::User],
        );
        channel.delete(&gone, &agent()).unwrap();
        let waiting = channel.post_card(
            agent(),
            "@user 計画です".to_owned(),
            None,
            vec![Member::User],
            card("s-a"),
        );
        for (at, post) in channel.posts.iter_mut().enumerate() {
            post.created_at = at as u64;
        }
        // 1 対 1 の会話で待っているエージェント（時刻を持たないので、対応待ちのいちばん上）
        let solo = Item::agent_await("s-solo", "許可を待っています".to_owned());
        let items = collect(
            std::slice::from_ref(&channel),
            &all_live,
            vec![solo.clone()],
        );
        let post_of = |item: &Item| match &item.place {
            Place::Post { post, .. } => post.clone(),
            Place::Agent(key) => key.clone(),
        };
        let order: Vec<(Kind, String, bool)> = items
            .iter()
            .map(|item| (item.kind, post_of(item), item.unread))
            .collect();
        assert_eq!(
            order,
            [
                (Kind::Await, "s-solo".to_owned(), true),
                (Kind::Await, waiting.clone(), true),
                (Kind::Mention, reply.clone(), true),
                (Kind::Mention, old.clone(), false),
                (Kind::Stamp, mine.clone(), false),
            ]
        );
        assert_eq!(items[0], solo);
        // スレッドの返信は、根を開いてその投稿へ送る
        assert_eq!(
            items[2].place,
            Place::Post {
                channel: channel.id.clone(),
                root: Some(mine.clone()),
                post: reply.clone()
            }
        );
        assert_eq!(items[4].stamp.as_deref(), Some("LGTM"));
        assert_eq!(items[4].from, agent());
        // 数は集めた物とそろう
        assert_eq!(
            counts_of(std::slice::from_ref(&channel), &all_live, 1),
            Counts {
                awaits: 2,
                mentions: 1
            }
        );
        // 「未読だけ」は対応待ちと未読のメンションだけ
        let unread: Vec<Kind> = items
            .iter()
            .filter(|item| Filter::Unread.shows(item))
            .map(|item| item.kind)
            .collect();
        assert_eq!(unread, [Kind::Await, Kind::Await, Kind::Mention]);
        // スレッドを読むと、メンションも読んだことになる
        channel.mark_read(ReadPlace::Thread(&mine));
        assert_eq!(
            counts_of(std::slice::from_ref(&channel), &all_live, 0).mentions,
            0
        );
        assert!(
            !collect(std::slice::from_ref(&channel), &all_live, Vec::new())
                .iter()
                .any(|item| item.kind == Kind::Mention && item.unread)
        );
        // アーカイブしたチャンネルからは集めない
        channel.archived = true;
        assert!(collect(&[channel], &all_live, Vec::new()).is_empty());
    }

    #[test]
    fn アーカイブしたエージェントの答えていないカードは_対応待ちにも数にも入れない() {
        let mut channel = Channel::new("general".to_owned(), "s-master".to_owned());
        channel.post_card(
            Member::Agent("s-gone".to_owned()),
            "@user 許可を".to_owned(),
            None,
            vec![Member::User],
            card("s-gone"),
        );
        let live = |key: &str| key != "s-gone";
        let channels = std::slice::from_ref(&channel);
        assert!(collect(channels, &live, Vec::new()).is_empty());
        assert_eq!(counts_of(channels, &live, 0), Counts::default());
        // 生きていれば入る
        assert_eq!(counts_of(channels, &all_live, 0).awaits, 1);
    }
}
