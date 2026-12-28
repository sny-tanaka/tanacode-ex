//! チャンネルとスレッド: 複数のセッション（エージェント）と人が交差して話す場所。
//!
//! セッションは 1 人のエージェントの作業場で、`store` が保存します。チャンネルはその上に置く投稿の記録で、
//! 参加しているメンバー（セッション）と、投稿の並びを持ちます。スレッドは、ある投稿（根）への返信の並びです。
//! どの投稿からでもスレッドを始められます。
//!
//! 投稿はメンションされた相手にだけ届けます（届ける仕組みは画面側）。メンションのない投稿は、だれにも届かない
//! メモとして残ります。例外は人の投稿で、スレッドの中なら、そのスレッドで一度でもメンションされたエージェントに届きます。1 つのチャンネルを 1 つの JSON ファイルにして、アプリのデータ領域の `channels/` に置きます。

pub(crate) use crate::channel_counts::{ChannelCounts, CountsCache, Posts};
use crate::part::Part;
use crate::store::{self, list, valid_id};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

/// 投稿した人、またはメンションの相手。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Member {
    /// このアプリを使っている人。
    User,
    /// セッション（エージェント）。中身はセッションの保存用 ID。
    Agent(String),
}

/// チャンネルかスレッドへの 1 件の投稿。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Post {
    pub id: String,
    pub author: Member,
    pub text: String,
    pub created_at: u64,
    /// スレッドの返信なら、根の投稿の ID。チャンネル直下の投稿なら `None`。
    pub parent: Option<String>,
    pub mentions: Vec<Member>,
    /// この投稿で始めた作業の、投稿からはわからない終わり方（投稿せずに終えた・失敗した・利用枠の上限で停止した。
    /// 終えた順で、エージェントごとに最後の 1 つ）。投稿の下に出します。
    pub quiet: Vec<EndMark>,
    /// 付いたスタンプ（最初に付いた順）。
    pub reactions: Vec<Reaction>,
    /// 書き手が最後に本文を直した時刻。直していなければ `None`。
    pub edited_at: Option<u64>,
    /// 書き手が消した時刻。行は残し、画面とエージェントからは見えなくします
    /// （返信のあるスレッドの根は「削除しました」とだけ出します）。
    pub deleted_at: Option<u64>,
    /// 添えた画像（アプリのデータ領域の `post_images/` に置いたファイルの名前、添えた順）。
    pub images: Vec<String>,
    /// エージェントが付けたファイルの絶対パス（付けた順）。コピーは作らないため、元のファイルが無くなると開けません。
    pub files: Vec<PathBuf>,
    /// 人に頼むカード（実行許可・質問）。ふつうの投稿なら `None`。
    pub card: Option<crate::card::Card>,
    /// 引用した投稿（引用返信）。投稿したあとは変わりません。
    pub quote: Option<PostQuote>,
}

/// 投稿に付いた物 1 つの場所。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Attached {
    /// `post_images/` に置いたファイルの名前（`Post::images`）。
    Stored(String),
    /// 元の場所にあるファイルの絶対パス（`Post::files`）。
    Linked(PathBuf),
}

impl Attached {
    /// 画面に出す名前。
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Stored(stored) => crate::post_file::display_name(stored).to_owned(),
            Self::Linked(path) => crate::post_file::file_name(path),
        }
    }
}

/// 投稿で始めた作業の、投稿からはわからない終わり方。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EndMark {
    /// 作業したエージェント（保存用 ID）。
    pub agent: String,
    pub end: WorkEnd,
}

/// 作業の終わり方。時刻は UNIX 秒です。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WorkEnd {
    /// どこにも投稿せずに終えた。
    Quiet,
    /// エラーで停止した。
    Failed { at: u64 },
    /// 利用枠の上限で停止した。自動で再開するなら、その時刻も持つ。
    UsageLimit { at: u64, resume_at: Option<u64> },
    /// 作業の途中で渡した返信が、届いたか分からない。
    Unsure { at: u64 },
}

impl EndMark {
    /// 投稿せずに終えた物は、以前のバージョンと同じくエージェントの ID だけの文字列で保存します。ほかの終わり方は、
    /// 以前のバージョンが読み飛ばすオブジェクトにします。
    pub(crate) fn to_value(&self) -> Value {
        match self.end {
            WorkEnd::Quiet => json!(self.agent),
            WorkEnd::Failed { at } => json!({"agent": self.agent, "end": "failed", "at": at}),
            WorkEnd::Unsure { at } => json!({"agent": self.agent, "end": "unsure", "at": at}),
            WorkEnd::UsageLimit { at, resume_at } => json!({
                "agent": self.agent,
                "end": "usage_limit",
                "at": at,
                "resume_at": resume_at,
            }),
        }
    }

    /// 保存した形から戻します。知らない終わり方と、読めない物は `None`。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let id = |value: &Value| value.as_str().filter(|id| valid_id(id)).map(str::to_owned);
        if value.is_string() {
            return Some(Self {
                agent: id(value)?,
                end: WorkEnd::Quiet,
            });
        }
        let at = value["at"].as_u64()?;
        Some(Self {
            agent: id(&value["agent"])?,
            end: match value["end"].as_str()? {
                "failed" => WorkEnd::Failed { at },
                "unsure" => WorkEnd::Unsure { at },
                "usage_limit" => WorkEnd::UsageLimit {
                    at,
                    resume_at: value["resume_at"].as_u64(),
                },
                _ => return None,
            },
        })
    }
}

/// 引用した投稿。正本は元の投稿の ID で、中身の写しは持ちません（元を直せば引用にも出て、消せばどこにも残らない）。
/// 出すとき・エージェントに渡すときに、ID で元を引きます。引けるのは同じチャンネルの投稿だけです。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PostQuote {
    /// 元の投稿の ID。
    pub post: String,
    /// 一部だけを引用したなら、その所（字は持たない）。全体の引用なら `None`。
    pub part: Option<Part>,
}

/// 保存する形の、引用した所の鍵（`PostQuote`・`handover::Quoted`・`strip_parts` で同じ）。
pub(crate) const PART_KEY: &str = "part";

/// 保存した値 `value` の中の、投稿 `post` の引用から、引用した所を落とします。落とした物があれば真。
pub(crate) fn strip_parts(value: &mut Value, post: &str) -> bool {
    match value {
        Value::Object(map) => {
            let mut changed = false;
            if let Some(source) = map.get("post").and_then(Value::as_str).map(str::to_owned) {
                let mut part = map.remove(PART_KEY);
                changed = crate::part::drop_gone(&source, &mut part, |source| source == post);
                map.extend(part.map(|part| (PART_KEY.to_owned(), part)));
            }
            for inner in map.values_mut() {
                changed |= strip_parts(inner, post);
            }
            changed
        }
        Value::Array(list) => list
            .iter_mut()
            .fold(false, |changed, inner| strip_parts(inner, post) | changed),
        _ => false,
    }
}

impl PostQuote {
    /// 全体の引用。
    pub(crate) fn whole(post: String) -> Self {
        Self { post, part: None }
    }

    /// 保存する形（JSON。あとから欄を足せるように、ID だけでも組にする）。
    pub(crate) fn encode(&self) -> String {
        let mut value = json!({ "post": self.post });
        if let Some(part) = self.part {
            value[PART_KEY] = part.to_value();
        }
        value.to_string()
    }

    /// 保存した形から戻します。読めない物は、引用の無い投稿として扱います。
    pub(crate) fn decode(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let post = value["post"].as_str().filter(|id| valid_id(id))?;
        Some(Self {
            post: post.to_owned(),
            part: Part::from_value(&value[PART_KEY]),
        })
    }
}

impl Post {
    /// 付いた物すべて（`images`、`files` の順）。
    pub(crate) fn attached(&self) -> impl Iterator<Item = Attached> + '_ {
        let stored = self.images.iter().cloned().map(Attached::Stored);
        stored.chain(self.files.iter().cloned().map(Attached::Linked))
    }

    pub(crate) fn deleted(&self) -> bool {
        self.deleted_at.is_some()
    }

    /// 以前のバージョンが残した、チャンネルマスターの記録のカードの投稿か。会話ではないので、未読・返信の数・最後の返信・
    /// 参加者のどれにも数えません（読むことはできる）。
    pub(crate) fn is_record(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|card| matches!(card.kind, crate::card::CardKind::MasterLog { .. }))
    }

    /// 人が既に答えたカードの投稿か。答えた人には読む物が残っていないので、未読とメンションに数えません。
    pub(crate) fn is_answered(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|card| card.answered.is_some())
    }

    /// 未読に数え得る投稿か（人以外が書いた、消していない投稿。記録のカードと答えたカードを除く）。未読の決まりの正本で、手元で数える
    /// （`UnreadTally`・`Channel::unread_posts`）・要約（`ChunkCounts`）・窓の頭を決める（`post_window::build`・
    /// 遠い所を捨てる）のどれもが使います。
    pub(crate) fn may_be_unread(&self) -> bool {
        self.author != Member::User && !self.deleted() && !self.is_record() && !self.is_answered()
    }
}

/// 投稿に付いた 1 種類のスタンプと、付けたメンバー（付けた順）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reaction {
    /// スタンプの名前。
    pub stamp: String,
    pub by: Vec<Member>,
}

