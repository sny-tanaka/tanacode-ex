//! チャンネルの投稿の並び（[`Posts`]）と、そこから数える物の覚え（[`ChannelCounts`]）。
//!
//! 未読の数・受信箱・スレッドのまとめは、描くたびに全部の投稿をなめずに済むよう、チャンネルごとに 1 度数えた結果を
//! 覚え、次のように直します。
//!
//! - 投稿の並びは [`Posts`] で持ち、足す・直す・消すと版（`rev`）が進みます。足すだけなら「土台の版」（`base`）は
//!   そのままで、足したこと以外（直す・消す・並べ替える）をすると土台の版も進みます。並びを直に書き換える道は
//!   無いので（`Vec` を渡さない）、どこで直しても版は必ず進みます。
//! - 既読の印（`ReadMarks`）も、動かすと版が進みます。
//! - 覚えた物を直すのは [`crate::channel::Channel::counts`] の 1 か所だけです。版が同じならそのまま返し、
//!   足しただけなら足した分だけを数え足し、それ以外は数え直します。
//!
//! 版はアプリ全体で 1 つの数から取るので、並びや印を丸ごと入れ替えても、前の版と重なりません。

use crate::channel::{Member, PlaceUnread, Post, ReadMarks, Unread, UnreadTally};
use crate::channel_summary::{Merged, PrefixCounts, Spot};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::ops::{Deref, Index, IndexMut};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

static NEXT_REV: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    /// この糸で、頭から全部なめて数えた回数（足しただけのときに、数え直していないかを確かめる）。
    pub(crate) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 人の投稿に付いたスタンプのうち、エージェントが付けた物の種類の数（受信箱に出す行の数。`inbox::collect_all`）。
/// 既読は数えない。
pub(crate) fn stamp_rows(post: &Post) -> usize {
    post.reactions
        .iter()
        .filter(|reaction| reaction.news_from().is_some())
        .count()
}

/// 新しい版（アプリ全体で重ならない）。
pub(crate) fn next_rev() -> u64 {
    NEXT_REV.fetch_add(1, Ordering::Relaxed)
}

/// チャンネルの投稿の並び（作った順）。読むのは `[Arc<Post>]` と同じに使えます。書き換えると番号（`rev`）が進みます。
///
/// 並びも投稿も `Arc` で持つので、複製しても中身は写しません（画面に公開する分。`crate::core::public`）。複製した後に
/// 変えると、並びと、変えた 1 件だけを写します。番号はアプリ全体で重ならないので、同じ番号なら中身も同じです。
#[derive(Clone)]
pub(crate) struct Posts {
    items: Arc<Vec<Arc<Post>>>,
    /// 何か変えるたびに進む版。
    rev: u64,
    /// 足したこと以外で変えるたびに進む版（足すだけなら、覚えた物に足した分だけ数え足せる）。
    base: u64,
    /// 手元に持っている分（窓）の頭の、チャンネル全体の中の位置（DB の `posts.position`）。手元に持つのは、
    /// いつもチャンネルの末尾までの続き（`[first, first + len)`）です。全部持っていれば 0。
    first: usize,
    /// 控え始めてから直した投稿の全体の位置（`track`。裏の糸で要約を作っている間の直しを、受け取るときにその区切り
    /// だけ手元から作り直すため）。控えていなければ `None`。
    edits: Option<Vec<usize>>,
    /// 控え始めてから、位置の分からない変え方（並べ替え・頭に足す・外す）をした（控えは使えない）。
    untracked: bool,
    /// 最近直した投稿の、直したときの版と全体の位置（古い順。`EDIT_LOG` 件まで。スレッドの一覧が、変わったスレッド
    /// だけを差し替えるため。`edited_since`）。
    log: std::collections::VecDeque<(u64, usize)>,
    /// `log` で分かるのは、この版より後の直しだけ（位置の分からない変え方をしたか、あふれて捨てた）。
    log_from: u64,
}

/// 直した投稿の位置を覚えておく数（あふれたら、全部のスレッドを見比べ直すだけ）。
const EDIT_LOG: usize = 64;

impl Posts {
    pub(crate) fn new() -> Self {
        Self::from(Vec::new())
    }

