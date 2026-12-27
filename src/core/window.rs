//! 投稿の範囲の読み込み: メモリに持つ範囲を広げる・縮める依頼と、その答えの反映。
//!
//! 見ている投稿を動かさないための合わせ直しは画面が行います。残す投稿は [`ShownRanges`] で受け取り、画面で行うことは
//! [`ChannelsEffect`] で頼みます。

use super::{ChannelsEffect, Core, PrefixEdit, ReadBottom, Shown};
use crate::{
    channel::{self, Post},
    channel_summary::ChunkCounts,
    post_window::{
        BuildJob, Built, Done, HeadJob, PrefetchJob, ReadError, SummarizeJob, WidenJob, Widened,
    },
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

/// 範囲を縮めても残す投稿。画面が、依頼するときと答えを受け取るときに、そのチャンネルの分を集めます。
#[derive(Debug, Default)]
pub(crate) struct KeptPosts {
    /// 開いているスレッドの根や編集中の投稿など（ID）。
    pub posts: HashSet<String>,
    /// 見えている一番上の投稿（ID）。見ないときは `None`。
    pub top: Option<String>,
}

/// 範囲を縮めても残す物を、画面が [`Core::step`] のたびに伝える分。縮める物があるチャンネル（公開した `resizing`）だけを集めます。
#[derive(Clone, Debug, Default)]
pub(crate) struct ShownRanges(pub HashMap<String, ShownRange>);

/// チャンネル 1 つの、画面が使っている投稿（ID）。
#[derive(Clone, Debug, Default)]
pub(crate) struct ShownRange {
    /// 中央に出しているチャンネルか（フォーカスに関わらない）。
    pub viewed: bool,
    /// 開いているスレッドの根、移動する先、編集中の投稿、画像の拡大と削除の確認のダイアログの投稿。
    pub posts: HashSet<String>,
    /// 下書きのあるスレッドの根。
    pub draft_roots: HashSet<String>,
    /// 見えている（見ていないチャンネルでは、見えていた）一番上の投稿と、一番下に付いていたか。
    pub top: Option<(String, bool)>,
}

impl ShownRange {
    /// 残す投稿。遠い所を捨てるとき（`trim`）は、下書きのあるスレッドの根も残します。一番下に付いているときと、見ていない
    /// チャンネルでは、一番上の投稿を見ません（少し上へ戻せば、起動した後と同じに空け場所から読み足す）。
    pub(crate) fn kept(&self, trim: bool) -> KeptPosts {
        let mut posts = self.posts.clone();
        if trim {
            posts.extend(self.draft_roots.iter().cloned());
        }
        let top = self.top.as_ref();
        let top = top.filter(|(_, bottom)| !trim || (self.viewed && !bottom));
        KeptPosts {
            posts,
            top: top.map(|(post, _)| post.clone()),
        }
    }
}

/// 投稿を範囲に入れられなかった理由。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WantError {
    /// 投稿の位置を読めない。
    Unreadable,
    /// 範囲を広げる読み込みを依頼できない。
    NotSent,
}

/// 範囲を広げる読み込みの答えを反映した結果。
#[derive(Debug)]
pub(crate) enum Widening {
    /// 広げていない（使わない答えだった・読み直しを依頼した）。
    Unchanged,
    /// 広げず、読み直しも依頼できなかった。
    NotSent,
    Unreadable(ReadError),
    /// 広げた。`next` は、続きの依頼ができたか（続きが無いときも真）。
    Widened {
        next: bool,
    },
}

/// 範囲を 1 度調べた答え（`Core::scan_window`）。
struct WindowScan<'a> {
    /// 縮めてよい頭の上限（区切りの頭）。
    limit: usize,
    /// 直下の印の投稿と、その全体の位置（範囲の中にあれば）。
    mark: Option<(usize, &'a Post)>,
    /// 範囲の中の、直下の最初の未読に数え得る投稿の全体の位置。
    first_unread: Option<usize>,
}

/// 別のスレッドで読んだ投稿 `post` に、依頼したとき（`since`）より後の直しを当てます（一番新しい物）。
fn patched_post(edits: &[PrefixEdit], channel: &str, since: u64, post: &mut Post) {
    if let Some(edit) = edits
        .iter()
        .rev()
        .find(|edit| edit.channel == channel && edit.seq > since && edit.post.id == post.id)
    {
        *post = edit.post.clone();
    }
}

/// 覚えた「範囲の先頭の 1 つ前に描く直下の投稿」が、もう直下に出ない（消して、返信も無い）か。そのときは、その前の
/// 投稿を別のスレッドで読み直す（`Core::refresh_heads`。全部を持つときと同じ投稿と比べるため）。
pub(crate) fn head_hidden(post: &Post, counts: &crate::channel_counts::ChannelCounts) -> bool {
    post.deleted() && !counts.thread(&post.id).is_some_and(|fold| fold.count > 0)
}