impl Reaction {
    /// 人の投稿に付いたスタンプとして受信箱に並べるなら、付けたエージェント（最初の 1 人）。既読と、人だけが付けた
    /// スタンプは並べない。受信箱の行と、その数（`channel_counts::stamp_rows`）の両方が使います。
    pub(crate) fn news_from(&self) -> Option<&Member> {
        if self.stamp == crate::stamp::SEEN {
            return None;
        }
        self.by.iter().find(|by| **by != Member::User)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Channel {
    pub id: String,
    pub name: String,
    /// チャンネルマスター（最初からいるメインのエージェント）のセッション。
    pub master: String,
    /// チャンネルの作業フォルダ。チャンネルマスターはここで、ほかのエージェントはここの worktree で働きます。
    pub workspace: Option<PathBuf>,
    /// 2 つ目以降の作業フォルダ（設定した順）。どのエージェントも、`workspace` と一緒に使えます（`crate::work_folder`）。
    pub folders: Vec<PathBuf>,
    /// メンション以外にも反応するか。入なら、人の投稿でだれにもメンションしていない物（チャンネル直下とスレッドの
    /// 両方）もチャンネルマスターに届けます。エージェントの投稿は届けません（エージェントどうしで反応し続けないため）。
    /// 既定は切（利用量を増やさない）。設定はチャンネルに持つので、マスターを交代すると新しいマスターに効きます。
    pub master_hears_all: bool,
    /// 参加しているセッション（チャンネルマスターを含む、入った順）。人はいつも参加しています。
    pub members: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub archived: bool,
    /// 投稿（作った順）。書き換えると版が進み、数えた物（`counts`）を直します。
    pub posts: Posts,
    /// 人がどこまで読んだか（チャンネル直下とスレッドごと）。
    pub read: ReadMarks,
    /// 投稿と既読の印から数えた物の覚え（`Channel::counts` だけが直す）。
    pub counts: CountsCache,
    /// 手元に持っていない（窓より前の）投稿を読む口（`find`・`root_of` が使う）。保存しないときは無い。
    pub archive: PostArchive,
    /// 窓より前の要約（`channel_summary`）。窓の頭が 0 なら空。全体の数は、これから始めて窓の中を数え足す。
    pub prefix: crate::channel_summary::PrefixCounts,
    /// 窓より前で、直下に出る最後の投稿（窓の頭の行の日付の区切り・まとめ・スレッドのあとの名前の出し直しを、
    /// 全部を持っているときと同じに決めるため）。窓の頭が 0 なら無い。
    pub before_head: Option<Post>,
}

/// 手元に持っていない（窓より前の）投稿を DB から読む口。読むだけのつながりを、チャンネルどうしで共有します。
/// 保存しないとき（テストなど）は無く、そのときは投稿を全部手元に持っています。
///
/// ID で引いた投稿は覚え（無かったことも覚える）、同じ投稿は 2 度読みません。毎フレームの道（後で見るの一覧など）
/// から引いても、DB を読むのは初めての 1 度だけです。窓より前の投稿を直したら `forget` で忘れます（直すのは
/// `Core::change_post` だけ）。件数の多い読み（範囲を広げる）は別のスレッドで行います。
#[derive(Clone, Default)]
pub(crate) struct PostArchive(Option<std::sync::Arc<std::sync::Mutex<ArchiveInner>>>);

/// DB を読めなかったあと、読み直さずに待つ時間（毎フレームの道が、読めない DB を毎回読み直さないため）。待つ間は
/// 読めなかった物として答え、時刻が来たら次の出来事か頼んだ描き直し（`PostArchive::retry_in`）で読み直す。
pub(crate) const ARCHIVE_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// 覚えた投稿と、分かっていれば全体の中の位置。
type Known = (Option<usize>, Post);

struct ArchiveInner {
    reader: crate::db::Db,
    /// 引いた投稿と、分かっていれば全体の中の位置（チャンネルの ID と投稿の ID ごと。無かった物は `None`）。
    known: HashMap<(String, String), Option<Known>>,
    /// 読めなかったときの、読み直してよくなる時刻。
    failed_until: Option<std::time::Instant>,
    /// 覚えを捨てるたびに進む数（裏の糸で読んだ答えを覚えるとき、読んでいる間に捨てた・直した物を古い形で覚え
    /// 直さないため。`remember`）。
    forgets: u64,
    /// DB を読んだ回数（テストで、毎フレーム読まないことを確かめる）。
    #[cfg(test)]
    reads: usize,
}

impl ArchiveInner {
    /// 読んでよいか（読めなかったあと待っている間は、読み直してよくなる時刻を返す。時刻を過ぎたら待つのをやめる）。
    fn may_read(&mut self) -> Result<(), std::time::Instant> {
        match self.failed_until {
            Some(until) if std::time::Instant::now() < until => Err(until),
            Some(_) => {
                self.failed_until = None;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// 読めなかったので、しばらく読み直さない。読み直してよくなる時刻を返す。
    fn failed(&mut self) -> std::time::Instant {
        let until = std::time::Instant::now() + ARCHIVE_RETRY;
        self.failed_until = Some(until);
        until
    }
}

impl PostArchive {
    pub(crate) fn new(reader: crate::db::Db) -> Self {
        Self(Some(std::sync::Arc::new(std::sync::Mutex::new(
            ArchiveInner {
                reader,
                known: HashMap::new(),
                failed_until: None,
                forgets: 0,
                #[cfg(test)]
                reads: 0,
            },
        ))))
    }

    /// 読む口があるか（保存するとき）。
    pub(crate) fn is_open(&self) -> bool {
        self.0.is_some()
    }

    fn lock(&self) -> Option<std::sync::MutexGuard<'_, ArchiveInner>> {
        Some(
            self.0
                .as_ref()?
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// チャンネル `channel` の投稿 `id`（無いか読めなければ `None`）。覚えていれば DB を読まない。
    fn post(&self, channel: &str, id: &str) -> Option<Post> {
        self.entry(channel, id, false)
            .ok()
            .flatten()
            .map(|(_, post)| post)
    }

    /// チャンネル `channel` の投稿 `id` の、全体の中の位置と、属する場所（スレッドの根。直下は `None`）。窓より前に
    /// ある既読の印の位置を引くのに使います。覚えていれば DB を読みません。読めなかった（待っている間も）なら
    /// `Unreadable`（読み直してよくなる時刻）で、無い投稿（見つからない印）とは分けます。
    pub(crate) fn place(&self, channel: &str, id: &str) -> crate::channel_counts::MarkPlace {
        use crate::channel_counts::MarkPlace;
        match self.entry(channel, id, true) {
            Ok(Some((Some(at), post))) => MarkPlace::At(at, post.parent),
            Ok(_) => MarkPlace::Missing,
            Err(until) => MarkPlace::Unreadable(until),
        }
    }

    /// 覚えた物か、無ければ DB から読んだ物（`need_position` なら、位置の分からない覚えは読み直す）。無ければ
    /// `Ok(None)`、読めなかった（読み直しを待っている間も）なら、読み直してよくなる時刻の `Err`。読めなかったことは、
    /// 投稿の覚えに入れません（無い投稿と取り違えない。読み直すと読める）。
    fn entry(
        &self,
        channel: &str,
        id: &str,
        need_position: bool,
    ) -> Result<Option<Known>, std::time::Instant> {
        let Some(mut inner) = self.lock() else {
            return Ok(None);
        };
        let key = (channel.to_owned(), id.to_owned());
        match inner.known.get(&key) {
            Some(Some((Some(at), post))) => return Ok(Some((Some(*at), post.clone()))),
            Some(Some((None, post))) if !need_position => return Ok(Some((None, post.clone()))),
            Some(None) => return Ok(None),
            _ => {}
        }
        inner.may_read()?;
        #[cfg(test)]
        {
            inner.reads += 1;
        }
        // 読めなかったときは、投稿は覚えず、読めなかったことを少しの間だけ覚える（その間は読み直さない）。
        let found = match inner.reader.post(channel, id) {
            Ok(found) => found.map(|(at, post)| (Some(at), post)),
            Err(_) => return Err(inner.failed()),
        };
        inner.known.insert(key, found.clone());
        Ok(found)
    }

    /// 読めなかったあと、読み直してよくなるまでの時間（待っていなければ `None`）。画面はこの時間のあとの描き直しを
    /// 頼む（時刻が来たら、次のフレームで読み直す）。
    pub(crate) fn retry_in(&self) -> Option<std::time::Duration> {
        let inner = self.lock()?;
        let until = inner.failed_until?;
        Some(until.saturating_duration_since(std::time::Instant::now()))
    }

    /// チャンネル `channel` の、まだ覚えていない投稿 `ids` を 1 度にまとめて読んで覚えます（毎フレームの一覧が、
    /// 件数ぶん 1 件ずつ読まないように）。
    pub(crate) fn prefetch<'a>(&self, channel: &str, ids: impl IntoIterator<Item = &'a str>) {
        let Some(mut inner) = self.lock() else {
            return;
        };
        let wanted: Vec<String> = ids
            .into_iter()
            .filter(|id| {
                !inner
                    .known
                    .contains_key(&(channel.to_owned(), (*id).to_owned()))
            })
            .map(str::to_owned)
            .collect();
        if wanted.is_empty() || inner.may_read().is_err() {
            return;
        }
        #[cfg(test)]
        {
            inner.reads += 1;
        }
        let Ok(found) = inner.reader.posts_by_ids(channel, &wanted) else {
            inner.failed();
            return;
        };
        let mut found: HashMap<String, (usize, Post)> = found
            .into_iter()
            .map(|(at, post)| (post.id.clone(), (at, post)))
            .collect();
        for id in wanted {
            // まとめ読みでも位置を覚える（下書きの並び・印の位置で、1 件ずつ読み直さない）。
            let post = found.remove(&id).map(|(at, post)| (Some(at), post));
            inner.known.insert((channel.to_owned(), id), post);
        }
    }

    /// 窓より前の投稿を直したので、覚えた物を忘れます（次に引くと読み直す）。
    pub(crate) fn forget(&self, channel: &str, id: &str) {
        self.forget_all(channel, [id]);
    }

    /// 窓から出た位置の範囲 `range` の投稿の覚えを捨てます（窓を縮めたとき）。何万件の ID を集めず、覚えの側を 1 度
    /// なめます。
    /// - 在る投稿の覚えは、位置で外します（覚えはいつも位置を持つ。`entry`・`remember`）。窓の中の投稿は手元で引く
    ///   ので、ふつう覚えには無いが、念のため外します。
    /// - 無い投稿の覚えは、このチャンネルの分を全部捨てます（位置を持たないので、外した範囲の投稿かを ID を集めずに
    ///   は見分けられない）。DB に書く前の投稿（新しい返信を指すスレッドの印など）を「無い」と覚えたまま、書いたあとに
    ///   窓から外すと、在る投稿を無いと引いてしまうためです。無い投稿の覚えは少なく、次に引くときに ID で 1 件ずつ
    ///   読み直します。
    pub(crate) fn forget_range(&self, channel: &str, range: std::ops::Range<usize>) {
        if let Some(mut inner) = self.lock() {
            inner.forgets += 1;
            inner.known.retain(|(owner, _), known| {
                owner != channel
                    || match known {
                        Some((Some(at), _)) => !range.contains(at),
                        Some((None, _)) | None => false,
                    }
            });
        }
    }

    /// 窓に入った・窓から出た投稿 `ids` の覚えを捨てます（窓に入れば手元で引き、出れば次に引くとき読み直す）。
    /// 窓を縮めると何万件にもなるので、鍵を 1 件ずつ作って引かず、覚えの側を 1 度なめて外します（覚えが空なら
    /// 何もしない）。
    pub(crate) fn forget_all<'a>(&self, channel: &str, ids: impl IntoIterator<Item = &'a str>) {
        if let Some(mut inner) = self.lock() {
            inner.forgets += 1;
            if !inner.known.keys().any(|(owner, _)| owner == channel) {
                return;
            }
            let ids: std::collections::HashSet<&str> = ids.into_iter().collect();
            inner
                .known
                .retain(|(owner, id), _| owner != channel || !ids.contains(id.as_str()));
        }
    }

    /// 覚えた物だけを引きます（DB を読まない）。覚えていなければ `None`、無いと覚えていれば `Some(None)`。
    #[cfg(test)]
    pub(crate) fn peek(&self, channel: &str, id: &str) -> Option<Option<Post>> {
        let inner = self.lock()?;
        inner
            .known
            .get(&(channel.to_owned(), id.to_owned()))
            .map(|known| known.as_ref().map(|(_, post)| post.clone()))
    }

    /// 覚えた物だけを、まとめて引きます（DB を読まない。鍵は 1 度だけ取る）。覚えている物だけが入り、無いと覚えて
    /// いれば `None` が入ります。
    pub(crate) fn peek_all<'a>(
        &self,
        channel: &str,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, Option<Post>> {
        let Some(inner) = self.lock() else {
            return HashMap::new();
        };
        let mut key = (channel.to_owned(), String::new());
        ids.into_iter()
            .filter_map(|id| {
                id.clone_into(&mut key.1);
                inner
                    .known
                    .get(&key)
                    .map(|known| (id.to_owned(), known.as_ref().map(|(_, post)| post.clone())))
            })
            .collect()
    }

    /// 覚えを捨てた回数（裏の糸で読み始めるときに控え、読んだ答えを覚えるときに比べる。`remember`）。
    pub(crate) fn forgets(&self) -> u64 {
        self.lock().map_or(0, |inner| inner.forgets)
    }

    /// 読み直しを待っている間か（読めなかったあと。裏の糸にも読み直しを頼まない）。
    pub(crate) fn waiting(&self) -> bool {
        self.lock()
            .is_some_and(|mut inner| inner.may_read().is_err())
    }

    /// 裏の糸で読んだ、チャンネル `channel` の投稿 `ids` の答え `found`（位置と投稿）を覚えます（無かった物は無いと
    /// 覚える）。読み始めたときから覚えを捨てていれば（`forgets` が違う。読んでいる間に直した）、覚えずに偽を返し
    /// ます（古い形で覚えない。次に引くときに読み直す）。
    pub(crate) fn remember(
        &self,
        channel: &str,
        forgets: u64,
        ids: &[String],
        found: Vec<(usize, Post)>,
    ) -> bool {
        let Some(mut inner) = self.lock() else {
            return false;
        };
        if inner.forgets != forgets {
            return false;
        }
        let mut found: HashMap<String, (usize, Post)> = found
            .into_iter()
            .map(|(at, post)| (post.id.clone(), (at, post)))
            .collect();
        for id in ids {
            let post = found.remove(id).map(|(at, post)| (Some(at), post));
            inner.known.insert((channel.to_owned(), id.clone()), post);
        }
        true
    }

    /// 裏の糸で読めなかったので、しばらく読み直さない（毎フレーム読み直しを頼まない）。
    pub(crate) fn fail(&self) {
        if let Some(mut inner) = self.lock() {
            inner.failed();
        }
    }

    /// DB を読んだ回数（テスト用）。
    #[cfg(test)]
    pub(crate) fn reads(&self) -> usize {
        self.lock().map_or(0, |inner| inner.reads)
    }

    /// スレッドの根（あれば先頭）と消していない返信（作った順。読めなければ空）。
    fn thread(&self, channel: &str, root: &str) -> Vec<Post> {
        #[allow(unused_mut, reason = "読んだ回数はテストでだけ数える")]
        let Some(mut inner) = self.lock() else {
            return Vec::new();
        };
        #[cfg(test)]
        {
            inner.reads += 1;
        }
        inner.reader.thread_posts(channel, root).unwrap_or_default()
    }
}

impl PartialEq for PostArchive {
    /// 読む口は中身ではないので、比べるときは無いものとします。
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for PostArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PostArchive")
    }
}

/// 人が読んだ所。チャンネル直下（`top`）とスレッド（根の ID ごと、`threads`）に、最後に読んだ投稿の ID を持ちます。
/// 位置ではなく ID で持つのは、投稿の並びの番号（`position`）が保存のたびに付け直されるためです。
///
/// - 印の無い場所は、まだ 1 度も見ていない場所で、人以外の投稿はすべて未読です。
/// - 印の投稿が見つからない場所（古いアーカイブとして投稿が消えたなど）は、すべて読んだものとします
///   （どこからが新しいか分からないのに、未読を多く見せないため）。
///
/// 印は [`ReadMarks::set`] でだけ動かし、動かすと版（`rev`）が進みます（数えた物の覚えを直すため）。
#[derive(Clone, Debug)]
pub(crate) struct ReadMarks {
    top: Option<String>,
    threads: std::collections::BTreeMap<String, String>,
    rev: u64,
}

impl Default for ReadMarks {
    fn default() -> Self {
        Self::from_parts(None, Default::default())
    }
}

/// 印だけを比べます（版は比べない）。
impl PartialEq for ReadMarks {
    fn eq(&self, other: &Self) -> bool {
        self.top == other.top && self.threads == other.threads
    }
}

/// 既読を見る場所。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadPlace<'a> {
    /// チャンネル直下。
    Top,
    /// スレッド（根の投稿の ID）。根そのものはチャンネル直下に数えます。
    Thread(&'a str),
}

impl ReadMarks {
    /// 前の版（既読の位置を持たない版）の印から、最初の既読の位置を作ります。メンションの未読（`unread`・
    /// `unread_threads`）がある場所は、最後の人へのメンション（消した投稿は除く）の 1 つ手前まで読んだことにし、
    /// ほかの場所は最後の投稿まで読んだことにします（移したときに、古い投稿がすべて未読にならないように）。
    /// 最後のメンションより前のメンションは、未読だったかもしれませんが、読んだことにします（`mark_before_mention`）。
    pub(crate) fn initial(
        posts: &[impl std::borrow::Borrow<Post>],
        unread: bool,
        unread_threads: &[String],
    ) -> Self {
        let top: Vec<&Post> = posts
            .iter()
            .map(std::borrow::Borrow::borrow)
            .filter(|post: &&Post| post.parent.is_none())
            .collect();
        let mut marks = Self::from_parts(mark_before_mention(&top, unread), Default::default());
        let mut roots: Vec<&str> = Vec::new();
        for post in posts.iter().map(std::borrow::Borrow::<Post>::borrow) {
            if let Some(root) = post.parent.as_deref()
                && !roots.contains(&root)
            {
                roots.push(root);
            }
        }
        for root in roots {
            let replies: Vec<&Post> = posts
                .iter()
                .map(std::borrow::Borrow::<Post>::borrow)
                .filter(|post| post.parent.as_deref() == Some(root))
                .collect();
            let pending = unread_threads.iter().any(|id| id == root);
            if let Some(mark) = mark_before_mention(&replies, pending) {
                marks.set(ReadPlace::Thread(root), mark);
            }
        }
        marks
    }

    /// 場所の印（最後に読んだ投稿の ID）。
    pub(crate) fn get(&self, place: ReadPlace) -> Option<&str> {
        match place {
            ReadPlace::Top => self.top.as_deref(),
            ReadPlace::Thread(root) => self.threads.get(root).map(String::as_str),
        }
    }

    /// 場所の印を動かします（版が進む）。
    pub(crate) fn set(&mut self, place: ReadPlace, post: String) {
        self.rev = crate::channel_counts::next_rev();
        match place {
            ReadPlace::Top => self.top = Some(post),
            ReadPlace::Thread(root) => {
                self.threads.insert(root.to_owned(), post);
            }
        }
    }

    /// 保存した印から作ります。
    pub(crate) fn from_parts(
        top: Option<String>,
        threads: std::collections::BTreeMap<String, String>,
    ) -> Self {
        Self {
            top,
            threads,
            rev: crate::channel_counts::next_rev(),
        }
    }

    /// チャンネル直下の印。
    pub(crate) fn top(&self) -> Option<&str> {
        self.top.as_deref()
    }

    /// スレッドの印（根の ID ごと）。
    pub(crate) fn threads(&self) -> &std::collections::BTreeMap<String, String> {
        &self.threads
    }

    /// 印の版（動かすたびに進む）。
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }
}

/// 並び（`posts`）のうち、`pending` なら最後の人へのメンション（消した投稿は除く）の 1 つ手前、そうでなければ
/// 最後の投稿の ID。手前が無い（最初の投稿がそのメンション）か、投稿が無ければ `None`。
/// 前の版の未読の印は「その場所に未読のメンションがあるか」だけで、どのメンションかを持たないので、確かに未読と
/// 言えるのは最後のメンションだけです。それより前のメンションは読んだことにします（多く見せすぎないため）。
fn mark_before_mention(posts: &[&Post], pending: bool) -> Option<String> {
    let end = if pending {
        posts
            .iter()
            .rposition(|post| !post.deleted() && post.mentions.contains(&Member::User))
            .unwrap_or(posts.len())
    } else {
        posts.len()
    };
    end.checked_sub(1).map(|last| posts[last].id.clone())
}

impl Channel {
    pub(crate) fn new(name: String, master: String) -> Self {
        let now = store::now_secs();
        Self {
            id: store::new_id(),
            name,
            members: vec![master.clone()],
            master,
            workspace: None,
            folders: Vec::new(),
            master_hears_all: false,
            created_at: now,
            updated_at: now,
            archived: false,
            posts: Posts::new(),
            read: ReadMarks::default(),
            counts: CountsCache::default(),
            archive: PostArchive::default(),
            prefix: Default::default(),
            before_head: None,
        }
    }

    /// 投稿を足して、その ID を返します。`parent` はスレッドの根の投稿の ID。
    pub(crate) fn post(
        &mut self,
        author: Member,
        text: String,
        parent: Option<String>,
        mentions: Vec<Member>,
    ) -> String {
        self.push_post(author, text, parent, mentions, (None, None))
    }

    /// 引用（あれば）を付けた投稿を足して、その ID を返します。引用できる場所かは `can_quote` で先に確かめます。
    pub(crate) fn post_quoting(
        &mut self,
        author: Member,
        text: String,
        parent: Option<String>,
        mentions: Vec<Member>,
        quote: Option<PostQuote>,
    ) -> String {
        self.push_post(author, text, parent, mentions, (None, quote))
    }

    /// `parent`（スレッドの根。チャンネル直下なら `None`）への投稿に、この引用を付けられるか。引用できるのは同じ場所の
    /// 投稿だけです（直下なら直下の投稿、スレッドならその根と返信）。消した投稿は、中身を出さない引用として残せます。
    pub(crate) fn can_quote(&self, quote: &PostQuote, parent: Option<&str>) -> bool {
        self.find_any(&quote.post).is_some_and(|post| {
            post.parent.as_deref() == parent || parent == Some(post.id.as_str())
        })
    }

    /// 投稿を最後に足します（足すだけなので、数えた物の覚えには足した分だけを数え足す）。
    fn push_post(
        &mut self,
        author: Member,
        text: String,
        parent: Option<String>,
        mentions: Vec<Member>,
        (card, quote): (Option<crate::card::Card>, Option<PostQuote>),
    ) -> String {
        let now = store::now_secs();
        let id = store::new_id();
        self.posts.push(Post {
            id: id.clone(),
            author,
            text,
            created_at: now,
            parent,
            mentions,
            quiet: Vec::new(),
            reactions: Vec::new(),
            edited_at: None,
            deleted_at: None,
            images: Vec::new(),
            files: Vec::new(),
            card,
            quote,
        });
        self.updated_at = now;
        id
    }

    /// 人に頼むカードを付けた投稿を足して、その ID を返します。
    pub(crate) fn post_card(
        &mut self,
        author: Member,
        text: String,
        parent: Option<String>,
        mentions: Vec<Member>,
        card: crate::card::Card,
    ) -> String {
        self.push_post(author, text, parent, mentions, (Some(card), None))
    }

    /// 書き手が投稿の本文を直します。メンションの相手は変えず、だれにも届け直しません。
    /// 直したら真、同じ本文なら偽、投稿が無いか書き手でないか消した投稿なら誤りを返します。
    #[cfg(test)]
    pub(crate) fn edit(&mut self, post: &str, by: &Member, text: String) -> Result<bool, String> {
        let at = self.own_post(post, by)?;
        // 同じ本文なら触れない（版を進めない）。
        if self.posts[at].text == text {
            return Ok(false);
        }
        let now = store::now_secs();
        edit_post(&mut self.posts[at], by, text, now)?;
        self.updated_at = now;
        Ok(true)
    }

    /// 書き手が投稿を消します（行は残して印を立てます）。製品のコードは、窓の外の投稿も消せて、引用した側からも場所と指紋を
    /// 落とす `Core::delete_post`（`delete_post` を当てる）を使います。
    #[cfg(test)]
    pub(crate) fn delete(&mut self, post: &str, by: &Member) -> Result<(), String> {
        let at = self.own_post(post, by)?;
        let now = store::now_secs();
        delete_post(&mut self.posts[at], by, now)?;
        self.updated_at = now;
        Ok(())
    }

    /// 消した投稿 `post` を引用した投稿（窓の中）から、引用した所の場所と指紋を落とします。
    pub(crate) fn forget_quoted_parts(&mut self, post: &str) {
        self.posts.update_each(
            |item| item.quote.is_some(),
            |item| {
                item.quote.as_mut().is_some_and(|quote| {
                    crate::part::drop_gone(&quote.post, &mut quote.part, |source| source == post)
                })
            },
        );
    }

    /// 書き手 `by` の、消していない投稿 `id` の位置。
    #[cfg(test)]
    fn own_post(&self, id: &str, by: &Member) -> Result<usize, String> {
        let at = self
            .posts
            .iter()
            .position(|post| post.id == id && !post.deleted())
            .ok_or_else(|| format!("投稿 {id} が見つかりません。"))?;
        own(&self.posts[at], by)?;
        Ok(at)
    }

    /// 投稿にスタンプを付ける（`on` が偽なら外す）。変わったら真、投稿が無ければ `None` を返します。製品のコードは、
    /// メモリに持つ範囲の外の投稿にも付けられる `Core::react`（`react_post` を当てる）を使います。
    #[cfg(test)]
    pub(crate) fn react(
        &mut self,
        post: &str,
        stamp: &str,
        member: &Member,
        on: bool,
    ) -> Option<bool> {
        // 付けた・外したか（返す値）。版を進めるのは、投稿が変わったとき（下の `update` の真偽）。
        let mut changed = false;
        self.posts.update(
            |item| item.id == post && !item.deleted(),
            |post| {
                let (reacted, modified) = react_post(post, stamp, member, on);
                changed = reacted;
                modified
            },
        )?;
        if changed {
            self.updated_at = store::now_secs();
        }
        Some(changed)
    }

    /// チャンネル直下の投稿（作った順）。消した投稿は、返信が残っているもの（「削除しました」と出す）だけ。
    pub(crate) fn top_level(&self) -> impl Iterator<Item = &Post> {
        self.posts
            .iter()
            .filter(|post| post.parent.is_none())
            .filter(|post| !post.deleted() || self.reply_count(&post.id) > 0)
    }

    /// 投稿 `root` が、チャンネルの列に並ぶか（`top_level` と同じ決まり: 消した投稿は、返信が残っているものだけ）。
    /// 根が窓より前でも分かります（返信の数はチャンネルが覚えた物、根は手元か読む口の覚えから）。根を今は読めない
    /// だけのときは、消えたとはせず真を返します。
    pub(crate) fn lists_root(&self, root: &str) -> bool {
        if self
            .counts()
            .thread(root)
            .is_some_and(|fold| fold.count > 0)
        {
            return true;
        }
        match self.find_any(root) {
            Some(post) => !post.deleted(),
            None => self.posts.first() > 0 && self.archive.waiting(),
        }
    }

    /// スレッドの最後の返信。窓の中なら位置で手元から、窓より前なら ID で読む口の覚えから引きます。
    pub(crate) fn last_reply(
        &self,
        last: &crate::channel_counts::LastReply,
    ) -> Option<std::borrow::Cow<'_, Post>> {
        match last.at.checked_sub(self.posts.first()) {
            Some(index) => (self.posts.get(index)).map(|post| std::borrow::Cow::Borrowed(&**post)),
            None => self
                .archive
                .post(&self.id, last.id.as_deref()?)
                .map(std::borrow::Cow::Owned),
        }
    }

    /// `find_any` と同じ投稿を、全体の位置 `at` から前へ探して返します（スレッドの根は、いつも返信より前で、ふつう
    /// 近くにある。毎フレームの一覧が、行ごとに頭から全部の投稿を探さないように）。
    pub(crate) fn find_back(&self, id: &str, at: usize) -> Option<std::borrow::Cow<'_, Post>> {
        let end = (at + 1).saturating_sub(self.posts.first());
        let near = self.posts.iter().take(end).rev().find(|post| post.id == id);
        match near {
            Some(post) => Some(std::borrow::Cow::Borrowed(post)),
            None if self.posts.first() == 0 => None,
            None => self.archive.post(&self.id, id).map(std::borrow::Cow::Owned),
        }
    }

