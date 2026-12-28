//! 窓より前の投稿の要約。
//!
//! チャンネルの投稿は、窓（末尾までの続き `[first, total)`）だけを手元に持ちます。窓より前 `[0, first)` は、
//! [`SUMMARY_CHUNK`] 件ごとの区切りの要約（[`ChunkCounts`]）にして持ち、全体の数（未読・受信箱・スレッドの
//! まとめ・人が加わっているスレッド）は、区切りの要約を頭から重ね、窓の中を数え足して出します
//! （`ChannelCounts::scan_from`）。区切りを重ねた答えは、`[0, first)` を頭からなめた `ChannelCounts` と同じです。
//!
//! - 位置は、どれもチャンネル全体の位置です。
//! - 未読は、印を持たずに、場所ごとの「未読になり得る投稿」（人以外が書いた、消していない投稿）の位置を区切りごとに
//!   並べて持ち、今の印の位置で二分探索して数えます。印が動いても作り直しません。
//! - 区切りの要約は投稿を持ちません（位置・ID・数だけ）。

use crate::channel::{Member, PlaceUnread, Post};
use crate::channel_counts::ThreadFold;
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    /// この糸で、区切りを重ねた答え（`PrefixCounts::merged`）を作った回数（画面の糸で重ねていないかを確かめる）。
    pub(crate) static MERGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 区切り 1 つの件数（窓の頭は、いつも区切りの頭）。
pub(crate) const SUMMARY_CHUNK: usize = 200;

/// 受信箱に出す投稿の場所（全体の位置・投稿の ID・スレッドの根）。窓より前の投稿は ID で引きます。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spot {
    pub at: usize,
    pub id: String,
    pub root: Option<String>,
}

impl Spot {
    pub(crate) fn of(at: usize, post: &Post) -> Self {
        Self {
            at,
            id: post.id.clone(),
            root: post.parent.clone(),
        }
    }
}

/// 1 つの場所（直下か、スレッドの根）の、未読になり得る投稿の位置（並びの順）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Candidates {
    /// 人以外が書いた、消していない投稿。
    posts: Vec<usize>,
    /// そのうち、人へのメンションの物。
    mentions: Vec<usize>,
}

impl Candidates {
    /// 後ろの区切りの物 `later` をつなぎます（位置の順のまま）。
    fn extend(&mut self, later: &Self) {
        self.posts.extend_from_slice(&later.posts);
        self.mentions.extend_from_slice(&later.mentions);
    }

    /// `mark` より後ろの数（`mark` が `None` なら全部）。区切りの中だけを二分探索します。
    fn after(&self, mark: Option<usize>) -> PlaceUnread {
        let count = |list: &[usize]| match mark {
            None => list.len(),
            Some(mark) => list.len() - list.partition_point(|&at| at <= mark),
        };
        PlaceUnread {
            posts: count(&self.posts),
            mentions: count(&self.mentions),
        }
    }
}

/// 区切り 1 つの要約（`[start, end)` をなめた物）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChunkCounts {
    pub start: usize,
    pub end: usize,
    /// 人の答えを待っているカードの投稿と、カードを出したエージェント（消した投稿は入れない）。
    pub awaits: Vec<(Spot, String)>,
    /// 人へのメンションの投稿（人が書いた・消した・カードの物は入れない）。
    pub mentions: Vec<Spot>,
    /// エージェントがスタンプを付けた、人の投稿（消した投稿は入れない）と、受信箱に出す行の数。
    pub stamped: Vec<(Spot, usize)>,
    /// 答えを待つカードの投稿（消した投稿も、書いた人によらず入れる）と、カードを出したエージェント。
    pub waiting_cards: Vec<(Spot, String)>,
    /// スレッドのまとめの部分（根ごと）。根の ID とまとめは、重ねた答え（`Merged`）と写さずに分け合います。
    pub threads: HashMap<Arc<str>, Arc<ThreadFold>>,
    /// 人が加わっているスレッドの根（`UnreadTally::add` と同じ決まり）。
    pub participating: HashSet<Arc<str>>,
    /// 投稿のある場所のうち、スレッドの根（区切りの中で根の ID を 1 つにする表も兼ねる）。
    pub places: HashSet<Arc<str>>,
    /// 直下に投稿があるか。
    pub top_place: bool,
    /// 直下の、未読になり得る投稿。
    top_unread: Candidates,
    /// スレッドの根ごとの、未読になり得る投稿。
    unread: HashMap<Arc<str>, Candidates>,
    /// 直下の行の数（つまみの見積もり。消した根も 1 行と数える近い値）。
    pub top_rows: usize,
    /// 直下の、人以外の、消していない投稿の数。
    pub top_others: usize,
    /// 直下の、人以外の、消した投稿（返信が残っていれば直下に出るので、数えるときに返信の有無を見る）。
    pub deleted_top_others: Vec<String>,
}

impl ChunkCounts {
    /// 全体の位置 `start` から始まる投稿 `posts`（区切り 1 つ分）をなめて要約にします。
    pub(crate) fn scan(start: usize, posts: &[impl Borrow<Post>]) -> Self {
        let mut chunk = Self {
            start,
            end: start + posts.len(),
            ..Self::default()
        };
        for (offset, post) in posts.iter().enumerate() {
            chunk.add(start + offset, post.borrow(), false);
        }
        // なめ終えたので、最後の返信の ID を入れる（この区切りの投稿は手元に残さないので、あとで ID で引くため）。
        for thread in chunk.threads.values_mut() {
            if let Some(last) = &mut Arc::make_mut(thread).last {
                last.id = Some(Arc::from(posts[last.at - start].borrow().id.as_str()));
            }
        }
        chunk
    }