    /// チャンネルの `first` 番目から末尾までの投稿（窓）を持ちます。
    #[cfg(test)]
    pub(crate) fn window(first: usize, items: Vec<Post>) -> Self {
        Self {
            first,
            ..Self::from(items)
        }
    }

    /// 手元の分（窓）の頭の、チャンネル全体の中の位置。
    pub(crate) fn first(&self) -> usize {
        self.first
    }

    /// チャンネル全体の投稿の数（窓より前の、手元に持っていない分も入れる）。
    pub(crate) fn total(&self) -> usize {
        self.first + self.items.len()
    }

    /// 足したこと以外で、位置の分からない変え方（並べ替え・頭に足す・外す）をしたときに呼びます。
    fn touch(&mut self) {
        self.bump();
        self.untracked = true;
        self.log.clear();
        self.log_from = self.rev;
    }

    /// 足したこと以外で変えたので、版と土台の版を進めます。
    fn bump(&mut self) {
        let rev = next_rev();
        self.rev = rev;
        self.base = rev;
    }

    /// 窓の `index` 番目の投稿を直したことを控えます。版を進めたあとに呼びます（直したときの版を控えるため）。
    fn record(&mut self, index: usize) {
        let at = self.first + index;
        if let Some(edits) = &mut self.edits {
            edits.push(at);
        }
        self.log.push_back((self.rev, at));
        if self.log.len() > EDIT_LOG
            && let Some((rev, _)) = self.log.pop_front()
        {
            self.log_from = rev;
        }
    }