    /// 投稿 `ids` のうち窓より前にある物を、1 度にまとめて読んで覚えます（毎フレームの一覧が、1 件ずつ読まないように）。
    pub(crate) fn prefetch_far<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        if self.posts.first() > 0 {
            let far: Vec<&str> = ids
                .into_iter()
                .filter(|id| self.find(id).is_none())
                .collect();
            self.archive.prefetch(&self.id, far);
        }
    }

    /// 手元に持っている分（窓）の中の投稿。画面に出している行など、窓の中にあると決まっている物に使います。
    pub(crate) fn find(&self, id: &str) -> Option<&Post> {
        self.posts.iter().find(|post| post.id == id)
    }

    /// チャンネルの投稿を、どの古さでも探します（窓に無ければ DB から読む）。ID で投稿を引く物（受信箱・検索・後で
    /// 見る・知らせの場所の名前・エージェントが ID で書く物など）に使います。
    pub(crate) fn find_any(&self, id: &str) -> Option<std::borrow::Cow<'_, Post>> {
        if let Some(post) = self.find(id) {
            return Some(std::borrow::Cow::Borrowed(post));
        }
        // 全部持っているなら、無い投稿は DB にも無い。
        if self.posts.first() == 0 {
            return None;
        }
        self.archive.post(&self.id, id).map(std::borrow::Cow::Owned)
    }

    /// スレッドの根（あれば先頭）と、消していない返信（作った順）。根が窓より前でも読む（窓より前の分は DB から、
    /// 窓の中の分は手元から。返信はいつも根より後ろにある）。
    pub(crate) fn thread_any(&self, root: &str) -> Vec<Post> {
        let held = self.find(root).is_some() || self.posts.first() == 0;
        let mut posts: Vec<Post> = if held {
            self.find(root).into_iter().cloned().collect()
        } else {
            self.archive
                .thread(&self.id, root)
                .into_iter()
                .filter(|post| self.find(&post.id).is_none())
                .collect()
        };
        posts.extend(self.replies(root).cloned());
        posts
    }

    /// 投稿が属するスレッドの根の ID（チャンネル直下の投稿なら、その投稿自身）。どの古さの投稿でも。
    pub(crate) fn root_of(&self, id: &str) -> Option<String> {
        let post = self.find_any(id)?;
        Some(post.parent.clone().unwrap_or_else(|| post.id.clone()))
    }

    /// スレッドの返信（作った順）。消した返信は入れません。
    pub(crate) fn replies<'a>(&'a self, root: &'a str) -> impl Iterator<Item = &'a Post> {
        self.posts
            .iter()
            .filter(move |post| post.parent.as_deref() == Some(root) && !post.deleted())
    }

    pub(crate) fn reply_count(&self, root: &str) -> usize {
        self.replies(root).count()
    }

    /// 場所の投稿（並びの順。消した投稿も入れる。既読の印は消した投稿を指すこともあるため）。
    fn place_posts<'a>(&'a self, place: ReadPlace<'a>) -> impl Iterator<Item = &'a Post> {
        self.posts.iter().filter(move |post| place.holds(post))
    }

    /// 場所の最後の投稿まで読んだことにします。印が動いたら真。
    pub(crate) fn mark_read(&mut self, place: ReadPlace) -> bool {
        let Some(last) = self.unread_end(place).map(str::to_owned) else {
            return false;
        };
        self.read.set(place, last);
        true
    }

    /// 場所の最後の投稿（まだそこまで読んでいなければ）。
    pub(crate) fn unread_end(&self, place: ReadPlace) -> Option<&str> {
        let last = self.posts.iter().rev().find(|post| place.holds(post))?;
        (self.read.get(place) != Some(last.id.as_str())).then_some(&last.id)
    }

    /// 場所の未読の投稿（並びの順）。人が書いた投稿と消した投稿は入れません。
    pub(crate) fn unread_posts<'a>(&'a self, place: ReadPlace<'a>) -> Vec<&'a Post> {
        let posts: Vec<&Post> = self.place_posts(place).collect();
        let start = match self.read.get(place) {
            None => 0,
            Some(mark) => match posts.iter().position(|post| post.id == mark) {
                Some(index) => index + 1,
                None => posts.len(),
            },
        };
        posts[start..]
            .iter()
            .copied()
            .filter(|post| post.may_be_unread())
            .collect()
    }

    /// 場所の未読のうち、人へのメンションの数。画面は `counts` の `UnreadTally` で数えるので、テストで数え方を
    /// 突き合わせるのに使います。
    #[cfg(test)]
    pub(crate) fn unread_mentions(&self, place: ReadPlace) -> usize {
        self.unread_posts(place)
            .iter()
            .filter(|post| post.mentions.contains(&Member::User))
            .count()
    }

    /// 場所の最初の未読の投稿の ID（「ここから未読」の線を引く所）。
    pub(crate) fn first_unread(&self, place: ReadPlace) -> Option<String> {
        self.unread_posts(place).first().map(|post| post.id.clone())
    }

    /// 人が加わっているスレッドか。根か返信を人が書いたか、根か返信で人にメンションされたもの。
    /// 新しい返信を人に知らせる（太字とスレッドのまとめの数）のは、このスレッドだけです。画面は
    /// `UnreadTally::participates` を使うので、テストで決まりを突き合わせるのに使います。
    #[cfg(test)]
    pub(crate) fn participates(&self, root: &str) -> bool {
        self.posts
            .iter()
            .filter(|post| post.id == root || post.parent.as_deref() == Some(root))
            .any(|post| post.author == Member::User || post.mentions.contains(&Member::User))
    }

    /// 一覧の行に出す未読（`ChannelCounts::summary`）。テストで使います。
    #[cfg(test)]
    pub(crate) fn unread(&self) -> Unread {
        self.counts().summary()
    }

    /// 前に公開した `self` が、`now` と同じ内容か。投稿と印は、中身ではなく番号で比べます。
    pub(crate) fn same_as(&self, now: &Self) -> bool {
        // 項目を足したら、ここで比べるまでコンパイルが通らない。
        let Self {
            id,
            name,
            master,
            workspace,
            folders,
            master_hears_all,
            members,
            created_at,
            updated_at,
            archived,
            posts,
            read,
            // 投稿と印から決まる。
            counts: _,
            // 同じ接続を分け合う。
            archive: _,
            prefix,
            before_head,
        } = now;
        self.posts.rev() == posts.rev()
            && self.read.rev() == read.rev()
            && self.prefix.rev() == prefix.rev()
            && self.updated_at == *updated_at
            && self.id == *id
            && self.name == *name
            && self.master == *master
            && self.workspace == *workspace
            && self.folders == *folders
            && self.master_hears_all == *master_hears_all
            && self.members == *members
            && self.created_at == *created_at
            && self.archived == *archived
            && self.before_head == *before_head
    }

    /// 投稿と既読の印から数えた物（未読・受信箱に出す投稿・スレッドのまとめ）。チャンネルごとに覚えておき、
    /// 投稿か印が変わったときだけ直します（足しただけなら足した分だけ。`crate::channel_counts`）。
    pub(crate) fn counts(&self) -> std::sync::Arc<ChannelCounts> {
        debug_assert_eq!(
            self.prefix.len(),
            self.posts.first(),
            "要約は読み込み範囲の先頭まで"
        );
        // 窓より前にある既読の印の位置は、読む口の覚えから引く（印ごとに 1 度だけ読む）。
        let mark_at = |id: &str| self.archive.place(&self.id, id);
        self.counts
            .get(&self.posts, &self.read, &self.prefix, &mark_at)
    }

    /// 窓の頭の前に、DB から読んだ投稿 `older`（区切りの頭から、今の窓の頭まで）を足します（窓を広げる）。外れる
    /// 区切りの要約を外すのと、その区切りの投稿を足すのを同時に行うので、二重に数えず、抜けもしません。
    /// `before_head` は、新しい窓の頭より前の、直下に出る最後の投稿です。窓に入った投稿は、読む口の覚えから捨てます。
    pub(crate) fn widen(&mut self, older: Vec<Post>, before_head: Option<Post>) {
        let first = self.posts.first() - older.len();
        debug_assert_eq!(
            first % crate::channel_summary::SUMMARY_CHUNK,
            0,
            "読み込み範囲の先頭は区切りの先頭"
        );
        self.archive
            .forget_all(&self.id, older.iter().map(|post| post.id.as_str()));
        self.prefix = self
            .prefix
            .truncated(first / crate::channel_summary::SUMMARY_CHUNK);
        self.posts.prepend(older);
        self.before_head = before_head;
    }

    /// 窓の頭から、全体の位置 `first`（区切りの頭）より前を手元から外し、要約にします（窓を縮める）。`chunks` は、
    /// 外す範囲の区切りの要約（今の窓の頭から `first` まで。裏の糸で作った物）です。外した投稿は、読む口の覚え
    /// からも捨てます（覚えが増える一方にならない）。
    pub(crate) fn shrink(
        &mut self,
        first: usize,
        chunks: Vec<crate::channel_summary::ChunkCounts>,
    ) {
        debug_assert_eq!(
            chunks.first().map(|chunk| chunk.start),
            Some(self.posts.first())
        );
        debug_assert_eq!(chunks.last().map(|chunk| chunk.end), Some(first));
        let prefix = self.prefix.extended(chunks);
        self.shrink_to(first, prefix);
    }

    /// `shrink` と同じに縮めます。`prefix` は、今の要約に外す範囲の区切りを足した物（裏の糸で重ねた答えまで作って
    /// あれば、画面の糸では重ねない）。
    pub(crate) fn shrink_to(&mut self, first: usize, prefix: crate::channel_summary::PrefixCounts) {
        debug_assert_eq!(
            first % crate::channel_summary::SUMMARY_CHUNK,
            0,
            "読み込み範囲の先頭は区切りの先頭"
        );
        debug_assert!(first > self.posts.first() && first <= self.posts.total());
        debug_assert_eq!(prefix.len(), first, "要約は新しい読み込み範囲の先頭まで");
        let from = self.posts.first();
        let dropped = self.posts.drop_front(first - from);
        self.archive.forget_range(&self.id, from..first);
        self.prefix = prefix;
        // 窓の頭の 1 つ前に描く直下の投稿（消した根は、返信が残っているときだけ直下に出る）。外した投稿を後ろから
        // 見て、ふつうはすぐに見つかる。
        let counts = self.counts();
        let shown = dropped
            .iter()
            .rev()
            .filter(|post| post.parent.is_none())
            .find(|post| {
                !post.deleted() || counts.thread(&post.id).is_some_and(|fold| fold.count > 0)
            })
            .cloned();
        if shown.is_some() {
            self.before_head = shown;
        }
        // 外した投稿（遠い所を捨てると何万件）の本文を離すのは、画面の糸を待たせないよう裏の糸で行います（糸を
        // 立てられなければ、ここで離す）。
        if dropped.len() >= DROP_ASIDE_MIN {
            let _ = std::thread::Builder::new()
                .name("posts-drop".to_owned())
                .spawn(move || drop(dropped));
        }
    }
}