impl Core {
    /// チャンネル `channel` の投稿 `id` を範囲に入れたい（飛ぶ先・開くスレッドの根）。範囲の中なら何もせず真。範囲より前
    /// なら、その投稿の `WINDOW_MARGIN` 前まで範囲を広げる読みを別のスレッドで始め、偽（読み終えたら、次のフレームで範囲に入る）。
    /// 無い投稿は真（前と同じく、送らない・開かない）。読めない・依頼できないときは `Err`。
    pub(crate) fn want_post(&mut self, channel: usize, id: &str) -> Result<bool, WantError> {
        let held = &self.channels[channel];
        if held.posts.first() == 0 || held.find(id).is_some() {
            return Ok(true);
        }
        match held.archive.place(&held.id, id) {
            crate::channel_counts::MarkPlace::At(at, _) if at < held.posts.first() => {
                self.window_wants.push((held.id.clone(), at));
                // 依頼できなければ（保存しない・スレッドを起動できない）、待ちを外すのも知らせるのも呼ぶ側が行う。
                if self.request_widen(channel) {
                    Ok(false)
                } else {
                    Err(WantError::NotSent)
                }
            }
            crate::channel_counts::MarkPlace::Unreadable(_) => Err(WantError::Unreadable),
            _ => Ok(true),
        }
    }

    /// チャンネル `channel` に、範囲に入れたい投稿（`window_wants`）があれば、一番古い物まで範囲を広げる読みを依頼します
    /// （同じ依頼は重ねない）。届いた物は外します。依頼できなければ偽
    /// （待ちは残すので、呼ぶ側が `forget_wants` で外す）。
    pub(crate) fn request_widen(&mut self, channel: usize) -> bool {
        let held = &self.channels[channel];
        let first = held.posts.first();
        let id = held.id.clone();
        self.window_wants
            .retain(|(want, at)| *want != id || *at < first);
        let Some(at) = self
            .window_wants
            .iter()
            .filter(|(want, _)| *want == id)
            .map(|(_, at)| *at)
            .min()
        else {
            return true;
        };
        let from = crate::post_window::head_for(at);
        let job = crate::post_window::Job::Widen(crate::post_window::WidenJob {
            channel: id.clone(),
            from,
            to: first,
            since: self.edit_seq,
            generation: self.window_generation,
        });
        self.window.send(job)
    }

    /// 投稿の範囲の仕事を 1 回進めます: 依頼し、届いた答えを反映します。`Core::step` の始めに呼びます（届いた物を通知や
    /// 既読に反映する前。画面に頼むことも、ほかの依頼より先に並ぶ）。`bottom` は、前の描画で一番下まで出ていたか。
    pub(crate) fn sync_ranges(&mut self, ranges: &ShownRanges, bottom: &ReadBottom, shown: &Shown) {
        #[cfg(test)]
        {
            self.trim_wait = None;
        }
        let viewed = shown.screen.as_ref().map(|place| place.channel.as_str());
        self.note_back_to_bottom(bottom);
        self.forget_unseen_wants(viewed);
        if let Some(index) = viewed.and_then(|id| self.channel_index(id)) {
            self.refresh_head(index);
        }
        self.request_builds();
        // スマホが開いているかは、読み足したチャンネルがあるときだけ調べる。
        let widened = self.widened.iter();
        let phone = widened.filter(|id| self.phone_reads(id)).cloned().collect();
        if let Some(wait) = self.collect_trims(viewed, &phone) {
            self.trim_wake_after(wait);
        }
        self.request_trims(ranges);
        for done in self.window.finished() {
            match done {
                Done::Widen(job, read) => self.range_widened(&job, *read, shown),
                Done::Build(job, read) => self.range_built(&job, read, ranges),
                Done::Summarize(job, read) => {
                    let error = self.summarized(&job, read);
                    self.range_unread(error);
                }
                Done::Head(job, read) => {
                    if let Some(wait) = self.head_read(job, read) {
                        self.wake_after(wait);
                    }
                }
                Done::Prefetch(job, read) => {
                    let error = self.bodies_read(&job, read);
                    self.range_unread(error);
                }
            }
        }
        self.drop_prefix_edits();
    }

    /// 遠い所を捨てる処理が、もう一度進めるよう頼むときは、いつもここを通します（テストで、ほかの物が頼んだ待ちと分ける）。
    fn trim_wake_after(&mut self, wait: Duration) {
        self.wake_after(wait);
        #[cfg(test)]
        {
            self.trim_wait = Some(self.trim_wait.map_or(wait, |before| before.min(wait)));
        }
    }

    /// 読み足して広がったチャンネルで、一番下に戻った: 遠い所を捨てられるか見ます（戻った時だけ）。依頼し直してよい時刻を
    /// 待っている間は見ません（時刻に `collect_trims` が見る）。
    fn note_back_to_bottom(&mut self, bottom: &ReadBottom) {
        let Some((id, true)) = &bottom.top else {
            return;
        };
        if !self.viewing.bottom.shows_end(&self.viewing.bottom.top, id)
            && self.widened.contains(id)
            && !self.trim_retry.contains_key(id)
        {
            self.trim_wanted.insert(id.clone());
        }
    }