    /// 区切りの中の位置 `at` の投稿を、`old` から `new` に直した分だけを差し替えます（作り直しを待たずに、答えた
    /// カード・消したメンションやスタンプ・未読を直す）。スレッドの最後の時刻と加わった人の並びは直さず、裏の作り直し
    /// で正しくなります（設計書 2.2「作り直す間の出し方」）。
    pub(crate) fn patch(&mut self, at: usize, old: &Post, new: &Post) {
        debug_assert!((self.start..self.end).contains(&at), "区切りの中の位置");
        self.awaits.retain(|(spot, _)| spot.at != at);
        self.mentions.retain(|spot| spot.at != at);
        self.stamped.retain(|(spot, _)| spot.at != at);
        self.waiting_cards.retain(|(spot, _)| spot.at != at);
        let place = match old.parent.as_deref() {
            None => Some(&mut self.top_unread),
            Some(root) => self.unread.get_mut(root),
        };
        if let Some(place) = place {
            place.posts.retain(|&spot| spot != at);
            place.mentions.retain(|&spot| spot != at);
        }
        if old.parent.is_none() {
            self.top_rows -= 1;
            if old.author != Member::User {
                if old.deleted() {
                    self.deleted_top_others.retain(|id| *id != old.id);
                } else {
                    self.top_others -= 1;
                }
            }
        }
        if let Some(root) = old
            .parent
            .as_deref()
            .filter(|_| !old.deleted() && !old.is_record())
            && let Some(thread) = self.threads.get_mut(root)
        {
            Arc::make_mut(thread).count -= 1;
        }
        self.add(at, new, true);
    }

    /// 区切りの中で 1 つにした、スレッドの根の ID（同じ根を何か所にも写さない）。
    fn root_key(&mut self, root: &str) -> Arc<str> {
        if let Some(key) = self.places.get(root) {
            return key.clone();
        }
        let key: Arc<str> = Arc::from(root);
        self.places.insert(key.clone());
        key
    }

    /// `ChannelCounts::add` と `UnreadTally::add` と同じ決まりで、1 件を数え足します（印は見ない）。並びは位置の
    /// 順に保ちます（`patching` なら途中に差し込む。スレッドの最後の時刻と加わった人は、無いときだけ入れる）。
    fn add(&mut self, at: usize, post: &Post, patching: bool) {
        // 投稿のある場所（スレッドの根は、区切りの中で 1 つの ID にする）。
        let root = match post.parent.as_deref() {
            Some(root) => Some(self.root_key(root)),
            None => {
                self.top_place = true;
                None
            }
        };
        if post.author == Member::User || post.mentions.contains(&Member::User) {
            let key = root.clone().unwrap_or_else(|| Arc::from(post.id.as_str()));
            self.participating.insert(key);
        }
        // 答えを待つカードは、消した投稿も、書いた人によらず控える（同じ許可のカードの判定を、全部をなめたときと
        // そろえるため）。
        if let Some(card) = post.card.as_ref().filter(|card| card.waiting()) {
            insert_spot(
                &mut self.waiting_cards,
                (Spot::of(at, post), card.agent.clone()),
            );
        }
        if root.is_none() {
            self.top_rows += 1;
            if post.author != Member::User {
                if post.deleted() {
                    self.deleted_top_others.push(post.id.clone());
                } else {
                    self.top_others += 1;
                }
            }
        }
        if post.may_be_unread() {
            let place = match &root {
                None => &mut self.top_unread,
                Some(root) => self.unread.entry(root.clone()).or_default(),
            };
            insert_at(&mut place.posts, at);
            if post.mentions.contains(&Member::User) {
                insert_at(&mut place.mentions, at);
            }
        }
        if post.deleted() {
            return;
        }
        if let Some(root) = root.filter(|_| !post.is_record()) {
            let thread = Arc::make_mut(self.threads.entry(root).or_default());
            thread.count += 1;
            if !patching || thread.last_at.is_none() {
                thread.set_last(at, post);
                if patching && let Some(last) = &mut thread.last {
                    last.id = Some(Arc::from(post.id.as_str()));
                }
            }
            if !thread.participants.contains(&post.author) {
                thread.participants.push(post.author.clone());
            }
        }
        if post.author == Member::User {
            let rows = crate::channel_counts::stamp_rows(post);
            if rows > 0 {
                insert_spot(&mut self.stamped, (Spot::of(at, post), rows));
            }
            return;
        }
        if let Some(agent) = crate::inbox::waiting_card(post) {
            insert_spot(&mut self.awaits, (Spot::of(at, post), agent.to_owned()));
        } else if post.mentions.contains(&Member::User) && !post.is_answered() {
            insert_spot(&mut self.mentions, Spot::of(at, post));
        }
    }
}

/// 位置の順の並びに、位置の順を保って差し込みます（頭からなめるときは末尾に足すのと同じ）。
fn insert_at(list: &mut Vec<usize>, at: usize) {
    let index = list.partition_point(|&spot| spot < at);
    list.insert(index, at);
}

/// 位置を持つ物の並び（`Spot` か、`Spot` とエージェント）に、位置の順を保って差し込みます。
fn insert_spot<T: AtSpot>(list: &mut Vec<T>, item: T) {
    let at = item.spot_at();
    let index = list.partition_point(|other| other.spot_at() < at);
    list.insert(index, item);
}