/// 窓を縮めて外した投稿がこれだけ以上なら、離すのを裏の糸で行います（少なければ、糸を立てるほうが重い）。
const DROP_ASIDE_MIN: usize = 1_000;

impl UnreadTally {
    pub(crate) fn new(read: ReadMarks) -> Self {
        Self {
            read,
            top: None,
            threads: std::collections::HashMap::new(),
            participating: std::collections::HashSet::new(),
            before: None,
        }
    }

    /// 窓より前の要約から数えた、場所ごとの未読と印の位置（`places`。直下は `None`。未読が無く印にも来ていない
    /// 場所は入れなくてよい）と、窓より前の重ねた答え（`before`。人が加わっているスレッドの根を写さずに引く）から
    /// 始めます（`ChannelCounts::scan_from`）。続きは `add` で窓の投稿を数え足します。
    pub(crate) fn seeded(
        read: ReadMarks,
        places: std::collections::HashMap<Option<String>, (PlaceUnread, Option<usize>)>,
        before: std::sync::Arc<crate::channel_summary::Merged>,
    ) -> Self {
        let mut tally = Self::new(read);
        tally.before = Some(before);
        for (root, entry) in places {
            match root {
                None => tally.top = Some(entry),
                Some(root) => {
                    tally.threads.insert(root, entry);
                }
            }
        }
        tally
    }