    /// 遠い所を捨てる要約の作成を依頼します（`request_trim`）。画面が残す物をまだ伝えていないチャンネルは、次の回に延ばします。
    pub(crate) fn request_trims(&mut self, ranges: &ShownRanges) {
        let wanted: Vec<String> = self.trim_wanted.iter().cloned().collect();
        for id in wanted {
            let range = ranges.0.get(&id);
            // アーカイブか削除で一覧から外れたチャンネルの分は、待っても届かない。延ばさず、`trim_ready` で待ちから外す。
            if range.is_none() && self.channel_index(&id).is_some() {
                self.trim_wake_after(Duration::ZERO);
                continue;
            }
            if let Some(index) = self.trim_ready(&id)
                && let Some(range) = range
            {
                self.request_trim(index, &range.kept(true), range.viewed);
            }
        }
    }

    fn range_unread(&mut self, error: Option<ReadError>) {
        if let Some(error) = error {
            let detail = error.detail(|key| self.l.t(key));
            self.fail("post_read_failed", detail);
        }
    }

    /// 範囲を広げる読み込みの答えを反映し、画面に合わせ直しを頼みます。
    pub(crate) fn range_widened(
        &mut self,
        job: &WidenJob,
        read: Result<Widened, ReadError>,
        shown: &Shown,
    ) {
        let screen = shown.screen.as_ref();
        let viewed = screen.map(|place| place.channel.as_str());
        let phone = self.phone_reads(&job.channel);
        let widening = self.window_widened(job, read, viewed, phone);
        let Some(index) = self.channel_index(&job.channel) else {
            return;
        };
        match widening {
            Widening::Unchanged => {}
            Widening::NotSent => self.widen_failed(index),
            Widening::Unreadable(error) => {
                self.forget_wants(&job.channel);
                let reason = error.detail(|key| self.l.t(key));
                self.tell_channels(ChannelsEffect::WidenFailed {
                    channel: job.channel.clone(),
                    reason,
                });
            }
            Widening::Widened { next } => {
                // 未読の線の位置は、この後の既読の反映で変わる前に決める。
                let root = screen
                    .filter(|place| place.channel == job.channel)
                    .and_then(|place| place.thread.as_deref());
                self.tell_widened(index, root);
                if !next {
                    self.widen_failed(index);
                }
            }
        }
    }

    /// 範囲が広がったことを画面に知らせます。`root` は、未読の線を決めるスレッドの根です。
    fn tell_widened(&mut self, index: usize, root: Option<&str>) {
        let held = &self.channels[index];
        let thread = root.filter(|root| held.find(root).is_some()).map(|root| {
            let unread = held.first_unread(channel::ReadPlace::Thread(root));
            (root.to_owned(), unread)
        });
        let channel = held.id.clone();
        self.tell_channels(ChannelsEffect::RangeChanged {
            channel,
            widened: true,
            thread,
        });
    }

    /// 画面が頼んだ投稿を範囲に入れます。頼んでから届くまでに範囲に入っていれば、画面が待ち続けないよう、すぐに
    /// 知らせます。
    pub(in crate::core) fn bring_post(&mut self, index: usize, post: &str) {
        match self.want_post(index, post) {
            Ok(false) => {}
            Ok(true) if self.channels[index].find(post).is_some() => {
                self.tell_widened(index, Some(post));
            }
            Ok(true) | Err(_) => self.widen_failed(index),
        }
    }

    /// 範囲を縮めるための要約の答えを反映し、縮めたら、画面に合わせ直しを頼みます。
    pub(crate) fn range_built(
        &mut self,
        job: &BuildJob,
        read: Result<Built, ReadError>,
        ranges: &ShownRanges,
    ) {
        let trim = job.to.is_some();
        let kept = match ranges.0.get(&job.channel) {
            Some(range) => range.kept(trim),
            None => {
                // 画面が残す物をまだ伝えていない: 縮めずに捨て、次の回に作り直す。
                if let Some(index) = self.channel_index(&job.channel) {
                    self.channels[index].posts.take_edits();
                    if trim {
                        self.trim_wanted.insert(job.channel.clone());
                        self.widened.insert(job.channel.clone());
                    }
                    self.trim_wake_after(Duration::ZERO);
                }
                return;
            }
        };
        if self.window_built(job, read, &kept) {
            self.tell_channels(ChannelsEffect::RangeChanged {
                channel: job.channel.clone(),
                widened: false,
                thread: None,
            });
        }
    }

    /// 範囲を縮めるか、縮められるか見る物があるチャンネル（ID）。画面は、この分だけ残す物を伝えます。
    pub(crate) fn resizing_channels(&self) -> impl Iterator<Item = &str> {
        let channels = self.channels.iter().map(|channel| channel.id.as_str());
        channels.filter(|&id| {
            self.shrink_wanted.contains(id)
                || self.widened.contains(id)
                || self.trim_wanted.contains(id)
                || self.window.building(id)
        })
    }

    /// 範囲を広げる読み込みを待っているチャンネル（ID）。
    pub(crate) fn widening_channels(&self) -> impl Iterator<Item = &str> {
        let channels = self.channels.iter().map(|channel| channel.id.as_str());
        channels.filter(|id| self.window.widening(id))
    }