    /// 版 `rev` のあとに直した投稿の全体の位置。分からなければ（位置の分からない変え方をした・控えがあふれた）
    /// `None`。足しただけの投稿は入りません。
    pub(crate) fn edited_since(&self, rev: u64) -> Option<impl Iterator<Item = usize> + '_> {
        (rev >= self.log_from).then(|| {
            self.log
                .iter()
                .filter(move |(edited, _)| *edited > rev)
                .map(|(_, at)| *at)
        })
    }

    /// これから直す投稿の位置を控え始めます（裏の糸で要約を作り始めるとき。前の控えは捨てる）。
    pub(crate) fn track(&mut self) {
        self.edits = Some(Vec::new());
        self.untracked = false;
    }

    /// 控え始めてから直した投稿の全体の位置を返し、控えをやめます。控えていなかった・位置の分からない変え方をした
    /// ときは `None`（作った要約は使えない）。
    pub(crate) fn take_edits(&mut self) -> Option<Vec<usize>> {
        let edits = self.edits.take()?;
        (!std::mem::take(&mut self.untracked)).then_some(edits)
    }

    /// 最後に足します（足しただけなので、覚えた物には足した分だけを数え足す）。
    pub(crate) fn push(&mut self, post: Post) {
        Arc::make_mut(&mut self.items).push(Arc::new(post));
        self.rev = next_rev();
    }

    /// 窓の頭の前に、DB から読んだ投稿 `older`（全体の位置 `first - older.len()` から窓の頭まで）を足します（窓を
    /// 広げる）。足したこと以外の変えたことと同じに、土台の版も進めます（数えた物は要約から数え直す）。
    pub(crate) fn prepend(&mut self, older: Vec<Post>) {
        assert!(
            older.len() <= self.first,
            "読み込み範囲より前の分だけを追加する"
        );
        self.first -= older.len();
        Arc::make_mut(&mut self.items).splice(0..0, older.into_iter().map(Arc::new));
        self.touch();
    }

    /// 窓の頭から `count` 件を手元から外します（窓を縮める）。外した投稿を返します。
    pub(crate) fn drop_front(&mut self, count: usize) -> Vec<Post> {
        let count = count.min(self.items.len());
        self.first += count;
        let items = Arc::make_mut(&mut self.items);
        let dropped = items.drain(..count).map(Arc::unwrap_or_clone).collect();
        // 外した分の場所も返す（並びの入れ物が、縮める前の大きさのまま残らないように）。
        items.shrink_to_fit();
        self.touch();
        dropped
    }

    /// 製品のコードは足すときに中身を決めて足します（`Channel::post`）。テストで、足した投稿を書き換えるのに使います。
    #[cfg(test)]
    pub(crate) fn last_mut(&mut self) -> Option<&mut Post> {
        self.touch();
        Arc::make_mut(&mut self.items).last_mut().map(Arc::make_mut)
    }

    /// 全部を書き換えられる形で渡します（版はいつも進む）。製品のコードは、変えたときだけ版を進める `update`・
    /// `update_each` を使います（触れただけで版を進めると、覚えた数を数え直し、保存の前の書き直しも起きるため）。
    #[cfg(test)]
    pub(crate) fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Post> {
        self.touch();
        Arc::make_mut(&mut self.items).iter_mut().map(Arc::make_mut)
    }

    /// `find` に合う最初の投稿を `change` で直します。`change` は変えたときだけ真を返し、そのときだけ版が進みます
    /// （偽を返すなら投稿を変えないこと）。合う投稿が無ければ `None`。
    pub(crate) fn update(
        &mut self,
        mut find: impl FnMut(&Post) -> bool,
        change: impl FnOnce(&mut Post) -> bool,
    ) -> Option<bool> {
        let at = self.items.iter().position(|post| find(post))?;
        let changed = change(self.item_mut(at));
        if changed {
            self.bump();
            self.record(at);
        }
        Some(changed)
    }

    /// `find` に合うどの投稿にも `change` を当てます（合わない投稿は、公開した分と分け合ったまま写さない）。どれかで真を返した
    /// （変えた）ときだけ番号が進みます（偽を返すなら投稿を変えないこと）。どれかを変えたら真。
    pub(crate) fn update_each(
        &mut self,
        find: impl Fn(&Post) -> bool,
        mut change: impl FnMut(&mut Post) -> bool,
    ) -> bool {
        let found: Vec<usize> = (0..self.items.len())
            .filter(|&index| find(&self.items[index]))
            .collect();
        let mut changed = Vec::new();
        for index in found {
            if change(self.item_mut(index)) {
                changed.push(index);
            }
        }
        if changed.is_empty() {
            return false;
        }
        self.bump();
        for index in changed {
            self.record(index);
        }
        true
    }

    /// 製品のコードは投稿を消さず、消した印（`deleted_at`）を付けます。テストで並びを作り直すのに使います。
    #[cfg(test)]
    pub(crate) fn remove(&mut self, index: usize) -> Post {
        self.touch();
        Arc::unwrap_or_clone(Arc::make_mut(&mut self.items).remove(index))
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.touch();
        Arc::make_mut(&mut self.items).clear();
    }

    /// 分け合う形のままの並び。
    pub(crate) fn items(&self) -> &[Arc<Post>] {
        &self.items
    }

    #[cfg(test)]
    pub(crate) fn to_vec(&self) -> Vec<Post> {
        self.iter().cloned().collect()
    }

    pub(crate) fn iter(&self) -> Iter<'_> {
        self.items.iter().map(|post| post)
    }

    /// 投稿 1 件を書き換えます（公開した分と分かれていなければ、並びとその 1 件だけを写す）。
    fn item_mut(&mut self, index: usize) -> &mut Post {
        Arc::make_mut(&mut Arc::make_mut(&mut self.items)[index])
    }

    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    pub(crate) fn base(&self) -> u64 {
        self.base
    }
}

impl Default for Posts {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Vec<Post>> for Posts {
    fn from(items: Vec<Post>) -> Self {
        let rev = next_rev();
        Self {
            items: Arc::new(items.into_iter().map(Arc::new).collect()),
            rev,
            base: rev,
            first: 0,
            edits: None,
            untracked: false,
            log: std::collections::VecDeque::new(),
            log_from: rev,
        }
    }
}

impl FromIterator<Post> for Posts {
    fn from_iter<I: IntoIterator<Item = Post>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<Vec<_>>())
    }
}

impl Deref for Posts {
    type Target = [Arc<Post>];
    fn deref(&self) -> &[Arc<Post>] {
        &self.items
    }
}

impl Index<usize> for Posts {
    type Output = Post;
    fn index(&self, index: usize) -> &Post {
        &self.items[index]
    }
}

