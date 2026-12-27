//! スレッドの一覧（左の列の「受信箱」のすぐ下の「スレッド」）の並び。アーカイブしていないすべてのチャンネルの、
//! 返信が 1 つ以上あるスレッドを、最後の返信が新しい順に並べます。
//!
//! 投稿はなめません。チャンネルが覚えたスレッドのまとめ（`ChannelCounts::thread`。窓より前の分は要約）から作るので、
//! 読み込んだ範囲より前のスレッドも出ます。並びは覚えておき、変わったスレッドだけを抜いて差し込みます。
//!
//! - 足した投稿と、最近直した投稿（`Posts::edited_since`）は位置が分かるので、そのスレッドだけを見ます。
//! - 窓より前は、直した返信と、作り直した区切りの中で変わったスレッドだけを見ます（`PrefixCounts::changed_since`）。
//! - どれが変わったか分からないとき（窓を広げた・縮めた、控えがあふれた）は、まとめを全部見比べますが、
//!   行を作り直したり並べ直したりはせず、違ったスレッドだけを差し替えます。
//! - 新しく出たチャンネル（初めて開いたとき・アーカイブから戻したとき）の分だけは、行を全部作ります。
//!
//! 新しい返信・消去・アーカイブと「元に戻す」は、どれも版かチャンネルの並びが変わるので、次に描くときに出ます。
//! 行に出す本文・名前・未読は持たず、見えている行だけを画面が引きます（`TanacodeApp::threads_view`）。

use crate::channel::Channel;
use crate::channel_counts::{ChannelCounts, ThreadFold};
use crate::thread_name::ThreadNames;
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// 最後の返信の時刻と、チャンネル全体の中の位置（同じ秒の返信は、後ろの物を先に並べる）。
type Last = (u64, usize);

/// 1 件ずつ差し替える数の上限。これより多く変わったら、まとめて入れ替えて 1 度だけ並べ直す。
const SPLICE_LIMIT: usize = 64;

/// 一覧の 1 行（スレッド 1 つ）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThreadRow {
    /// チャンネルの ID。
    pub channel: Arc<str>,
    /// スレッドの根の投稿の ID。
    pub root: Arc<str>,
    last: Last,
}

/// 並びに入れてあるチャンネル。
struct Held {
    id: Arc<str>,
    /// 投稿の並びの版・窓より前の要約の版・投稿の数（合わせたときの物）。
    posts: u64,
    prefix: u64,
    total: usize,
    /// 並びに入れてあるスレッドの、最後の返信（行を探すのに使う）。
    threads: HashMap<Arc<str>, Last>,
}

/// 覚えた並び。
#[derive(Default)]
pub(crate) struct ThreadList {
    channels: HashMap<String, Held>,
    rows: Vec<ThreadRow>,
}

impl ThreadList {
    pub(crate) fn rows(&self) -> &[ThreadRow] {
        &self.rows
    }

    /// 行 `row` が（最後の返信も同じまま）今どこにあるか。
    pub(crate) fn position(&self, row: &ThreadRow) -> Option<usize> {
        self.rows
            .binary_search_by(|held| newest_first(held, row))
            .ok()
    }

    /// チャンネルの今の形に合わせます。何も変わっていなければ、版を比べるだけです。並びが変わったら真。
    pub(crate) fn refresh<C: Borrow<Channel>>(&mut self, channels: &[C]) -> bool {
        let open = || {
            let channels = channels.iter().map(Borrow::borrow);
            channels.filter(|channel: &&Channel| !channel.archived)
        };
        let mut changed = false;
        // 無くなった（アーカイブした・消した）チャンネルの行を外す。
        let gone: HashSet<Arc<str>> = self
            .channels
            .values()
            .filter(|held| !open().any(|channel| *channel.id == *held.id))
            .map(|held| held.id.clone())
            .collect();
        if !gone.is_empty() {
            self.channels.retain(|_, held| !gone.contains(&held.id));
            self.rows.retain(|row| !gone.contains(&row.channel));
            changed = true;
        }
        // 差し替えは並んだ行の中を探すので、初めてのチャンネルの行を足す前に済ませる。
        let mut new = Vec::new();
        for channel in open() {
            match self.channels.get_mut(&channel.id) {
                Some(held) => changed |= held.update(channel, &mut self.rows),
                None => new.push(channel),
            }
        }
        // 並べ直すのは、全部のチャンネルの行を足したあとの 1 回だけにする。
        if !new.is_empty() {
            for channel in new {
                let held = Held::new(channel, &mut self.rows);
                self.channels.insert(channel.id.clone(), held);
            }
            self.rows.sort_by(newest_first);
            changed = true;
        }
        changed
    }
}