    /// チャンネル `id` の、範囲に入れたい投稿の待ちを外します。
    pub(crate) fn forget_wants(&mut self, id: &str) {
        self.window_wants.retain(|(want, _)| want != id);
    }

    /// 範囲を縮めたいチャンネル（`shrink_wanted`）の要約を、別のスレッドで作るよう依頼します（チャンネルごとに 1 つまで）。
    /// DB は手元と同じでなければならないので、先に手元の変えた所を書きます（書けなければ、このフレームは依頼しない）。
    /// 作っている間の手元の直しは控え（`Posts::track`）、受け取るときにその区切りだけ手元から作り直します。
    pub(crate) fn request_builds(&mut self) {
        let wanted: Vec<String> = self.shrink_wanted.iter().cloned().collect();
        for id in wanted {
            let Some(index) = self.channel_index(&id) else {
                self.shrink_wanted.remove(&id);
                continue;
            };
            if self.channels[index].posts.first() > 0 || self.channels[index].archived {
                self.shrink_wanted.remove(&id);
                continue;
            }
            if self.window.building(&id) || !self.flushed_for_window(index) {
                continue;
            }
            let held = &mut self.channels[index];
            let job = crate::post_window::BuildJob {
                channel: id.clone(),
                from: 0,
                to: None,
                total: held.posts.total(),
                mark: held.read.get(channel::ReadPlace::Top).map(str::to_owned),
                base: crate::post_window::BasePrefix(held.prefix.clone()),
            };
            held.posts.track();
            if !self.window.send(crate::post_window::Job::Build(job)) {
                self.shrink_wanted.remove(&id);
            }
        }
    }

    /// 読み足して広がったチャンネル（`widened`）のうち、遠い所を捨てられるか見る物を `trim_wanted` に移し
    /// ます。見なくなったチャンネルは、すぐに見ます。見ているチャンネルは、一番下に戻ったとき（`note_back_to_bottom`）か、
    /// 読み足してから `TRIM_AFTER` が経ったときに見ます。要約を作れなかった・依頼できなかったチャンネルは、見ている・
    /// 見ていないによらず、依頼し直してよい時刻（`trim_retry`。`TRIM_RETRY` 後）まで見ず、その時刻に見ます。
    ///
    /// 次に見る時刻までの待ち時間を返します（待つ物が無ければ `None`）。描き直しは `sync_ranges` が毎回頼みます。`shown` は
    /// 表示中のチャンネル（フォーカスによらない）、`phone` は読み足した物のうちスマホが開いているチャンネル。
    pub(crate) fn collect_trims(
        &mut self,
        shown: Option<&str>,
        phone: &HashSet<String>,
    ) -> Option<Duration> {
        let now = std::time::Instant::now();
        let mut wait: Option<std::time::Duration> = None;
        let mut wait_until = |at: std::time::Instant| {
            let left = at - now;
            wait = Some(wait.map_or(left, |wait| wait.min(left)));
        };
        let due = match self.trim_due {
            Some(at) if now >= at => {
                self.trim_due = None;
                true
            }
            Some(at) => {
                wait_until(at);
                false
            }
            None => false,
        };
        // 依頼し直してよい時刻が来たチャンネルは、見ているチャンネルでもここで見る（もう広がっていなければ外すだけ）。
        let mut retried = HashSet::new();
        let widened = &self.widened;
        self.trim_retry.retain(|id, at| {
            if now < *at && widened.contains(id) {
                return true;
            }
            retried.insert(id.clone());
            false
        });
        for at in self.trim_retry.values() {
            wait_until(*at);
        }
        for id in &self.widened {
            // スマホが開いている間は捨てない（捨てると、また読み足すことになる）。
            if self.trim_retry.contains_key(id) || phone.contains(id) {
                continue;
            }
            if due || retried.contains(id) || shown != Some(id.as_str()) {
                self.trim_wanted.insert(id.clone());
            }
        }
        wait
    }

    /// チャンネル `id` の遠い所を捨てる依頼が失敗した: 広がった印を戻し、`TRIM_RETRY` 後まで依頼し直しません。
    fn trim_failed(&mut self, id: &str) {
        self.widened.insert(id.to_owned());
        self.trim_retry.insert(
            id.to_owned(),
            std::time::Instant::now() + crate::post_window::TRIM_RETRY,
        );
    }

    /// 遠い所を捨てたいチャンネル `id`（`trim_wanted`）の位置。まだ依頼できない・もう依頼しなくてよいときは `None`。
    /// 範囲を広げている・要約を作っている間は待ちます。書けないチャンネルは、書けるまで依頼しません（`flushed_for_window`）。
    pub(crate) fn trim_ready(&mut self, id: &str) -> Option<usize> {
        let Some(index) = self.channel_index(id) else {
            self.trim_wanted.remove(id);
            self.widened.remove(id);
            return None;
        };
        // 依頼し直してよい時刻の前（一番下に戻ったなど、ほかの出来事で入った）: 依頼せず、時刻に `collect_trims` が見る。
        if self.trim_retry.contains_key(id) {
            self.trim_wanted.remove(id);
            return None;
        }
        if self.window.building(id) || self.window.widening(id) || !self.flushed_for_window(index) {
            return None;
        }
        self.trim_wanted.remove(id);
        Some(index)
    }