impl IndexMut<usize> for Posts {
    fn index_mut(&mut self, index: usize) -> &mut Post {
        self.touch();
        self.item_mut(index)
    }
}

/// 投稿を順に返します。
pub(crate) type Iter<'a> =
    std::iter::Map<std::slice::Iter<'a, Arc<Post>>, fn(&'a Arc<Post>) -> &'a Post>;

impl<'a> IntoIterator for &'a Posts {
    type Item = &'a Post;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// 中身だけを比べます（版は比べない）。
impl PartialEq for Posts {
    fn eq(&self, other: &Self) -> bool {
        self.first == other.first
            && (Arc::ptr_eq(&self.items, &other.items) || self.items == other.items)
    }
}

impl std::fmt::Debug for Posts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.items.fmt(f)
    }
}

/// スレッドの返信のまとめ（消した返信と、以前のバージョンの記録のカードは数えない）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ThreadFold {
    pub count: usize,
    pub last_at: Option<u64>,
    /// 最後の返信（スレッドの一覧が、並びの順と書き出しを出すのに使う。`last_at` と一緒に進める）。
    pub last: Option<LastReply>,
    /// 返信した人（最初に返信した順）。
    pub participants: Vec<Member>,
}

/// スレッドの最後の返信の場所。本文は持たず、出すときに引く（`Channel::last_reply`）。
#[derive(Clone)]
pub(crate) struct LastReply {
    /// チャンネル全体の中の位置。
    pub at: usize,
    /// 投稿の ID。窓より前の返信だけが持つ（窓の中なら、位置で手元から引ける）。返信を数えるたびに作らず、区切りを
    /// なめ終えたときに 1 度だけ入れる（`ChunkCounts::scan`）。
    pub id: Option<Arc<str>>,
}

/// 位置で比べます（ID は位置から決まり、窓の中か前かで持つかが違うので、比べない）。
impl PartialEq for LastReply {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}

impl std::fmt::Debug for LastReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LastReply({})", self.at)
    }
}

impl ThreadFold {
    /// 全体の位置 `at` の返信 `post` を、最後の返信にします（ID は入れない。数えるたびに確保しない）。
    pub(crate) fn set_last(&mut self, at: usize, post: &Post) {
        self.last_at = Some(post.created_at);
        self.last = Some(LastReply { at, id: None });
    }
}

/// 投稿の ID から、その投稿の全体の中の位置と、属する場所（スレッドの根。直下は `None`）を引く口（既読の印が
/// 窓より前にあるときに使う）。
pub(crate) type MarkAt<'a> = dyn Fn(&str) -> MarkPlace + 'a;

/// 既読の印の投稿を引いた答え（`MarkAt`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MarkPlace {
    /// 全体の中の位置と、属する場所（スレッドの根。直下は `None`）。
    At(usize, Option<String>),
    /// 無い投稿（見つからない印）。
    Missing,
    /// 読めなかった（読み直しを待っている間も）。読み直してよくなる時刻を持つ。数えた物はその時刻までだけ覚え、
    /// 過ぎたら数え直す（読めない間に、数えるたびに窓を数え直さない。数を古いまま残さない）。
    Unreadable(std::time::Instant),
}