/// 一覧の行 `rows` に出す投稿（スレッドの根と、最後の返信）のうち、読み込んだ範囲より前の物を、チャンネルごとにまとめて
/// 1 度で読んで覚えます（行ごとに 1 件ずつ読まない）。
pub(crate) fn prefetch_rows<C: Borrow<Channel>>(
    channels: &[C],
    names: &ThreadNames,
    rows: &[ThreadRow],
) {
    for channel in channels.iter().map(Borrow::borrow) {
        if channel.posts.first() == 0 {
            continue;
        }
        let counts = channel.counts();
        let mut wanted: Vec<&str> = Vec::new();
        for row in rows.iter().filter(|row| *row.channel == *channel.id) {
            if names.get(&row.root).is_none() {
                wanted.push(&row.root);
            }
            // 読み込んだ範囲の中の返信は ID を持たない（位置で手元から引ける）。
            wanted.extend(
                counts
                    .thread(&row.root)
                    .and_then(|fold| fold.last.as_ref()?.id.as_deref()),
            );
        }
        if !wanted.is_empty() {
            channel.prefetch_far(wanted);
        }
    }
}

impl Held {
    /// 初めて並びに入れるチャンネル。スレッドの行を全部 `rows` に足します（並べ直すのは呼ぶ側）。
    fn new(channel: &Channel, rows: &mut Vec<ThreadRow>) -> Self {
        let id: Arc<str> = Arc::from(channel.id.as_str());
        let threads: HashMap<Arc<str>, Last> = channel
            .counts()
            .threads()
            .map(|(root, fold)| (Arc::from(root), last_of(fold)))
            .collect();
        rows.extend(threads.iter().map(|(root, last)| ThreadRow {
            channel: id.clone(),
            root: root.clone(),
            last: *last,
        }));
        Self {
            id,
            posts: channel.posts.rev(),
            prefix: channel.prefix.rev(),
            total: channel.posts.total(),
            threads,
        }
    }

    /// 変わったスレッドだけを `rows` で差し替えます。並びが変わったら真。
    fn update(&mut self, channel: &Channel, rows: &mut Vec<ThreadRow>) -> bool {
        let (posts, prefix) = (channel.posts.rev(), channel.prefix.rev());
        if (posts, prefix) == (self.posts, self.prefix) {
            return false;
        }
        let counts = channel.counts();
        let changes: Vec<(Arc<str>, Option<Last>)> = match self.touched(channel) {
            Some(roots) => roots
                .into_iter()
                .filter_map(|root| self.change(root, &counts))
                .collect(),
            None => self.compare(&counts),
        };
        self.posts = posts;
        self.prefix = prefix;
        self.total = channel.posts.total();
        if changes.is_empty() {
            return false;
        }
        let row = |root: &Arc<str>, last: Last| ThreadRow {
            channel: self.id.clone(),
            root: root.clone(),
            last,
        };
        if changes.len() > SPLICE_LIMIT {
            let roots: HashSet<&Arc<str>> = changes.iter().map(|(root, _)| root).collect();
            rows.retain(|held| held.channel != self.id || !roots.contains(&held.root));
            rows.extend(
                changes
                    .iter()
                    .filter_map(|(root, last)| Some(row(root, (*last)?))),
            );
            rows.sort_by(newest_first);
        } else {
            for (root, last) in &changes {
                if let Some(old) = self.threads.get(root)
                    && let Ok(at) = find(rows, &row(root, *old))
                {
                    rows.remove(at);
                }
                if let Some(last) = last {
                    let new = row(root, *last);
                    let at = find(rows, &new).unwrap_or_else(|at| at);
                    rows.insert(at, new);
                }
            }
        }
        for (root, last) in changes {
            match last {
                Some(last) => self.threads.insert(root, last),
                None => self.threads.remove(&root),
            };
        }
        true
    }