    /// 全体の位置 `index` の、場所 `root` の、人以外が書いた消していない投稿が未読か（`is_unread` と同じ決まり。
    /// 投稿を読まずに決める）。
    pub(crate) fn is_unread_at(&self, index: usize, root: Option<&str>) -> bool {
        let marked = self.read.get(ReadPlace::of(root)).is_some();
        match self.entry(root).map(|(_, seen)| *seen) {
            Some(Some(mark)) => index > mark,
            _ => !marked,
        }
    }

    /// 並びの `index` 番目の投稿 `post` を数え足します（投稿は頭から順に渡す）。
    pub(crate) fn add(&mut self, index: usize, post: &Post) {
        let root = post.parent.as_deref();
        if post.author == Member::User || post.mentions.contains(&Member::User) {
            self.participating
                .insert(root.unwrap_or(&post.id).to_owned());
        }
        let marked = self.read.get(ReadPlace::of(root)) == Some(post.id.as_str());
        let entry = match root {
            None => self.top.get_or_insert_with(Default::default),
            Some(root) => self.threads.entry(root.to_owned()).or_default(),
        };
        if marked {
            // 印の投稿まで来たら、それより前に数えた分は読んだもの。
            *entry = (PlaceUnread::default(), Some(index));
            return;
        }
        if !post.may_be_unread() {
            return;
        }
        entry.0.posts += 1;
        if post.mentions.contains(&Member::User) {
            entry.0.mentions += 1;
        }
    }

    fn entry(&self, root: Option<&str>) -> Option<&(PlaceUnread, Option<usize>)> {
        match root {
            None => self.top.as_ref(),
            Some(root) => self.threads.get(root),
        }
    }
}

impl<'a> ReadPlace<'a> {
    /// 投稿 `post` が、この場所の物か（根そのものは、チャンネル直下）。
    fn holds(&self, post: &Post) -> bool {
        match self {
            Self::Top => post.parent.is_none(),
            Self::Thread(root) => post.parent.as_deref() == Some(root),
        }
    }

    /// 投稿の `parent` から場所を作ります（`None` はチャンネル直下）。
    pub(crate) fn of(root: Option<&'a str>) -> Self {
        root.map_or(Self::Top, Self::Thread)
    }
}

/// 1 つの場所の未読（人が書いた投稿と消した投稿は数えない）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PlaceUnread {
    /// 未読の投稿の数（メンションも含む）。
    pub posts: usize,
    /// そのうち、人へのメンションの数。
    pub mentions: usize,
}

/// 既読の印から数えた未読（`Channel::counts` の一部）。場所（チャンネル直下と、スレッドの根）ごとに、印より後の
/// 未読と、印の投稿まで来たかを持ちます。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UnreadTally {
    /// 数えたときの既読の印。
    read: ReadMarks,
    /// チャンネル直下の、印より後の未読と、印の投稿の並びの番号（`Channel::posts` の位置。まだ来ていなければ
    /// `None`）。直下の投稿が 1 つも無ければ `None`。
    top: Option<(PlaceUnread, Option<usize>)>,
    /// スレッド（根の ID）ごとの、同じ物（未読が無く印にも来ていない場所は持たないことがある。無い場所と同じ）。
    threads: std::collections::HashMap<String, (PlaceUnread, Option<usize>)>,
    /// 窓の中で、人が加わったスレッドの根。
    participating: std::collections::HashSet<String>,
    /// 窓より前の重ねた答え（人が加わっているスレッドの根を、写さずに引く）。
    before: Option<std::sync::Arc<crate::channel_summary::Merged>>,
}

impl UnreadTally {
    /// 場所の未読。印の無い場所は頭から数え、印のある場所は印より後を数え、印の投稿が見つからない場所は
    /// 未読なしとします（`ReadMarks` の決まり）。
    pub(crate) fn place(&self, root: Option<&str>) -> PlaceUnread {
        let marked = self.read.get(ReadPlace::of(root)).is_some();
        match self.entry(root) {
            Some((unread, seen)) if seen.is_some() || !marked => *unread,
            _ => PlaceUnread::default(),
        }
    }

    /// `Channel::posts` の `index` 番目の投稿 `post` が未読か（人が書いた投稿と消した投稿は未読にしない）。
    pub(crate) fn is_unread(&self, index: usize, post: &Post) -> bool {
        if !post.may_be_unread() {
            return false;
        }
        self.is_unread_at(index, post.parent.as_deref())
    }

    /// 人が加わっているスレッドか（`Channel::participates` と同じ決まり）。
    pub(crate) fn participates(&self, root: &str) -> bool {
        self.participating.contains(root)
            || self
                .before
                .as_ref()
                .is_some_and(|before| before.participating.contains(root))
    }

    /// 一覧の行に出す未読: 直下の分に、スレッドの分 `threads`（`thread_summary`）を足した物。
    pub(crate) fn summary(&self, threads: Unread) -> Unread {
        let top = self.place(None);
        Unread {
            mentions: threads.mentions + top.mentions,
            new_posts: threads.new_posts || top.posts > top.mentions,
        }
    }

    /// すべてのスレッドの未読。メンションでない新しい返信は、人が加わっているスレッドの分だけ。
    pub(crate) fn thread_summary(&self) -> Unread {
        let mut unread = Unread::default();
        for root in self.threads.keys() {
            let place = self.place(Some(root));
            unread.mentions += place.mentions;
            if place.posts > place.mentions && self.participates(root) {
                unread.new_posts = true;
            }
        }
        unread
    }
}

/// チャンネルの一覧の行に出す未読。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Unread {
    /// 未読の人へのメンションの数（チャンネル直下と、すべてのスレッド）。数の印にします。
    pub mentions: usize,
    /// メンションでない新しい投稿もあるか（チャンネル直下と、人が加わっているスレッド）。題を太字にします。
    pub new_posts: bool,
}

/// 名前に使える字（メンションの終わりを見分けるのに使います）。
pub(crate) fn is_name_char(char: char) -> bool {
    char.is_alphanumeric() || char == '-' || char == '_'
}

/// 名前の長さの上限（字）。
pub(crate) const MAX_NAME_CHARS: usize = 32;

/// エージェントと自分の名前として使えるか。空白・記号・`@` を含まない、1〜32 字。
pub(crate) fn valid_name(name: &str) -> bool {
    let count = name.chars().count();
    (1..=MAX_NAME_CHARS).contains(&count) && name.chars().all(is_name_char)
}

/// 人とエージェントの間で、見た目で取り違える同じ名前か（大文字と小文字・全角と半角の違いを除いて比べる）。
/// 人かエージェントの名前を新しく決めるとき、相手側の名前との重なりはこれで確かめます。エージェントどうしの重なりと、
/// メンションの相手は、書いた字のとおりの名前で比べます。
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    fold_name(a) == fold_name(b)
}

/// 比べるためにそろえた名前（画面には出さない）。
fn fold_name(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    // 小文字にすると形が分かれる字（İ など）があるので、もう一度そろえる。
    name.nfkc()
        .collect::<String>()
        .to_lowercase()
        .nfkc()
        .collect()
}

/// スレッドの投稿 `posts` で、一度でもメンションされたエージェントの保存用 ID（初めにメンションされた順）。消した投稿の
/// メンションは数えません（間違えて呼んだ相手は、その投稿を消せば外れる）。
pub(crate) fn mentioned_agents(posts: &[impl std::borrow::Borrow<Post>]) -> Vec<&str> {
    let mut agents: Vec<&str> = Vec::new();
    for member in posts
        .iter()
        .map(std::borrow::Borrow::<Post>::borrow)
        .filter(|post| !post.deleted())
        .flat_map(|post| &post.mentions)
    {
        if let Member::Agent(key) = member
            && !agents.contains(&key.as_str())
        {
            agents.push(key);
        }
    }
    agents
}

/// 本文の `@名前` を、`candidates`（名前と相手）から拾います。名前のすぐ後が名前の字なら別の名前とみなします。
/// 同じ相手は 1 回だけ、出てきた順に返します。
pub(crate) fn parse_mentions(text: &str, candidates: &[(String, Member)]) -> Vec<Member> {
    scan_mentions(text, candidates, |_| false)
}

/// 本文に、自分が前に使った名前 `names` への `@名前` があるか。今の名前と違い、本人が今は名乗っていない名前（よくある語の
/// `user` も入る）なので、コードの中と、`@user/pkg` のように続きのある字は拾いません。
pub(crate) fn mentions_past_name(text: &str, names: &[String]) -> bool {
    if names.is_empty() || !text.contains('@') {
        return false;
    }
    let candidates: Vec<(String, Member)> = names
        .iter()
        .map(|name| (name.clone(), Member::User))
        .collect();
    let prose = crate::markdown_text::without_code(text);
    !scan_mentions(&prose, &candidates, continues_name).is_empty()
}

/// `@名前` のすぐ後の字 `rest` が、パッケージやアドレスなど、名前の続きか（`@user/pkg`・`@user.name`・`@user@host`）。
/// 文の区切りの「.」「:」（後ろが空白や日本語）と、人を並べた `@a/@b` は続きとみなしません。
pub(crate) fn continues_name(rest: &str) -> bool {
    let mut chars = rest.chars();
    let mark = chars.next();
    let next = chars.next();
    match mark {
        Some('/' | '\\') => next.is_some_and(is_name_char),
        Some('.' | ':' | '@') => next.is_some_and(|char| char.is_ascii_alphanumeric()),
        _ => false,
    }
}

/// 本文に書かれた `@名前` の並び（`@` の字の位置と名前。出てきた順）。拾い方は `parse_mentions` と同じです。
pub(crate) fn mention_tokens(text: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut previous: Option<char> = None;
    for (index, (at, char)) in text.char_indices().enumerate() {
        if char == '@' && !previous.is_some_and(is_name_char) {
            let rest = &text[at + 1..];
            let end = rest
                .find(|char: char| !is_name_char(char))
                .unwrap_or(rest.len());
            if end > 0 {
                found.push((index, &rest[..end]));
            }
        }
        previous = Some(char);
    }
    found
}

/// 投稿の本文の `@名前` が指すもの（`mentioned_agent`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Mentioned {
    /// メンションの記録にあるエージェント（保存用 ID）。
    Agent(String),
    /// 記録とは関わりのない名前（書いた本人の名前や、あとから入ったメンバーなど）。今のメンバーから探してよい。
    Unrecorded,
    /// 自分（人）か、記録のだれのことか決められない名前。
    Unknown,
}

/// 投稿 `post` の本文の `@name` が指すエージェントを、メンションの記録（`Post::mentions`）から決めます。
///
/// 記録は、本文に出てきた順に、同じ相手を 1 回だけ並べたものです。本文の名前の種類と記録のエージェントが同じ数なら
/// 順に 1 対 1 で対応するので、エージェントが名前を変えたあとも、名前が入れ替わったあとも、書いたときの相手が分かります。
/// 記録に自分がいれば、自分の名前を本文の名前から外して数えます（自分の名前が 1 種類でなければ、どれが自分か決められない
/// ので対応させない）。
/// 数が合わない投稿（居ない名前や `@types/node` も書いた）と、書いたあとに直した投稿（記録は直す前の本文のもの）では、
/// 記録の全員の今の名前（`name_of`）が、記録と同じ順で本文にあるときだけ、今の名前で決めます。1 人でも欠けていれば、
/// 改名が重なって前の名前を別のエージェントが名乗っているかもしれないので、どの名前も決めません。
/// `me` は自分の今の名前、`past_me` は前に使った名前です。
pub(crate) fn mentioned_agent(
    post: &Post,
    name: &str,
    me: &str,
    past_me: &[String],
    name_of: &dyn Fn(&str) -> Option<String>,
) -> Mentioned {
    let recorded: Vec<(&str, Option<String>)> = post
        .mentions
        .iter()
        .filter_map(|member| match member {
            Member::Agent(key) => Some((key.as_str(), name_of(key))),
            Member::User => None,
        })
        .collect();
    // 自分のことを指す名前。記録に自分がいるときだけ（いなければ、前にその名前だったエージェントかもしれない）。
    let to_me = post.mentions.contains(&Member::User);
    let mine =
        |name: &str| to_me && (name == me || past_me.iter().any(|past| past.as_str() == name));
    if mine(name) {
        return Mentioned::Unknown;
    }
    let mut written: Vec<&str> = Vec::new();
    for (_, name) in mention_tokens(&post.text) {
        if !written.contains(&name) {
            written.push(name);
        }
    }
    let (my_names, names): (Vec<&str>, Vec<&str>) = written.iter().partition(|name| mine(name));
    let ordered = post.edited_at.is_none()
        && names.len() == recorded.len()
        && my_names.len() == usize::from(to_me);
    if ordered && let Some(at) = names.iter().position(|written| *written == name) {
        return Mentioned::Agent(recorded[at].0.to_owned());
    }
    // 記録の全員の今の名前が、本文に出てくる位置。
    let places: Option<Vec<usize>> = recorded
        .iter()
        .map(|(_, now)| {
            let now = now.as_deref()?;
            names.iter().position(|written| *written == now)
        })
        .collect();
    // 名前が入れ替わっていると、全員そろっていても記録の順と合わない。
    if !places.is_some_and(|places| places.is_sorted()) {
        return Mentioned::Unknown;
    }
    if let Some((key, _)) = recorded
        .iter()
        .find(|(_, now)| now.as_deref() == Some(name))
    {
        return Mentioned::Agent((*key).to_owned());
    }
    // エージェントを呼んだ投稿の、記録に無い名前は、書いたとき誰でもなかった名前。あとからその名前になった人とは
    // 決めない（「@coder を @front に改名して」のあと、coder が front になり、別の人が coder を名乗ることがある）。
    // 直した投稿は、直したときに足した名前かもしれないので、今のメンバーから探す。
    if recorded.is_empty() || post.edited_at.is_some() {
        Mentioned::Unrecorded
    } else {
        Mentioned::Unknown
    }
}