/// 並びの物の、全体の位置。
trait AtSpot {
    fn spot_at(&self) -> usize;
}

impl AtSpot for Spot {
    fn spot_at(&self) -> usize {
        self.at
    }
}

impl AtSpot for (Spot, String) {
    fn spot_at(&self) -> usize {
        self.0.at
    }
}

impl AtSpot for (Spot, usize) {
    fn spot_at(&self) -> usize {
        self.0.at
    }
}

/// 窓より前の要約（区切りの要約を頭から並べた物）。窓の頭が 0 なら空です。区切りは作ったあと変えません
/// （区切りを足す・外す・作り直すときは、新しい `PrefixCounts` を作り、版も進む）。
#[derive(Clone, Debug, Default)]
pub(crate) struct PrefixCounts {
    chunks: Vec<Chunk>,
    /// 版（区切りを足す・外す・作り直すたびに進む。数えた物の覚えの鍵）。
    rev: u64,
    /// 印に関係しない、区切りを重ねた答え（初めて要るときに 1 度だけ作る。区切りは変えないので作り直さない）。
    merged: std::sync::OnceLock<std::sync::Arc<Merged>>,
    /// 最近の版と、その版でまとめが変わったかもしれないスレッドの根（古い順。`CHANGE_LOG` 件まで。スレッドの一覧が、
    /// 変わったスレッドだけを差し替えるため。`changed_since`）。
    log: std::collections::VecDeque<(u64, Vec<Arc<str>>)>,
    /// `log` で分かるのは、この版より後だけ（区切りを足した・外したか、あふれて捨てた）。
    log_from: u64,
}

/// 変わったスレッドを覚えておく版の数（あふれたら、全部のスレッドを見比べ直すだけ）。
const CHANGE_LOG: usize = 64;

/// 区切り 1 つ（要約と、その区切りの版）。要約は複製しても写さない（`Arc`）。
#[derive(Clone, Debug)]
struct Chunk {
    counts: std::sync::Arc<ChunkCounts>,
    /// 区切りの版（その区切りの投稿を直すたびに進む。裏の作り直しは、読み始めと読み終わりでこれを比べる）。
    rev: u64,
    /// 1 件分だけを先に直していて、作り直しを待っている（`PrefixCounts::patched`）。
    stale: bool,
}

impl Chunk {
    fn new(counts: ChunkCounts) -> Self {
        Self {
            counts: std::sync::Arc::new(counts),
            rev: crate::channel_counts::next_rev(),
            stale: false,
        }
    }
}

/// 区切りの中身だけを比べます（版と、区切りから作る重ねた答えは比べない。`Posts` と同じ。数えたチャンネルと
/// 読み直したばかりのチャンネルが等しくなるように）。
impl PartialEq for PrefixCounts {
    fn eq(&self, other: &Self) -> bool {
        self.chunks.len() == other.chunks.len()
            && self
                .chunks
                .iter()
                .zip(&other.chunks)
                .all(|(a, b)| a.counts == b.counts)
    }
}

/// 区切りを頭から重ねた、印に関係しない答え（`PrefixCounts::merged`）。区切りの物は写さずに分け合います（区切り
/// そのもの・根の ID・1 つの区切りだけにあるスレッドのまとめは `Arc`）。
#[derive(Debug, Default)]
pub(crate) struct Merged {
    /// 頭からの区切り（受信箱に出す投稿の位置は、ここから順になめる。写さない）。
    chunks: Vec<Arc<ChunkCounts>>,
    pub participating: HashSet<Arc<str>>,
    pub threads: HashMap<Arc<str>, Arc<ThreadFold>>,
    /// 投稿のある場所（直下は `None`）。並びの順に意味は無い（集合から作るので、作るたびに順が変わる）。
    pub places: Vec<Option<Arc<str>>>,
    /// 直下の、未読になり得る投稿を区切りの順につないだ物（位置の順。数えるたびに区切りを全部なめず、印の位置で
    /// 二分探索だけする）。
    top_unread: Candidates,
    /// スレッドの根ごとの、同じ物。
    unread: HashMap<Arc<str>, Candidates>,
}

/// 答えで比べます（投稿のある場所は、並びの順を見ずに集合として比べる）。
impl PartialEq for Merged {
    fn eq(&self, other: &Self) -> bool {
        let places = |merged: &Self| merged.places.iter().cloned().collect::<HashSet<_>>();
        self.chunks == other.chunks
            && self.participating == other.participating
            && self.threads == other.threads
            && self.places.len() == other.places.len()
            && places(self) == places(other)
            && self.top_unread == other.top_unread
            && self.unread == other.unread
    }
}

impl Merged {
    /// 人の答えを待っているカードの投稿と、カードを出したエージェント（位置の順）。
    pub(crate) fn awaits(&self) -> impl Iterator<Item = &(Spot, String)> + Clone + '_ {
        self.chunks.iter().flat_map(|chunk| chunk.awaits.iter())
    }

    /// 人へのメンションの投稿（位置の順）。
    pub(crate) fn mentions(&self) -> impl Iterator<Item = &Spot> + Clone + '_ {
        self.chunks.iter().flat_map(|chunk| chunk.mentions.iter())
    }

    /// エージェントがスタンプを付けた人の投稿と、受信箱に出す行の数（位置の順）。
    pub(crate) fn stamped(&self) -> impl Iterator<Item = &(Spot, usize)> + Clone + '_ {
        self.chunks.iter().flat_map(|chunk| chunk.stamped.iter())
    }

    /// 答えを待つカードの投稿（消した投稿も、書いた人によらず入れる。同じ許可のカードを全部なめたときと同じに
    /// 見つけるため）と、カードを出したエージェント。
    pub(crate) fn waiting_cards(&self) -> impl Iterator<Item = &(Spot, String)> + '_ {
        self.chunks
            .iter()
            .flat_map(|chunk| chunk.waiting_cards.iter())
    }

    /// 場所 `root`（直下は `None`）の、未読になり得る投稿。
    fn unread(&self, root: Option<&str>) -> Option<&Candidates> {
        match root {
            None => Some(&self.top_unread),
            Some(root) => self.unread.get(root),
        }
    }
}