    /// 前に合わせてから、返信を足した・直したスレッドの根。どれが変わったか分からなければ `None`。
    fn touched<'a>(&self, channel: &'a Channel) -> Option<HashSet<&'a str>> {
        let far = channel.prefix.changed_since(self.prefix)?;
        let first = channel.posts.first();
        let edited = channel.posts.edited_since(self.posts)?;
        Some(
            edited
                .chain(self.total..channel.posts.total())
                .filter_map(|at| channel.posts.get(at.checked_sub(first)?)?.parent.as_deref())
                .chain(far)
                .collect(),
        )
    }

    /// スレッド `root` の今の最後の返信が、並びに入れてある物と違えば、その根と今の物（無くなったなら `None`）。
    fn change(&self, root: &str, counts: &ChannelCounts) -> Option<(Arc<str>, Option<Last>)> {
        let now = counts
            .thread(root)
            .filter(|fold| fold.count > 0)
            .map(last_of);
        match self.threads.get_key_value(root) {
            Some((_, held)) if Some(*held) == now => None,
            Some((root, _)) => Some((root.clone(), now)),
            None => now.map(|last| (Arc::from(root), Some(last))),
        }
    }

    /// まとめを全部見比べて、違ったスレッドを返します（変わっていない物の根は写さない）。
    fn compare(&self, counts: &ChannelCounts) -> Vec<(Arc<str>, Option<Last>)> {
        let mut kept = 0;
        let mut changes = Vec::new();
        for (root, fold) in counts.threads() {
            match self.threads.get_key_value(root) {
                Some((_, held)) if *held == last_of(fold) => kept += 1,
                Some((root, _)) => {
                    kept += 1;
                    changes.push((root.clone(), Some(last_of(fold))));
                }
                None => changes.push((Arc::from(root), Some(last_of(fold)))),
            }
        }
        // 並びにあるのに、まとめに無いスレッド（返信が無くなった）。
        if kept < self.threads.len() {
            changes.extend(
                self.threads
                    .keys()
                    .filter(|root| counts.thread(root).is_none_or(|fold| fold.count == 0))
                    .map(|root| (root.clone(), None)),
            );
        }
        changes
    }
}

fn last_of(fold: &ThreadFold) -> Last {
    (
        fold.last_at.unwrap_or_default(),
        fold.last.as_ref().map_or(0, |last| last.at),
    )
}

fn find(rows: &[ThreadRow], row: &ThreadRow) -> Result<usize, usize> {
    rows.binary_search_by(|held| newest_first(held, row))
}