/// 1 つのチャンネルの投稿から数えた物（未読・受信箱に出す投稿の位置・スレッドのまとめ）。窓より前の分は、要約の
/// 重ねた答え（`base`。要約ごとに 1 つ）を写さずに分け合い、窓の中の分だけを自分で持ちます（数え直すたびに
/// 何万件のまとめを写さない）。
#[derive(Clone, Debug)]
pub(crate) struct ChannelCounts {
    pub tally: UnreadTally,
    /// 窓より前の、印に関係しない答え（`PrefixCounts::merged`）。
    base: Arc<Merged>,
    /// 窓の中の、人の答えを待っているカードの投稿（場所と、カードを出したエージェント）。消した投稿は入れない。
    awaits: Vec<(Spot, String)>,
    /// 読み込んである範囲の、人へのメンションの投稿（人が書いた・消した・カードの物は入れない）。
    mentions: Vec<Spot>,
    /// 窓の中の、エージェントがスタンプを付けた人の投稿（消した投稿は入れない）。
    stamped: Vec<(Spot, usize)>,
    /// 窓の中に返信があるスレッドの、根の ID ごとのまとめ（窓より前にも返信があれば、その分も重ねた物。窓の中に返信が
    /// 無いスレッドは `base` から引く。返信の無い投稿は入れない）。
    threads: HashMap<String, ThreadFold>,
    /// 一覧の行に出す未読（`UnreadTally::summary`。数え足すたびに出し直す）。
    summary: Unread,
    /// そのうちスレッドの分（左の列の「スレッド」の行に出す。`UnreadTally::thread_summary`）。
    thread_summary: Unread,
    /// 窓より前の既読の印を読めなかったときの、読み直してよくなる時刻（数えた物は、この時刻までだけ覚える）。
    retry_at: Option<std::time::Instant>,
    /// 窓の頭の、全体の中の位置（窓の `index` 番目の投稿は、全体の `first + index` 番目）。
    first: usize,
    /// 窓の中で数え終えた投稿の数（ここから後を数え足す）。
    len: usize,
}

/// 数えた答えで比べます（窓より前の分を分け合っているか、自分で持っているかは比べない）。
impl PartialEq for ChannelCounts {
    fn eq(&self, other: &Self) -> bool {
        let roots = |counts: &Self| -> std::collections::HashSet<String> {
            counts
                .base
                .threads
                .keys()
                .map(|root| root.to_string())
                .chain(counts.threads.keys().cloned())
                .collect()
        };
        let roots_here = roots(self);
        self.tally == other.tally
            && self.awaits().eq(other.awaits())
            && self.mentions().eq(other.mentions())
            && self.stamped().eq(other.stamped())
            && roots_here == roots(other)
            && roots_here
                .iter()
                .all(|root| self.thread(root) == other.thread(root))
            && self.summary == other.summary
            && self.thread_summary == other.thread_summary
            && self.retry_at == other.retry_at
            && self.first == other.first
            && self.len == other.len
    }
}

impl ChannelCounts {
    /// 投稿を頭から全部なめて数えます（窓より前は無い）。
    #[cfg(test)]
    pub(crate) fn scan(posts: &[impl Borrow<Post>], read: &ReadMarks) -> Self {
        Self::scan_from(
            &PrefixCounts::default(),
            &|_| MarkPlace::Missing,
            posts,
            read,
        )
    }

    /// 窓より前の要約 `prefix` から始めて、窓の投稿 `posts`（全体の位置 `prefix.len()` から）を数え足します。
    /// 答えは、全部の投稿を頭からなめたときと同じです（`channel_summary`）。`mark_at` は、投稿の ID から全体の
    /// 位置を引きます（窓より前にある既読の印の位置を知るため。窓より前が空なら呼びません）。
    pub(crate) fn scan_from(
        prefix: &PrefixCounts,
        mark_at: &MarkAt<'_>,
        posts: &[impl Borrow<Post>],
        read: &ReadMarks,
    ) -> Self {
        #[cfg(test)]
        SCANS.with(|scans| scans.set(scans.get() + 1));
        let first = prefix.len();
        // 印に関係しない、区切りを重ねた答え（要約の版ごとに 1 度だけ作って持つ。毎回重ね直さない）。
        let merged = prefix.merged();
        // 場所ごとの、窓より前の未読と、印の投稿まで来たか（今の印で数える）。印が窓より前なら、印より後ろだけを
        // 数え、印まで来たことにする。印が窓の中か、無いか、見つからなければ、窓より前は全部を数えておき、窓の中で
        // 印の投稿に来たら数え直す（`UnreadTally::add` と同じ）。
        let mut retry_at: Option<std::time::Instant> = None;
        let places = merged
            .places
            .iter()
            .map(|root| {
                // 印の投稿がその場所（同じ根）に無ければ、見つからない印（`UnreadTally::add` は同じ場所の投稿だけを
                // 印と見比べる）。読めなければ、数えた物は読み直してよくなる時刻までだけ覚える（一番早い時刻。見つから
                // ない印と取り違えない）。
                let mark = match read
                    .get(crate::channel::ReadPlace::of(root.as_deref()))
                    .map(mark_at)
                {
                    Some(MarkPlace::At(at, place))
                        if at < first && place.as_deref() == root.as_deref() =>
                    {
                        Some(at)
                    }
                    Some(MarkPlace::Unreadable(until)) => {
                        retry_at = Some(retry_at.map_or(until, |at| at.min(until)));
                        None
                    }
                    _ => None,
                };
                let unread = prefix.unread_after(root.as_deref(), mark);
                (root, (unread, mark))
            })
            // 未読が無く、印にも来ていない場所は持たない（無い場所と同じに数える。窓の中で数え足すときも、無い所から
            // 始めるのと同じ）。直下は、直下の投稿があることを覚えるので持つ。
            .filter(|(root, (unread, mark))| {
                root.is_none() || mark.is_some() || *unread != PlaceUnread::default()
            })
            .map(|(root, entry)| (root.as_deref().map(str::to_owned), entry))
            .collect();
        let mut counts = Self {
            tally: UnreadTally::seeded(read.clone(), places, merged.clone()),
            base: merged,
            awaits: Vec::new(),
            mentions: Vec::new(),
            stamped: Vec::new(),
            threads: HashMap::new(),
            summary: Unread::default(),
            thread_summary: Unread::default(),
            retry_at,
            first,
            len: 0,
        };
        counts.extend(posts);
        counts
    }