    /// 外す範囲の要約を別のスレッドで作るよう依頼します（DB から読む。外す投稿はメモリにもあるが、ここでは調べない）。
    /// `kept` は残す物、`shown` は表示中か。外せる所が無ければ、見ていないチャンネルは広がった記録も外します
    /// （見ているチャンネルは、一番下に戻ったときなどにまた見る）。
    pub(crate) fn request_trim(&mut self, index: usize, kept: &KeptPosts, shown: bool) {
        let id = self.channels[index].id.clone();
        let Some(to) = self.trim_target(index, kept) else {
            if !shown {
                self.widened.remove(&id);
            }
            return;
        };
        self.widened.remove(&id);
        let held = &mut self.channels[index];
        let job = crate::post_window::BuildJob {
            channel: id.clone(),
            from: held.posts.first(),
            to: Some(to),
            total: held.posts.total(),
            mark: None,
            base: crate::post_window::BasePrefix(held.prefix.clone()),
        };
        held.posts.track();
        // 依頼できなければ（別のスレッドが止まった。知らせは `Worker` が出す）、広がった印を戻し、`TRIM_RETRY` 後まで依頼し
        // 直さない（描くたびにスレッドを起動し直さない）。
        if !self.window.send(crate::post_window::Job::Build(job)) {
            self.trim_failed(&id);
        }
    }

    /// 遠い所を捨てるときの新しい範囲の先頭（区切りの頭）。起動時と同じ決まり（`head_of`。直下の既読の印・最初の未読・
    /// 末尾から `WINDOW_MIN`）で決めた頭と、捨てない物（`shrink_limit`）より前で、今の範囲の先頭から `TRIM_MIN` 以上
    /// 外せるときだけ返します。印の位置・最初の未読が手元で決められないとき（印が範囲より前・範囲より前に未読がある）は
    /// 捨てません。
    fn trim_target(&self, index: usize, kept: &KeptPosts) -> Option<usize> {
        use crate::post_window::{TRIM_MIN, TopMark, window_head};
        let held = &self.channels[index];
        let first = held.posts.first();
        let total = held.posts.total();
        if held.archived || first + TRIM_MIN > total {
            return None;
        }
        let mark_id = held.read.get(channel::ReadPlace::Top);
        // 印が無く、範囲より前に未読がある: 最初の未読は範囲より前なので、捨てられる所は無い。
        if mark_id.is_none() && held.prefix.unread_after(None, None).posts > 0 {
            return None;
        }
        let scan = self.scan_window(index, kept, true, mark_id);
        let mark = match mark_id {
            None => TopMark::None,
            // 印が範囲の中に無い: 範囲より前か、無い投稿か（手元では見分けられない）。捨てない。
            Some(_) => TopMark::of(Some(scan.mark?)),
        };
        let to = window_head(mark, scan.first_unread, total).min(scan.limit);
        (to >= first + TRIM_MIN).then_some(to)
    }