/// 最後の返信が新しい順（同じなら、位置の後ろ → 根 → チャンネルの ID の順。描くたびに入れ替わらず、行の場所が 1 つに
/// 決まるように）。
fn newest_first(a: &ThreadRow, b: &ThreadRow) -> Ordering {
    b.last
        .cmp(&a.last)
        .then_with(|| a.root.cmp(&b.root))
        .then_with(|| a.channel.cmp(&b.channel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{Member, Post, Posts};

    fn post(id: &str, parent: Option<&str>, at: u64) -> Post {
        Post {
            id: id.to_owned(),
            author: Member::User,
            text: id.to_owned(),
            created_at: at,
            parent: parent.map(str::to_owned),
            mentions: Vec::new(),
            quiet: Vec::new(),
            reactions: Vec::new(),
            edited_at: None,
            deleted_at: None,
            images: Vec::new(),
            files: Vec::new(),
            card: None,
            quote: None,
        }
    }

    fn channel(name: &str, posts: Vec<Post>) -> Channel {
        let mut channel = Channel::new(name.to_owned(), "m".to_owned());
        channel.id = name.to_owned();
        channel.posts = Posts::from(posts);
        channel
    }

    fn roots(list: &ThreadList) -> Vec<&str> {
        list.rows().iter().map(|row| &*row.root).collect()
    }

    fn delete(channel: &mut Channel, id: &str) {
        channel.posts.update(
            |post| post.id == id,
            |post| {
                post.deleted_at = Some(40);
                true
            },
        );
    }

    #[test]
    fn 最後の返信が新しい順に並べ_返信が来れば上へ_消えれば下がるか外れる() {
        let mut channels = vec![
            channel(
                "a",
                vec![
                    post("a1", None, 1),
                    post("a2", None, 2),
                    post("a3", None, 3),
                    post("r1", Some("a1"), 10),
                    post("r2", Some("a2"), 30),
                ],
            ),
            channel("b", vec![post("b1", None, 1), post("s1", Some("b1"), 20)]),
        ];
        let mut list = ThreadList::default();
        assert!(list.refresh(&channels));
        // 返信の無い a3 は出さない
        assert_eq!(roots(&list), ["a2", "b1", "a1"]);
        assert!(!list.refresh(&channels));
        // 新しい返信が来ると上に移る（同じ秒なら、後ろの返信が先）
        channels[0].posts.push(post("r3", Some("a3"), 30));
        assert!(list.refresh(&channels));
        assert_eq!(roots(&list), ["a3", "a2", "b1", "a1"]);
        // 返信を消すと、残った返信の順に戻り、無くなれば外れる
        delete(&mut channels[0], "r2");
        delete(&mut channels[0], "r1");
        assert!(list.refresh(&channels));
        assert_eq!(roots(&list), ["a3", "b1"]);
        // アーカイブすると外れ、戻すとまた出る
        channels[0].archived = true;
        assert!(list.refresh(&channels));
        assert_eq!(roots(&list), ["b1"]);
        channels[0].archived = false;
        assert!(list.refresh(&channels));
        assert_eq!(roots(&list), ["a3", "b1"]);
    }

    #[test]
    fn 差し替えた並びは_いつも初めから作った並びと同じ() {
        let mut channels = vec![
            channel("a", crate::channel_summary::tests::mixed(900)),
            channel(
                "b",
                vec![post("b1", None, 1), post("s1", Some("b1"), 1_500)],
            ),
        ];
        let mut list = ThreadList::default();
        list.refresh(&channels);
        let check = |list: &mut ThreadList, channels: &[Channel], step: &str| {
            list.refresh(channels);
            let mut fresh = ThreadList::default();
            fresh.refresh(channels);
            assert_eq!(list.rows(), fresh.rows(), "{step}");
            for (at, row) in list.rows().iter().enumerate() {
                assert_eq!(list.position(row), Some(at), "{step}");
            }
        };
        // 直しと足しを混ぜる（足す・消す・本文だけ直す・まとめて）
        for n in 0..40usize {
            let root = format!("p-{}", n * 7);
            channels[0]
                .posts
                .push(post(&format!("new-{n}"), Some(&root), 2_000 + n as u64 / 3));
            if n % 3 == 0 {
                delete(&mut channels[0], &format!("p-{}", 800 + n));
            }
            if n % 4 == 0 {
                delete(&mut channels[0], &format!("new-{n}"));
            }
            check(&mut list, &channels, &format!("{n} 回目"));
        }
        // 覚えておく数より多く直す（全部を見比べる道と、まとめて入れ替える道）
        channels[0].posts.update_each(
            |_| true,
            |post| {
                let hit = post.parent.is_some() && post.created_at % 2 == 0 && !post.deleted();
                if hit {
                    post.deleted_at = Some(9_000);
                }
                hit
            },
        );
        check(&mut list, &channels, "まとめて消す");
        // 窓を縮めても、並びは変わらない
        let chunks = channels[0].posts.items()[..600]
            .chunks(crate::channel_summary::SUMMARY_CHUNK)
            .enumerate()
            .map(|(index, posts)| {
                crate::channel_summary::ChunkCounts::scan(
                    index * crate::channel_summary::SUMMARY_CHUNK,
                    posts,
                )
            })
            .collect();
        channels[0].shrink(600, chunks);
        assert!(!list.refresh(&channels));
        check(&mut list, &channels, "窓を縮める");
    }

    #[test]
    fn スタンプや本文を直しただけなら_並びは変わらない() {
        let mut channels = vec![channel(
            "a",
            vec![post("a1", None, 1), post("r1", Some("a1"), 10)],
        )];
        let mut list = ThreadList::default();
        list.refresh(&channels);
        channels[0].posts.update(
            |post| post.id == "r1",
            |post| {
                post.text = "直した".to_owned();
                true
            },
        );
        assert!(!list.refresh(&channels));
        channels[0].posts.push(post("a2", None, 20));
        assert!(!list.refresh(&channels));
        assert_eq!(roots(&list), ["a1"]);
    }
}