    /// 数え終えた所（`len`）から後の投稿を数え足します。
    fn extend(&mut self, posts: &[impl Borrow<Post>]) {
        for (index, post) in posts.iter().enumerate().skip(self.len) {
            self.add(self.first + index, post.borrow());
        }
        self.len = posts.len();
        self.thread_summary = self.tally.thread_summary();
        self.summary = self.tally.summary(self.thread_summary);
    }

    /// 一覧の行に出す未読。
    pub(crate) fn summary(&self) -> Unread {
        self.summary
    }

    /// スレッドだけの未読（左の列の「スレッド」の行）。
    pub(crate) fn thread_summary(&self) -> Unread {
        self.thread_summary
    }

    /// 返信のあるスレッドすべて（根の ID とまとめ。並びの順に意味は無い）。
    pub(crate) fn threads(&self) -> impl Iterator<Item = (&str, &ThreadFold)> + '_ {
        let here = self
            .threads
            .iter()
            .map(|(root, fold)| (root.as_str(), fold));
        let before = self
            .base
            .threads
            .iter()
            .filter(|(root, _)| !self.threads.contains_key(&***root))
            .map(|(root, fold)| (&**root, &**fold));
        here.chain(before).filter(|(_, fold)| fold.count > 0)
    }

    fn add(&mut self, index: usize, post: &Post) {
        self.tally.add(index, post);
        if post.deleted() {
            return;
        }
        if let Some(root) = post.parent.as_deref().filter(|_| !post.is_record()) {
            // 窓より前にも返信があるスレッドは、窓より前のまとめから数え足す（重ねた物を数え足すときに 1 度だけ作って
            // 持つ。引くたびに重ねて写さない。重ね方は `PrefixCounts::merged` と同じ）。
            let base = &self.base;
            let thread = self.threads.entry(root.to_owned()).or_insert_with(|| {
                base.threads
                    .get(root)
                    .map(|before| ThreadFold::clone(before))
                    .unwrap_or_default()
            });
            thread.count += 1;
            thread.set_last(index, post);
            if !thread.participants.contains(&post.author) {
                thread.participants.push(post.author.clone());
            }
        }
        if post.author == Member::User {
            let rows = stamp_rows(post);
            if rows > 0 {
                self.stamped.push((Spot::of(index, post), rows));
            }
            return;
        }
        if let Some(agent) = crate::inbox::waiting_card(post) {
            self.awaits.push((Spot::of(index, post), agent.to_owned()));
        } else if post.mentions.contains(&Member::User) && !post.is_answered() {
            self.mentions.push(Spot::of(index, post));
        }
    }

    /// 人の答えを待っているカードの投稿（全体の位置と ID と根、カードを出したエージェント）。位置の順です
    /// （窓より前の分のあとに窓の中の分）。
    pub(crate) fn awaits(&self) -> impl Iterator<Item = &(Spot, String)> + Clone + '_ {
        self.base.awaits().chain(&self.awaits)
    }

    /// 人へのメンションの投稿（位置の順）。
    pub(crate) fn mentions(&self) -> impl Iterator<Item = &Spot> + Clone + '_ {
        self.base.mentions().chain(&self.mentions)
    }

    /// エージェントがスタンプを付けた、人の投稿と、受信箱に出す行の数（エージェントが付けたスタンプの種類の数）。
    /// 位置の順です。
    pub(crate) fn stamped(&self) -> impl Iterator<Item = &(Spot, usize)> + Clone + '_ {
        self.base.stamped().chain(&self.stamped)
    }

    /// 未読の人へのメンションの数（受信箱の行の数）。投稿は読まず、位置と場所と印で決めます（毎フレームの道）。
    pub(crate) fn unread_mentions(&self) -> usize {
        self.mentions()
            .filter(|spot| self.tally.is_unread_at(spot.at, spot.root.as_deref()))
            .count()
    }

    /// スレッドのまとめ（返信が無ければ `None`）。窓の中に返信があれば、窓より前の分も重ねて数え足した物（`add`）、
    /// 無ければ窓より前の物を引きます（写さない）。
    pub(crate) fn thread(&self, root: &str) -> Option<&ThreadFold> {
        self.threads
            .get(root)
            .or_else(|| self.base.threads.get(root).map(|fold| &**fold))
    }

    /// チャンネル直下の未読（`UnreadTally::place`）。
    pub(crate) fn top_unread(&self) -> PlaceUnread {
        self.tally.place(None)
    }

    /// スレッドの未読（`UnreadTally::place`）。
    pub(crate) fn thread_unread(&self, root: &str) -> PlaceUnread {
        self.tally.place(Some(root))
    }
}