/// `parse_mentions` の本体。名前のすぐ後の字を `skip` に渡し、真なら拾いません。
fn scan_mentions(
    text: &str,
    candidates: &[(String, Member)],
    skip: impl Fn(&str) -> bool,
) -> Vec<Member> {
    let mut found: Vec<Member> = Vec::new();
    let mut previous: Option<char> = None;
    for (at, char) in text.char_indices() {
        // メールアドレスのような「名前の字のすぐ後の @」はメンションにしない。
        if char == '@' && !previous.is_some_and(is_name_char) {
            let rest = &text[at + 1..];
            let matched = candidates
                .iter()
                .filter(|(name, _)| {
                    rest.starts_with(name.as_str())
                        && !rest[name.len()..].chars().next().is_some_and(is_name_char)
                })
                .max_by_key(|(name, _)| name.len());
            if let Some((name, member)) = matched
                && !found.contains(member)
                && !skip(&rest[name.len()..])
            {
                found.push(member.clone());
            }
        }
        previous = Some(char);
    }
    found
}

/// カーソル（`cursor` 文字目）の直前が書きかけの `@名前` なら、その `@` の位置と書きかけの名前。日本語の文は名前と空白なしで
/// 続くので、カーソルの後ろの文字では打ち切りません。
pub(crate) fn partial_mention(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let end = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(at, _)| at);
    let text = &text[..end];
    let at = text.rfind('@')?;
    let partial = &text[at + 1..];
    let before = text[..at].chars().next_back();
    (partial.chars().all(is_name_char) && !before.is_some_and(is_name_char))
        .then_some((at, partial))
}

/// `at` にある書きかけの `@partial` を、選んだ名前 `chosen` で置き換えます。カーソルが名前の途中にあったときは、
/// 後ろに残る名前の続きも一緒に置き換えます（`names` は候補の名前すべて）。新しいカーソルの位置（何文字目か）を返します。
pub(crate) fn complete_mention(
    text: &mut String,
    at: usize,
    partial: &str,
    chosen: &str,
    names: &[String],
) -> usize {
    let end = at + '@'.len_utf8() + partial.len();
    let after = &text[end..];
    // 選んだ名前の続きか、書きかけの所を含む別の候補の名前。長い方を取る。
    let whole = names
        .iter()
        .map(String::as_str)
        .filter(|_| !partial.is_empty())
        .chain([chosen])
        .filter_map(|name| {
            let head = name.get(..partial.len())?;
            let rest = &name[partial.len()..];
            let left = after.strip_prefix(rest)?;
            // 続きの後ろにも英数字が並ぶなら（`@co|derby`）、別の単語。
            let ends = rest.is_empty()
                || !left.starts_with(|char: char| char.is_ascii() && is_name_char(char));
            (head.eq_ignore_ascii_case(partial) && ends).then_some(rest.len())
        })
        .max()
        .unwrap_or(0);
    // 名前が途中までしか残っていないとき（`@co|de` から coder）。英数字の並び全体が続きのときだけ置き換える。
    let word = after
        .find(|char: char| !(char.is_ascii() && is_name_char(char)))
        .unwrap_or(after.len());
    // `@` だけなら、後ろの英単語が名前の続きとは言えない（`@|code を直して`）。
    let cut = !partial.is_empty()
        && chosen
            .get(partial.len()..)
            .is_some_and(|rest| rest.starts_with(&after[..word]));
    let end = end + if cut { whole.max(word) } else { whole };
    // 後ろに空白があれば、重ねない。
    let end = end + usize::from(text[end..].starts_with(' '));
    let mention = format!("@{chosen} ");
    text.replace_range(at..end, &mention);
    text[..at + mention.len()].chars().count()
}

/// 書きかけの `@名前` に合う名前の位置を、Slack と同じ順に並べます。
/// 大文字と小文字は区別せず、名前がそのもの、前方一致、名前の途中の順。同じ順位なら元の並び。
/// 打ち切った名前（`@claude` に対する `claude`）も候補に残すので、`claude` と `claude-2` が並びます。
pub(crate) fn mention_matches(names: &[String], partial: &str) -> Vec<usize> {
    let partial = partial.to_lowercase();
    let mut ranked: Vec<(usize, usize)> = names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let name = name.to_lowercase();
            let rank = if name == partial {
                0
            } else if name.starts_with(&partial) {
                1
            } else if name.contains(&partial) {
                2
            } else {
                return None;
            };
            Some((rank, index))
        })
        .collect();
    ranked.sort_by_key(|&(rank, _)| rank);
    ranked.into_iter().map(|(_, index)| index).collect()
}

// ---- JSON との変換 ----

/// 書き手 `by` の投稿か（直す・消すのは書き手だけ）。
fn own(post: &Post, by: &Member) -> Result<(), String> {
    if &post.author != by {
        return Err("自分の投稿だけを編集・削除できます。".to_owned());
    }
    Ok(())
}

/// 書き手が投稿の本文を直します（投稿 1 件に当てる決まり。窓の外の投稿にも使う）。直したら真、同じ本文なら偽。
/// 消した投稿か書き手でなければ誤り。
pub(crate) fn edit_post(
    post: &mut Post,
    by: &Member,
    text: String,
    now: u64,
) -> Result<bool, String> {
    if post.deleted() {
        return Err(format!("投稿 {} が見つかりません。", post.id));
    }
    own(post, by)?;
    if post.text == text {
        return Ok(false);
    }
    post.text = text;
    post.edited_at = Some(now);
    Ok(true)
}

/// 書き手が投稿を消します（行は残して印を立てる。投稿 1 件に当てる決まり）。消した投稿か書き手でなければ誤り。
pub(crate) fn delete_post(post: &mut Post, by: &Member, now: u64) -> Result<(), String> {
    if post.deleted() {
        return Err(format!("投稿 {} が見つかりません。", post.id));
    }
    own(post, by)?;
    post.deleted_at = Some(now);
    Ok(())
}

/// ユーザーの投稿に、エージェント `by` の既読のスタンプを付けます。投稿が変わったら真を返します。
pub(crate) fn mark_seen(post: &mut Post, by: &Member) -> bool {
    !post.deleted()
        && post.author == Member::User
        && react_post(post, crate::stamp::SEEN, by, true).1
}

/// 投稿にスタンプを付ける（`on` が偽なら外す。投稿 1 件に当てる決まり）。付けた・外したかと、投稿が変わったかを
/// 返します（付けた人がいなくなったスタンプは、外す相手がいなくても片付けるので、外さなくても変わることがある）。
pub(crate) fn react_post(post: &mut Post, stamp: &str, member: &Member, on: bool) -> (bool, bool) {
    let index = post
        .reactions
        .iter()
        .position(|reaction| reaction.stamp == stamp);
    match (index, on) {
        (Some(index), true) => {
            let by = &mut post.reactions[index].by;
            let added = !by.contains(member);
            if added {
                by.push(member.clone());
            }
            (added, added)
        }
        (None, true) => {
            post.reactions.push(Reaction {
                stamp: stamp.to_owned(),
                by: vec![member.clone()],
            });
            (true, true)
        }
        (Some(index), false) => {
            let by = &mut post.reactions[index].by;
            let before = by.len();
            by.retain(|item| item != member);
            let removed = by.len() != before;
            // 付けた人がいなくなったスタンプは消す（前と同じく、外す相手がいなくても、前から空だった物を片付ける）。
            let emptied = by.is_empty();
            if emptied {
                post.reactions.remove(index);
            }
            (removed, removed || emptied)
        }
        (None, false) => (false, false),
    }
}

pub(crate) fn member_to_value(member: &Member) -> Value {
    match member {
        Member::User => json!({ "type": "user" }),
        Member::Agent(id) => json!({ "type": "agent", "id": id }),
    }
}

pub(crate) fn member_from_value(value: &Value) -> Option<Member> {
    Some(match value["type"].as_str()? {
        "user" => Member::User,
        "agent" => Member::Agent(value["id"].as_str().filter(|id| valid_id(id))?.to_owned()),
        _ => return None,
    })
}

/// 付いたスタンプを JSON にします（データベースの列に入れます）。
pub(crate) fn reactions_to_value(reactions: &[Reaction]) -> Value {
    json!(
        reactions
            .iter()
            .map(|reaction| json!({
                "stamp": reaction.stamp,
                "by": reaction.by.iter().map(member_to_value).collect::<Vec<_>>(),
            }))
            .collect::<Vec<_>>()
    )
}