impl PrefixCounts {
    /// 窓より前の投稿 `posts`（全体の位置 0 から）を、区切りごとに要約にします。
    #[cfg(test)]
    pub(crate) fn scan(posts: &[impl Borrow<Post>]) -> Self {
        Self::of(
            posts
                .chunks(SUMMARY_CHUNK)
                .enumerate()
                .map(|(index, chunk)| Chunk::new(ChunkCounts::scan(index * SUMMARY_CHUNK, chunk)))
                .collect(),
        )
    }

    fn of(chunks: Vec<Chunk>) -> Self {
        debug_assert!(
            chunks
                .iter()
                .enumerate()
                .all(|(index, chunk)| chunk.counts.start == index * SUMMARY_CHUNK),
            "区切りは頭から続く"
        );
        let rev = crate::channel_counts::next_rev();
        Self {
            chunks,
            rev,
            merged: Default::default(),
            log: Default::default(),
            log_from: rev,
        }
    }

    /// 区切りの中身だけを `chunks` に替えた要約。変わったかもしれないスレッドの根 `roots` を控えます。
    fn revised(&self, chunks: Vec<Chunk>, roots: Vec<Arc<str>>) -> Self {
        let mut next = Self::of(chunks);
        next.log = self.log.clone();
        next.log_from = self.log_from;
        next.log.push_back((next.rev, roots));
        if next.log.len() > CHANGE_LOG
            && let Some((rev, _)) = next.log.pop_front()
        {
            next.log_from = rev;
        }
        next
    }

