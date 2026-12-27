//! チャンネルと投稿の保存、既読、後で見る、スレッドの名前。

use super::{Core, SYNC_TICK, ViewedPlace};
use crate::{
    channel::{self, Member, Post, PostQuote},
    db::Db,
    runtime::PostsRead,
    store,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

/// メモリに持つ範囲より前の投稿を読む依頼を待っている間に、その範囲より前で直した投稿（直した後の形）。
/// ほかのスレッドの答えは、依頼した時より後の変更を差し替えて使います（捨てて読み直さないので、続けて直されても必ず終わる）。
#[derive(Clone, Debug)]
pub(crate) struct PrefixEdit {
    pub channel: String,
    /// 変更の通し番号（`Core::edit_seq`）。
    pub seq: u64,
    pub post: Post,
}

/// 範囲より前の投稿を直せなかった理由（`Core::change_post`）。見つからないときは誤りではなく `Ok(None)`。
#[derive(Debug, PartialEq)]
pub(crate) enum PostChangeError {
    /// DB から投稿を読めなかった（中身は DB のエラーの文）。
    Read(String),
    /// 直した投稿を DB に書けなかった。
    Write(String),
}

impl PostChangeError {
    /// エージェントへ返す文（`what` は直そうとした物。「投稿 p-1」「スタンプを付ける投稿」など）。
    pub(crate) fn for_agent(&self, what: &str) -> String {
        match self {
            Self::Read(error) => {
                format!("{what}を読み込めませんでした（{error}）。もう一度お試しください。")
            }
            Self::Write(error) => {
                format!("{what}を保存できませんでした（{error}）。もう一度お試しください。")
            }
        }
    }
}

/// 投稿に添える画像。
pub(crate) enum PostImages {
    /// これから保存先に写す画像（入力欄で添えた・エージェントが指した）。
    New(Vec<crate::attachment::Image>),
    /// もう保存先にある画像の名前（予約した投稿）。
    Saved(Vec<String>),
}

/// チャンネルに加える投稿。引用とメンションは、呼ぶ側が確かめておきます。
pub(crate) struct AddedPost {
    pub author: Member,
    pub text: String,
    /// スレッドの根の投稿の ID（チャンネル直下なら `None`）。
    pub parent: Option<String>,
    pub mentions: Vec<Member>,
    pub images: PostImages,
    /// エージェントが付けたファイルの絶対パス（`Post::files`）。
    pub files: Vec<PathBuf>,
    pub quote: Option<PostQuote>,
}

/// チャンネル直下の投稿の下に出す、スレッドのまとめ。
#[derive(Default)]
pub(crate) struct ThreadSummary {
    pub count: usize,
    /// 未読の人へのメンションの数。
    pub mentions: usize,
    /// 人が加わっているスレッドの、未読の返信の数（加わっていなければ 0）。
    pub new_replies: usize,
    /// 返信した人（最初に返信した順、重ならない）。
    pub participants: Vec<Member>,
    /// 最後の返信の時刻。
    pub last_at: Option<u64>,
    /// 人が付けた名前（`of` は入れない。画面が `thread_names` から足す）。
    pub name: Option<String>,
}

impl ThreadSummary {
    /// スレッド（根の ID が `root`）のまとめ。チャンネルが覚えた物（`Channel::counts`）から作るので、描くたびに
    /// 投稿をなめません。返信が無ければ `None`。
    pub(crate) fn of(counts: &channel::ChannelCounts, root: &str) -> Option<Self> {
        let thread = counts.thread(root)?;
        let unread = counts.thread_unread(root);
        Some(Self {
            count: thread.count,
            mentions: unread.mentions,
            new_replies: if counts.tally.participates(root) {
                unread.posts
            } else {
                0
            },
            participants: thread.participants.clone(),
            last_at: thread.last_at,
            name: None,
        })
    }

    /// 前の作り方（投稿を全部なめる）。覚えた物から作った `of` と突き合わせるテストで使います。新しい作り
    /// （`ChannelCounts`・`UnreadTally`）は使わず、未読は `unread_posts`・`unread_mentions`・`participates` で決めます。
    #[cfg(test)]
    pub(crate) fn all(channel: &channel::Channel) -> std::collections::HashMap<&str, Self> {
        let mut summaries = std::collections::HashMap::<&str, Self>::new();
        for reply in &channel.posts {
            let Some(root) = reply.parent.as_deref() else {
                continue;
            };
            if reply.deleted() || reply.is_record() {
                continue;
            }
            let summary = summaries.entry(root).or_default();
            summary.count += 1;
            summary.last_at = Some(reply.created_at);
            if !summary.participants.contains(&reply.author) {
                summary.participants.push(reply.author.clone());
            }
        }
        for (root, summary) in &mut summaries {
            let place = channel::ReadPlace::Thread(root);
            summary.mentions = channel.unread_mentions(place);
            summary.new_replies = if channel.participates(root) {
                channel.unread_posts(place).len()
            } else {
                0
            };
        }
        summaries
    }
}

/// 投稿の下に出す作業の終わり方 1 つ（エージェントの名前・終わり方・「もう一度依頼」で始められなかった理由）。
pub(crate) type WorkEndRow = (String, channel::WorkEnd, Option<String>);

/// `Core::work_ends` と `Public::work_ends` の中身。
pub(crate) fn work_ends(
    post: &Post,
    refusals: &HashMap<(String, String), String>,
    name_of: impl Fn(&Member) -> String,
) -> Vec<WorkEndRow> {
    let marks = post.quiet.iter();
    marks
        .map(|mark| {
            let name = name_of(&Member::Agent(mark.agent.clone()));
            let spot = (post.id.clone(), mark.agent.clone());
            (name, mark.end, refusals.get(&spot).cloned())
        })
        .collect()
}

impl Core {
    /// 投稿をチャンネルに加え、画像を保存先に置きます。投稿の ID と、保存した画像の名前を返します。
    /// チャンネルは書かないので、呼ぶ側が続けて `save_channel` を呼びます。
    pub(crate) fn add_post(&mut self, index: usize, post: AddedPost) -> (String, Vec<String>) {
        let AddedPost {
            author,
            text,
            parent,
            mentions,
            images,
            files,
            quote,
        } = post;
        let id = self.channels[index].post_quoting(author, text, parent, mentions, quote);
        let saved = match (&self.post_images_dir, images) {
            (_, PostImages::Saved(names)) => names,
            (Some(dir), PostImages::New(images)) if !images.is_empty() => {
                crate::post_image::save(dir, &id, &images).unwrap_or_default()
            }
            (_, PostImages::New(_)) => Vec::new(),
        };
        self.channels[index].posts.update(
            |post| post.id == id,
            |post| {
                let changed = post.images != saved || post.files != files;
                if changed {
                    post.images = saved.clone();
                    post.files.clone_from(&files);
                }
                changed
            },
        );
        (id, saved)
    }

    /// チャンネル `channel` の投稿 `id` に `change` を当てます（どの古さの投稿でも）。`change` は（返す値, 投稿を
    /// 変えたか）を返し、変えたときだけ投稿の並びの番号を進めます。
    /// - 範囲の中の投稿は手元を直します（チャンネルの保存は呼ぶ側が行う）。
    /// - 範囲より前の投稿は DB から読んで直し、変えたらその 1 件とチャンネルの最後に動いた時刻を、ここで 1 つの
    ///   トランザクションで書きます。読む口の覚えも忘れます。
    ///
    /// 投稿が無ければ `Ok(None)`。範囲より前の投稿を読めない・書けなければ、知らせて `Err`（その理由）を返します
    /// （「見つからない」と取り違えないため）。
    pub(crate) fn change_post<R>(
        &mut self,
        channel: usize,
        id: &str,
        change: impl FnOnce(&mut Post) -> (R, bool),
    ) -> Result<Option<R>, PostChangeError> {
        let held = &mut self.channels[channel];
        if held.find(id).is_some() || held.posts.first() == 0 {
            let mut out = None;
            held.posts.update(
                |post| post.id == id,
                |post| {
                    let (value, modified) = change(post);
                    out = Some(value);
                    modified
                },
            );
            return Ok(out);
        }
        let channel_id = held.id.clone();
        let Some(db) = self.db.as_mut() else {
            return Ok(None);
        };
        let found = match db.post(&channel_id, id) {
            Ok(found) => found,
            Err(error) => {
                let reason = error.to_string();
                self.fail("post_read_failed", error);
                return Err(PostChangeError::Read(reason));
            }
        };
        let Some((at, mut post)) = found else {
            return Ok(None);
        };
        let old = post.clone();
        let (value, modified) = change(&mut post);
        if modified {
            let now = store::now_secs();
            if let Err(error) = db.save_posts(&channel_id, [&post], now) {
                let reason = error.to_string();
                self.fail("save_failed", error);
                return Err(PostChangeError::Write(reason));
            }
            self.far_posts_saved(channel, vec![(at, old, post)], now);
        }
        Ok(Some(value))
    }

    /// 範囲より前の投稿（位置・前・後）を DB に書けたあと、手元の覚えをそろえます（要約の直しは、何件でも 1 回）。
    fn far_posts_saved(&mut self, channel: usize, edits: Vec<(usize, Post, Post)>, now: u64) {
        let held = &mut self.channels[channel];
        let channel_id = held.id.clone();
        held.updated_at = now;
        // DB に書けたので、要約のその分を先に直し、その区切りの番号を進めて、別のスレッドでその区切りだけ作り直す。
        let summarized = held.prefix.len();
        held.prefix = held.prefix.patched(
            edits
                .iter()
                .filter(|(at, ..)| *at < summarized)
                .map(|(at, old, new)| (*at, old, new)),
        );
        let waiting = self.window.oldest_since(&channel_id).is_some();
        for (_, old, post) in edits {
            let held = &mut self.channels[channel];
            held.archive.forget(&channel_id, &post.id);
            if held
                .before_head
                .as_ref()
                .is_some_and(|head| head.id == post.id)
            {
                held.before_head = Some(post.clone());
            }
            if post.deleted() && !old.deleted() {
                self.deleted_far.insert(post.id.clone());
            }
            // 範囲より前を読む頼みを待っていれば、直した形を控える（答えを受け取るときに差し替える）。
            self.edit_seq += 1;
            if waiting {
                self.prefix_edits.push(PrefixEdit {
                    channel: channel_id.clone(),
                    seq: self.edit_seq,
                    post,
                });
            }
        }
        self.request_summaries(channel);
        self.db_written();
    }

    /// 1 件分だけを先に直して作り直しを待っている区切り（`PrefixCounts::stale_chunks`）の作り直しを、別のスレッドに頼み
    /// ます（同じ区切りの同じ番号は重ねない）。
    pub(crate) fn request_summaries(&mut self, channel: usize) {
        let held = &self.channels[channel];
        let jobs: Vec<_> = held
            .prefix
            .stale_chunks()
            .map(|(index, rev)| {
                crate::post_window::Job::Summarize(crate::post_window::SummarizeJob {
                    channel: held.id.clone(),
                    index,
                    rev,
                })
            })
            .collect();
        for job in jobs {
            self.window.send(job);
        }
    }

    pub(crate) fn save_channel(&mut self, index: usize) {
        if let Err(error) = self.write_channel(index) {
            self.fail("save_failed", error);
        }
    }

    /// チャンネルを書きます（知らせは呼ぶ側が出す）。書かなくてよいとき（DB が無い・古いアーカイブとして消した）も
    /// `Ok`。書けたら、そのときの投稿の並びの番号を覚えます。
    pub(crate) fn write_channel(&mut self, index: usize) -> rusqlite::Result<()> {
        // 古いアーカイブとして消したチャンネルは、保存で作り直さない（UPSERT が行だけを黙って作り直すため）。
        if self.deleted_channels.contains(&self.channels[index].id) {
            return Ok(());
        }
        let Some(db) = self.db.as_mut() else {
            return Ok(());
        };
        let channel = &self.channels[index];
        db.save_channel(channel)?;
        self.saved_posts
            .insert(channel.id.clone(), channel.posts.rev());
        // 書けたので、読む前に書けなかった印も外す（ふだんの保存で書けたときも。次に書けなければまた知らせる）。
        self.unflushed.remove(&channel.id);
        self.unflushed_retry.remove(&channel.id);
        // DB に書けるようになったので、ほかの書けなかったチャンネルも、次の範囲の読み込みの前に 1 度書いてみる。
        let now = std::time::Instant::now();
        for at in self.unflushed_retry.values_mut() {
            *at = now;
        }
        self.db_written();
        Ok(())
    }

    /// 範囲の読み込み（要約を作る・縮める・範囲の先頭の 1 つ前を読み直す）の前に、チャンネル `index` の手元の変えた所を書きます。
    /// 書けなかったチャンネル（`unflushed`）は、書けるまで偽（縮めず、範囲の先頭の 1 つ前も読み直さない）。毎フレームは
    /// 書き直さず、ほかのチャンネルの保存が書けたとき・`SYNC_TICK` ごとに 1 度だけ書いてみる（`unflushed_retry`）。
    pub(crate) fn flushed_for_window(&mut self, index: usize) -> bool {
        let id = self.channels[index].id.clone();
        if self.unflushed.contains(&id) {
            let now = std::time::Instant::now();
            if self.unflushed_retry.get(&id).is_some_and(|at| now < *at) {
                return false;
            }
            self.unflushed_retry.insert(id, now + SYNC_TICK);
        }
        self.flush_posts(&[index]).is_empty()
    }

    /// `targets` のチャンネルのうち、投稿の並びを保存してから変えた物を書きます（DB から投稿を読む前に。手元で
    /// 変えて、まだ書いていない投稿を読み落とさないため）。書けなかったチャンネル（の位置）を返し、そのチャンネルは
    /// 手元の投稿から読みます（`PostSources`）。書けなかった知らせは、書けるようになるまでチャンネルごとに 1 度だけ。
    pub(crate) fn flush_posts(&mut self, targets: &[usize]) -> HashSet<usize> {
        let mut unwritten = HashSet::new();
        for &index in targets {
            let channel = &self.channels[index];
            if self.saved_posts.get(&channel.id) == Some(&channel.posts.rev()) {
                continue;
            }
            let id = channel.id.clone();
            // 書けたら、印は `write_channel` が外す。
            if let Err(error) = self.write_channel(index) {
                unwritten.insert(index);
                // 次に範囲の読み込みの前に書いてみるのは、ほかの保存が書けたときか `SYNC_TICK` 後（`flushed_for_window`）。
                self.unflushed_retry
                    .insert(id.clone(), std::time::Instant::now() + SYNC_TICK);
                if self.unflushed.insert(id) {
                    self.fail("save_failed", error);
                }
            }
        }
        unwritten
    }

    /// DB に書けた。書けずに控えた既読があれば、次の `Core::step` で付け直す（見回りはしない）。
    pub(crate) fn db_written(&mut self) {
        if !self.seen_unsaved.is_empty() && !self.seen_retry {
            self.seen_retry = true;
            crate::wake::wake();
        }
    }

    /// エージェントに渡った投稿のうち、人の投稿に、そのエージェントの既読のスタンプ（`stamp::SEEN`）を付けます。
    /// もう付いていれば何もしないので、同じ投稿を渡し直しても 2 度は付きません。範囲より前の投稿にも付けます。
    /// 書き手は人なのでだれにも届けず、知らせも出しません。範囲より前の投稿を読めない・書けないときは控えておき、
    /// DB に書けるようになったら付け直します（`db_written`）。
    pub(crate) fn mark_posts_read(&mut self, key: &str, read: &PostsRead) {
        if let Err(error) = self.try_mark_read(key, read) {
            self.fail("save_failed", error);
            self.seen_unsaved.push((key.to_owned(), read.clone()));
        }
    }

    /// 書けずに控えた既読を付け直します（DB に書けた印が立ったときだけ）。まだ書けなければ、知らせずに控え直す。
    pub(crate) fn retry_marks(&mut self) {
        if !std::mem::take(&mut self.seen_retry) {
            return;
        }
        let waiting = std::mem::take(&mut self.seen_unsaved);
        let mut left = Vec::new();
        for (key, read) in waiting {
            if self.try_mark_read(&key, &read).is_err() {
                left.push((key, read));
            }
        }
        self.seen_unsaved = left;
        // ここまでの書き込みで立った印は倒す（書けなかった分だけのために、次のフレームで試し続けない）。
        self.seen_retry = false;
    }

    fn try_mark_read(&mut self, key: &str, read: &PostsRead) -> rusqlite::Result<()> {
        let Some(channel) = self.channel_index(&read.channel) else {
            return Ok(());
        };
        let by = Member::Agent(key.to_owned());
        let mark = |post: &mut Post| channel::mark_seen(post, &by);
        let held = &mut self.channels[channel];
        let far: Vec<String> = if held.posts.first() == 0 {
            Vec::new()
        } else {
            read.posts
                .iter()
                .filter(|id| held.find(id).is_none())
                .cloned()
                .collect()
        };
        // 範囲の中の分は、手元を 1 度に直して、チャンネルの保存 1 回で書く。
        if held
            .posts
            .update_each(|post| read.posts.contains(&post.id), mark)
        {
            held.updated_at = store::now_secs();
            self.save_channel(channel);
        }
        let Some(db) = self.db.as_mut().filter(|_| !far.is_empty()) else {
            return Ok(());
        };
        // 範囲より前の分は、まとめて読み、1 つのトランザクションで書く。
        let edits: Vec<(usize, Post, Post)> = db
            .posts_by_ids(&read.channel, &far)?
            .into_iter()
            .filter_map(|(at, old)| {
                let mut post = old.clone();
                mark(&mut post).then_some((at, old, post))
            })
            .collect();
        if !edits.is_empty() {
            let now = store::now_secs();
            db.save_posts(&read.channel, edits.iter().map(|(_, _, post)| post), now)?;
            self.far_posts_saved(channel, edits, now);
        }
        Ok(())
    }

    /// 場所（スレッドの根。チャンネル直下なら `None`）を最後の投稿まで読んだことにし、印が動いたら書きます。
    pub(crate) fn read_to_end(&mut self, index: usize, root: Option<&str>) {
        let place = channel::ReadPlace::of(root);
        // 見ている間は毎回呼ばれるので、読んだ所が動くときだけ書き換える。
        if self.channels[index].unread_end(place).is_none() {
            return;
        }
        self.channels[index].mark_read(place);
        let id = self.channels[index].id.clone();
        // 古いアーカイブとして消したチャンネルは書かない（`save_channel` と同じ）。
        if self.deleted_channels.contains(&id) {
            return;
        }
        let Some(post) = self.channels[index].read.get(place).map(str::to_owned) else {
            return;
        };
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_read_mark(&id, place, &post)
        {
            self.fail("save_failed", error);
        }
    }

    /// スレッドに名前を付けて保存します（空なら名前を消す）。書けなければ知らせ、手元の名前も変えずに偽を返します
    /// （手元だけ変わると、同じ名前で書き直せず、起動し直したときに戻る）。
    pub(crate) fn name_thread(&mut self, index: usize, root: &str, input: &str) -> bool {
        let name = crate::thread_name::normalize(input);
        if self.thread_names.get(root) == name.as_deref() {
            return true;
        }
        let channel = self.channels[index].id.clone();
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_thread_name(&channel, root, name.as_deref())
        {
            self.fail("save_failed", error);
            return false;
        }
        self.thread_names.set(&channel, root, name);
        true
    }

    /// 投稿を消したので、その「後で見る」の印も外します（印があったときだけ書く）。
    pub(crate) fn forget_saved_post(&mut self, post: &str) {
        if self.saved.get(post).is_some() && self.saved.remove(post) {
            self.save_saved();
        }
    }

    /// 後で見る投稿を保存します（書けなければ画面で知らせる）。
    pub(crate) fn save_saved(&mut self) {
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_saved_posts(self.saved.all())
        {
            self.fail("save_failed", error);
        }
    }

    /// 予約した投稿を投稿できるチャンネル（一覧にあって、アーカイブしていない）の ID。
    pub(crate) fn open_channels(&self) -> HashSet<String> {
        self.channels
            .iter()
            .filter(|channel| !channel.archived)
            .map(|channel| channel.id.clone())
            .collect()
    }

    /// 一覧に出しているチャンネルの位置。
    pub(crate) fn channel_index(&self, id: &str) -> Option<usize> {
        self.channels.iter().position(|channel| channel.id == id)
    }

    /// 投稿 `post` がもう無いか（消した・どこにも無い）。範囲の外の投稿は DB で見ます。確かめられないときも無いとみなします
    /// （消した投稿の指紋を残すより、全体の引用になる方がよい）。
    pub(crate) fn post_gone(&self, post: &str) -> bool {
        if let Some(held) = self.channels.iter().find_map(|channel| channel.find(post)) {
            return held.deleted();
        }
        self.db
            .as_ref()
            .is_none_or(|db| db.post_gone(post).unwrap_or(true))
    }

    /// 前に出しているチャンネル直下と、開いているスレッドを、最後の投稿まで読んだことにします（`Channel::read`）。
    /// 毎回の描画の前に呼び、印が動いた場所の印だけを書きます（`Db::save_read_mark`）。見ている間に届いた投稿も、
    /// ここで読んだことになります。ただし次のときは進めません（Slack と同じ考え方）。
    /// - ウィンドウが前面に無い（`viewed` が `None`）。画面をロックしている間も、フォーカスが外れるので進めない。
    /// - 一覧が前の描画で一番下（最新の投稿）まで出ていない（`ReadBottom`）。上へ戻して読んでいる間は、どこまで
    ///   読んだか分からないので進めず、一番下まで戻したときに最後まで進める。
    pub(crate) fn sync_read_marks(&mut self, viewed: Option<&ViewedPlace>) {
        let Some(viewed) = viewed else {
            return;
        };
        let Some(index) = self.channel_index(&viewed.channel) else {
            return;
        };
        let bottom = &self.viewing.bottom;
        let top = bottom.shows_end(&bottom.top, &viewed.channel);
        let thread = viewed
            .thread
            .as_deref()
            .filter(|root| bottom.shows_end(&bottom.thread, root));
        if top {
            self.read_to_end(index, None);
        }
        if let Some(root) = thread {
            self.read_to_end(index, Some(root));
        }
    }

    /// 投稿で始めた作業の、投稿からはわからない終わり方（エージェントの名前と、「もう一度依頼」で始められなかった理由と）。
    pub(crate) fn work_ends(&self, post: &Post) -> Vec<WorkEndRow> {
        work_ends(post, &self.ask_refusals, |member| self.member_name(member))
    }

    /// 見えているスレッドの行に出す投稿（名前の無いスレッドの根と、最後の返信）のうち、読み込んだ範囲より前の物を、チャンネル
    /// ごとにまとめて 1 度で読んで覚えます（覚えた物はもう読まない）。
    pub(crate) fn prefetch_thread_rows(&self, rows: &[crate::thread_list::ThreadRow]) {
        for channel in self
            .channels
            .iter()
            .filter(|channel| channel.posts.first() > 0)
        {
            let counts = channel.counts();
            let mut wanted: Vec<&str> = Vec::new();
            for row in rows.iter().filter(|row| *row.channel == *channel.id) {
                if self.thread_names.get(&row.root).is_none() {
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

    /// 投稿の検索の結果が、探したあとで消した投稿か（結果から外す。新しい投稿は追いかけない）。毎フレームの道なので
    /// DB は読まない: 読み込んだ範囲の中の投稿は手元で、読み込んだ範囲より前の投稿は探したあとに消した物（`deleted_far`）で見る。
    pub(crate) fn search_hit_deleted(&self, hit: &crate::db::Hit) -> bool {
        self.deleted_far.contains(&hit.post.id)
            || self
                .channels
                .iter()
                .find(|channel| channel.id == hit.channel)
                .and_then(|channel| channel.find(&hit.post.id))
                .is_some_and(|post| post.deleted())
    }

    /// 語 `query` で、チャンネル `ids` の投稿を探し始めます（Mac の「検索」のタブと、スマホの検索で同じ）。
    pub(crate) fn start_post_search(
        &mut self,
        search: &mut crate::post_search::PostSearch,
        query: String,
        ids: Vec<String>,
        author: Option<Member>,
    ) {
        use crate::post_search::MAX_HITS;
        let (generation, slot) = search.begin();
        match self.db.as_ref().map(|db| (db.file_path(), db)) {
            // ふつうは、データベースのファイルを読むだけのつながりで、裏の糸で探す。
            Some((Some(path), _)) => {
                std::thread::spawn(move || {
                    let hits = Db::open_reader(&path)
                        .and_then(|db| db.search(&query, &ids, author.as_ref(), MAX_HITS))
                        .unwrap_or_default();
                    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                        Some((generation, hits));
                    crate::wake::wake();
                });
            }
            // ファイルの無いデータベース（メモリの上。テストと画面の写真）は、その場で探す。
            Some((None, db)) => match db.search(&query, &ids, author.as_ref(), MAX_HITS) {
                Ok(hits) => {
                    search.finish(generation, Some(hits));
                }
                Err(error) => {
                    search.finish(generation, Some(Vec::new()));
                    self.fail("post_search_failed", error);
                }
            },
            None => {
                search.finish(generation, Some(Vec::new()));
            }
        }
    }

    /// 人が自分の投稿を書き直します（Mac とスマホで同じ。どの古さの投稿でも）。本文が変わったら真。投稿が無ければ
    /// `None`、直せないわけは中の `Err` で返します。
    pub(crate) fn edit_own_post(
        &mut self,
        index: usize,
        post: &str,
        text: String,
    ) -> Result<Option<Result<bool, String>>, PostChangeError> {
        let now = store::now_secs();
        let changed = self.change_post(index, post, |post| {
            let before = post.text.clone();
            let edited = channel::edit_post(post, &Member::User, text.clone(), now);
            let modified = edited == Ok(true);
            ((edited, before), modified)
        })?;
        let Some((edited, before)) = changed else {
            return Ok(None);
        };
        if edited == Ok(true) {
            self.works.log.edited(post, &before, &text);
            self.channels[index].updated_at = now;
            self.save_channel(index);
            // 前の本文の訳は、消したときと同じく忘れる（新しい本文は別の文として訳す）。
            self.forget_translation(&before);
        }
        Ok(Some(edited))
    }
}