pub(crate) fn reactions_from_value(value: &Value) -> Vec<Reaction> {
    list(value, |reaction| {
        let stamp = reaction["stamp"].as_str()?.trim();
        let by = list(&reaction["by"], member_from_value);
        (!stamp.is_empty() && !by.is_empty()).then(|| Reaction {
            stamp: stamp.to_owned(),
            by,
        })
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> Channel {
        let mut channel = Channel::new("general".to_owned(), "s-master".to_owned());
        channel.members.push("s-a".to_owned());
        let root = channel.post(
            Member::User,
            "ログイン画面を作りたい".to_owned(),
            None,
            vec![],
        );
        channel.post(
            Member::User,
            "@a フォームをお願い".to_owned(),
            Some(root.clone()),
            vec![Member::Agent("s-a".to_owned())],
        );
        channel.post(
            Member::Agent("s-a".to_owned()),
            "@Aoi できました".to_owned(),
            Some(root),
            vec![Member::User],
        );
        channel.post(Member::User, "メモ".to_owned(), None, vec![]);
        channel.posts[1].quiet.push(EndMark {
            agent: "s-a".to_owned(),
            end: WorkEnd::Quiet,
        });
        let reply = channel.posts[2].id.clone();
        channel.react(&reply, "LGTM", &Member::User, true);
        channel.react(&reply, "LGTM", &Member::Agent("s-master".to_owned()), true);
        channel
    }

    fn root_of_first(channel: &Channel) -> String {
        channel.posts[0].id.clone()
    }

    #[test]
    fn 投稿を変えなかったときは_投稿の並びの版を進めない() {
        let mut channel = sample();
        let id = channel.posts[0].id.clone();
        let author = channel.posts[0].author.clone();
        let rev = channel.posts.rev();
        // 無い投稿・変わらないスタンプ・同じ本文・何も変えない直しは、版を進めない（保存の前の書き直しも起きない）。
        assert_eq!(channel.react("none", "LGTM", &Member::User, true), None);
        assert_eq!(
            channel.react(&id, "LGTM", &Member::User, false),
            Some(false)
        );
        let text = channel.posts[0].text.clone();
        assert_eq!(channel.edit(&id, &author, text), Ok(false));
        assert_eq!(
            channel.posts.update(|post| post.id == id, |_| false),
            Some(false)
        );
        assert!(!channel.posts.update_each(|_| true, |_| false));
        assert_eq!(channel.posts.rev(), rev);
        // 変えたら進む。
        assert_eq!(channel.react(&id, "LGTM", &Member::User, true), Some(true));
        assert_ne!(channel.posts.rev(), rev);
        // 付けた人のいないスタンプは、外す相手がいなくても前と同じく片付ける（返す値は「外したか」なので偽）。
        let mut empty = channel.posts[0].clone();
        empty.reactions.push(Reaction {
            stamp: "空".to_owned(),
            by: Vec::new(),
        });
        channel.posts.update(
            |post| post.id == id,
            |post| {
                *post = empty;
                true
            },
        );
        let rev = channel.posts.rev();
        assert_eq!(channel.react(&id, "空", &Member::User, false), Some(false));
        assert!(!channel.posts[0].reactions.iter().any(|r| r.stamp == "空"));
        assert_ne!(channel.posts.rev(), rev);
    }

    #[test]
    fn 既読の印の後の人以外の投稿を未読とし_読むと印が最後の投稿へ動く() {
        let mut channel = sample();
        let root = root_of_first(&channel);
        let agent = Member::Agent("s-a".to_owned());
        // 印の無い場所は、人以外の投稿がすべて未読（人の投稿は数えない）
        assert!(channel.unread_posts(ReadPlace::Top).is_empty());
        let thread = channel.unread_posts(ReadPlace::Thread(&root));
        assert_eq!(thread.len(), 1);
        assert_eq!(channel.unread_mentions(ReadPlace::Thread(&root)), 1);
        // 読むと最後の投稿まで動き、もう一度読んでも動かない
        assert!(channel.mark_read(ReadPlace::Thread(&root)));
        assert!(!channel.mark_read(ReadPlace::Thread(&root)));
        assert!(channel.unread_posts(ReadPlace::Thread(&root)).is_empty());
        // 印の後に届いた投稿だけが未読。消した投稿は数えない
        assert!(channel.mark_read(ReadPlace::Top));
        let first = channel.post(agent.clone(), "報告".to_owned(), None, vec![Member::User]);
        let second = channel.post(agent.clone(), "消す".to_owned(), None, vec![]);
        channel.delete(&second, &agent).unwrap();
        let unread: Vec<&str> = channel
            .unread_posts(ReadPlace::Top)
            .iter()
            .map(|post| post.id.as_str())
            .collect();
        assert_eq!(unread, [first.as_str()]);
        assert_eq!(channel.unread_mentions(ReadPlace::Top), 1);
        // 印の投稿が見つからなければ、すべて読んだものとする
        channel.read.set(ReadPlace::Top, "gone".to_owned());
        assert!(channel.unread_posts(ReadPlace::Top).is_empty());
        // 投稿の無い場所は、読んでも印を作らない
        assert!(!channel.mark_read(ReadPlace::Thread("none")));
        assert!(!channel.read.threads().contains_key("none"));
    }

    #[test]
    fn 一覧の未読は_メンションを全部の場所で数え_太字は直下と加わっているスレッドだけ() {
        let mut channel = sample();
        let root = root_of_first(&channel);
        let agent = Member::Agent("s-a".to_owned());
        // 人が書いた根のスレッドで、人へのメンション 1 件（sample の最後の返信）
        assert!(channel.participates(&root));
        assert_eq!(
            channel.unread(),
            Unread {
                mentions: 1,
                new_posts: false
            }
        );
        // 人の加わっていないスレッドの返信は、太字にしない。メンションなら数える
        let other = channel.post(agent.clone(), "設計".to_owned(), None, vec![]);
        channel.mark_read(ReadPlace::Top);
        channel.mark_read(ReadPlace::Thread(&root));
        channel.post(
            agent.clone(),
            "返信".to_owned(),
            Some(other.clone()),
            vec![],
        );
        assert!(!channel.participates(&other));
        assert_eq!(channel.unread(), Unread::default());
        channel.post(
            agent.clone(),
            "@Aoi 見て".to_owned(),
            Some(other.clone()),
            vec![Member::User],
        );
        assert_eq!(channel.unread().mentions, 1);
        // メンションされたので加わったことになり、そのあとの返信は太字にする
        assert!(channel.participates(&other));
        channel.mark_read(ReadPlace::Thread(&other));
        channel.post(
            agent.clone(),
            "続き".to_owned(),
            Some(other.clone()),
            vec![],
        );
        assert!(channel.unread().new_posts);
        channel.mark_read(ReadPlace::Thread(&other));
        // 直下の新しい投稿は太字。人の投稿と消した投稿は数えない
        channel.post(Member::User, "メモ".to_owned(), None, vec![]);
        assert_eq!(channel.unread(), Unread::default());
        let gone = channel.post(agent.clone(), "消す".to_owned(), None, vec![]);
        channel.delete(&gone, &agent).unwrap();
        assert_eq!(channel.unread(), Unread::default());
        let first = channel.post(agent.clone(), "報告".to_owned(), None, vec![]);
        assert!(channel.unread().new_posts);
        assert_eq!(channel.first_unread(ReadPlace::Top), Some(first));
        // 場所ごとの数え方（`unread_mentions`）と、一覧の数がそろう
        channel.post(agent, "@Aoi 確認".to_owned(), None, vec![Member::User]);
        let places = [
            ReadPlace::Top,
            ReadPlace::Thread(&root),
            ReadPlace::Thread(&other),
        ];
        let total: usize = places
            .iter()
            .map(|place| channel.unread_mentions(*place))
            .sum();
        assert_eq!(channel.unread().mentions, total);
        // 印の投稿が見つからない場所は、未読なし
        channel.read.set(ReadPlace::Top, "gone".to_owned());
        assert_eq!(channel.unread(), Unread::default());
    }

    #[test]
    fn 最初の既読の位置は_未読のメンションの手前まで_ほかは最後まで読んだことにする() {
        let mut channel = sample();
        let root = root_of_first(&channel);
        let agent = Member::Agent("s-a".to_owned());
        let mention = channel.post(
            agent.clone(),
            "@Aoi 見て".to_owned(),
            None,
            vec![Member::User],
        );
        let after = channel.post(agent, "続き".to_owned(), None, vec![]);
        let before_mention = channel.posts[3].id.clone();
        // 直下はメンションが未読なら、その手前まで
        let marks = ReadMarks::initial(&channel.posts, true, &[]);
        assert_eq!(marks.top.as_deref(), Some(before_mention.as_str()));
        // 未読でなければ最後まで。スレッドは未読の印が無ければ最後の返信まで
        let marks = ReadMarks::initial(&channel.posts, false, &[]);
        assert_eq!(marks.top.as_deref(), Some(after.as_str()));
        assert_eq!(
            marks.threads.get(&root).map(String::as_str),
            Some(channel.posts[2].id.as_str())
        );
        // 未読のスレッドは、人へのメンションの手前まで
        let marks = ReadMarks::initial(&channel.posts, false, std::slice::from_ref(&root));
        assert_eq!(
            marks.threads.get(&root).map(String::as_str),
            Some(channel.posts[1].id.as_str())
        );
        // 消したメンションは探さない（その前の、消していないメンションの手前まで）
        let deleted = channel.post(
            Member::Agent("s-a".to_owned()),
            "@Aoi 取り消し".to_owned(),
            None,
            vec![Member::User],
        );
        channel
            .delete(&deleted, &Member::Agent("s-a".to_owned()))
            .unwrap();
        let marks = ReadMarks::initial(&channel.posts, true, &[]);
        assert_eq!(marks.top.as_deref(), Some(before_mention.as_str()));
        // 最初の投稿がメンションなら印は作らない（すべて未読）
        let only: Vec<Post> = channel
            .posts
            .iter()
            .filter(|post| post.id == mention)
            .cloned()
            .collect();
        assert_eq!(ReadMarks::initial(&only, true, &[]).top, None);
    }

    #[test]
    fn 本文から知っている名前のメンションだけを拾う() {
        let candidates = vec![
            ("claude".to_owned(), Member::Agent("s-1".to_owned())),
            ("claude-2".to_owned(), Member::Agent("s-2".to_owned())),
            ("たなか".to_owned(), Member::User),
        ];
        let mentions = parse_mentions(
            "@claude-2 と @claude、@たなか へ。@claude2 と a@claude と @unknown は違う。@claude-2 again",
            &candidates,
        );
        assert_eq!(
            mentions,
            vec![
                Member::Agent("s-2".to_owned()),
                Member::Agent("s-1".to_owned()),
                Member::User,
            ]
        );
        assert!(parse_mentions("メモだけ", &candidates).is_empty());
    }

    #[test]
    fn メンションの相手は記録から決め_決められない名前は決めない() {
        let agent = |key: &str| Member::Agent(key.to_owned());
        let found = |key: &str| Mentioned::Agent(key.to_owned());
        let past = ["user".to_owned(), "taro".to_owned()];
        // 今の名前。a は coder から front に変え、b があとから coder を名乗った。gone は消えて名前も分からない。
        let name_of = |key: &str| match key {
            "a" => Some("front".to_owned()),
            "b" => Some("coder".to_owned()),
            "c" => Some("reviewer".to_owned()),
            _ => None,
        };
        let ask = |text: &str, mentions: Vec<Member>, edited: bool, name: &str| {
            let mut channel = Channel::new("test".to_owned(), "m".to_owned());
            channel.post(agent("m"), text.to_owned(), None, mentions);
            let mut post = Post::clone(channel.posts.last().unwrap());
            post.edited_at = edited.then_some(1);
            mentioned_agent(&post, name, "hanako", &past, &name_of)
        };
        // 書いた順に対応するので、前の名前でも、同じ名前を別人が名乗っていても、書いたときの相手
        let two = || vec![agent("a"), agent("c")];
        assert_eq!(
            ask("@coder と @reviewer", two(), false, "coder"),
            found("a")
        );
        assert_eq!(
            ask("@coder と @reviewer @coder", two(), false, "reviewer"),
            found("c")
        );
        assert_eq!(
            ask(
                "@coder @front",
                vec![agent("b"), agent("a")],
                false,
                "coder"
            ),
            found("b")
        );
        // 自分へのメンションが混ざっても、順はずれない（前の名前の記録は、並びの最後に付く）
        let with_me = || vec![agent("a"), Member::User];
        assert_eq!(ask("@hanako @coder", with_me(), false, "coder"), found("a"));
        assert_eq!(ask("@taro @coder", with_me(), false, "coder"), found("a"));
        for me in ["hanako", "taro"] {
            let text = format!("@{me} @coder");
            assert_eq!(ask(&text, with_me(), false, me), Mentioned::Unknown);
        }
        // 居ない名前も書いてあって数が合わない: 名前を変えた相手がいれば、どれも決めない
        for name in ["ghost", "coder", "reviewer"] {
            assert_eq!(
                ask("@ghost @coder @reviewer", two(), false, name),
                Mentioned::Unknown
            );
        }
        // エージェントを呼んだ投稿の、記録に無い名前は決めない。直した投稿と、記録が無い投稿では、記録の外の名前
        assert_eq!(
            ask("@ghost @reviewer", vec![agent("c")], false, "ghost"),
            Mentioned::Unknown
        );
        assert_eq!(
            ask("@ghost @reviewer", vec![agent("c")], false, "reviewer"),
            found("c")
        );
        assert_eq!(
            ask("@ghost @reviewer", vec![agent("c")], true, "ghost"),
            Mentioned::Unrecorded
        );
        assert_eq!(
            ask("@coder", Vec::new(), false, "coder"),
            Mentioned::Unrecorded
        );
        // 直した投稿の記録は前の本文のものなので、順では決めない
        assert_eq!(
            ask("@ghost", vec![agent("c")], true, "ghost"),
            Mentioned::Unknown
        );
        assert_eq!(
            ask("@reviewer", vec![agent("c")], true, "reviewer"),
            found("c")
        );
        // もう居ない相手も、今その名前の別人にはしない
        assert_eq!(
            ask("@coder", vec![agent("gone")], false, "coder"),
            found("gone")
        );
    }

    #[test]
    fn 改名が重なっても_前の名前を継いだ別のエージェントをメンションの相手にしない() {
        let agent = |key: &str| Member::Agent(key.to_owned());
        let found = |key: &str| Mentioned::Agent(key.to_owned());
        let ask = |text: &str,
                   mentions: Vec<Member>,
                   edited: bool,
                   now: &[(&str, &str)],
                   me: (&str, &[&str]),
                   name: &str| {
            let mut channel = Channel::new("test".to_owned(), "m".to_owned());
            channel.post(agent("m"), text.to_owned(), None, mentions);
            let mut post = Post::clone(channel.posts.last().unwrap());
            post.edited_at = edited.then_some(1);
            let past: Vec<String> = me.1.iter().map(|past| (*past).to_owned()).collect();
            let name_of = |key: &str| {
                now.iter()
                    .find(|(agent, _)| *agent == key)
                    .map(|(_, name)| (*name).to_owned())
            };
            mentioned_agent(&post, name, me.0, &past, &name_of)
        };
        let me: (&str, &[&str]) = ("me", &["user"]);
        let two = || vec![agent("a"), agent("b")];
        // a は coder → front、b は reviewer → coder
        let moved = [("a", "front"), ("b", "coder")];
        // 名前が丸ごと入れ替わった
        let swapped = [("a", "reviewer"), ("b", "coder")];
        for now in [&moved, &swapped] {
            // (a) 居ない名前や、パッケージの名前で数が合わない・(b) 書いたあとに直した
            for (text, edited) in [
                ("@coder @reviewer @ghost", false),
                ("@coder @reviewer と @types/node", false),
                ("@coder @reviewer", true),
            ] {
                for name in ["coder", "reviewer", "ghost", "types"] {
                    assert_eq!(
                        ask(text, two(), edited, now, me, name),
                        Mentioned::Unknown,
                        "{text} {name}"
                    );
                }
            }
            // 数が合えば、書いた順で元の相手
            let text = "@coder @reviewer";
            assert_eq!(ask(text, two(), false, now, me, "coder"), found("a"));
            assert_eq!(ask(text, two(), false, now, me, "reviewer"), found("b"));
        }
        // 名前を変えていなければ、数が合わなくても・直しても決まる
        let same = [("a", "coder"), ("b", "reviewer")];
        for (text, edited) in [
            ("@coder @reviewer @ghost", false),
            ("@coder @reviewer", true),
        ] {
            assert_eq!(ask(text, two(), edited, &same, me, "coder"), found("a"));
            assert_eq!(ask(text, two(), edited, &same, me, "reviewer"), found("b"));
        }
        // 書いたとき居なかった名前へ a が改名し、b があとから coder を名乗った（「@coder を @front に改名して」）
        let text = "@coder を @front に改名して";
        let one = || vec![agent("a")];
        assert_eq!(
            ask(text, one(), false, &moved, me, "coder"),
            Mentioned::Unknown
        );
        // 改名なし・1 人だけ改名・自分も一緒に呼ぶ投稿は、今までどおり決まる
        let first = [("a", "front"), ("b", "reviewer")];
        assert_eq!(
            ask("@coder @reviewer", two(), false, &same, me, "coder"),
            found("a")
        );
        assert_eq!(
            ask("@coder @reviewer", two(), false, &first, me, "coder"),
            found("a")
        );
        assert_eq!(
            ask("@coder @reviewer", two(), false, &first, me, "reviewer"),
            found("b")
        );
        for now in [&same, &first] {
            let with_me = vec![agent("a"), agent("b"), Member::User];
            let text = "@me @coder @reviewer";
            assert_eq!(
                ask(text, with_me.clone(), false, now, me, "coder"),
                found("a")
            );
            assert_eq!(ask(text, with_me, false, now, me, "reviewer"), found("b"));
        }
        // (c) a は hanako → front、そのあと利用者が hanako を名乗った。記録に自分はいない
        let now = [("a", "front"), ("c", "coder")];
        let taken: (&str, &[&str]) = ("hanako", &["me", "user"]);
        let both = || vec![agent("a"), agent("c")];
        for name in ["hanako", "coder", "ghost"] {
            let text = "@hanako @coder @ghost";
            assert_eq!(
                ask(text, both(), false, &now, taken, name),
                Mentioned::Unknown,
                "{name}"
            );
        }
        let text = "@hanako @coder";
        assert_eq!(ask(text, both(), false, &now, taken, "hanako"), found("a"));
        assert_eq!(ask(text, both(), false, &now, taken, "coder"), found("c"));
        // 記録に自分もいて、自分の名前にあたる字が 2 種類ある: どれが自分か決められないので、順では決めない
        let with_me = || vec![agent("a"), agent("c"), Member::User];
        for name in ["hanako", "me", "coder", "ghost"] {
            let text = "@hanako @me @coder @ghost";
            assert_eq!(
                ask(text, with_me(), false, &now, taken, name),
                Mentioned::Unknown,
                "{name}"
            );
        }
    }

    #[test]
    fn 前の名前は_コードの中と続きのある字では拾わず_今の名前の拾い方は変えない() {
        let names = vec!["user".to_owned(), "taro".to_owned()];
        for text in [
            "@user できました",
            "できました @taro",
            "**@user** できました",
            "- *@user*: できました",
            "@user: できました",
            "@user:できました",
            "@user. 次へ",
            "@user/@coder 見てください",
            "`npm test` は通りました。@user",
            "```\n@taro\n```\n@user どうぞ",
            "| 担当 |\n| --- |\n| @user |",
        ] {
            assert!(mentions_past_name(text, &names), "{text}");
        }
        for text in [
            "`@user` を消しました",
            "```ts\n@user\n```",
            "````\n```\n@user\n```\n````",
            "| 名前 |\n| --- |\n| `@user` |",
            "`import x from '@user'`",
            "@user/pkg を入れました",
            "@user.name と @user@example.com と @user:3000",
            "https://example.com/@user",
            "a@user と @user2 と @userさん",
            "@saburo",
            "",
        ] {
            assert!(!mentions_past_name(text, &names), "{text}");
        }
        assert!(!mentions_past_name("@user", &[]));
        // 今の名前とエージェントは、今までどおりコードの中と続きのある字でも拾う。
        let current = vec![
            ("user".to_owned(), Member::User),
            ("coder".to_owned(), Member::Agent("a".to_owned())),
        ];
        assert_eq!(
            parse_mentions("`@user` と @coder/pkg", &current),
            vec![Member::User, Member::Agent("a".to_owned())]
        );
    }

    #[test]
    fn メンションを補うと_名前の続きは重ならず_ほかの文は残る() {
        let names = ["coder", "codex", "田中太郎"].map(str::to_owned);
        let complete = |text: &str, cursor: usize, chosen: &str| {
            let mut input = text.to_owned();
            let (at, partial) = partial_mention(text, cursor).unwrap();
            let cursor = complete_mention(&mut input, at, partial, chosen, &names);
            (input, cursor)
        };
        let done = |text: &str, cursor: usize| (text.to_owned(), cursor);
        assert_eq!(
            complete("@co税率を直して", 3, "coder"),
            done("@coder 税率を直して", 7)
        );
        assert_eq!(complete("@coder", 3, "coder"), done("@coder ", 7));
        assert_eq!(
            complete("@coderを直して", 3, "coder"),
            done("@coder を直して", 7)
        );
        // 別の名前に替えても、前の名前の続きは残さない。
        assert_eq!(
            complete("@coder お願い", 3, "codex"),
            done("@codex お願い", 7)
        );
        assert_eq!(complete("@code", 3, "coder"), done("@coder ", 7));
        assert_eq!(
            complete("@田中太郎さん", 2, "田中太郎"),
            done("@田中太郎 さん", 6)
        );
        // 名前と関係のない英単語は残す。
        assert_eq!(
            complete("@coREADMEを直して", 3, "coder"),
            done("@coder READMEを直して", 7)
        );
        assert_eq!(complete("@coderby", 3, "coder"), done("@coder derby", 7));
        assert_eq!(complete("@design", 1, "coder"), done("@coder design", 7));
        // `@` だけを入れたなら、後ろの単語が名前の書き出しと同じでも残す。
        assert_eq!(
            complete("@code を直して", 1, "coder"),
            done("@coder code を直して", 7)
        );
        assert_eq!(
            complete("お願い @co", 7, "coder"),
            done("お願い @coder ", 11)
        );
    }

    #[test]
    fn 書きかけのメンションと名前の形を見分ける() {
        assert_eq!(
            partial_mention("お願い @cla", usize::MAX),
            Some((10, "cla"))
        );
        assert_eq!(partial_mention("@", usize::MAX), Some((0, "")));
        assert_eq!(partial_mention("@claude できた", usize::MAX), None);
        assert_eq!(partial_mention("a@b", usize::MAX), None);
        // 本文の途中では、カーソルの前だけを見る。
        assert_eq!(partial_mention("@cla お願い", 4), Some((0, "cla")));
        assert_eq!(partial_mention("お願い", 0), None);
        // 空白なしで日本語が続いていても、名前の途中でも出す。
        assert_eq!(partial_mention("@co税率を直して", 3), Some((0, "co")));
        assert_eq!(partial_mention("@coder", 3), Some((0, "co")));
        let names: Vec<String> = ["claude-2", "Claude", "reviewer", "gemini"]
            .map(str::to_owned)
            .into();
        assert_eq!(mention_matches(&names, "claude"), [1, 0]);
        assert_eq!(mention_matches(&names, "CL"), [0, 1]);
        assert_eq!(mention_matches(&names, "mini"), [3]);
        assert_eq!(mention_matches(&names, ""), [0, 1, 2, 3]);
        assert!(mention_matches(&names, "x").is_empty());
        assert!(valid_name("claude-2") && valid_name("たなか"));
        assert!(
            !valid_name("")
                && !valid_name("a b")
                && !valid_name("@a")
                && !valid_name(&"a".repeat(33))
        );
    }

    #[test]
    fn 自分の投稿だけを直したり消したりでき_消した投稿は返信があれば残す() {
        let mut channel = sample();
        let root = channel.posts[0].id.clone();
        let agent = Member::Agent("s-a".to_owned());
        // ほかの人の投稿は直せない。
        assert!(channel.edit(&root, &agent, "x".to_owned()).is_err());
        assert!(channel.delete(&root, &agent).is_err());
        assert_eq!(
            channel.edit(&root, &Member::User, "ログイン画面を作りたい".to_owned()),
            Ok(false)
        );
        assert_eq!(
            channel.edit(&root, &Member::User, "ログイン画面を作る".to_owned()),
            Ok(true)
        );
        assert!(channel.posts[0].edited_at.is_some());
        // 返信のある根を消すと、印を立てて「削除しました」として残る。
        channel.delete(&root, &Member::User).unwrap();
        assert!(channel.posts[0].deleted());
        assert_eq!(channel.top_level().count(), 2);
        assert!(channel.edit(&root, &Member::User, "y".to_owned()).is_err());
        assert_eq!(channel.react(&root, "LGTM", &Member::User, true), None);
        // 返信を消すと、スレッドから外れて数にも入らない。
        let reply = channel.posts[2].id.clone();
        channel.delete(&reply, &agent).unwrap();
        assert_eq!(channel.reply_count(&root), 1);
        // 返信の無い投稿を消すと、チャンネルからも見えなくなる。
        let memo = channel.posts[3].id.clone();
        channel.delete(&memo, &Member::User).unwrap();
        assert_eq!(channel.top_level().count(), 1);
        assert_eq!(channel.posts.len(), 4);
    }

    #[test]
    fn 投稿とスレッドの返信を分けて数える() {
        let channel = sample();
        let top: Vec<_> = channel.top_level().map(|post| post.text.as_str()).collect();
        assert_eq!(top, ["ログイン画面を作りたい", "メモ"]);
        let root = channel.posts[0].id.clone();
        assert_eq!(channel.reply_count(&root), 2);
        assert_eq!(channel.reply_count(&channel.posts[3].id), 0);
        assert_eq!(
            channel.find(&root).map(|post| post.author.clone()),
            Some(Member::User)
        );
        assert_eq!(channel.root_of(&channel.posts[2].id), Some(root.clone()));
        assert_eq!(channel.root_of(&root), Some(root.clone()));
    }

    #[test]
    fn スタンプは付けた人を数え_外すと消える() {
        let mut channel = sample();
        let reply = channel.posts[2].id.clone();
        let user = Member::User;
        assert_eq!(channel.react(&reply, "LGTM", &user, true), Some(false));
        assert_eq!(channel.react(&reply, "No", &user, true), Some(true));
        let stamps: Vec<(&str, usize)> = channel.posts[2]
            .reactions
            .iter()
            .map(|reaction| (reaction.stamp.as_str(), reaction.by.len()))
            .collect();
        assert_eq!(stamps, [("LGTM", 2), ("No", 1)]);
        assert_eq!(channel.react(&reply, "No", &user, false), Some(true));
        assert_eq!(channel.react(&reply, "No", &user, false), Some(false));
        assert_eq!(channel.posts[2].reactions.len(), 1);
        assert_eq!(channel.react("none", "LGTM", &user, true), None);
    }

    #[test]
    fn 作業の終わり方は読み戻せて_投稿せずに終えた物は以前と同じ形で保存する() {
        for end in [
            WorkEnd::Quiet,
            WorkEnd::Failed { at: 5 },
            WorkEnd::Unsure { at: 6 },
            WorkEnd::UsageLimit {
                at: 5,
                resume_at: Some(9),
            },
            WorkEnd::UsageLimit {
                at: 5,
                resume_at: None,
            },
        ] {
            let agent = "s-a".to_owned();
            let mark = EndMark { agent, end };
            assert_eq!(EndMark::from_value(&mark.to_value()), Some(mark));
        }
        let old = json!("s-a");
        assert_eq!(EndMark::from_value(&old).unwrap().to_value(), old);
    }
}