    /// 版 `rev` のあとに、まとめが変わったかもしれないスレッドの根。分からなければ（区切りを足した・外した・控えが
    /// あふれた）`None`。
    pub(crate) fn changed_since(&self, rev: u64) -> Option<impl Iterator<Item = &str> + '_> {
        (rev >= self.log_from).then(|| {
            self.log
                .iter()
                .filter(move |(changed, _)| *changed > rev)
                .flat_map(|(_, roots)| roots.iter().map(|root| &**root))
        })
    }

    /// 区切り `index` の版。
    #[cfg(test)]
    pub(crate) fn chunk_rev(&self, index: usize) -> Option<u64> {
        self.chunks.get(index).map(|chunk| chunk.rev)
    }

    /// 1 件分だけを先に直して、作り直しを待っている区切り（番号と版）。
    pub(crate) fn stale_chunks(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        self.chunks
            .iter()
            .enumerate()
            .filter(|(_, chunk)| chunk.stale)
            .map(|(index, chunk)| (index, chunk.rev))
    }

    /// 頭から `chunks` 個の区切りだけを残した要約（窓を広げるとき。外した区切りは窓の中で数える）。
    pub(crate) fn truncated(&self, chunks: usize) -> Self {
        Self::of(self.chunks[..chunks.min(self.chunks.len())].to_vec())
    }

    /// 後ろに区切り `more` を足した要約（窓を縮めるとき。`more` は今の末尾から続く区切り）。
    pub(crate) fn extended(&self, more: Vec<ChunkCounts>) -> Self {
        let mut chunks = self.chunks.clone();
        chunks.extend(more.into_iter().map(Chunk::new));
        Self::of(chunks)
    }

    /// 窓より前の投稿を直した分（位置・前・後）を先に直した要約。直した区切りの版を進め、作り直しを待つ印を付けます
    /// （裏の糸でその区切りだけ作り直す。`replaced`）。何件直しても、区切りの重ね直しは 1 回です。
    pub(crate) fn patched<'a>(
        &self,
        edits: impl IntoIterator<Item = (usize, &'a Post, &'a Post)>,
    ) -> Self {
        let mut chunks = self.chunks.clone();
        let mut roots = Vec::new();
        for (at, old, new) in edits {
            let chunk = &mut chunks[at / SUMMARY_CHUNK];
            std::sync::Arc::make_mut(&mut chunk.counts).patch(at, old, new);
            chunk.rev = crate::channel_counts::next_rev();
            chunk.stale = true;
            roots.extend(old.parent.as_deref().map(Arc::from));
        }
        self.revised(chunks, roots)
    }

    /// 裏の糸で作り直した区切り `index`（読み始めたときの版 `rev`）に替えた要約。版が違えば（読んでいる間に、その
    /// 区切りの投稿をまた直した）`None` で、捨てて読み直します。
    pub(crate) fn replaced(&self, index: usize, rev: u64, counts: ChunkCounts) -> Option<Self> {
        let chunk = self.chunks.get(index)?;
        if chunk.rev != rev || counts.start != chunk.counts.start || counts.end != chunk.counts.end
        {
            return None;
        }
        // この区切りの中だけを見比べる（区切り 1 つの件数まで）。
        let before = &chunk.counts.threads;
        let roots = counts
            .threads
            .iter()
            .filter(|(root, fold)| before.get(*root) != Some(*fold))
            .map(|(root, _)| root.clone())
            .chain(
                before
                    .keys()
                    .filter(|root| !counts.threads.contains_key(*root))
                    .cloned(),
            )
            .collect();
        let mut chunks = self.chunks.clone();
        chunks[index] = Chunk {
            counts: std::sync::Arc::new(counts),
            rev,
            stale: false,
        };
        Some(self.revised(chunks, roots))
    }

    /// 区切り `index`（版 `rev`）の作り直しの待ちを外した要約（作り直せなかったとき。1 件分を先に直した形のまま
    /// 使い、作り直しを毎フレーム頼み直さない）。版が違えば `None`。
    pub(crate) fn settled(&self, index: usize, rev: u64) -> Option<Self> {
        let chunk = self.chunks.get(index)?;
        if chunk.rev != rev || !chunk.stale {
            return None;
        }
        let mut chunks = self.chunks.clone();
        chunks[index].stale = false;
        Some(self.revised(chunks, Vec::new()))
    }

    /// 窓より前の直下の行の数（つまみの見積もり）。
    pub(crate) fn top_rows(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.counts.top_rows).sum()
    }

    /// 印に関係しない、区切りを重ねた答え。初めて要るときに 1 度だけ作って持ちます（数えるたびに重ね直さない）。
    pub(crate) fn merged(&self) -> std::sync::Arc<Merged> {
        self.merged
            .get_or_init(|| {
                #[cfg(test)]
                MERGES.with(|merges| merges.set(merges.get() + 1));
                let mut merged = Merged {
                    chunks: self
                        .chunks
                        .iter()
                        .map(|chunk| chunk.counts.clone())
                        .collect(),
                    threads: self.threads(),
                    ..Merged::default()
                };
                let mut places: HashSet<Arc<str>> = HashSet::new();
                let mut top_place = false;
                for chunk in self.counts() {
                    merged
                        .participating
                        .extend(chunk.participating.iter().cloned());
                    places.extend(chunk.places.iter().cloned());
                    top_place |= chunk.top_place;
                    // 区切りは頭から順で、区切りの中も位置の順なので、つなぐだけで位置の順になる。
                    merged.top_unread.extend(&chunk.top_unread);
                    for (root, part) in &chunk.unread {
                        merged.unread.entry(root.clone()).or_default().extend(part);
                    }
                }
                merged.places = top_place
                    .then_some(None)
                    .into_iter()
                    .chain(places.into_iter().map(Some))
                    .collect();
                std::sync::Arc::new(merged)
            })
            .clone()
    }

    /// 要約の版。区切りを足す・外す・作り直す・1 件分を直すたびに、新しい要約として新しい版を付けます（`of`。
    /// 区切りを変えずに中身だけを替える道は無い）。なので、**版が同じなら中身も同じ**です。数えた物の覚え
    /// （`CountsCache`）と、裏の糸への頼みの見分け・遅れて届いた答えの見分け（`post_window::BasePrefix`）は、この前提で
    /// 中身を比べずに版だけを比べます。
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    /// 区切りの要約（頭から）。
    fn counts(&self) -> impl Iterator<Item = &ChunkCounts> {
        self.chunks.iter().map(|chunk| &*chunk.counts)
    }

    /// 窓より前の件数（窓の頭の位置）。
    pub(crate) fn len(&self) -> usize {
        self.chunks.last().map_or(0, |chunk| chunk.counts.end)
    }

    /// スレッドのまとめを、区切りの順に重ねます（数は足し、最後の時刻は後ろの区切りの物、加わった人は前の区切り
    /// から順に、まだいない人を後ろに足す。`ChannelCounts::add` の「最初に返信した順」と同じ）。
    /// 1 つの区切りにだけあるスレッドは、区切りのまとめを写さずに分け合います（`Arc`）。
    fn threads(&self) -> HashMap<Arc<str>, Arc<ThreadFold>> {
        let mut threads: HashMap<Arc<str>, Arc<ThreadFold>> = HashMap::new();
        for chunk in self.counts() {
            for (root, part) in &chunk.threads {
                let thread = match threads.entry(root.clone()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(part.clone());
                        continue;
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        Arc::make_mut(entry.into_mut())
                    }
                };
                thread.count += part.count;
                if part.last_at.is_some() {
                    thread.last_at = part.last_at;
                    thread.last = part.last.clone();
                }
                for member in &part.participants {
                    if !thread.participants.contains(member) {
                        thread.participants.push(member.clone());
                    }
                }
            }
        }
        threads
    }

    /// 場所 `root` の、`mark` の位置より後ろの未読（`mark` が `None` なら全部）。区切りをつないだ並び（`merged`。
    /// 要約ごとに 1 度だけ作る）を二分探索するだけで、区切りをなめません（場所の数 × 区切りの数にならない）。
    pub(crate) fn unread_after(&self, root: Option<&str>, mark: Option<usize>) -> PlaceUnread {
        self.merged()
            .unread(root)
            .map_or_else(PlaceUnread::default, |place| place.after(mark))
    }

    /// 窓より前の、直下に出る人以外の投稿の数（「最新へ戻る」の件数の窓より前の分。`latest_count(top_level())` と
    /// 同じ数え方）。消した根は、返信が残っているとき（`has_replies`。窓の中の返信も見る）だけ数えます。
    pub(crate) fn top_others(&self, has_replies: impl Fn(&str) -> bool) -> usize {
        self.counts()
            .map(|chunk| {
                chunk.top_others
                    + chunk
                        .deleted_top_others
                        .iter()
                        .filter(|root| has_replies(root))
                        .count()
            })
            .sum()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::channel::{Reaction, ReadMarks};
    use crate::channel_counts::{ChannelCounts, CountsCache, MarkPlace, Posts};
    use std::collections::BTreeMap;

    /// 根・返信・人と 2 人のエージェント・人へのメンション・スタンプ・答えを待つカード・消した投稿を混ぜた `n` 件。
    /// 古い根（`p-0`・`p-7`…）への新しい返信も混ぜ、区切りをまたぐスレッドを作る。
    pub(crate) fn mixed(n: usize) -> Vec<Post> {
        (0..n)
            .map(|i| {
                let author = match i % 5 {
                    0 | 3 => Member::User,
                    1 => Member::Agent("a-1".to_owned()),
                    _ => Member::Agent("a-2".to_owned()),
                };
                // 7 件に 3 件は返信。根は 7 の倍数の投稿で、遠い根にも返す。
                let parent = (i % 7 >= 4 && i >= 7).then(|| {
                    let back = if i % 3 == 0 { 7 } else { i / 7 * 7 };
                    format!("p-{}", back.min(i - 1) / 7 * 7)
                });
                let card = (i % 41 == 6).then(|| crate::card::Card {
                    to_master: false,
                    agent: "a-2".to_owned(),
                    label: String::new(),
                    origin: None,
                    kind: crate::card::CardKind::Question {
                        questions: Vec::new(),
                    },
                    answered: None,
                });
                Post {
                    id: format!("p-{i}"),
                    author,
                    text: format!("{i}"),
                    created_at: 1_000 + i as u64,
                    parent,
                    mentions: if i % 4 == 2 {
                        vec![Member::User]
                    } else {
                        Vec::new()
                    },
                    quiet: Vec::new(),
                    reactions: if i % 9 == 3 {
                        vec![Reaction {
                            stamp: "LGTM".to_owned(),
                            by: vec![Member::Agent("a-1".to_owned())],
                        }]
                    } else {
                        Vec::new()
                    },
                    edited_at: None,
                    deleted_at: (i % 23 == 11).then_some(5_000),
                    images: Vec::new(),
                    files: Vec::new(),
                    card,
                    quote: None,
                }
            })
            .collect()
    }

    /// 比べる中身（全体の位置で）。
    pub(crate) fn view(counts: &ChannelCounts, roots: &[String]) -> String {
        let threads: Vec<String> = roots
            .iter()
            .map(|root| {
                format!(
                    "{root}:{:?}/{:?}/{}",
                    counts.thread(root),
                    counts.thread_unread(root),
                    counts.tally.participates(root)
                )
            })
            .collect();
        let mention_unread: Vec<bool> = counts
            .mentions()
            .map(|spot| counts.tally.is_unread_at(spot.at, spot.root.as_deref()))
            .collect();
        format!(
            "summary={:?}\ntop={:?}\nawaits={:?}\nmentions={:?}\nstamped={:?}\nunread_mentions={}\nmention_unread={mention_unread:?}\nthreads={threads:?}",
            counts.summary(),
            counts.tally.place(None),
            counts.awaits().collect::<Vec<_>>(),
            counts.mentions().collect::<Vec<_>>(),
            counts.stamped().collect::<Vec<_>>(),
            counts.unread_mentions(),
        )
    }

    /// 全部をなめた答えと、窓より前を区切りの要約にして窓の中を数え足した答えが、同じか。
    fn same(posts: &[Post], read: &ReadMarks, first: usize) {
        let roots: Vec<String> = posts
            .iter()
            .filter(|post| post.parent.is_none())
            .map(|post| post.id.clone())
            .collect();
        let full = ChannelCounts::scan(posts, read);
        let prefix = PrefixCounts::scan(&posts[..first]);
        let mark_at = |id: &str| match posts.iter().position(|post| post.id == id) {
            Some(at) => MarkPlace::At(at, posts[at].parent.clone()),
            None => MarkPlace::Missing,
        };
        let windowed = ChannelCounts::scan_from(&prefix, &mark_at, &posts[first..], read);
        assert_eq!(
            view(&windowed, &roots),
            view(&full, &roots),
            "first={first} read={read:?}"
        );
        // 「最新へ戻る」の件数（直下に出る人以外の投稿。消した根は返信が残っている物だけ）。
        let latest = |posts: &[Post], counts: &ChannelCounts| {
            posts
                .iter()
                .filter(|post| post.parent.is_none() && post.author != Member::User)
                .filter(|post| {
                    !post.deleted() || counts.thread(&post.id).is_some_and(|fold| fold.count > 0)
                })
                .count()
        };
        let has_replies = |root: &str| windowed.thread(root).is_some_and(|fold| fold.count > 0);
        assert_eq!(
            prefix.top_others(has_replies) + latest(&posts[first..], &windowed),
            latest(posts, &full),
            "first={first}"
        );
    }

    #[test]
    fn 区切りの要約から始めて窓の中を数え足すと_全部をなめたときと同じ数になる() {
        let posts = mixed(1_000);
        let mark = |at: usize| posts[at].id.clone();
        let mut reads = vec![
            // 印の無いチャンネル
            ReadMarks::default(),
            // 直下の印が窓より前・窓の中・見つからない
            ReadMarks::from_parts(Some(mark(150)), BTreeMap::new()),
            ReadMarks::from_parts(Some(mark(900)), BTreeMap::new()),
            ReadMarks::from_parts(Some("none".to_owned()), BTreeMap::new()),
        ];
        // スレッドの印: 古い根（p-7）のスレッドの印が窓より前の返信にある・窓の中の根（p-700）の印が窓の中の返信にある・
        // 見つからない・別の場所の投稿を指している（見つからない物と同じ扱い）。
        let reply = |root: &str, below: usize| {
            posts[..below]
                .iter()
                .rev()
                .find(|post| post.parent.as_deref() == Some(root))
                .map(|post| post.id.clone())
                .unwrap()
        };
        let threads: BTreeMap<String, String> = [
            ("p-7".to_owned(), reply("p-7", 150)),
            ("p-700".to_owned(), reply("p-700", 710)),
            ("p-14".to_owned(), "none".to_owned()),
            ("p-21".to_owned(), reply("p-7", 120)),
        ]
        .into_iter()
        .collect();
        reads.push(ReadMarks::from_parts(Some(mark(420)), threads));
        for read in &reads {
            for first in [0, SUMMARY_CHUNK, 2 * SUMMARY_CHUNK, 4 * SUMMARY_CHUNK] {
                same(&posts, read, first);
            }
        }
        // 比べた答えに中身があること（未読・対応待ち・メンション・スタンプ・スレッド）。
        let full = ChannelCounts::scan(&posts, &reads[4]);
        assert!(full.unread_mentions() > 0 && full.awaits().next().is_some());
        assert!(full.stamped().next().is_some());
        assert!(full.thread("p-7").is_some_and(|fold| fold.count > 0));
        assert!(full.tally.place(Some("p-7")).posts > 0);
    }

    #[test]
    fn 窓より前の_1_件を直した分を先に直すと_スレッドの時刻と加わった人のほかは全部をなめた答えと同じで_作り直すと全部同じ()
     {
        let posts = mixed(SUMMARY_CHUNK * 3);
        let first = SUMMARY_CHUNK * 2;
        let roots: Vec<String> = posts
            .iter()
            .filter(|post| post.parent.is_none())
            .map(|post| post.id.clone())
            .collect();
        let read = ReadMarks::from_parts(Some(posts[100].id.clone()), BTreeMap::new());
        let answer = crate::card::CardAnswer {
            at: 9_000,
            text: String::new(),
            answers: Vec::new(),
            declined: false,
            closed: false,
            delivered: None,
            reason: None,
            by_master: false,
        };
        // 直し方（区切り 1 の中）: 答えを待つカードに答える（p-211）・人の投稿のスタンプを外す（p-210）・人の投稿に
        // スタンプを付ける（p-205）・メンションの返信を消す（p-202）・返信を消す（p-214）・エージェントの根を消す（p-217）。
        type Change = Box<dyn Fn(&mut Post)>;
        let changes: Vec<(usize, Change)> = vec![
            (
                211,
                Box::new(move |post| post.card.as_mut().unwrap().answered = Some(answer.clone())),
            ),
            (210, Box::new(|post| post.reactions.clear())),
            (
                205,
                Box::new(|post| {
                    post.reactions = vec![Reaction {
                        stamp: "LGTM".to_owned(),
                        by: vec![Member::Agent("a-2".to_owned())],
                    }]
                }),
            ),
            (202, Box::new(|post| post.deleted_at = Some(9_000))),
            (214, Box::new(|post| post.deleted_at = Some(9_000))),
            (217, Box::new(|post| post.deleted_at = Some(9_000))),
        ];
        let mark_at = |posts: &[Post]| {
            let positions: HashMap<String, (usize, Option<String>)> = posts
                .iter()
                .enumerate()
                .map(|(at, post)| (post.id.clone(), (at, post.parent.clone())))
                .collect();
            move |id: &str| match positions.get(id) {
                Some((at, root)) => MarkPlace::At(*at, root.clone()),
                None => MarkPlace::Missing,
            }
        };
        // スレッドは返信の数だけを比べる（最後の時刻と加わった人は、作り直すまで前のまま）。
        let rough = |view: String| {
            view.lines()
                .filter(|line| !line.starts_with("threads="))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let thread_counts = |counts: &ChannelCounts| {
            roots
                .iter()
                .map(|root| counts.thread(root).map(|fold| fold.count))
                .collect::<Vec<_>>()
        };
        for (at, change) in &changes {
            let at = *at;
            let mut changed = posts.clone();
            change(&mut changed[at]);
            assert_ne!(changed[at], posts[at], "直し方 {at} は投稿を変える");
            let full = ChannelCounts::scan(&changed, &read);
            let prefix = PrefixCounts::scan(&posts[..first]);
            let before = prefix.chunk_rev(1).unwrap();
            let patched = prefix.patched([(at, &posts[at], &changed[at])]);
            assert_ne!(patched.chunk_rev(1), Some(before));
            assert_eq!(
                patched.stale_chunks().collect::<Vec<_>>(),
                vec![(1, patched.chunk_rev(1).unwrap())]
            );
            let windowed =
                ChannelCounts::scan_from(&patched, &mark_at(&changed), &changed[first..], &read);
            assert_eq!(
                rough(view(&windowed, &roots)),
                rough(view(&full, &roots)),
                "at={at}"
            );
            assert_eq!(thread_counts(&windowed), thread_counts(&full), "at={at}");
            // 裏で作り直した区切りに替えると、全部が同じ（読み始めの版が違えば替えない）。
            let rebuilt = ChunkCounts::scan(SUMMARY_CHUNK, &changed[SUMMARY_CHUNK..first]);
            assert!(patched.replaced(1, before, rebuilt.clone()).is_none());
            let replaced = patched
                .replaced(1, patched.chunk_rev(1).unwrap(), rebuilt)
                .unwrap();
            assert_eq!(replaced.stale_chunks().count(), 0);
            let windowed =
                ChannelCounts::scan_from(&replaced, &mark_at(&changed), &changed[first..], &read);
            assert_eq!(view(&windowed, &roots), view(&full, &roots), "at={at}");
        }
    }

    #[test]
    fn 要約の区切りを外す_足すと_その頭までをなめた要約と同じ() {
        let posts = mixed(SUMMARY_CHUNK * 4);
        let all = PrefixCounts::scan(&posts);
        assert_eq!(
            all.truncated(2),
            PrefixCounts::scan(&posts[..SUMMARY_CHUNK * 2])
        );
        assert_eq!(all.truncated(2).len(), SUMMARY_CHUNK * 2);
        let more = vec![
            ChunkCounts::scan(
                SUMMARY_CHUNK * 2,
                &posts[SUMMARY_CHUNK * 2..SUMMARY_CHUNK * 3],
            ),
            ChunkCounts::scan(SUMMARY_CHUNK * 3, &posts[SUMMARY_CHUNK * 3..]),
        ];
        assert_eq!(all.truncated(2).extended(more), all);
        assert_eq!(
            all.top_rows(),
            posts.iter().filter(|post| post.parent.is_none()).count()
        );
    }

    #[test]
    fn 窓より前の印を読めなければ_読み直してよい時刻まで覚え_過ぎたら数え直して正しい数を出す() {
        let posts = mixed(SUMMARY_CHUNK * 3);
        let first = SUMMARY_CHUNK * 2;
        let prefix = PrefixCounts::scan(&posts[..first]);
        let window = Posts::window(first, posts[first..].to_vec());
        let reply = posts[..SUMMARY_CHUNK]
            .iter()
            .rev()
            .find(|post| post.parent.as_deref() == Some("p-7"))
            .unwrap()
            .id
            .clone();
        let read = ReadMarks::from_parts(None, [("p-7".to_owned(), reply)].into_iter().collect());
        let scans = || crate::channel_counts::SCANS.with(std::cell::Cell::get);
        let now = std::time::Instant::now();
        // 読み直してよくなる時刻がまだ先（1 時間後）の口と、もう過ぎた口（時刻を待たないので、時間で落ちない）。
        let later = |_: &str| MarkPlace::Unreadable(now + std::time::Duration::from_secs(3600));
        let passed = |_: &str| MarkPlace::Unreadable(now);
        let at = |id: &str| match posts.iter().position(|post| post.id == id) {
            Some(at) => MarkPlace::At(at, posts[at].parent.clone()),
            None => MarkPlace::Missing,
        };
        let full = ChannelCounts::scan(&posts, &read);
        // 読めない間の答えは、読めたときの答えと違う（印より前も未読に数える）。読み直してよくなる時刻までは覚え、
        // 数えるたびに窓を数え直さない（読める口でも、時刻までは読み直さない）。
        let cache = CountsCache::default();
        let before = scans();
        let guessed = cache.get(&window, &read, &prefix, &later);
        assert_ne!(guessed.thread_unread("p-7"), full.thread_unread("p-7"));
        let again = cache.get(&window, &read, &prefix, &at);
        assert!(std::sync::Arc::ptr_eq(&guessed, &again));
        assert_eq!(scans(), before + 1);
        // 時刻を過ぎたら、版が同じでも数え直して正しい数を出す（数を古いまま残さない）。
        let cache = CountsCache::default();
        let guessed = cache.get(&window, &read, &prefix, &passed);
        assert_ne!(guessed.thread_unread("p-7"), full.thread_unread("p-7"));
        let counted = cache.get(&window, &read, &prefix, &at);
        assert_eq!(counted.thread_unread("p-7"), full.thread_unread("p-7"));
        // 正しい数は覚える（次は読めない口でも同じ答え）。
        let kept = cache.get(&window, &read, &prefix, &later);
        assert!(std::sync::Arc::ptr_eq(&counted, &kept));
    }

    #[test]
    fn 重ねた答えは要約ごとに_1_度だけ作る() {
        let prefix = PrefixCounts::scan(&mixed(SUMMARY_CHUNK * 2));
        let once = prefix.merged();
        assert!(std::sync::Arc::ptr_eq(&once, &prefix.merged()));
        assert!(once.waiting_cards().next().is_some());
    }

    #[test]
    fn 未読は_印のある区切りだけを二分探索して数える() {
        let posts = mixed(SUMMARY_CHUNK * 3);
        let prefix = PrefixCounts::scan(&posts);
        let all = prefix.unread_after(None, None);
        // 印の位置より後ろの「人以外の、消していない直下の投稿」を、頭から数えた数と同じ。
        for mark in [
            0,
            1,
            SUMMARY_CHUNK - 1,
            SUMMARY_CHUNK,
            SUMMARY_CHUNK * 2 + 5,
        ] {
            let expected = posts
                .iter()
                .enumerate()
                .filter(|(at, post)| {
                    *at > mark
                        && post.parent.is_none()
                        && post.author != Member::User
                        && !post.deleted()
                })
                .count();
            assert_eq!(prefix.unread_after(None, Some(mark)).posts, expected);
        }
        // 印が無ければ、直下の未読になり得る投稿の全部（頭から数えた数と同じ）。
        let every = posts
            .iter()
            .filter(|post| post.parent.is_none() && post.author != Member::User && !post.deleted())
            .count();
        assert_eq!(all.posts, every);
    }
}