    /// 範囲を 1 度だけ調べて、縮めてよい頭の上限（`shrink_limit`）と、直下の印 `mark` の位置と投稿・最初の未読の
    /// 位置（遠い所を捨てるときの範囲の先頭）を出します（残す投稿ごとに範囲を調べ直さない）。
    fn scan_window<'a>(
        &'a self,
        index: usize,
        kept: &KeptPosts,
        trim: bool,
        mark: Option<&str>,
    ) -> WindowScan<'a> {
        let channel = &self.channels[index];
        let keep_above = if trim {
            crate::post_window::TRIM_KEEP_ABOVE
        } else {
            0
        };
        let first = channel.posts.first();
        let mut limit = channel.posts.total();
        let mut scan = WindowScan {
            limit: 0,
            mark: None,
            first_unread: None,
        };
        for (offset, post) in channel.posts.iter().enumerate() {
            let at = first + offset;
            if kept.posts.contains(&post.id) {
                limit = limit.min(at);
            }
            if kept.top.as_deref() == Some(post.id.as_str()) {
                limit = limit.min(at.saturating_sub(keep_above));
            }
            if mark == Some(post.id.as_str()) {
                scan.mark = Some((at, post));
            }
            if scan.first_unread.is_none() && crate::post_window::top_unread(post) {
                scan.first_unread = Some(at);
            }
        }
        let chunk = crate::channel_summary::SUMMARY_CHUNK;
        scan.limit = limit / chunk * chunk;
        scan
    }

    /// 範囲を縮めてよい頭の上限（全体の位置。区切りの頭）。見ている一番上の行・開いているスレッドの根・飛んでいる
    /// 先・直している投稿・画像の拡大と削除の確認のダイアログの投稿より前だけを縮めます（見ている物を手元から外さない）。
    /// 遠い所を捨てるとき（`trim`）は、見ているチャンネルでは見えている一番上から `TRIM_KEEP_ABOVE` 前までを残し、
    /// 見ていないチャンネルでは見えていた一番上を見ません（戻ったら、範囲より前なら広げてから合わせる。
    /// `select_channel`）。下書きのあるスレッドの根より前だけにします。
    fn shrink_limit(&self, index: usize, kept: &KeptPosts, trim: bool) -> usize {
        self.scan_window(index, kept, trim, None).limit
    }

    /// 範囲より前の空け場所が見えた: 範囲の先頭から `WINDOW_PREPEND_CHUNKS` 区切りまで広げる読みを依頼します（空け場所が
    /// 見えている間は、読み終えるたびに次を依頼する）。
    /// 依頼できなければ偽。
    pub(crate) fn widen_for_spacer(&mut self, index: usize) -> bool {
        let held = &self.channels[index];
        let first = held.posts.first();
        if first == 0 || self.window.widening(&held.id) {
            return true;
        }
        let chunk = crate::channel_summary::SUMMARY_CHUNK;
        let from = first.saturating_sub(crate::post_window::WINDOW_PREPEND_CHUNKS * chunk);
        // `head_for` は WINDOW_MARGIN 前の区切りまで広げるので、その分だけ先を依頼する。
        let at = (from + crate::post_window::WINDOW_MARGIN).min(first - 1);
        self.window_wants.push((held.id.clone(), at));
        self.request_widen(index)
    }

    /// 範囲を縮めるための要約の答え（`request_builds`・`request_trims`）。作っている間に手元で直した区切りは、その
    /// 区切りだけ手元から作り直し、縮めてよい所（`shrink_limit`。受け取るときの見ている所で決め直す）までで縮めます。
    /// 依頼したときと範囲の先頭が違えば（読み足した・ほかに縮めた）、捨てます。`kept` は、受け取ったときに残す物。縮めたら真を返します。
    pub(crate) fn window_built(
        &mut self,
        job: &crate::post_window::BuildJob,
        read: Result<crate::post_window::Built, crate::post_window::ReadError>,
        kept: &KeptPosts,
    ) -> bool {
        let trim = job.to.is_some();
        let Some(index) = self.channel_index(&job.channel) else {
            self.shrink_wanted.remove(&job.channel);
            return false;
        };
        let held = &mut self.channels[index];
        let edits = held.posts.take_edits();
        if held.posts.first() != job.from {
            self.shrink_wanted.remove(&job.channel);
            return false;
        }
        let crate::post_window::Built {
            head,
            mut chunks,
            ready,
        } = match read {
            Ok(built) => built,
            // 作れなければ、縮めずに全部を持ち続ける（前と同じ）。遠い所を捨てるときは、広がった印を戻し、見ている・
            // 見ていないによらず `TRIM_RETRY` 後まで依頼し直さない（`trim_failed`・`collect_trims`）。
            Err(_) => {
                self.shrink_wanted.remove(&job.channel);
                if trim {
                    self.trim_failed(&job.channel);
                }
                return false;
            }
        };
        // 位置の分からない変え方をした（まれ）: 作り直す（次のフレームでまた依頼する）。
        let Some(edits) = edits else {
            if trim {
                self.trim_wanted.insert(job.channel.clone());
                self.widened.insert(job.channel.clone());
            }
            return false;
        };
        let chunk = crate::channel_summary::SUMMARY_CHUNK;
        let mut dirty: Vec<usize> = edits
            .into_iter()
            .filter_map(|at| at.checked_sub(job.from))
            .map(|at| at / chunk)
            .filter(|&index| index < chunks.len())
            .collect();
        dirty.sort_unstable();
        dirty.dedup();
        // 別のスレッドが重ねた答えまで作った要約は、作り直す区切りが無く、範囲より前の要約が依頼したときと同じ番号のときだけ
        // 使う（遅れて届いた答えで、間に要約が替わっていれば捨てる）。
        let mut ready =
            (dirty.is_empty() && held.prefix.rev() == job.base.0.rev()).then_some(ready);
        for at in dirty {
            chunks[at] = crate::channel_summary::ChunkCounts::scan(
                job.from + at * chunk,
                &held.posts.items()[at * chunk..(at + 1) * chunk],
            );
        }
        // 手元の変えた所が DB に書けていなければ、縮めない（書けていない変更が手元から消えるため）。次のフレームで
        // 作り直しを依頼する。
        if !self.flushed_for_window(index) {
            if trim {
                self.trim_wanted.insert(job.channel.clone());
                self.widened.insert(job.channel.clone());
            }
            return false;
        }
        self.shrink_wanted.remove(&job.channel);
        let first = head.min(self.shrink_limit(index, kept, trim));
        // 遠い所を捨てるときは、受け取るときの見ている所で決め直しても `TRIM_MIN` 以上外せるときだけ（依頼してから上へ
        // 戻した: 少しだけ捨てて、すぐ読み直すことはしない）。広がった印は残し、次の出来事でまた見る。
        if trim && first < job.from + crate::post_window::TRIM_MIN {
            self.widened.insert(job.channel.clone());
            return false;
        }
        if first <= job.from {
            return false;
        }
        // 見ている所などで、作った区切りの一部だけを使うときも、別のスレッドの要約は使わない（区切りが違う）。
        if first != head {
            ready = None;
        }
        chunks.truncate((first - job.from) / chunk);
        let saved = self.saved_posts.get(&job.channel) == Some(&self.channels[index].posts.rev());
        let held = &mut self.channels[index];
        // 別のスレッドの要約を使えなければ、今の形のとおり呼び出し元のスレッドで区切りを足して重ねる（答えは同じ）。
        match ready {
            Some(prefix) => held.shrink_to(first, prefix),
            None => held.shrink(first, chunks),
        }
        // 外したのは DB にある投稿なので、書き直さない（書いた番号も合わせる）。
        if saved {
            self.saved_posts
                .insert(job.channel.clone(), held.posts.rev());
        }
        true
    }

    /// 受信箱の行の本文 `wanted`（チャンネルの ID と投稿の ID）を、別のスレッドで読むよう依頼します。
    pub(crate) fn send_inbox_bodies(&mut self, wanted: Vec<(String, Vec<String>)>) {
        for (channel, ids) in wanted {
            let Some(index) = self.channel_index(&channel) else {
                continue;
            };
            let mut job = crate::post_window::PrefetchJob {
                channel,
                ids,
                forgets: self.channels[index].archive.forgets(),
            };
            // 依頼したあとに一部をほかの所で読むと ID の並びが変わるので、依頼ではなく ID ごとに重なりを除く。
            self.window.drop_requested(&mut job);
            if !job.ids.is_empty() {
                self.window.send(crate::post_window::Job::Prefetch(job));
            }
        }
    }

    /// 見ているチャンネル（位置 `index`）の、覚えた「範囲の先頭の 1 つ前に描く直下の投稿」がもう直下に出ない（消した）なら、その前の
    /// 投稿を別のスレッドで読み直すよう依頼します（同じ依頼は重ねない。読み直しを待っている間は依頼しない）。
    pub(crate) fn refresh_head(&mut self, index: usize) {
        let Some(held) = self.channels.get(index) else {
            return;
        };
        if held.posts.first() == 0
            || self
                .head_retry_at
                .is_some_and(|at| std::time::Instant::now() < at)
        {
            return;
        }
        let Some(head) = held.before_head.as_ref() else {
            return;
        };
        if !head_hidden(head, &held.counts()) {
            return;
        }
        // 別のスレッドは DB を読むので、手元の範囲の変えた所（返信を消したなど）を先に書く。書けない間は、DB が手元より
        // 古く、答えもまだ出ない形のままなので依頼しない（書けないことは `flush_posts` が 1 度だけ知らせる。書けたら
        // 次のフレームで依頼する）。
        let id = held.id.clone();
        if !self.flushed_for_window(index) {
            return;
        }
        let held = &self.channels[index];
        let job = crate::post_window::HeadJob {
            channel: id,
            before: held.posts.first(),
            since: self.edit_seq,
        };
        // 同じ範囲の先頭と直しの番号で読んだ答えが、まだ直下に出ない形だった: 何かが変わるまで続けて依頼しない（読む→起こす→
        // 依頼するを回し続けない）。
        if self.head_settled.as_ref() == Some(&job) {
            return;
        }
        self.head_retry_at = None;
        self.window.send(crate::post_window::Job::Head(job));
    }

    /// 見ていないチャンネルの、範囲に入れたい投稿の待ちを外します（別の所へ移ったら、
    /// 見ていないチャンネルを広げない）。
    pub(crate) fn forget_unseen_wants(&mut self, shown: Option<&str>) {
        let before = self.window_wants.len();
        self.window_wants
            .retain(|(want, _)| shown == Some(want.as_str()));
        // 待ちを外したら世代を進める（外した待ちのために依頼した読みの答えは、戻ってきても使わない）。
        if self.window_wants.len() != before {
            self.window_generation += 1;
        }
    }

    /// 範囲を広げる読みの答え（`sync_ranges`）。
    /// `shown` は表示中のチャンネル（フォーカスによらない）、`phone` はスマホがこのチャンネルを開いているか。
    pub(crate) fn window_widened(
        &mut self,
        job: &crate::post_window::WidenJob,
        read: Result<crate::post_window::Widened, crate::post_window::ReadError>,
        shown: Option<&str>,
        phone: bool,
    ) -> Widening {
        let channel = job.channel.as_str();
        let Some(index) = self.channel_index(channel) else {
            // チャンネルが無くなった: 待ちも外す。
            self.window_wants.retain(|(want, _)| want != channel);
            return Widening::Unchanged;
        };
        // 読んでいる間に別の所へ移った（戻ってきた後も）: 外した待ちの答えは使わない（世代が違う）。見ていない
        // チャンネルも広げない。戻ったら、そのときの位置から依頼し直す。
        // スマホが開いているチャンネルは、Mac で見ていなくても広げる。
        if !phone && (job.generation != self.window_generation || shown != Some(channel)) {
            return Widening::Unchanged;
        }
        let held = &self.channels[index];
        if held.posts.first() != job.to {
            // 範囲が動いた: 捨てて、まだ必要な分を読み直す（範囲が動くのは、広げた・縮めたときだけなので終わる）。
            return if self.request_widen(index) {
                Widening::Unchanged
            } else {
                Widening::NotSent
            };
        }
        match read {
            Ok((mut posts, mut before)) => {
                // 読んでいる間に直した投稿は、直した形に差し替える（捨てて読み直さない。続けて直されても終わる）。
                for post in posts.iter_mut().chain(before.as_mut()) {
                    patched_post(&self.prefix_edits, channel, job.since, post);
                }
                let saved = self.saved_posts.get(channel) == Some(&held.posts.rev());
                let held = &mut self.channels[index];
                held.widen(posts, before);
                // 足した投稿は DB から読んだ物なので、書き直さない（書いた番号も合わせる）。
                if saved {
                    self.saved_posts
                        .insert(channel.to_owned(), held.posts.rev());
                }
                // 広がった範囲は、見なくなった・一番下に戻った・`TRIM_AFTER` が経ったときに遠い所を捨てる（時間は、
                // その時刻に画面を起こして見る。`collect_trims`）。読み足すたびに、時刻を先へ送る。
                self.widened.insert(channel.to_owned());
                self.trim_due = Some(std::time::Instant::now() + crate::post_window::TRIM_AFTER);
                Widening::Widened {
                    next: self.request_widen(index),
                }
            }
            Err(error) => Widening::Unreadable(error),
        }
    }

    /// 作り直した区切りの要約を、番号が同じときだけ反映します。読めなければ理由を返します。作り直せなければ、1 件分を先に直した
    /// 要約のまま使います（数は合っている。スレッドの最後の時刻と加わった人だけが前のまま）。次にその区切りを直したときに、
    /// また作り直します。
    pub(crate) fn summarized(
        &mut self,
        job: &SummarizeJob,
        read: Result<Box<ChunkCounts>, ReadError>,
    ) -> Option<ReadError> {
        let at = self.channel_index(&job.channel)?;
        let held = &mut self.channels[at];
        let (prefix, error) = match read {
            Ok(counts) => (held.prefix.replaced(job.index, job.rev, *counts), None),
            Err(error) => (held.prefix.settled(job.index, job.rev), Some(error)),
        };
        if let Some(prefix) = prefix {
            held.prefix = prefix;
        }
        self.request_summaries(at);
        error
    }

    /// 範囲の先頭の 1 つ前の投稿の答えを反映します。読めなければ、読み直してよくなるまでの待ち時間を返します（見た目だけなので
    /// 知らせない。投稿を読む接続の待ちとは分ける）。
    pub(crate) fn head_read(
        &mut self,
        job: HeadJob,
        read: Result<Option<Box<Post>>, ReadError>,
    ) -> Option<Duration> {
        let at = self.channel_index(&job.channel)?;
        let Ok(head) = read else {
            self.head_retry_at = Some(Instant::now() + crate::channel::ARCHIVE_RETRY);
            return Some(crate::channel::ARCHIVE_RETRY);
        };
        // 範囲の先頭が依頼したときと同じときだけ替える（動いていれば、広げた・縮めた方が覚え直している）。読んでいる間に
        // 直した投稿なら、直した形に差し替える（もう直下に出ない形なら、次のフレームでその前を読み直す）。
        let head = head.map(|post| {
            let mut post = *post;
            patched_post(&self.prefix_edits, &job.channel, job.since, &mut post);
            post
        });
        let held = &mut self.channels[at];
        if held.posts.first() == job.before {
            held.before_head = head;
            let counts = held.counts();
            // 替えた答えがまだ直下に出ない形なら、同じ依頼は続けない。
            if held
                .before_head
                .as_ref()
                .is_some_and(|post| head_hidden(post, &counts))
            {
                self.head_settled = Some(job);
            }
        }
        None
    }

    /// 受信箱の行の本文の答えを覚えます。知らせる失敗があれば理由を返します（続けて読めない間は、初めの 1 度だけ）。
    pub(crate) fn bodies_read(
        &mut self,
        job: &PrefetchJob,
        read: Result<Vec<(usize, Post)>, ReadError>,
    ) -> Option<ReadError> {
        let at = self.channel_index(&job.channel)?;
        let archive = &self.channels[at].archive;
        match read {
            // 読んでいる間に覚えを捨てていれば（直した）、覚えない。次に描くときに読み直しを依頼する。
            Ok(found) => {
                self.inbox_read_failed = false;
                archive.remember(&job.channel, job.forgets, &job.ids, found);
                None
            }
            // 読めなければ、しばらく依頼し直さない（毎フレーム読み直さない。読み直しの時刻に描き直す）。
            Err(error) => {
                archive.fail();
                (!std::mem::replace(&mut self.inbox_read_failed, true)).then_some(error)
            }
        }
    }

    /// 待っている依頼が使わない変更の控えを捨てます（依頼が無くなれば空になる。増える一方にならない）。
    pub(crate) fn drop_prefix_edits(&mut self) {
        let window = &self.window;
        self.prefix_edits.retain(|edit| {
            window
                .oldest_since(&edit.channel)
                .is_some_and(|since| edit.seq > since)
        });
    }
}