/// 覚えた物の鍵（並びの版・土台の版・既読の印の版）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    rev: u64,
    base: u64,
    read: u64,
    /// 窓より前の要約の版（要約が替われば数え直す）。
    prefix: u64,
}

/// チャンネルが持つ、数えた物の覚え。複製は覚えも写し、比べるときは無いものとします（中身は並びと印から決まる）。
#[derive(Default)]
pub(crate) struct CountsCache(Mutex<Option<(Key, Arc<ChannelCounts>)>>);

impl CountsCache {
    /// 並びと印から数えた物を返します。覚えた物を直すのはここだけです（`Channel::counts`）。
    pub(crate) fn get(
        &self,
        posts: &Posts,
        read: &ReadMarks,
        prefix: &PrefixCounts,
        mark_at: &MarkAt<'_>,
    ) -> Arc<ChannelCounts> {
        let key = Key {
            rev: posts.rev(),
            base: posts.base(),
            read: read.rev(),
            prefix: prefix.rev(),
        };
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // 窓より前の印を読めなかった答えは、読み直してよくなる時刻を過ぎたら捨てて数え直す。
        if slot.as_ref().is_some_and(|(_, counts)| {
            counts
                .retry_at
                .is_some_and(|until| std::time::Instant::now() >= until)
        }) {
            *slot = None;
        }
        if let Some((cached, counts)) = slot.as_mut() {
            if *cached == key {
                return counts.clone();
            }
            // 足しただけなら、足した分だけを数え足す。
            if cached.base == key.base
                && cached.read == key.read
                && cached.prefix == key.prefix
                && counts.len <= posts.len()
            {
                Arc::make_mut(counts).extend(posts);
                *cached = key;
                return counts.clone();
            }
        }
        let counts = Arc::new(ChannelCounts::scan_from(prefix, mark_at, posts, read));
        // 窓より前の印を読めなかった答えも、読み直してよくなる時刻までは覚える（読めない間に、数えるたびに窓を
        // 数え直さない。時刻を過ぎたら上で捨てる）。
        *slot = Some((key, counts.clone()));
        counts
    }
}

impl Clone for CountsCache {
    fn clone(&self) -> Self {
        Self(Mutex::new(
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        ))
    }
}

impl PartialEq for CountsCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for CountsCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CountsCache")
    }
}
