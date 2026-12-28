//! 遠隔操作のスマホの画面と Mac の画面の間の受け渡し。
//!
//! Mac の画面が、エージェントの一覧と会話を JSON にして `watch` で出し、スマホからの頼み（依頼を送る・確認に答える・
//! 質問に答える）を `mpsc` で受けます。待ち受け（`remote_server`）はこの 2 つをつなぐだけで、エージェントには触りません。
//! 決めたこと:
//! - 一覧と会話は、読める形の要約だけを押し出す（会話は終わりから `FIRST_POSTS` 件、文は `MAX_TEXT` 字まで）
//! - ファイルなどの中身は押し出さず、スマホが頼んだときに待ち受けが作って返す（`remote_contents`）。そのために、
//!   会話ごとの作業フォルダを `Snapshot` に入れる。スマホがファイルを書いたら、Mac に読み直させる（`Command::FilesChanged`）
//! - ツールの行は、読んだ・書いたファイルと中身（入力・差分・出力）の有無を出す（スマホは行からファイルを開き、中身は
//!   頼んだときに引く。tanacode のツールのカードと同じ）。中身は `Snapshot::tools` に持ち、スマホへは押し出さない
//! - 確認と質問には印（中身から作る）を付け、スマホが答えたときに同じ印のものにだけ答える（Mac で先に答えて次の確認が出ていたら、古い画面の答えは捨てる）
//! - 一覧と会話は、スマホがつながっている間だけ作る。会話は、スマホが開いている物だけを作る（待ち受けは、裏に回った
//!   画面には一覧も会話も送らず、前に出たら全部を送り直す）

use serde_json::{Value, json};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;
use tokio::sync::watch;

/// スマホへ出す 1 つの文の長さの上限（字）。
pub(crate) const MAX_TEXT: usize = 4000;

/// 確認の全文をスマホに送る上限（文字数）。これより長い確認は、スマホでは許可できず Mac で答えます。
pub(crate) const MAX_WHOLE_PERMISSION: usize = 200_000;
/// ツールのまとまりで出す行の数の上限（終わりから）。
pub(crate) const MAX_TOOL_ROWS: usize = 20;
/// スマホが示すエージェントの鍵の長さの上限（バイト。頼み・会話を開く・中身の頼みで共有する）。
pub(crate) const MAX_AGENT_KEY: usize = 128;
/// スマホから送れる依頼の長さの上限（字）。
pub(crate) const MAX_REQUEST: usize = 20_000;

/// 会話とチャンネルを開いたときに出す件数（終わりから）。スマホが上へ送ると、`MAX_POSTS` まで増やして頼む。
pub(crate) const FIRST_POSTS: usize = 50;
/// 1 つの場所で出す投稿と一覧の行の数の上限。
pub(crate) const MAX_POSTS: usize = 1000;
/// 投稿を探す語の長さの上限（字）。
const MAX_QUERY: usize = 100;

/// スマホが会話と同じ仕組み（開く・差分で受ける・送る）で開く、エージェントの会話のほかの場所。会話の鍵の代わりに
/// [`PhonePlace::key`] の字で指します（エージェントの鍵には `:` が入らないので、取り違えない）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PhonePlace {
    /// すべてのチャンネルのスレッドの一覧。
    Threads,
    /// 自分に向いた物の一覧（Mac の受信箱）。
    Inbox,
    /// 後で見る投稿の一覧。
    Later,
    /// 投稿を探した結果（探す語）。
    Search(SearchFor),
    /// チャンネル（ID）の直下。
    Channel(String),
    /// チャンネルの中の 1 つのスレッド（根の投稿の ID。返信がまだ無い投稿でもよい）。
    Thread { channel: String, root: String },
}

impl PhonePlace {
    pub(crate) fn parse(key: &str) -> Option<Self> {
        let id = |id: &str| crate::store::valid_id(id).then(|| id.to_owned());
        match key.split_once(':')? {
            ("view", "threads") => Some(Self::Threads),
            ("view", "inbox") => Some(Self::Inbox),
            ("view", "later") => Some(Self::Later),
            (head, text) if head == "search" || head.starts_with("search+") => {
                SearchFor::parse(head, text).map(Self::Search)
            }
            ("channel", channel) => Some(Self::Channel(id(channel)?)),
            ("thread", rest) => {
                let (channel, root) = rest.split_once(':')?;
                Some(Self::Thread {
                    channel: id(channel)?,
                    root: id(root)?,
                })
            }
            _ => None,
        }
    }

    /// 投稿のある場所（`root` が無ければチャンネル直下）。
    pub(crate) fn of(channel: &str, root: Option<&str>) -> Self {
        let channel = channel.to_owned();
        match root {
            Some(root) => Self::Thread {
                channel,
                root: root.to_owned(),
            },
            None => Self::Channel(channel),
        }
    }

    pub(crate) fn key(&self) -> String {
        match self {
            Self::Threads => "view:threads".to_owned(),
            Self::Inbox => "view:inbox".to_owned(),
            Self::Later => "view:later".to_owned(),
            Self::Search(search) => search.key(),
            Self::Channel(channel) => format!("channel:{channel}"),
            Self::Thread { channel, root } => format!("thread:{channel}:{root}"),
        }
    }

    /// 投稿を並べる場所なら、チャンネルの ID と、スレッドの根。
    pub(crate) fn posts(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::Channel(channel) => Some((channel, None)),
            Self::Thread { channel, root } => Some((channel, Some(root))),
            Self::Threads | Self::Inbox | Self::Later | Self::Search(_) => None,
        }
    }
}

/// 投稿を集めた一覧。
pub(crate) const LISTS: [PhonePlace; 3] =
    [PhonePlace::Threads, PhonePlace::Inbox, PhonePlace::Later];

/// `LISTS` のうち、スマホの接続中は開く前から作っておく物。受信箱は、投稿が多いと画面のスレッドを 16 ミリ秒より長く
/// 使うことがあるので（`perf_bench_phone_lists`）、開いている間だけ作る。
pub(crate) const LISTS_AHEAD: [PhonePlace; 2] = [PhonePlace::Threads, PhonePlace::Later];

/// 開いた場所か会話 `key` の中身を送るまでの待ちを、どの種類で数えるか。投稿の検索は DB を調べる時間が入るので
/// 数えません。
pub(crate) fn open_wait(key: &str) -> Option<crate::stall::Wait> {
    use crate::stall::Wait;
    match PhonePlace::parse(key) {
        None => Some(Wait::OpenTalk),
        Some(PhonePlace::Threads | PhonePlace::Inbox | PhonePlace::Later) => Some(Wait::OpenList),
        Some(PhonePlace::Channel(_)) => Some(Wait::OpenChannel),
        Some(PhonePlace::Thread { .. }) => Some(Wait::OpenThread),
        Some(PhonePlace::Search(_)) => None,
    }
}

/// 探す投稿（語と絞り込み）。鍵は `search:<語>` か、絞り込みがあれば
/// `search+<チャンネルの ID>+<投稿した人の鍵>+<アーカイブも探すなら 1>:<語>`（絞らない所は空）です。
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct SearchFor {
    pub text: String,
    /// チャンネルの ID。
    pub channel: Option<String>,
    /// 投稿した人（`user` か、エージェントの鍵）。
    pub author: Option<String>,
    /// アーカイブしたチャンネルも探す。
    pub archived: bool,
}

impl SearchFor {
    fn parse(head: &str, text: &str) -> Option<Self> {
        let fits = !text.is_empty()
            && text.trim() == text
            && text.chars().count() <= MAX_QUERY
            && !text.chars().any(char::is_control);
        let mut search = Self {
            text: fits.then(|| text.to_owned())?,
            ..Self::default()
        };
        let Some(filter) = head.strip_prefix("search+") else {
            return Some(search);
        };
        let parts: Vec<&str> = filter.split('+').collect();
        let [channel, author, archived] = parts[..] else {
            return None;
        };
        let pick = |id: &str| match id {
            "" => Some(None),
            id if crate::store::valid_id(id) => Some(Some(id.to_owned())),
            _ => None,
        };
        search.channel = pick(channel)?;
        search.author = pick(author)?;
        search.archived = match archived {
            "" => false,
            "1" => true,
            _ => return None,
        };
        Some(search)
    }

    fn key(&self) -> String {
        if self.channel.is_none() && self.author.is_none() && !self.archived {
            return format!("search:{}", self.text);
        }
        format!(
            "search+{}+{}+{}:{}",
            self.channel.as_deref().unwrap_or_default(),
            self.author.as_deref().unwrap_or_default(),
            if self.archived { "1" } else { "" },
            self.text
        )
    }
}

/// Mac の画面が出す、いまの様子。`list` は一覧の JSON、`conversations` はエージェントの鍵ごとの会話の JSON、
/// `workspaces` はエージェントの鍵ごとの作業フォルダ（スマホに頼まれた中身を作るときに使い、スマホへは出さない）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Snapshot {
    pub list: Arc<str>,
    /// 自分のアイコンの画像（data URL）。一覧はよく変わるので一覧には入れず、待ち受けは、つないだときと変わったときだけ
    /// 別の伝文（`user_icon`）で送る。
    pub user_icon: Arc<str>,
    /// エージェントの顔とスタンプの絵（data URL の JSON）。`user_icon` と同じく、つないだときと変わったときだけ
    /// 別の伝文（`faces`）で送る。
    pub faces: Arc<str>,
    /// エージェントの会話と、チャンネルなどの場所（`PhonePlace::key`）。
    pub conversations: HashMap<String, Arc<Conversation>>,
    /// 今回見た場所（`PhonePlace::key`）。ここに無い場所は、まだ作っていない（無い場所とは決めずに待つ）。
    pub places: std::collections::HashSet<String>,
    /// 一覧（`LISTS`）を作ったときの件数の上限。全部が入っていれば `usize::MAX`。
    pub list_depths: HashMap<String, usize>,
    /// ずれの備えの番号。Mac が `REMOTE_RESYNC_EVERY` 秒ごと（画面の見直しの間隔 `SYNC_TICK` で起きたフレームに乗せる）に
    /// 1 つ進め、待ち受けは進んだら、開いている会話を差分でなく全部送り直す。
    pub resync: u64,
    /// あるのに、まだ `conversations` に作っていない会話（エージェントの鍵）。メモリに読んでいない会話（スマホが開くと
    /// Mac が読む）と、どのスマホも開いていない会話（作らない。スマホが開くと Mac が作る）。
    /// 待ち受けは、これを無い会話（null）として出さずに、作られるまで待つ。
    pub pending: std::collections::HashSet<String>,
    pub workspaces: HashMap<String, crate::remote_contents::Workspace>,
    /// エージェントの鍵ごとの、ターミナルの持ち主と開ける場所（スマホへは出さない）。
    pub terminals: HashMap<String, crate::remote_terminal::TerminalPlaces>,
    /// エージェントの鍵ごとの、ブラウザのタブの持ち主（スマホに映すタブを選ぶ。スマホへは一覧の頼みで出す）。
    pub browsers: HashMap<String, Vec<crate::remote_browser::Owner>>,
    /// エージェントの鍵ごとの、会話に出したツールの行の中身（入力・差分・出力。ツールの呼び出しの ID ごと。スマホへは
    /// 頼まれたときに出す）。Mac の会話のものを共有で持つので、作り直しても中身は写さない。
    pub tools: HashMap<String, HashMap<String, ToolShown>>,
    /// 添えたファイルの写しの置き場（スマホから届いたファイルを置く。スマホへは出さない）。
    pub attached_files: Option<std::path::PathBuf>,
}

impl Snapshot {
    /// 開いた会話か場所 `key` を、Mac がまだ作っていないか（待ち受けは、作られるまで何も出さずに待つ）。
    pub(crate) fn waits_for(&self, key: &str) -> bool {
        self.pending.contains(key)
            || (PhonePlace::parse(key).is_some() && !self.places.contains(key))
    }

    /// 先に作った一覧 `key` が、スマホの頼んだ件数 `depth` に足りないか（足りる物が作られるまで待つ。少ない件数を
    /// 送ると、スマホで見ている所が動くため）。
    pub(crate) fn is_short(&self, key: &str, depth: usize) -> bool {
        self.list_depths
            .get(key)
            .is_some_and(|made| *made < depth.clamp(FIRST_POSTS, MAX_POSTS))
    }

    /// 開いたチャンネルかスレッド `key` を、Mac がまだ写しに入れていないか（作業フォルダ・ターミナル・ブラウザも引けない）。
    pub(crate) fn lacks_posts(&self, key: &str) -> bool {
        PhonePlace::parse(key).is_some_and(|place| place.posts().is_some())
            && !self.places.contains(key)
    }
}

/// スマホへ出す会話 1 つ。件（`items`）は 1 件ずつ JSON の字で持ち、待ち受けが前に送った物と件ごとに比べて、変わった件
/// だけを送る（`patch`）。`head` は件と省いた数の外（鍵・名前・題・作業中・確認・質問・頼み）の JSON の物。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Conversation {
    pub head: Arc<str>,
    /// 窓（`items`）より前に省いた会話の行の数。件の会話の中の位置は `omitted + 窓の中の位置`（スマホと同じ数え方）。
    pub omitted: usize,
    pub items: Vec<Arc<str>>,
}

/// 差分で送るより全部を送る方が軽いとみなす、変わった件の割合（窓の件の数に対して）。字の量でなく、変わった件の数で
/// 測る（件の字を数えて比べる手間をかけない。伸びた分だけの件も 1 件と数える）。
const PATCH_MAX_SHARE: f64 = 0.5;

impl Conversation {
    /// `head`（JSON の物）・省いた数・件から作る。
    pub(crate) fn new(head: &Value, omitted: usize, items: &[Value]) -> Self {
        Self {
            head: Arc::from(head.to_string()),
            omitted,
            items: items
                .iter()
                .map(|item| Arc::from(item.to_string()))
                .collect(),
        }
    }

    /// 全部の JSON（スマホが受ける形。`head` の欄に `omitted` と `items` を足した物）。
    pub(crate) fn full(&self) -> String {
        let mut value: Value = serde_json::from_str(&self.head).unwrap_or_else(|_| json!({}));
        value["omitted"] = json!(self.omitted);
        value["items"] = Value::Array(
            self.items
                .iter()
                .map(|item| serde_json::from_str(item).unwrap_or(Value::Null))
                .collect(),
        );
        value.to_string()
    }

    /// 全部の JSON から作る（テスト用。`omitted` と `items` を外して `head` にする）。
    #[cfg(test)]
    pub(crate) fn parse(text: &str) -> Self {
        let mut head: Value = serde_json::from_str(text).unwrap();
        let object = head.as_object_mut().unwrap();
        let omitted = object
            .remove("omitted")
            .and_then(|omitted| omitted.as_u64())
            .unwrap_or(0) as usize;
        let items = match object.remove("items") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        Self::new(&head, omitted, &items)
    }

    /// 前に送った `sent` から今の物へ直す差分（スマホへの `conversation_patch` の欄。`seq`・`base`・`agent` は待ち受けが
    /// 足す）。`head` は変わったときだけ入れる。件は、今の窓の中で前と違う件と前の窓に無かった件だけを、会話の中の位置
    /// （`at`）と一緒に入れ、前の件の文が伸びただけなら伸びた分（`append`）だけを入れる。窓に無くなった件は送らない
    /// （スマホは `omitted` と `count` の窓の外の件を捨てる）。変わらなければ `None`（送らない）。変わった件が多い
    /// （窓の `PATCH_MAX_SHARE` を超える）ときは `Some(None)`（全部を送る方が軽い）。
    pub(crate) fn patch(&self, sent: &Self) -> Option<Option<Value>> {
        if self == sent {
            return None;
        }
        let old = |at: usize| {
            at.checked_sub(sent.omitted)
                .and_then(|index| sent.items.get(index))
        };
        let mut changed = Vec::new();
        for (index, item) in self.items.iter().enumerate() {
            let at = self.omitted + index;
            match old(at) {
                Some(before) if before == item => {}
                Some(before) => changed.push(match appended(before, item) {
                    Some(tail) => json!({ "at": at, "append": tail }),
                    None => json!({ "at": at, "item": parse_item(item) }),
                }),
                None => changed.push(json!({ "at": at, "item": parse_item(item) })),
            }
        }
        if changed.len() as f64 > self.items.len() as f64 * PATCH_MAX_SHARE && changed.len() > 1 {
            return Some(None);
        }
        let mut patch = json!({
            "omitted": self.omitted,
            "count": self.items.len(),
            "items": changed,
        });
        if self.head != sent.head {
            patch["head"] = serde_json::from_str(&self.head).unwrap_or(Value::Null);
        }
        Some(Some(patch))
    }
}

fn parse_item(item: &str) -> Value {
    serde_json::from_str(item).unwrap_or(Value::Null)
}

/// 件 `before` から `after` へ、文（`text`）が伸びただけか。伸びただけなら伸びた分の字を返す（ほかの欄は同じ）。
fn appended(before: &str, after: &str) -> Option<String> {
    let (Value::Object(mut before), Value::Object(mut after)) =
        (parse_item(before), parse_item(after))
    else {
        return None;
    };
    let (Some(Value::String(old)), Some(Value::String(new))) =
        (before.remove("text"), after.remove("text"))
    else {
        return None;
    };
    (before == after && new.len() > old.len())
        .then(|| new.strip_prefix(old.as_str()).map(str::to_owned))
        .flatten()
}

/// 確認への答え。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PermissionReply {
    Allow,
    AllowForSession,
    /// 断る（書いてあれば、その理由）。
    Deny(Option<String>),
}

/// 質問の 1 つへの答え（選んだ選択肢と、書いた文）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuestionDraft {
    pub picked: Vec<String>,
    pub text: String,
}

/// スマホの依頼に添えたファイル。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PhoneFile {
    /// 置き場の、送る前の名前（`remote_files`）。
    pub stored: String,
    /// 開いて見分けた物（[`PhoneRequest::open_files`] が入れる）。写しが消えていれば `None`。
    pub opened: Option<crate::post_file::Copying>,
}

/// スマホが依頼を送る頼み（`{type:call, kind:send, …}`）の種類の名前。
pub(crate) const SEND_CALL: &str = "send";
/// 送る物の印の長さの上限（バイト）。
const MAX_TOKEN: usize = 64;
/// 依頼の文に入っている、人が打っていない部分の数の上限。
const MAX_INSERTED: usize = 200;
/// 1 つのチャンネルに指定できる、2 つ目以降の作業フォルダの数。
const MAX_MORE_FOLDERS: usize = 50;
/// フォルダのパスの長さ（バイト。macOS の `PATH_MAX`）。
const MAX_FOLDER_PATH: usize = 1024;

/// スマホからの依頼。スマホは、返事（[`SendOutcome`]）が来るまで文と添付を入力欄に持ち、つながりが切れたら同じ印で、
/// 受け取っていたかを聞きます。Mac は印で見分け、2 回は始めません（スマホの側の順の決まりは `assets/remote/outbox.js`）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PhoneRequest {
    pub agent: String,
    pub text: String,
    pub files: Vec<PhoneFile>,
    /// 引用した会話の行。
    pub quote: Option<crate::channel::PostQuote>,
    /// `text` のうち、人が打っていない文（取り消して戻した依頼に入っていた物。分けられない文なら `None`）。
    pub inserted: crate::judge::InsertedText,
    /// 送る物ごとの印（スマホが作る。前の版の画面からの依頼には無い）。
    pub token: Option<String>,
    /// つながりが切れたあとの確かめ（受け取っていたかだけを答え、受け取っていなければ始めない）。
    pub ask: bool,
    pub answer: Answer,
}

impl PhoneRequest {
    /// `text` を、書いた人ごとに分けた物。
    pub(crate) fn parts(&self) -> crate::judge::UserText {
        match &self.inserted {
            Some(inserted) => crate::judge::UserText::split(&self.text, inserted),
            None => crate::judge::UserText::Unknown,
        }
    }

    /// 依頼に添えたファイルを、置き場 `store` から開いて見分けます。中身を読むので、裏の糸で呼びます（Mac の画面を
    /// 待たせない）。
    pub(crate) fn open_files(mut self, store: Option<&std::path::Path>) -> Self {
        for file in &mut self.files {
            file.opened =
                store.and_then(|store| crate::post_file::Copying::reopened(store, &file.stored));
        }
        self
    }

    /// 返事の口を付けます。
    pub(crate) fn answered_to(mut self, sender: tokio::sync::oneshot::Sender<SendOutcome>) -> Self {
        self.answer = Answer::to(sender);
        self
    }
}

/// 依頼がどうなったか。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SendOutcome {
    /// 始めた。
    Started,
    /// 受け箱に積んだ（作業や用意が終わったら・起動し直したら・先に待っている依頼のあとに始まる）。`id` は依頼の ID、`seq` は
    /// 積んだ回数（スマホは、会話の `queue_seq` がここに届くまで、自分で行を出しておく）。
    Queued { id: String, seq: u64 },
    /// 始められなかった。スマホは文と添付を入力欄に残し、わけ（画面の言語の文）を出す。
    Refused {
        reason: String,
        /// Mac の写しが消えていた添付（置き場の名前。スマホが中身を送り直す）。
        missing: Vec<String>,
    },
    /// 受け取っていたかを聞かれたが、受け取っていない（始めていない。この印の依頼は、あとから届いても始めない）。
    Unknown,
}

impl SendOutcome {
    pub(crate) fn refused(reason: String) -> Self {
        Self::Refused {
            reason,
            missing: Vec::new(),
        }
    }

    pub(crate) fn value(&self) -> Value {
        match self {
            Self::Started => json!({ "state": "started" }),
            Self::Queued { id, seq } => json!({ "state": "queued", "id": id, "seq": seq }),
            Self::Unknown => json!({ "state": "unknown" }),
            Self::Refused { reason, missing } => {
                json!({ "state": "refused", "reason": reason, "missing": missing })
            }
        }
    }
}

/// 返事を待つ頼みの、返事の口の中身。
type AnswerSlot<T> = Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<T>>>>;

/// 返事の口（前の版の画面からの依頼には無い）。頼みは比べて試すので、口の違いは比べない。
pub(crate) struct Answer<T = SendOutcome>(Option<AnswerSlot<T>>);

impl<T> Clone for Answer<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Default for Answer<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> Answer<T> {
    pub(crate) fn to(sender: tokio::sync::oneshot::Sender<T>) -> Self {
        Self(Some(Arc::new(std::sync::Mutex::new(Some(sender)))))
    }

    /// 返事をします。返す先が無ければ偽。
    pub(crate) fn send(&self, outcome: T) -> bool {
        let Some(sender) = &self.0 else {
            return false;
        };
        let sender = sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        sender.is_some_and(|sender| sender.send(outcome).is_ok())
    }
}

impl<T> PartialEq for Answer<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Answer<T> {}

impl<T> std::fmt::Debug for Answer<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Answer")
    }
}

/// 順番待ちまわりと会話の行への、スマホからの操作（決まりは `core/phone/queue.rs`）。押したときに見えていた物の ID を持ち、今の物と違えば何もしない。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueueAction {
    /// 依頼 `id` を取り消し、文と添付を受け取る（`token` は取り消すごとの印）。
    Take { id: String, token: String },
    /// 受け取った。
    Taken { id: String, token: String },
    /// 失敗して止めている依頼を始める（`id` は先頭の依頼）。
    Start { id: String },
    /// 届いたか分からない依頼を、もう一度送る。
    Resend { id: String },
    /// 途中で止まった作業の「続ける」の帯に答える。
    Offer { resume: bool },
    /// 作業 `run` を中断する。
    Stop { run: String },
    /// 会話の行 `row`（件の `row`）を引用する。返事は、札に出す中身か `gone`。
    QuoteRow { row: String, pick: Pick },
    /// 会話の行 `row` の、切っていない文をもらう（全文をコピー）。
    RowText { row: String },
}

/// スマホで引用する所。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    /// 全体。
    Whole,
    /// 「字を選ぶ」で選んだ所（出している文の中の場所）。
    Spot(crate::part::Spot),
    /// 前に Mac が決めて渡した所（取り消して戻した依頼の控えから、札の中身をもらい直す）。
    Kept(crate::part::Part),
}

impl Pick {
    /// 頼みの `picked`（選んだ所）か `part`（前に渡した所）から読みます。形が違えば全体の引用にします。
    fn from_message(message: &Value) -> Self {
        if let Some(spot) = crate::part::Spot::from_value(&message["picked"]) {
            return Self::Spot(spot);
        }
        crate::part::Part::from_value(&message["part"]).map_or(Self::Whole, Self::Kept)
    }
}

/// 順番待ちまわりの操作の頼み（`{type:call, kind:queue_take など, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueRequest {
    pub agent: String,
    pub action: QueueAction,
    pub answer: Answer<Value>,
}

/// 頼みが、順番待ちまわりの操作の種類か。
pub(crate) fn is_queue_call(kind: &str) -> bool {
    matches!(
        kind,
        "queue_take"
            | "queue_taken"
            | "queue_start"
            | "queue_resend"
            | "resume_offer"
            | "stop_run"
            | "quote_row"
            | "row_text"
    )
}

/// 順番待ちまわりの操作の頼みを読む（形が違えば `None`）。
pub(crate) fn parse_queue_request(message: &Value) -> Option<QueueRequest> {
    let text = |key: &str| {
        message[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= MAX_TOKEN)
            .map(str::to_owned)
    };
    let action = match message["kind"].as_str()? {
        "queue_take" => QueueAction::Take {
            id: text("queued")?,
            token: text("token")?,
        },
        "queue_taken" => QueueAction::Taken {
            id: text("queued")?,
            token: text("token")?,
        },
        "queue_start" => QueueAction::Start {
            id: text("queued")?,
        },
        "queue_resend" => QueueAction::Resend {
            id: text("queued")?,
        },
        "resume_offer" => QueueAction::Offer {
            resume: message["resume"].as_bool()?,
        },
        "stop_run" => QueueAction::Stop { run: text("run")? },
        "quote_row" => QueueAction::QuoteRow {
            row: text("row")?,
            pick: Pick::from_message(message),
        },
        "row_text" => QueueAction::RowText { row: text("row")? },
        _ => return None,
    };
    Some(QueueRequest {
        agent: agent_of(message)?,
        action,
        answer: Answer::default(),
    })
}

/// 投稿への、スマホからの操作。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PostDeed {
    /// スタンプを付ける・外す。
    React { stamp: String, on: bool },
    /// 自分の投稿の本文を直す。
    Edit { text: String },
    /// 自分の投稿を消す。
    Delete,
    /// この投稿まで読んだ（場所の最後の投稿のときだけ、既読を進める）。
    Read,
    /// 後で見るに入れる・外す。
    Save { on: bool },
    /// 切っていない全文をもらう。
    Text,
    /// 引用する前に確かめる（入力欄の上に出す中身をもらう）。
    Quote { pick: Pick },
    /// 「後で見る」に入れて、`at`（UNIX 秒）に知らせる。`None` なら、知らせる時刻だけを取り消す。
    Remind { at: Option<u64> },
    /// 「後で見る」を完了にする・未完了に戻す。
    Done { on: bool },
    /// スレッドの名前を変える（空なら名前を消す）。
    ThreadName { name: String },
    /// カードの実行許可に答える（`id` は見えていたカードの印、`whole` は、切っていない中身を画面に出したか）。
    Permission {
        id: String,
        reply: PermissionReply,
        whole: bool,
    },
    /// カードの実行許可の、切っていない説明と中身をもらう。
    CardText { id: String },
    /// カードの質問に答える（`answers` が `None` なら、答えずに閉じる）。
    Question {
        id: String,
        answers: Option<Vec<QuestionDraft>>,
    },
}

/// 投稿への操作の頼み（`{type:call, kind:post_react など, agent: 場所の鍵, post, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PostRequest {
    pub channel: String,
    pub post: String,
    pub deed: PostDeed,
    pub answer: Answer<Value>,
}

/// 投稿への操作の頼みの種類の頭。
const POST_CALL: &str = "post_";

/// 頼みが、投稿への操作の種類か。
pub(crate) fn is_post_call(kind: &str) -> bool {
    kind.starts_with(POST_CALL)
}

/// 投稿への操作の頼みを読む（形が違えば `None`）。
pub(crate) fn parse_post_request(message: &Value) -> Option<PostRequest> {
    let place = PhonePlace::parse(message["agent"].as_str()?)?;
    let (channel, _) = place.posts()?;
    let post = message["post"]
        .as_str()
        .filter(|id| crate::store::valid_id(id))?
        .to_owned();
    let short = |key: &str| {
        message[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= MAX_TOKEN)
            .map(str::to_owned)
    };
    let deed = match message["kind"].as_str()?.strip_prefix(POST_CALL)? {
        "react" => PostDeed::React {
            stamp: short("stamp")?,
            on: message["on"].as_bool()?,
        },
        "edit" => PostDeed::Edit {
            text: message["text"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.chars().count() <= MAX_REQUEST)?
                .to_owned(),
        },
        "delete" => PostDeed::Delete,
        "read" => PostDeed::Read,
        "save" => PostDeed::Save {
            on: message["on"].as_bool()?,
        },
        "text" => PostDeed::Text,
        "quote" => PostDeed::Quote {
            pick: Pick::from_message(message),
        },
        "remind" => PostDeed::Remind {
            at: match &message["at"] {
                Value::Null => None,
                at => Some(at.as_u64()?),
            },
        },
        "done" => PostDeed::Done {
            on: message["on"].as_bool()?,
        },
        "thread_name" => PostDeed::ThreadName {
            name: message["name"]
                .as_str()
                .filter(|name| name.len() <= MAX_DEFINITION_FIELD)?
                .to_owned(),
        },
        // `id` は頼みの番号の欄なので、カードの印は `card` で受ける。
        "permission" => PostDeed::Permission {
            id: short("card")?,
            reply: permission_reply(message)?,
            whole: message["whole"] == true,
        },
        "card_text" => PostDeed::CardText { id: short("card")? },
        "question" => PostDeed::Question {
            id: short("card")?,
            answers: question_answers(message)?,
        },
        _ => return None,
    };
    Some(PostRequest {
        channel: channel.to_owned(),
        post,
        deed,
        answer: Answer::default(),
    })
}

/// エージェント定義の、スマホからの頼み。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DefinitionDeed {
    /// 一覧をもらう。
    List,
    /// 編集の画面に出す中身をもらう（`None` なら、新しい定義の下書き）。
    Open { id: Option<String> },
    /// 取り込めるファイルの定義の一覧をもらう。
    Personas,
    /// ファイルの定義を写した、新しい定義の下書きをもらう。
    Persona { id: String },
    /// アイコンにする画像を取り込む（base64）。
    Picture { data: String },
    /// 削除する。
    Delete { id: String },
    /// 接続のモデルの一覧をもらう。`reload` なら読み直す（起動コマンドのある接続のサーバーが止まっていれば起動する）。
    Models { connection: String, reload: bool },
    /// 作る・直す。
    Save(DefinitionDraft),
    /// チャンネルのエージェントの、編集の画面に出す中身をもらう（欄は定義と同じ）。
    OpenAgent { agent: String },
    /// チャンネルのエージェントの設定を保存する（`id` はエージェントの鍵）。
    SaveAgent(DefinitionDraft),
}

/// スマホで書いた定義。どの欄も、使える値かは Mac の側で確かめる（`core/phone/definitions.rs`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DefinitionDraft {
    pub id: String,
    /// 開いたときの中身の印（新しい定義には無い）。今の定義の印と違えば、ほかで変わっている。
    pub version: Option<String>,
    pub name: String,
    pub icon: Option<String>,
    pub prompt: String,
    pub connection: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context_size: Option<u64>,
}

/// エージェント定義の頼み（`{type:call, kind:def_list など, …}`）。どのエージェントの物でもないので、`agent` は見ない。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DefinitionRequest {
    pub deed: DefinitionDeed,
    pub answer: Answer<Value>,
}

/// エージェント定義の頼みの種類の頭。
const DEFINITION_CALL: &str = "def_";
/// 定義の欄（名前・接続・モデルなど、指示のほか）の長さの上限（バイト）。
const MAX_DEFINITION_FIELD: usize = 512;

/// 頼みが、エージェント定義の種類か。
pub(crate) fn is_definition_call(kind: &str) -> bool {
    kind.starts_with(DEFINITION_CALL)
}

/// エージェント定義の頼みを読む（形が違えば `None`）。
pub(crate) fn parse_definition_request(message: &Value) -> Option<DefinitionRequest> {
    let id = |value: &Value| {
        value
            .as_str()
            .filter(|id| crate::store::valid_id(id))
            .map(str::to_owned)
    };
    let field = |key: &str| {
        message[key]
            .as_str()
            .filter(|value| value.len() <= MAX_DEFINITION_FIELD)
            .map(str::to_owned)
    };
    // 無くてもよい欄。null は「決めない」で、空の字や字でない物は形の違いとして断る。
    let optional = |key: &str| match &message[key] {
        Value::Null => Some(None),
        _ => field(key).filter(|value| !value.is_empty()).map(Some),
    };
    let deed = match message["kind"].as_str()?.strip_prefix(DEFINITION_CALL)? {
        "list" => DefinitionDeed::List,
        "open" if message["of"] == "agent" => DefinitionDeed::OpenAgent {
            agent: id(&message["definition"])?,
        },
        "open" => DefinitionDeed::Open {
            id: match &message["definition"] {
                Value::Null => None,
                value => Some(id(value)?),
            },
        },
        "personas" => DefinitionDeed::Personas,
        "persona" => DefinitionDeed::Persona {
            id: field("persona")?,
        },
        "picture" => DefinitionDeed::Picture {
            data: message["data"].as_str()?.to_owned(),
        },
        "delete" => DefinitionDeed::Delete {
            id: id(&message["definition"])?,
        },
        "models" => DefinitionDeed::Models {
            connection: optional("connection")??,
            reload: message["reload"] == true,
        },
        "save" => {
            let draft = DefinitionDraft {
                id: id(&message["definition"])?,
                version: optional("version")?,
                name: field("name")?,
                icon: optional("icon")?,
                prompt: message["prompt"].as_str()?.to_owned(),
                connection: optional("connection")?,
                model: optional("model")?,
                effort: optional("effort")?,
                context_size: match &message["context_size"] {
                    Value::Null => None,
                    value => Some(value.as_u64()?),
                },
            };
            if message["of"] == "agent" {
                DefinitionDeed::SaveAgent(draft)
            } else {
                DefinitionDeed::Save(draft)
            }
        }
        _ => return None,
    };
    Some(DefinitionRequest {
        deed,
        answer: Answer::default(),
    })
}

/// チャンネルのメンバーの、スマホからの頼み。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MemberDeed {
    /// 追加するエージェントの元に選べる物をもらう。
    Choices,
    /// エージェントを 1 人作って、チャンネルに追加する。
    Add(MemberSource),
    /// アーカイブしたエージェントの一覧をもらう。
    Archived,
    /// アーカイブしたエージェントを、このチャンネルに戻す。
    Restore { agent: String },
    /// アーカイブしたエージェントの worktree を削除する。
    CleanWorktree { agent: String },
}

/// 追加するエージェントの元。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MemberSource {
    /// エージェント定義（ID）。
    Definition(String),
    /// チャンネルの作業フォルダにある定義のファイル（名前）。
    Persona(String),
}

/// チャンネルのメンバーの頼み（`{type:call, kind:member_choices など, agent: 場所の鍵, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MemberRequest {
    pub channel: String,
    pub deed: MemberDeed,
    pub answer: Answer<Value>,
}

/// チャンネルのメンバーの頼みの種類の頭。
const MEMBER_CALL: &str = "member_";

/// チャンネルのメンバーの頼みを読む（形が違えば `None`）。
pub(crate) fn parse_member_request(message: &Value) -> Option<MemberRequest> {
    let place = PhonePlace::parse(message["agent"].as_str()?)?;
    let (channel, _) = place.posts()?;
    let deed = match message["kind"].as_str()?.strip_prefix(MEMBER_CALL)? {
        "choices" => MemberDeed::Choices,
        "archived" => MemberDeed::Archived,
        "restore" => MemberDeed::Restore {
            agent: message["member"]
                .as_str()
                .filter(|key| crate::store::valid_id(key))?
                .to_owned(),
        },
        "worktree" => MemberDeed::CleanWorktree {
            agent: message["member"]
                .as_str()
                .filter(|key| crate::store::valid_id(key))?
                .to_owned(),
        },
        "add" => MemberDeed::Add(match (&message["definition"], &message["persona"]) {
            (Value::String(id), Value::Null) if crate::store::valid_id(id) => {
                MemberSource::Definition(id.clone())
            }
            (Value::Null, Value::String(name))
                if !name.is_empty() && name.len() <= MAX_DEFINITION_FIELD =>
            {
                MemberSource::Persona(name.clone())
            }
            _ => return None,
        }),
        _ => return None,
    };
    Some(MemberRequest {
        channel: channel.to_owned(),
        deed,
        answer: Answer::default(),
    })
}

/// 新しいチャンネルの中身。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChannelDraft {
    pub name: String,
    /// 作業フォルダの絶対パス。
    pub folder: String,
    /// 2 つ目以降の作業フォルダの絶対パス。
    pub folders: Vec<String>,
    /// チャンネルマスターにするエージェント定義の ID。
    pub master: String,
    /// ほかに追加するエージェント定義の ID と人数。
    pub members: Vec<(String, usize)>,
}

/// チャンネルの、スマホからの操作。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChannelDeed {
    /// 作成（`None`）か編集の画面に出す中身をもらう。
    Open {
        channel: Option<String>,
    },
    Create(ChannelDraft),
    /// 名前と作業フォルダを変える（`folder` が `None` なら、フォルダは決まっていないまま）。
    Save {
        channel: String,
        name: String,
        folder: Option<String>,
        /// 2 つ目以降の作業フォルダ。`None`（この項目を知らない画面）なら変えない。
        folders: Option<Vec<String>>,
    },
    /// 「メンション以外にも反応する」を切り替える。
    HearsAll {
        channel: String,
        on: bool,
    },
    Archive {
        channel: String,
    },
    /// アーカイブしたチャンネルの一覧をもらう。
    Archived,
    Restore {
        channel: String,
    },
}

/// チャンネルの操作の依頼（`{type:call, kind:channel_open など, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChannelRequest {
    pub deed: ChannelDeed,
    pub answer: Answer<Value>,
}

/// チャンネルの操作の依頼の種類の頭。
const CHANNEL_CALL: &str = "channel_";
/// 1 回の作成で追加できるエージェントの数。
const MAX_NEW_MEMBERS: usize = 50;

/// チャンネルの操作の依頼を読む（形が違えば `None`）。
pub(crate) fn parse_channel_request(message: &Value) -> Option<ChannelRequest> {
    let id = |value: &Value| {
        value
            .as_str()
            .filter(|id| crate::store::valid_id(id))
            .map(str::to_owned)
    };
    let field = |key: &str| {
        message[key]
            .as_str()
            .filter(|value| value.len() <= MAX_DEFINITION_FIELD)
            .map(str::to_owned)
    };
    let path = |value: &Value| {
        value
            .as_str()
            .filter(|path| !path.is_empty() && path.len() <= MAX_FOLDER_PATH)
            .map(str::to_owned)
    };
    let folder = || path(&message["folder"]);
    // 内側の `None` は、項目が無い（以前の画面）。外側の `None` は、読めない頼み。
    let folders = || match &message["folders"] {
        Value::Null => Some(None),
        Value::Array(list) if list.len() <= MAX_MORE_FOLDERS => {
            list.iter().map(path).collect::<Option<Vec<_>>>().map(Some)
        }
        _ => None,
    };
    let channel = || id(&message["channel"]);
    let deed = match message["kind"].as_str()?.strip_prefix(CHANNEL_CALL)? {
        "open" => ChannelDeed::Open {
            channel: match &message["channel"] {
                Value::Null => None,
                value => Some(id(value)?),
            },
        },
        "create" => {
            let members = message["members"]
                .as_array()?
                .iter()
                .map(|member| {
                    let count = usize::try_from(member["count"].as_u64()?).ok()?;
                    Some((id(&member["definition"])?, count))
                })
                .collect::<Option<Vec<_>>>()?;
            let total = members
                .iter()
                .try_fold(0usize, |total, (_, count)| total.checked_add(*count))?;
            if total > MAX_NEW_MEMBERS {
                return None;
            }
            ChannelDeed::Create(ChannelDraft {
                name: field("name")?,
                folder: folder()?,
                folders: folders()?.unwrap_or_default(),
                master: id(&message["master"])?,
                members,
            })
        }
        "save" => ChannelDeed::Save {
            channel: channel()?,
            name: field("name")?,
            folder: match &message["folder"] {
                Value::Null => None,
                _ => Some(folder()?),
            },
            folders: folders()?,
        },
        "hears_all" => ChannelDeed::HearsAll {
            channel: channel()?,
            on: message["on"].as_bool()?,
        },
        "archive" => ChannelDeed::Archive {
            channel: channel()?,
        },
        "archived" => ChannelDeed::Archived,
        "restore" => ChannelDeed::Restore {
            channel: channel()?,
        },
        _ => return None,
    };
    Some(ChannelRequest {
        deed,
        answer: Answer::default(),
    })
}

/// 「自分」の画面からの操作。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MeDeed {
    /// 画面に出す中身をもらう。
    Open,
    /// 「残高」の画面に出す利用枠をもらう。
    Usage,
    Rename {
        name: String,
    },
    /// 同梱のアイコン（`None` なら自動）。
    Icon {
        icon: Option<String>,
    },
    /// 画像（base64）をアイコンにする。
    Picture {
        data: String,
    },
    /// ステータスを変える。`until` は取り込み中の終わり（UNIX 秒）。
    Status {
        status: String,
        until: Option<u64>,
    },
    /// 自作のスタンプを足す・消す。
    AddStamp {
        name: String,
        meaning: String,
        data: String,
    },
    RemoveStamp {
        name: String,
    },
}

/// 「自分」の画面からの依頼（`{type:call, kind:me_open など, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MeRequest {
    pub deed: MeDeed,
    pub answer: Answer<Value>,
}

/// 「自分」の画面からの依頼の種類の頭。
const ME_CALL: &str = "me_";
/// 画像（base64）の長さの上限（字節）。スマホは 256px に小さくしてから送る。
const MAX_PICTURE: usize = 1024 * 1024;

/// 「自分」の画面からの依頼を読む（形が違えば `None`）。
pub(crate) fn parse_me_request(message: &Value) -> Option<MeRequest> {
    let text = |key: &str, max: usize| {
        message[key]
            .as_str()
            .filter(|value| value.len() <= max)
            .map(str::to_owned)
    };
    let deed = match message["kind"].as_str()?.strip_prefix(ME_CALL)? {
        "open" => MeDeed::Open,
        "usage" => MeDeed::Usage,
        "rename" => MeDeed::Rename {
            name: text("name", MAX_DEFINITION_FIELD)?,
        },
        "icon" => MeDeed::Icon {
            icon: match &message["icon"] {
                Value::Null => None,
                _ => Some(text("icon", MAX_TOKEN)?),
            },
        },
        "picture" => MeDeed::Picture {
            data: text("data", MAX_PICTURE)?,
        },
        "status" => MeDeed::Status {
            status: text("status", MAX_TOKEN)?,
            until: match &message["until"] {
                Value::Null => None,
                until => Some(until.as_u64()?),
            },
        },
        "add_stamp" => MeDeed::AddStamp {
            name: text("name", MAX_DEFINITION_FIELD)?,
            meaning: text("meaning", MAX_DEFINITION_FIELD)?,
            data: text("data", MAX_PICTURE)?,
        },
        "remove_stamp" => MeDeed::RemoveStamp {
            name: text("name", MAX_DEFINITION_FIELD)?,
        },
        _ => return None,
    };
    Some(MeRequest {
        deed,
        answer: Answer::default(),
    })
}

/// 「概要」「メモ」「コンテキスト」の画面からの依頼の中身。カードとリストは番号で指す。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MemoDeed {
    /// 一覧（`closed` なら、閉じたカードと削除したリストも）。
    Open {
        closed: bool,
    },
    /// カード 1 枚の本文と記録。
    Card {
        card: i64,
    },
    /// チェックを付ける・外す。
    Check {
        card: i64,
        on: bool,
    },
    /// 削除する・復元する。
    Remove {
        card: i64,
        on: bool,
    },
    Edit {
        card: i64,
        title: String,
        body: String,
    },
    Add {
        section: String,
        title: String,
    },
    RemoveList {
        list: i64,
        on: bool,
    },
    /// コンテキストの内訳。
    Context {
        by_size: bool,
    },
}

impl MemoDeed {
    /// 指しているカード。
    pub(crate) fn card(&self) -> Option<i64> {
        match self {
            Self::Card { card }
            | Self::Check { card, .. }
            | Self::Remove { card, .. }
            | Self::Edit { card, .. } => Some(*card),
            _ => None,
        }
    }
}

/// メモとコンテキストの画面からの依頼（`{type:call, kind:memo_open など, agent: 場所の鍵, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MemoRequest {
    pub agent: String,
    pub deed: MemoDeed,
    pub answer: Answer<Value>,
}

/// メモとコンテキストの画面からの依頼の種類の頭。
const MEMO_CALL: &str = "memo_";
/// カードの本文の長さの上限（バイト）。保存するときに、メモの側の字数の上限でも切る。
const MAX_CARD_BODY: usize = 128 * 1024;

/// メモとコンテキストの画面からの依頼を読む（形が違えば `None`）。
pub(crate) fn parse_memo_request(message: &Value) -> Option<MemoRequest> {
    let text = |key: &str, max: usize| {
        message[key]
            .as_str()
            .filter(|value| value.len() <= max)
            .map(str::to_owned)
    };
    let on = || message["on"].as_bool();
    let card = || message["card"].as_i64();
    let deed = match message["kind"].as_str()?.strip_prefix(MEMO_CALL)? {
        "open" => MemoDeed::Open {
            closed: message["closed"].as_bool()?,
        },
        "card" => MemoDeed::Card { card: card()? },
        "check" => MemoDeed::Check {
            card: card()?,
            on: on()?,
        },
        "remove" => MemoDeed::Remove {
            card: card()?,
            on: on()?,
        },
        "edit" => MemoDeed::Edit {
            card: card()?,
            title: text("title", MAX_DEFINITION_FIELD)?,
            body: text("body", MAX_CARD_BODY)?,
        },
        "add" => MemoDeed::Add {
            section: text("section", MAX_TOKEN)?,
            title: text("title", MAX_DEFINITION_FIELD)?,
        },
        "remove_list" => MemoDeed::RemoveList {
            list: message["list"].as_i64()?,
            on: on()?,
        },
        "context" => MemoDeed::Context {
            by_size: message["by_size"].as_bool()?,
        },
        _ => return None,
    };
    Some(MemoRequest {
        agent: text("agent", MAX_TOKEN)?,
        deed,
        answer: Answer::default(),
    })
}

/// コードを見ながらの、スマホからの操作の中身。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CodeDeed {
    /// 行へのコメントを、次の依頼に添える一覧に追加する。
    Comment {
        path: String,
        start: usize,
        end: usize,
        text: String,
    },
    /// 一覧の `row` 番目を消す（`place` と `text` は見えていた中身）。
    Uncomment {
        row: usize,
        place: String,
        text: String,
    },
    /// ウォークスルーの今のステップ。
    Walk,
    WalkGo {
        step: usize,
    },
    WalkClose,
    /// Markdown の中の図（mermaid の文）を絵にする。
    Diagram {
        source: String,
    },
    /// 今のステップについて質問する。
    WalkAsk {
        text: String,
    },
}

/// コードを見ながらの操作の依頼（`{type:call, kind:code_comment など, agent: エージェントの鍵, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodeRequest {
    pub agent: String,
    pub deed: CodeDeed,
    pub answer: Answer<Value>,
}

/// コードを見ながらの操作の依頼の種類の頭。
const CODE_CALL: &str = "code_";
/// パスの長さの上限（バイト）。
const MAX_CODE_PATH: usize = 4_096;

/// コードを見ながらの操作の依頼を読む（形が違えば `None`）。
pub(crate) fn parse_code_request(message: &Value) -> Option<CodeRequest> {
    let text = |key: &str| {
        message[key]
            .as_str()
            .filter(|text| !text.trim().is_empty() && text.chars().count() <= MAX_REQUEST)
            .map(str::to_owned)
    };
    let number = |key: &str| usize::try_from(message[key].as_u64()?).ok();
    let deed = match message["kind"].as_str()?.strip_prefix(CODE_CALL)? {
        "comment" => {
            let (start, end) = (number("start")?, number("end")?);
            CodeDeed::Comment {
                path: text("path").filter(|path| path.len() <= MAX_CODE_PATH)?,
                start: Some(start).filter(|start| (1..=end).contains(start))?,
                end,
                text: text("text")?,
            }
        }
        "uncomment" => CodeDeed::Uncomment {
            row: number("row")?,
            place: text("place")?,
            text: text("text")?,
        },
        "walk" => CodeDeed::Walk,
        "walk_go" => CodeDeed::WalkGo {
            step: number("step")?,
        },
        "walk_close" => CodeDeed::WalkClose,
        "diagram" => CodeDeed::Diagram {
            source: text("source")?,
        },
        "walk_ask" => CodeDeed::WalkAsk {
            text: text("text")?,
        },
        _ => return None,
    };
    Some(CodeRequest {
        agent: agent_of(message)?,
        deed,
        answer: Answer::default(),
    })
}

/// 会話の取り込みの画面からの依頼の中身。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ImportDeed {
    /// 画面を開き、接続の会話を探し始める（`None` なら最初の接続）。
    Open { connection: Option<String> },
    /// 見つかった会話（語で絞り込む）。
    List { query: String },
    /// 会話をチャンネルに取り込み始める。
    Take {
        conversation: String,
        channel: String,
    },
    /// 取り込みの結果。
    Wait,
}

/// 会話の取り込みの依頼（`{type:call, kind:import_open など, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImportRequest {
    pub deed: ImportDeed,
    pub answer: Answer<Value>,
}

/// 会話の取り込みの依頼の種類の頭。
const IMPORT_CALL: &str = "import_";

/// 会話の取り込みの依頼を読む（形が違えば `None`）。
pub(crate) fn parse_import_request(message: &Value) -> Option<ImportRequest> {
    let text = |key: &str| {
        message[key]
            .as_str()
            .filter(|text| text.len() <= MAX_DEFINITION_FIELD)
            .map(str::to_owned)
    };
    let deed = match message["kind"].as_str()?.strip_prefix(IMPORT_CALL)? {
        "open" => ImportDeed::Open {
            connection: match &message["connection"] {
                Value::Null => None,
                _ => Some(text("connection")?),
            },
        },
        "list" => ImportDeed::List {
            query: text("query")?,
        },
        "take" => ImportDeed::Take {
            conversation: text("conversation")?,
            channel: text("channel")?,
        },
        "wait" => ImportDeed::Wait,
        _ => return None,
    };
    Some(ImportRequest {
        deed,
        answer: Answer::default(),
    })
}

/// 言語サーバーのおすすめへの答え。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfferReply {
    Install,
    NotNow,
    Never,
    DisableAll,
}

/// MCP サーバー 1 つの操作。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ServerAct {
    Stop,
    /// つなぎ直す。
    Retry,
    /// ツールを AI に提供するか。
    Offer {
        tool: String,
        on: bool,
    },
    /// ツールを常に許可するか。
    Allow {
        tool: String,
        on: bool,
    },
}

/// 「設定」の画面からの依頼の中身。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SettingsDeed {
    /// 画面に出す行の並び。
    Open,
    /// 行 `id` の値を変える。
    Set { id: String, value: Value },
    /// 内蔵ブラウザで許可するサイトを足す・外す。
    Host { host: String, on: bool },
    /// 既定の接続・モデル・エフォートか、判定に使うモデル（`judge`）を変える。
    Model {
        judge: bool,
        connection: Option<String>,
        model: Option<String>,
        effort: Option<String>,
    },
    /// プラグインを読み直す。
    CheckPlugins,
}

/// 「設定」の画面からの依頼（`{type:call, kind:settings_open など, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettingsRequest {
    pub deed: SettingsDeed,
    pub answer: Answer<Value>,
}

/// 「設定」の画面からの依頼の種類の頭。
const SETTINGS_CALL: &str = "settings_";

/// 「設定」の画面からの依頼を読む（形が違えば `None`）。
pub(crate) fn parse_settings_request(message: &Value) -> Option<SettingsRequest> {
    let text = |key: &str| {
        message[key]
            .as_str()
            .filter(|text| text.len() <= MAX_DEFINITION_FIELD)
            .map(str::to_owned)
    };
    let maybe = |key: &str| match &message[key] {
        Value::Null => Some(None),
        _ => text(key).map(Some),
    };
    let deed = match message["kind"].as_str()?.strip_prefix(SETTINGS_CALL)? {
        "open" => SettingsDeed::Open,
        "set" => SettingsDeed::Set {
            id: text("row")?,
            value: match &message["value"] {
                Value::String(_) => Value::String(text("value")?),
                value @ (Value::Null | Value::Bool(_) | Value::Number(_)) => value.clone(),
                _ => return None,
            },
        },
        "host" => SettingsDeed::Host {
            host: text("host")?,
            on: message["on"].as_bool()?,
        },
        "model" => SettingsDeed::Model {
            judge: message["judge"].as_bool()?,
            connection: maybe("connection")?,
            model: maybe("model")?,
            effort: maybe("effort")?,
        },
        "plugins" => SettingsDeed::CheckPlugins,
        _ => return None,
    };
    Some(SettingsRequest {
        deed,
        answer: Answer::default(),
    })
}

/// エージェントとの会話への、スマホからの操作。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TalkDeed {
    /// プロバイダーのツールと MCP サーバーの一覧。
    Tools,
    /// プロバイダーのツールを使うか。
    Builtin {
        name: String,
        on: bool,
    },
    /// MCP サーバー 1 つの操作。
    Server {
        name: String,
        act: ServerAct,
    },
    /// 言語サーバーのおすすめ（プラグインの ID）への答え。
    Offer {
        id: String,
        reply: OfferReply,
    },
    /// プラグインのコマンドの確認（見せた中身の印とプラグイン）への答え。
    PluginCommand {
        id: String,
        plugin: String,
        run: bool,
    },
    /// 最適化圧縮を始める。
    Compact,
    /// オンラインにする・オフラインにする。
    Online {
        on: bool,
    },
    /// 裏のコマンドを止める。
    StopTask {
        task: String,
    },
    /// タスク 1 つの中身（出力の終わり・ワークフローのエージェント）。
    Task {
        task: String,
    },
    /// 入力の候補（`text` はキャレットの前までの文）。
    Suggest {
        text: String,
    },
    /// 追加フォルダを足す・外す。
    AddFolder {
        folder: String,
    },
    RemoveFolder {
        folder: String,
    },
    /// 会話を HTML にする。
    Export {
        options: crate::export::Options,
    },
    /// 発言か投稿を日本語に訳す。`retry` なら、訳せなかった物を訳し直す。
    Translate {
        row: String,
        retry: bool,
    },
}

/// 会話の操作の依頼（`{type:call, kind:talk_compact など, agent: 会話の鍵, …}`。翻訳は、チャンネルとスレッドの鍵も受ける）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TalkRequest {
    pub agent: String,
    pub deed: TalkDeed,
    pub answer: Answer<Value>,
}

/// 会話の操作の依頼の種類の頭。
const TALK_CALL: &str = "talk_";
/// 入力の候補を頼む文の長さの上限（字節）。
const MAX_SUGGEST: usize = 20_000;
/// タスクの ID（ツールの呼び出しの ID か、裏のコマンドの ID）の長さの上限（字節）。
const MAX_TASK_ID: usize = 256;

/// 会話の操作の依頼を読む（形が違えば `None`）。
pub(crate) fn parse_talk_request(message: &Value) -> Option<TalkRequest> {
    let short = |key: &str, max: usize| {
        message[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= max)
            .map(str::to_owned)
    };
    let flag = |key: &str| message[key].as_bool();
    let deed = match message["kind"].as_str()?.strip_prefix(TALK_CALL)? {
        "compact" => TalkDeed::Compact,
        "tools" => TalkDeed::Tools,
        "builtin" => TalkDeed::Builtin {
            name: short("name", MAX_TOKEN)?,
            on: flag("on")?,
        },
        "server" => TalkDeed::Server {
            name: short("server", MAX_DEFINITION_FIELD)?,
            act: match message["act"].as_str()? {
                "stop" => ServerAct::Stop,
                "retry" => ServerAct::Retry,
                "offer" => ServerAct::Offer {
                    tool: short("tool", MAX_DEFINITION_FIELD)?,
                    on: flag("on")?,
                },
                "allow" => ServerAct::Allow {
                    tool: short("tool", MAX_DEFINITION_FIELD)?,
                    on: flag("on")?,
                },
                _ => return None,
            },
        },
        "offer" => TalkDeed::Offer {
            id: short("offer", MAX_DEFINITION_FIELD)?,
            reply: match message["reply"].as_str()? {
                "install" => OfferReply::Install,
                "not_now" => OfferReply::NotNow,
                "never" => OfferReply::Never,
                "off" => OfferReply::DisableAll,
                _ => return None,
            },
        },
        "plugin_command" => TalkDeed::PluginCommand {
            id: short("command", MAX_DEFINITION_FIELD)?,
            plugin: short("plugin", MAX_DEFINITION_FIELD)?,
            run: flag("run")?,
        },
        "online" => TalkDeed::Online { on: flag("on")? },
        "stop_task" => TalkDeed::StopTask {
            task: short("task", MAX_TASK_ID)?,
        },
        "task" => TalkDeed::Task {
            task: short("task", MAX_TASK_ID)?,
        },
        "suggest" => TalkDeed::Suggest {
            text: short("text", MAX_SUGGEST)?,
        },
        "add_folder" => TalkDeed::AddFolder {
            folder: short("folder", MAX_DEFINITION_FIELD)?,
        },
        "remove_folder" => TalkDeed::RemoveFolder {
            folder: short("folder", MAX_DEFINITION_FIELD)?,
        },
        "export" => TalkDeed::Export {
            options: crate::export::Options {
                tool_output: flag("tool_output")?,
                diffs: flag("diffs")?,
                home_to_tilde: flag("tilde")?,
            },
        },
        "translate" => TalkDeed::Translate {
            row: short("row", MAX_TOKEN)?,
            retry: flag("retry")?,
        },
        _ => return None,
    };
    Some(TalkRequest {
        agent: agent_of(message)?,
        deed,
        answer: Answer::default(),
    })
}

/// 予約への、スマホからの操作（チャンネル・スレッドへの投稿と、エージェントへの依頼）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ScheduleDeed {
    /// `at`（UNIX 秒）に送る。
    Add { request: Box<PhoneRequest>, at: u64 },
    /// 時刻を待たずに送る。
    Now { id: String },
    /// 時刻を変える。
    Move { id: String, at: u64 },
    /// 取り消す前に、入力欄に戻す文・添付・引用をもらう（自分の予約だけ。予約は残す）。
    Take { id: String },
    /// 取り消す。
    Cancel { id: String },
}

/// 予約の操作の依頼（`{type:call, kind:schedule_add など, agent: 場所かエージェントの鍵, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScheduleRequest {
    pub place: String,
    pub deed: ScheduleDeed,
    pub answer: Answer<Value>,
}

impl ScheduleRequest {
    /// 添付を置き場 `store` から開いて見分けます（中身を読むので、画面の外の糸で呼ぶ）。
    pub(crate) fn open_files(mut self, store: Option<&std::path::Path>) -> Self {
        if let ScheduleDeed::Add { request, .. } = &mut self.deed {
            **request = std::mem::take(&mut **request).open_files(store);
        }
        self
    }
}

/// 予約の操作の依頼の種類の頭。
const SCHEDULE_CALL: &str = "schedule_";

/// 予約の操作の依頼を読む（形が違えば `None`）。
pub(crate) fn parse_schedule_request(message: &Value) -> Option<ScheduleRequest> {
    let id = || {
        message["scheduled"]
            .as_str()
            .filter(|id| crate::store::valid_id(id))
            .map(str::to_owned)
    };
    let at = || message["at"].as_u64();
    let deed = match message["kind"].as_str()?.strip_prefix(SCHEDULE_CALL)? {
        "add" => ScheduleDeed::Add {
            request: Box::new(parse_request(message)?),
            at: at()?,
        },
        "now" => ScheduleDeed::Now { id: id()? },
        "move" => ScheduleDeed::Move {
            id: id()?,
            at: at()?,
        },
        "take" => ScheduleDeed::Take { id: id()? },
        "cancel" => ScheduleDeed::Cancel { id: id()? },
        _ => return None,
    };
    Some(ScheduleRequest {
        place: agent_of(message)?,
        deed,
        answer: Answer::default(),
    })
}

/// エージェントへの、スマホからの操作。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AgentDeed {
    /// エージェントの画面に出す中身をもらう。
    Info,
    /// アーカイブする（チャンネルからも外れる）。
    Archive,
    /// チャンネルマスターにする。
    Master,
    /// 今の設定をエージェント定義として保存する。
    SaveDefinition,
}

/// エージェントへの操作の頼み（`{type:call, kind:agent_info など, agent: エージェントの鍵}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentRequest {
    pub agent: String,
    pub deed: AgentDeed,
    pub answer: Answer<Value>,
}

/// エージェントへの操作の頼みの種類の頭。
const AGENT_CALL: &str = "agent_";

/// エージェントへの操作の頼みを読む（形が違えば `None`）。
pub(crate) fn parse_agent_request(message: &Value) -> Option<AgentRequest> {
    Some(AgentRequest {
        agent: agent_of(message)?,
        deed: match message["kind"].as_str()?.strip_prefix(AGENT_CALL)? {
            "info" => AgentDeed::Info,
            "archive" => AgentDeed::Archive,
            "master" => AgentDeed::Master,
            "definition" => AgentDeed::SaveDefinition,
            _ => return None,
        },
        answer: Answer::default(),
    })
}

/// 頼みが、Mac の画面が返事をする種類（メンバー・エージェント・人を待っている頼み）か。
pub(crate) fn is_screen_call(kind: &str) -> bool {
    [
        MEMBER_CALL,
        AGENT_CALL,
        ASK_CALL,
        CHANNEL_CALL,
        SCHEDULE_CALL,
        TALK_CALL,
        ME_CALL,
        MEMO_CALL,
        CODE_CALL,
        SETTINGS_CALL,
        IMPORT_CALL,
    ]
    .iter()
    .any(|head| kind.starts_with(head))
}

/// Mac の画面が返事をする頼みを読み、返事の宛先を付けて `Command` にする（形が違えば `None`）。
pub(crate) fn parse_screen_command(message: &Value, answer: Answer<Value>) -> Option<Command> {
    let kind = message["kind"].as_str()?;
    if kind.starts_with(MEMBER_CALL) {
        let request = parse_member_request(message)?;
        Some(Command::Member(MemberRequest { answer, ..request }))
    } else if kind.starts_with(AGENT_CALL) {
        let request = parse_agent_request(message)?;
        Some(Command::Agent(AgentRequest { answer, ..request }))
    } else if kind.starts_with(ME_CALL) {
        let request = parse_me_request(message)?;
        Some(Command::Me(MeRequest { answer, ..request }))
    } else if kind.starts_with(MEMO_CALL) {
        let request = parse_memo_request(message)?;
        Some(Command::Memo(MemoRequest { answer, ..request }))
    } else if kind.starts_with(CODE_CALL) {
        let request = parse_code_request(message)?;
        Some(Command::Code(CodeRequest { answer, ..request }))
    } else if kind.starts_with(IMPORT_CALL) {
        let request = parse_import_request(message)?;
        Some(Command::Import(ImportRequest { answer, ..request }))
    } else if kind.starts_with(SETTINGS_CALL) {
        let request = parse_settings_request(message)?;
        Some(Command::Settings(SettingsRequest { answer, ..request }))
    } else if kind.starts_with(TALK_CALL) {
        let request = parse_talk_request(message)?;
        Some(Command::Talk(TalkRequest { answer, ..request }))
    } else if kind.starts_with(SCHEDULE_CALL) {
        let request = parse_schedule_request(message)?;
        Some(Command::Schedule(ScheduleRequest { answer, ..request }))
    } else if kind.starts_with(CHANNEL_CALL) {
        let request = parse_channel_request(message)?;
        Some(Command::Channel(ChannelRequest { answer, ..request }))
    } else {
        let request = parse_ask_request(message)?;
        Some(Command::Ask(AskRequest { answer, ..request }))
    }
}

/// エージェントが人を待っている頼みへの、スマホからの答え。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AskDeed {
    /// ブラウザでの操作の頼みに答える（`done` が偽なら「できない」）。
    Browser { done: bool, reason: String },
    /// MCP サーバーの質問に答える。
    Elicitation(ElicitationReply),
    /// 確認（許可・拒否）に答える。`whole` は、切っていない中身を画面に出したか。
    Permission { reply: PermissionReply, whole: bool },
    /// 確認の、切っていない説明と中身をもらう。
    PermissionText,
    /// 質問に答える（`None` なら答えずに閉じる）。
    Question(Option<Vec<QuestionDraft>>),
}

/// MCP サーバーの質問への答え。項目の値は、Mac の側で項目の形に直して確かめる。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ElicitationReply {
    /// 項目の順に並べた値（文字・真偽・選んだ値の並び）。
    Send(Vec<Value>),
    Decline,
    Cancel,
}

/// 人を待っている頼みへの答え（`{type:call, kind:ask_browser など, agent: 頼んだエージェントの鍵, card: 見えていた印, …}`）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AskRequest {
    pub agent: String,
    /// 見えていた頼みの印。
    pub id: String,
    pub deed: AskDeed,
    pub answer: Answer<Value>,
}

/// 人を待っている頼みへの答えの種類の頭。
const ASK_CALL: &str = "ask_";

/// 人を待っている頼みへの答えを読む（形が違えば `None`）。
pub(crate) fn parse_ask_request(message: &Value) -> Option<AskRequest> {
    let deed = match message["kind"].as_str()?.strip_prefix(ASK_CALL)? {
        "browser" => AskDeed::Browser {
            done: message["done"].as_bool()?,
            reason: reason_of(message)?.unwrap_or_default(),
        },
        "elicitation" => AskDeed::Elicitation(match message["reply"].as_str()? {
            "send" => ElicitationReply::Send(message["values"].as_array()?.clone()),
            "decline" => ElicitationReply::Decline,
            "cancel" => ElicitationReply::Cancel,
            _ => return None,
        }),
        "permission" => AskDeed::Permission {
            reply: permission_reply(message)?,
            whole: message["whole"] == true,
        },
        "text" => AskDeed::PermissionText,
        "question" => AskDeed::Question(question_answers(message)?),
        _ => return None,
    };
    Some(AskRequest {
        agent: agent_of(message)?,
        id: message["card"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= MAX_TOKEN)?
            .to_owned(),
        deed,
        answer: Answer::default(),
    })
}

/// 確認への答え（`reply`）を読む。
fn permission_reply(message: &Value) -> Option<PermissionReply> {
    match message["reply"].as_str()? {
        "allow" => Some(PermissionReply::Allow),
        "session" => Some(PermissionReply::AllowForSession),
        "deny" => Some(PermissionReply::Deny(reason_of(message)?)),
        _ => None,
    }
}

/// 断る・できない理由（`reason`。書いていなければ `Some(None)`、形が違うか長すぎれば `None`）。
fn reason_of(message: &Value) -> Option<Option<String>> {
    match &message["reason"] {
        Value::Null => Some(None),
        Value::String(reason) if reason.chars().count() <= MAX_REQUEST => {
            Some(Some(reason.trim().to_owned()).filter(|reason| !reason.is_empty()))
        }
        _ => None,
    }
}

/// 質問への答え（`answers`。null なら答えずに閉じる）を読む。
fn question_answers(message: &Value) -> Option<Option<Vec<QuestionDraft>>> {
    match &message["answers"] {
        Value::Null => Some(None),
        Value::Array(answers) if answers.len() <= 8 => Some(Some(
            answers
                .iter()
                .map(|answer| {
                    let picked = match &answer["picked"] {
                        Value::Array(picked) if picked.len() <= 8 => picked
                            .iter()
                            .map(|label| label.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()?,
                        _ => return None,
                    };
                    let text = answer["text"].as_str().unwrap_or_default();
                    (text.chars().count() <= MAX_REQUEST).then(|| QuestionDraft {
                        picked,
                        text: text.to_owned(),
                    })
                })
                .collect::<Option<Vec<_>>>()?,
        )),
        _ => None,
    }
}

/// スマホからの頼み。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    /// 会話を見ているはずの端末に、回答待ちの知らせが届いていなかった。
    Missed(crate::remote_push::Notice),
    Send(PhoneRequest),
    Queue(QueueRequest),
    Post(PostRequest),
    Definition(DefinitionRequest),
    Member(MemberRequest),
    Ask(AskRequest),
    Agent(AgentRequest),
    Channel(ChannelRequest),
    Schedule(ScheduleRequest),
    Talk(TalkRequest),
    Me(MeRequest),
    /// 「概要」「メモ」「コンテキスト」の画面からの依頼。
    Memo(MemoRequest),
    /// コードを見ながらの操作の依頼。
    Code(CodeRequest),
    /// 「設定」の画面からの依頼。
    Settings(SettingsRequest),
    /// 会話の取り込みの依頼。
    Import(ImportRequest),
    Permission {
        agent: String,
        id: String,
        reply: PermissionReply,
    },
    /// `answers` が `None` なら、答えずに閉じる。
    Question {
        agent: String,
        id: String,
        answers: Option<Vec<QuestionDraft>>,
    },
    /// スマホがエージェントの作業フォルダのファイルを書いた・作った・名前を変えた・ゴミ箱に入れた
    /// （エディタとエクスプローラーに伝える）。待ち受けが作る頼みで、スマホの伝文からは作らない。
    FilesChanged {
        agent: String,
        change: crate::remote_contents::Change,
    },
}

/// スマホからの頼みを、送った時刻と一緒に Mac の画面へ渡す送り口。
#[derive(Clone)]
pub(crate) struct Commands(mpsc::Sender<(Instant, Command)>);

/// Mac の画面が終わっていて、頼みを渡せなかった。
#[derive(Debug)]
pub(crate) struct Closed;

impl Commands {
    pub(crate) fn send(&self, command: Command) -> Result<(), Closed> {
        self.0.send((Instant::now(), command)).map_err(|_| Closed)
    }
}

/// Mac の画面の側の口。
pub(crate) struct AppSide {
    snapshot: watch::Sender<Arc<Snapshot>>,
    commands: mpsc::Receiver<(Instant, Command)>,
    link: Link,
}

/// 待ち受けの側の口（待ち受けを作り直すたびに複製して渡す）。
#[derive(Clone)]
pub(crate) struct Link {
    pub snapshot: watch::Receiver<Arc<Snapshot>>,
    pub commands: Commands,
    /// つながっているスマホの数。
    pub clients: Arc<AtomicUsize>,
    /// Mac の画面を待った時間の計測。
    pub stall: crate::stall::Stall,
    /// Mac のターミナル（スマホの画面のターミナルも、同じものを見て打つ）。
    pub terminals: crate::terminal::Terminals,
    /// Mac の内蔵ブラウザ（スマホの画面に、そのタブを映す）。
    pub browsers: crate::browser::Browsers,
    /// スマホに映しているタブ（Mac のブラウザのタブに「スマホに映しています」を出す）。
    pub mirrored: crate::remote_browser::Mirrored,
    /// つながっているスマホが、どの会話を前に出して見ているか（プッシュ通知を、見ている端末に送らないため）。
    pub viewing: Viewing,
}

/// つながっているスマホの画面ごとの、どの端末か・開いている会話・前に出ているか（tanacode の `remoteHost.viewing`）。
#[derive(Clone, Default)]
pub(crate) struct Viewing(Arc<std::sync::Mutex<HashMap<u64, Seen>>>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// 登録した端末の ID。
    pub device: String,
    /// 開いている会話（エージェントの鍵か、`PhonePlace::key`）。一覧を見ていれば `None`。
    pub agent: Option<String>,
    /// 出す投稿の数（チャンネルなどの場所だけが使う。`FIRST_POSTS` より少なければ `FIRST_POSTS`）。
    pub depth: usize,
    /// 画面が前に出ているか（裏に回っていれば、会話を開いていても見ていない）。
    pub visible: bool,
    /// 会話の代わりに、ファイルやターミナルなどの画面を出しているか。会話の確認や質問は見えていない。
    pub panel: bool,
    /// 端末から応答が無く、接続が切れているかもしれないか。見ているとはみなさない。
    pub silent: bool,
    /// 会話を見ているとみなして送らなかった、回答待ちの知らせと、その順番（`next_order`）。
    pub missed: Option<(crate::remote_push::Notice, u64)>,
}

/// 知らせを控えたのと、スマホから何かが届いたのと、どちらが先かを比べる番号（あとの物ほど大きい）。
pub(crate) fn next_order() -> u64 {
    static ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ORDER.fetch_add(1, Ordering::SeqCst)
}

impl Seen {
    /// その会話を前に出して見ているか（会話のファイルなどの画面を出している・応答の無い端末は、見ていない）。
    fn watches(&self, agent: &str) -> bool {
        self.visible && !self.panel && !self.silent && self.agent.as_deref() == Some(agent)
    }
}

impl Viewing {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Seen>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 接続 `connection` の様子を変える。
    pub(crate) fn update<T>(&self, connection: u64, change: impl FnOnce(&mut Seen) -> T) -> T {
        change(self.lock().entry(connection).or_default())
    }

    /// 接続が切れた。
    pub(crate) fn remove(&self, connection: u64) -> Option<Seen> {
        self.lock().remove(&connection)
    }

    /// 知らせ `notice` の会話を前に出して見ている端末。回答待ちの知らせは、本当は届いていなかったときのために控えます。
    pub(crate) fn watching(
        &self,
        notice: &crate::remote_push::Notice,
    ) -> std::collections::HashSet<String> {
        self.lock()
            .values_mut()
            .filter(|seen| seen.watches(&notice.agent))
            .map(|seen| {
                if notice.waits.is_some() {
                    seen.missed = Some((notice.clone(), next_order()));
                }
                seen.device.clone()
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn devices_on(&self, agent: &str) -> std::collections::HashSet<String> {
        self.lock()
            .values()
            .filter(|seen| seen.watches(agent))
            .map(|seen| seen.device.clone())
            .collect()
    }

    /// 場所 `key` に出す投稿の数（開いているスマホの頼みのうち、いちばん多い物）。
    pub(crate) fn depth(&self, key: &str) -> usize {
        self.lock()
            .values()
            .filter(|seen| seen.agent.as_deref() == Some(key))
            .map(|seen| seen.depth)
            .max()
            .unwrap_or_default()
            .clamp(FIRST_POSTS, MAX_POSTS)
    }

    /// どれかのスマホが開いている会話（エージェントの鍵。裏に回っている画面の物も入れる。前に出たらすぐ出せるように）。
    pub(crate) fn opened(&self) -> std::collections::HashSet<String> {
        self.lock()
            .values()
            .filter_map(|seen| seen.agent.clone())
            .collect()
    }
}

impl Default for AppSide {
    /// テストなどで使う口（ブラウザは起こさない）。
    fn default() -> Self {
        let browsers = crate::browser::Browsers::with_launcher(
            Arc::new(|| Err("no browser".to_owned())),
            std::env::temp_dir().join("tanacode-ex-remote-shots"),
        );
        Self::new(crate::terminal::Terminals::default(), browsers)
    }
}

impl AppSide {
    /// Mac のターミナルと内蔵ブラウザを、待ち受けの側にも渡す口。
    pub(crate) fn new(
        terminals: crate::terminal::Terminals,
        browsers: crate::browser::Browsers,
    ) -> Self {
        let (snapshot, receiver) = watch::channel(Arc::new(Snapshot::default()));
        let (sender, commands) = mpsc::channel();
        let clients = Arc::new(AtomicUsize::new(0));
        Self {
            snapshot,
            commands,
            link: Link {
                snapshot: receiver,
                commands: Commands(sender),
                stall: crate::stall::Stall::new(clients.clone()),
                clients,
                terminals,
                browsers,
                mirrored: crate::remote_browser::Mirrored::default(),
                viewing: Viewing::default(),
            },
        }
    }

    pub(crate) fn stall(&self) -> &crate::stall::Stall {
        &self.link.stall
    }

    pub(crate) fn link(&self) -> Link {
        self.link.clone()
    }

    /// 今スマホに映しているタブ。
    pub(crate) fn mirrored(&self) -> &crate::remote_browser::Mirrored {
        &self.link.mirrored
    }

    /// どれかのスマホが開いている会話（エージェントの鍵）。
    pub(crate) fn opened_agents(&self) -> std::collections::HashSet<String> {
        self.link.viewing.opened()
    }

    /// スマホが開いている、チャンネルなどの場所。
    pub(crate) fn opened_places(&self) -> Vec<PhonePlace> {
        self.opened_agents()
            .iter()
            .filter_map(|key| PhonePlace::parse(key))
            .collect()
    }

    /// 場所 `key` に出す投稿の数。
    pub(crate) fn depth(&self, key: &str) -> usize {
        self.link.viewing.depth(key)
    }

    /// スマホがつながっているか（つながっている間だけ一覧と会話を作る）。
    pub(crate) fn watched(&self) -> bool {
        self.link.clients.load(Ordering::Relaxed) > 0
    }

    /// いまの様子を出す（前と同じなら出さない）。
    pub(crate) fn publish(&self, snapshot: Snapshot) {
        self.snapshot.send_if_modified(|current| {
            if **current == snapshot {
                return false;
            }
            *current = Arc::new(snapshot);
            true
        });
    }

    /// 先に作っておいた一覧を、出した様子から外します（次につながったスマホに古い一覧を送らない）。
    pub(crate) fn forget_lists(&self) {
        self.snapshot.send_if_modified(|current| {
            if current.list_depths.is_empty() {
                return false;
            }
            let snapshot = Arc::make_mut(current);
            for key in std::mem::take(&mut snapshot.list_depths).into_keys() {
                snapshot.conversations.remove(&key);
                snapshot.places.remove(&key);
            }
            true
        });
    }

    /// 届いている頼みと、送られた時刻。
    pub(crate) fn take_timed_commands(&self) -> Vec<(Instant, Command)> {
        self.commands.try_iter().collect()
    }

    /// 届いている頼み。
    #[cfg(test)]
    pub(crate) fn take_commands(&self) -> Vec<Command> {
        self.commands
            .try_iter()
            .map(|(_, command)| command)
            .collect()
    }
}

/// 確認や質問の印（中身から作る。同じ中身なら同じ印）。
pub(crate) fn fingerprint(parts: &[&str]) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// 長い文を `MAX_TEXT` 字までにする（切ったら「…」を付ける）。
pub(crate) fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// 伝文の、どのエージェントへの頼みか。
fn agent_of(message: &Value) -> Option<String> {
    message["agent"]
        .as_str()
        .filter(|agent| !agent.is_empty() && agent.len() <= MAX_AGENT_KEY)
        .map(str::to_owned)
}

/// 依頼を送る頼みを読む（形が違えば `None`）。添える数では断らない（tanacode と同じ）。
pub(crate) fn parse_request(message: &Value) -> Option<PhoneRequest> {
    let agent = agent_of(message)?;
    let text = message["text"].as_str()?.trim();
    // 送る前の写しの名前だけを受ける。同じ物を 2 つ並べた頼みも受けない（1 つの写しは 1 度しか送れない）。
    let files: Vec<PhoneFile> = match &message["files"] {
        Value::Null => Vec::new(),
        Value::Array(files) => files
            .iter()
            .map(|file| {
                let stored = file
                    .as_str()
                    .filter(|file| crate::remote_files::is_draft(file))?;
                Some(PhoneFile {
                    stored: stored.to_owned(),
                    opened: None,
                })
            })
            .collect::<Option<_>>()?,
        _ => return None,
    };
    let mut seen = std::collections::HashSet::new();
    if !files.iter().all(|file| seen.insert(file.stored.as_str())) {
        return None;
    }
    let token = match &message["token"] {
        Value::Null => None,
        Value::String(token) if !token.is_empty() && token.len() <= MAX_TOKEN => {
            Some(token.clone())
        }
        _ => return None,
    };
    let quote = match &message["quote"] {
        Value::Null => None,
        Value::String(id) if crate::store::valid_id(id) => {
            Some(crate::channel::PostQuote {
                post: id.clone(),
                // 取り消して戻した、一部だけの引用（Mac が渡した形のまま返って来る。前の版の画面からは来ず、全体の引用になる）。
                part: crate::part::Part::from_value(&message["quote_part"]),
            })
        }
        _ => return None,
    };
    // 以前のバージョンの画面（戻した文の分け方を返さない）と、形の違う物は、分けられない文とする。
    let inserted = crate::judge::TextPart::list_from(&message["inserted"])
        .filter(|inserted| inserted.len() <= MAX_INSERTED);
    // 行へのコメントだけを送る依頼（コメントは Mac の側で添える）は、文が無くてもよい。
    let empty = text.is_empty() && files.is_empty() && message["reviews"] != true;
    (!empty && text.chars().count() <= MAX_REQUEST).then(|| PhoneRequest {
        agent,
        text: text.to_owned(),
        files,
        quote,
        inserted,
        token,
        ask: message["ask"] == true,
        answer: Answer::default(),
    })
}

/// スマホから届いた、返事を待たない 1 つの伝文を頼みにする（形が違えば `None`）。
pub(crate) fn parse_command(message: &Value) -> Option<Command> {
    let text = |key: &str| message[key].as_str().map(str::to_owned);
    let agent = agent_of(message)?;
    match message["type"].as_str()? {
        // 前の版の画面を開いたままのスマホからの依頼（文だけ。今の画面は、返事を待つ `SEND_CALL` で送る）。
        "send" => parse_request(message)
            .filter(|request| request.files.is_empty())
            .map(Command::Send),
        // 確認と質問への回答も、以前のバージョンの画面だけが送る（今の画面は、返事を待つ `ask_permission`・`ask_question`）。
        "permission" => Some(Command::Permission {
            agent,
            id: text("id")?,
            reply: permission_reply(message)?,
        }),
        "question" => Some(Command::Question {
            agent,
            id: text("id")?,
            answers: question_answers(message)?,
        }),
        _ => None,
    }
}

/// 会話の 1 件（スマホへ出す形）。
pub(crate) fn user_item(text: &str) -> Value {
    json!({ "kind": "user", "text": clip(text) })
}

pub(crate) fn assistant_item(label: &str, text: &str) -> Value {
    json!({ "kind": "assistant", "label": label, "text": clip(text) })
}

/// 人の発言か返事の件に、行の名前（`row`。引用と全文のコピーで指す）・文を切ったか（`cut`）・引用した行（`quote`）を足す。
/// 無い欄は足さない（前の版の画面は、どれも読み飛ばす）。
pub(crate) fn mark_item(item: &mut Value, row: Option<&str>, text: &str, quote: Option<Value>) {
    if let Some(row) = row {
        item["row"] = json!(row);
        if text.chars().nth(MAX_TEXT).is_some() {
            item["cut"] = json!(true);
        }
    }
    if let Some(quote) = quote {
        item["quote"] = quote;
    }
}

/// エージェントの考え（スマホでは畳んで出す）。
pub(crate) fn thinking_item(text: &str) -> Value {
    json!({ "kind": "thinking", "text": clip(text.trim()) })
}

pub(crate) fn notice_item(text: &str, danger: bool) -> Value {
    json!({ "kind": "notice", "text": clip(text), "danger": danger })
}

/// 会話に出すファイル 1 つ（場所・名前・種類と大きさの補足）。
pub(crate) struct FileShown {
    pub path: String,
    pub name: String,
    pub note: String,
    /// 押すと再生する動画か。
    pub video: bool,
}

/// 届いた・添えたファイルのカード（押すとファイルの画面で開き、保存もできる）。
pub(crate) fn files_item(title: &str, caption: &str, files: &[FileShown]) -> Value {
    json!({
        "kind": "files",
        "title": title,
        "caption": clip(caption),
        "files": files
            .iter()
            .map(|file| json!({ "path": file.path, "name": file.name, "note": file.note, "video": file.video }))
            .collect::<Vec<_>>(),
    })
}

pub(crate) fn mention_item(header: &str, text: &str) -> Value {
    json!({ "kind": "mention", "header": header, "text": clip(text) })
}

/// スマホの頼みの種類: ツールの行の中身（入力・差分・出力。tanacode のツールのカードを開いたときに当たる）。
pub(crate) const TOOL_DETAIL_CALL: &str = "tool_detail";

/// ツールの行の様子（スマホへは `id` の字で出す）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolLineState {
    Running,
    Done,
    Failed,
}

impl ToolLineState {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// ツールの 1 行（スマホへ出す形の元）。
pub(crate) struct ToolLine<'a> {
    /// ツールの呼び出しの ID（中身を頼むときの印）。
    pub id: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub state: ToolLineState,
    /// 読んだ・書いたファイル（`tools::file_of`）。
    pub file: Option<&'a str>,
    /// 書いたときの差分。
    pub patch: Option<&'a Arc<crate::diff::Patch>>,
    /// もとの引数（入力の正本。入力を見せない行は空）。
    pub arguments: &'a Arc<crate::tools::KeptArguments>,
    /// 出力。
    pub output: &'a Arc<str>,
}

/// スマホが開けるツールの行の中身（Mac の会話と共有で持ち、作り直しても中身は写さない）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolShown {
    /// ツールの名前（入力の見せ方と、見出しを「プロンプト」にするかを決める）。
    pub name: String,
    /// もとの引数。入力を見せない行（引数が空）は `None`。見せ方は開いたときにだけ作る。
    pub arguments: Option<Arc<crate::tools::KeptArguments>>,
    /// 出力。ファイルを扱うツールが済んだときは出さない（ファイルを開いて見る。tanacode と同じ）。
    pub output: Option<Arc<str>>,
    pub failed: bool,
    pub patch: Option<Arc<crate::diff::Patch>>,
}

/// ツールの行。行を押すとファイルを開き（書いたものは最初に変わった行 `line` へ）、中身のある行（`detail`）は
/// 入力・差分・出力を開ける（tanacode のツールのカードと同じ）。中身は押し出さず、スマホが開いたときに
/// `TOOL_DETAIL_CALL` で引く。そのために、出した行の中身を `shown` に、行ごとに重ならない印（`row_key`。会話の中の
/// まとまりの位置 `at` と、まとまりの中の行の位置）で入れ、行にもその印（`key`）を付ける。呼び出しの ID が
/// 1 つの会話で重なっても、押した行の中身が出る。
pub(crate) fn tools_item(
    rows: &[ToolLine],
    at: usize,
    shown: &mut HashMap<String, ToolShown>,
) -> Value {
    let skip = rows.len().saturating_sub(MAX_TOOL_ROWS);
    let lines: Vec<Value> = rows[skip..]
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let key = row_key(at, skip + index);
            let failed = row.state == ToolLineState::Failed;
            let detail = ToolShown {
                name: row.name.to_owned(),
                arguments: (!row.arguments.text.is_empty()).then(|| Arc::clone(row.arguments)),
                output: (!row.output.is_empty() && (failed || row.file.is_none()))
                    .then(|| Arc::clone(row.output)),
                failed,
                patch: row.patch.filter(|patch| !patch.lines.is_empty()).cloned(),
            };
            let has_detail =
                detail.arguments.is_some() || detail.output.is_some() || detail.patch.is_some();
            if has_detail {
                shown.insert(key.clone(), detail);
            }
            json!({
                "id": row.id,
                "key": key,
                "name": row.name,
                "summary": clip(row.summary),
                "state": row.state.id(),
                "file": row.file,
                "line": row.patch.and_then(|patch| patch.first_changed_line()),
                "detail": has_detail,
            })
        })
        .collect();
    json!({ "kind": "tools", "count": rows.len(), "rows": lines })
}

/// ツールの行の、1 つの会話の中で重ならない印（会話の中のまとまりの位置 `at` と、まとまりの中の行の位置）。
pub(crate) fn row_key(at: usize, index: usize) -> String {
    format!("{at}/{index}")
}

/// スマホが開いたツールの行の中身（`TOOL_DETAIL_CALL`。`agent` の会話の、印 `row`（`row_key`）の行のもの）。
/// 入力（行に持たせたもとの引数から、このときにだけ見せ方 `tools::input_detail_of` を作る。tanacode と同じ
/// `tools::MAX_INPUT_CHARS` 字まで）・出力（Mac のカードと同じ `tools::MAX_CARD_OUTPUT_CHARS`
/// 字まで）と、それぞれの省いた字の数（`input_omitted`・`output_omitted`。スマホが改行のあとに「…（N 文字省略）」を
/// 足す）・入力がプロンプトか・失敗したか・差分（git の差分と同じ形 `diff::Patch::remote_value`）を返し、無いものは null。
/// 今の会話に出していない行は `NotFound`。
pub(crate) fn tool_detail(
    current: &Snapshot,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_contents::Failure;
    let (Some(agent), Some(row)) = (message["agent"].as_str(), message["row"].as_str()) else {
        return Err(Failure::BadRequest);
    };
    let shown = current
        .tools
        .get(agent)
        .and_then(|tools| tools.get(row))
        .ok_or(Failure::NotFound)?;
    use crate::tools::{MAX_CARD_OUTPUT_CHARS, MAX_INPUT_CHARS, clip_shown};
    // 見せ方はここでだけ作る。保存のときに切った字の数（`KeptArguments::omitted`）も、省いた字の数に足す
    let detail = shown.arguments.as_deref().and_then(|arguments| {
        let detail = crate::tools::input_detail_of(&shown.name, &arguments.text);
        (!detail.is_empty()).then_some((detail, arguments.omitted))
    });
    let input = detail.as_ref().map(|(detail, kept_omitted)| {
        let (kept, omitted) = clip_shown(detail, MAX_INPUT_CHARS);
        (kept, omitted + kept_omitted)
    });
    let output = shown
        .output
        .as_deref()
        .map(|output| clip_shown(output, MAX_CARD_OUTPUT_CHARS));
    Ok(json!({
        "input": input.map(|(kept, _)| kept),
        "input_omitted": input.map_or(0, |(_, omitted)| omitted),
        // 子エージェントへ渡した中身は「プロンプト」の見出し（tanacode の Agent・Task と同じ）
        "prompt": crate::tools::kind_of(&shown.name) == crate::tools::ToolKind::Delegate,
        "output": output.map(|(kept, _)| kept),
        "output_omitted": output.map_or(0, |(_, omitted)| omitted),
        "failed": shown.failed,
        "diff": shown.patch.as_deref().map(crate::diff::Patch::remote_value),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 届いた伝文を頼みにする() {
        assert_eq!(
            parse_command(&json!({"type": "send", "agent": "a1", "text": "  直して  "})),
            Some(Command::Send(PhoneRequest {
                agent: "a1".into(),
                text: "直して".into(),
                ..Default::default()
            }))
        );
        // ファイルだけでも送れる。送る前の名前でない物が混じれば受けない
        let with = |files: Value| {
            parse_request(&json!({"agent": "a1", "text": "", "files": files, "token": "t1"}))
        };
        assert_eq!(
            with(json!(["draft-1~a.pdf"])),
            Some(PhoneRequest {
                agent: "a1".into(),
                files: vec![PhoneFile {
                    stored: "draft-1~a.pdf".into(),
                    opened: None,
                }],
                token: Some("t1".into()),
                ..Default::default()
            })
        );
        // 返事を待たない前の形では、ファイルを添えた物を受けない（失敗を知らせられない）
        assert_eq!(
            parse_command(
                &json!({"type": "send", "agent": "a1", "text": "", "files": ["draft-1~a.pdf"]})
            ),
            None
        );
        // 印は決まった長さまで
        for token in [json!(""), json!(1), json!("x".repeat(MAX_TOKEN + 1))] {
            let message = json!({"agent": "a1", "text": "a", "token": token});
            assert_eq!(parse_request(&message), None);
        }
        // 同じ写しを 2 つ並べた物は受けない。数では断らない
        assert_eq!(with(json!(["draft-1~a.pdf", "draft-1~a.pdf"])), None);
        let many: Vec<String> = (0..50)
            .map(|index| format!("draft-{index}~a.pdf"))
            .collect();
        assert_eq!(with(json!(many)).unwrap().files.len(), 50);
        assert_eq!(with(json!(["draft-1~a.pdf", "post-1~a.pdf"])), None);
        assert_eq!(with(json!(["../draft-1~a.pdf"])), None);
        assert_eq!(with(json!([])), None);
        assert_eq!(
            parse_command(&json!({"type": "send", "agent": "a1", "text": "   "})),
            None
        );
        assert_eq!(
            parse_command(
                &json!({"type": "permission", "agent": "a1", "id": "x", "reply": "session"})
            ),
            Some(Command::Permission {
                agent: "a1".into(),
                id: "x".into(),
                reply: PermissionReply::AllowForSession
            })
        );
        assert_eq!(
            parse_command(
                &json!({"type": "permission", "agent": "a1", "id": "x", "reply": "always"})
            ),
            None
        );
        assert_eq!(
            parse_command(&json!({"type": "question", "agent": "a1", "id": "q",
                "answers": [{"picked": ["はい"], "text": ""}, {"picked": [], "text": "別の案"}]})),
            Some(Command::Question {
                agent: "a1".into(),
                id: "q".into(),
                answers: Some(vec![
                    QuestionDraft {
                        picked: vec!["はい".into()],
                        text: String::new()
                    },
                    QuestionDraft {
                        picked: vec![],
                        text: "別の案".into()
                    },
                ])
            })
        );
        assert_eq!(
            parse_command(&json!({"type": "question", "agent": "a1", "id": "q", "answers": null})),
            Some(Command::Question {
                agent: "a1".into(),
                id: "q".into(),
                answers: None
            })
        );
        assert_eq!(parse_command(&json!({"type": "send", "text": "x"})), None);
        assert_eq!(parse_command(&json!({"type": "run", "agent": "a1"})), None);
    }

    #[test]
    fn ツールの行を出し切れないときは_出した行の中身だけを控え_外の行の中身は返さない() {
        let patch = Arc::new(crate::diff::unified("a\n", "b\n"));
        // 書くツールは引数を持たない
        let arguments = Arc::new(crate::tools::KeptArguments::default());
        let output: Arc<str> = Arc::from("書きました");
        let ids: Vec<String> = (0..MAX_TOOL_ROWS + 1).map(|n| format!("t{n}")).collect();
        let rows: Vec<ToolLine> = ids
            .iter()
            .map(|id| ToolLine {
                id,
                name: "edit_workspace_file",
                summary: "a.txt",
                state: ToolLineState::Done,
                file: Some("a.txt"),
                patch: Some(&patch),
                arguments: &arguments,
                output: &output,
            })
            .collect();
        let mut patches = HashMap::new();
        let item = tools_item(&rows, 7, &mut patches);
        // 出すのは終わりから MAX_TOOL_ROWS 行。いちばん古い t0（まとまり 7 の 0 行目）は出さない
        assert_eq!(item["count"], MAX_TOOL_ROWS + 1);
        let shown: Vec<(&str, &str)> = item["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (row["id"].as_str().unwrap(), row["key"].as_str().unwrap()))
            .collect();
        assert_eq!(shown.len(), MAX_TOOL_ROWS);
        assert!(!shown.iter().any(|(id, _)| *id == "t0"));
        // 行の印は、まとまりの位置と、まとまりの中の行の位置（出さなかった行も数える）
        assert_eq!(shown[0], ("t1", "7/1"));
        assert_eq!(patches.len(), MAX_TOOL_ROWS);
        assert!(!patches.contains_key(&row_key(7, 0)));
        let snapshot = Snapshot {
            tools: [("a1".to_owned(), patches)].into_iter().collect(),
            ..Default::default()
        };
        let ask = |row: &str| tool_detail(&snapshot, &json!({ "agent": "a1", "row": row }));
        assert_eq!(
            ask(&row_key(7, 0)),
            Err(crate::remote_contents::Failure::NotFound)
        );
        // 済んだファイルのツールは出力を出さない（ファイルを開いて見る）。入力が空なら null
        assert_eq!(
            ask(&row_key(7, MAX_TOOL_ROWS)),
            Ok(json!({
                "input": null, "input_omitted": 0, "prompt": false,
                "output": null, "output_omitted": 0, "failed": false, "diff": patch.remote_value(),
            }))
        );
    }

    #[test]
    fn ツールの行の中身は入力と出力と失敗を返し_入力と出力は上限で切って省いた字の数を返す() {
        use ToolLineState::{Done, Failed, Running};
        let none: Option<&Arc<crate::diff::Patch>> = None;
        // 行に持たせるのは、もとの引数（`KeptArguments`。長い字の値は保存のときに切り、切った数を持つ）
        let kept = |name: &str, args: Value| Arc::new(crate::tools::KeptArguments::of(name, &args));
        let input = kept(
            "run_command",
            json!({ "description": "試す", "command": "cargo test" }),
        );
        let long: Arc<str> = Arc::from("x".repeat(crate::tools::MAX_CARD_OUTPUT_CHARS + 10));
        let prompt = kept(
            crate::tools::DELEGATE_TOOL,
            json!({ "connectionId": "c", "model": "m", "task": "あ".repeat(crate::tools::MAX_INPUT_CHARS + 3) }),
        );
        let no_arguments = Arc::new(crate::tools::KeptArguments::default());
        let empty: Arc<str> = Arc::from("");
        let failed: Arc<str> = Arc::from("見つかりません");
        let line = |id, name, state, file, arguments, output| ToolLine {
            id,
            name,
            summary: "",
            state,
            file,
            patch: none,
            arguments,
            output,
        };
        let rows = [
            line("run", "run_command", Done, None, &input, &long),
            line(
                "read-ok",
                "read_workspace_file",
                Done,
                Some("a.txt"),
                &no_arguments,
                &long,
            ),
            line(
                "read-ng",
                "read_workspace_file",
                Failed,
                Some("a.txt"),
                &no_arguments,
                &failed,
            ),
            line("going", "run_command", Running, None, &no_arguments, &empty),
            line(
                "child",
                crate::tools::DELEGATE_TOOL,
                Running,
                None,
                &prompt,
                &empty,
            ),
        ];
        let mut shown = HashMap::new();
        let item = tools_item(&rows, 0, &mut shown);
        let details: Vec<bool> = item["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["detail"].as_bool().unwrap())
            .collect();
        // 済んだファイルのツールで入力も無ければ、開ける中身は無い（行を押すとファイルを開く）
        assert_eq!(details, [true, false, true, false, true]);
        // 様子は id の字で出す
        assert_eq!(item["rows"][2]["state"], "failed");
        // 出力も引数も Mac の会話と同じものを共有して持つ（見せ方はまだ作らない）
        let run = row_key(0, 0);
        assert!(Arc::ptr_eq(shown[&run].arguments.as_ref().unwrap(), &input));
        assert!(Arc::ptr_eq(shown[&run].output.as_ref().unwrap(), &long));
        let snapshot = Snapshot {
            tools: [("a1".to_owned(), shown)].into_iter().collect(),
            ..Default::default()
        };
        let ask = |index: usize| {
            tool_detail(
                &snapshot,
                &json!({ "agent": "a1", "row": row_key(0, index) }),
            )
            .unwrap()
        };
        // 出力は Mac のカードと同じ字の数まで切り、省いた字の数を返す（スマホが「…（N 文字省略）」を足す）
        assert_eq!(
            ask(0),
            json!({
                "input": "# 試す\ncargo test", "input_omitted": 0, "prompt": false,
                "output": "x".repeat(crate::tools::MAX_CARD_OUTPUT_CHARS), "output_omitted": 10,
                "failed": false, "diff": null,
            })
        );
        // 失敗したファイルのツールは、理由を出す
        let failed = ask(2);
        assert_eq!(failed["output"], "見つかりません");
        assert_eq!(failed["failed"], true);
        // 子エージェントへの委譲は「プロンプト」の見出しで、入力は tanacode と同じ字の数まで（保存のときに切った分を数える）
        let child = ask(4);
        assert_eq!(child["prompt"], true);
        assert_eq!(child["input"], "あ".repeat(crate::tools::MAX_INPUT_CHARS));
        assert_eq!(child["input_omitted"], 3);
        assert_eq!(
            tool_detail(&snapshot, &json!({ "agent": "a1" })),
            Err(crate::remote_contents::Failure::BadRequest)
        );
    }

    #[test]
    fn 会話の差分は_変わった件と増えた件だけを_伸びた文は伸びた分だけを入れる() {
        let head = json!({ "key": "a1", "busy": true });
        let say = |text: &str| json!({ "kind": "assistant", "label": "A", "text": text });
        let user = |text: &str| json!({ "kind": "user", "text": text });
        let sent = Conversation::new(&head, 3, &[user("頼み"), say("はじ")]);
        // 同じなら送らない
        assert_eq!(sent.patch(&sent.clone()), None);
        // 返している途中の返事は、伸びた分だけ
        let grown = Conversation::new(&head, 3, &[user("頼み"), say("はじめます")]);
        assert_eq!(
            grown.patch(&sent),
            Some(Some(json!({
                "omitted": 3, "count": 2,
                "items": [{ "at": 4, "append": "めます" }],
            })))
        );
        // 件が増えた・件の外（作業中）が変わった
        let added = Conversation::new(
            &json!({ "key": "a1", "busy": false }),
            3,
            &[user("頼み"), say("はじめます"), user("次")],
        );
        assert_eq!(
            added.patch(&grown),
            Some(Some(json!({
                "omitted": 3, "count": 3,
                "items": [{ "at": 5, "item": user("次") }],
                "head": { "key": "a1", "busy": false },
            })))
        );
        // 文が伸びたのでなく直った件は、件ごと送る（ほかの欄が変わったときも）
        let edited = Conversation::new(&head, 3, &[user("頼み"), say("やり直し")]);
        assert_eq!(
            edited.patch(&grown),
            Some(Some(json!({
                "omitted": 3, "count": 2,
                "items": [{ "at": 4, "item": say("やり直し") }],
            })))
        );
        // 窓がずれた（古い件が抜けて、省いた数が増えた）: 残る件は送らず、増えた件だけ
        let slid = Conversation::new(&head, 4, &[say("はじめます"), user("次")]);
        assert_eq!(
            slid.patch(&grown),
            Some(Some(json!({
                "omitted": 4, "count": 2,
                "items": [{ "at": 5, "item": user("次") }],
            })))
        );
        // 消えた件は送らない（窓の件の数が減る）
        let removed = Conversation::new(&head, 3, &[user("頼み")]);
        assert_eq!(
            removed.patch(&grown),
            Some(Some(json!({ "omitted": 3, "count": 1, "items": [] })))
        );
        // 多くが変わった（縮めたなど）なら、全部を送る方が軽い
        let rewritten = Conversation::new(&head, 0, &[user("a"), user("b"), user("c")]);
        assert_eq!(rewritten.patch(&grown), Some(None));
        // 全部の JSON は件の外の欄に、省いた数と件を足した物
        let full: Value = serde_json::from_str(&grown.full()).unwrap();
        assert_eq!(
            full,
            json!({ "key": "a1", "busy": true, "omitted": 3, "items": [user("頼み"), say("はじめます")] })
        );
        assert_eq!(Conversation::parse(&grown.full()), grown);
    }

    #[test]
    fn 長い文は切る() {
        let long = "あ".repeat(MAX_TEXT + 10);
        let clipped = clip(&long);
        assert_eq!(clipped.chars().count(), MAX_TEXT + 1);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip("短い"), "短い");
    }

    #[test]
    fn 同じ中身なら出し直さない() {
        let app = AppSide::default();
        let mut receiver = app.link().snapshot;
        receiver.mark_unchanged();
        let snapshot = Snapshot {
            list: Arc::from("{}"),
            ..Default::default()
        };
        app.publish(snapshot.clone());
        assert!(receiver.has_changed().unwrap());
        receiver.mark_unchanged();
        app.publish(snapshot);
        assert!(!receiver.has_changed().unwrap());
    }

    #[test]
    fn 場所の鍵は読んで元に戻り_形の違う鍵は断る() {
        for key in [
            "channel:c1",
            "thread:c1:p1",
            "view:threads",
            "view:inbox",
            "view:later",
            "search:画面: 直し",
        ] {
            assert_eq!(PhonePlace::parse(key).unwrap().key(), key);
        }
        for key in [
            "",
            "a1",
            "channel:",
            "thread:c1",
            "thread:c1:",
            "view:other",
            "channel:../x",
            "search:",
            "search: x",
        ] {
            assert_eq!(PhonePlace::parse(key), None, "{key}");
        }
    }

    #[test]
    fn 投稿への操作は_場所と投稿と中身が揃った物だけを受ける() {
        let parse = |kind: &str, more: Value| {
            let mut message = more;
            message["kind"] = json!(kind);
            message["agent"] = json!("channel:c1");
            message["post"] = json!("p1");
            parse_post_request(&message).map(|request| request.deed)
        };
        assert_eq!(parse("post_delete", json!({})), Some(PostDeed::Delete));
        assert_eq!(
            parse("post_edit", json!({ "text": " 直した " })),
            Some(PostDeed::Edit {
                text: "直した".to_owned()
            })
        );
        for (kind, more) in [
            ("post_edit", json!({ "text": "  " })),
            ("post_react", json!({ "stamp": "LGTM" })),
            ("post_react", json!({ "on": true })),
            ("post_permission", json!({ "card": "x", "reply": "always" })),
            // カードの印を頼みの番号の欄（`id`）で送ると、待ち受けが捨てるので、受けない
            ("post_permission", json!({ "id": "x", "reply": "allow" })),
            ("post_other", json!({})),
        ] {
            assert_eq!(parse(kind, more), None, "{kind}");
        }
        // 集めた一覧とエージェントの会話には、投稿が無い
        for agent in ["view:threads", "a1"] {
            let message = json!({ "kind": "post_delete", "agent": agent, "post": "p1" });
            assert_eq!(parse_post_request(&message), None);
        }
    }

    #[test]
    fn 人を待つ頼みへの答えは_形の合う物だけを受ける() {
        let parse = |message: Value| parse_ask_request(&message).map(|request| request.deed);
        let browser = |more: Value| {
            let mut message = more;
            message["kind"] = json!("ask_browser");
            message["agent"] = json!("a1");
            message["card"] = json!("7");
            message
        };
        assert_eq!(
            parse(browser(json!({ "done": false, "reason": " 鍵が無い " }))),
            Some(AskDeed::Browser {
                done: false,
                reason: "鍵が無い".to_owned()
            })
        );
        let elicitation = json!({
            "kind": "ask_elicitation", "agent": "a1", "card": "e", "reply": "send", "values": ["a", true, ["b"]],
        });
        assert_eq!(
            parse(elicitation),
            Some(AskDeed::Elicitation(ElicitationReply::Send(vec![
                json!("a"),
                json!(true),
                json!(["b"])
            ])))
        );
        // 確認と質問への回答
        let ask = |kind: &str, mut message: Value| {
            message["kind"] = json!(kind);
            message["agent"] = json!("a1");
            message["card"] = json!("p");
            message
        };
        assert_eq!(
            parse(ask("ask_permission", json!({ "reply": "allow" }))),
            Some(AskDeed::Permission {
                reply: PermissionReply::Allow,
                whole: false
            })
        );
        // 全文を出したかは、真のときだけ受ける
        for (whole, expected) in [(json!(true), true), (json!("true"), false)] {
            assert_eq!(
                parse(ask(
                    "ask_permission",
                    json!({ "reply": "allow", "whole": whole })
                )),
                Some(AskDeed::Permission {
                    reply: PermissionReply::Allow,
                    whole: expected
                })
            );
        }
        assert_eq!(
            parse(ask("ask_text", json!({}))),
            Some(AskDeed::PermissionText)
        );
        assert_eq!(
            parse(ask("ask_question", json!({ "answers": null }))),
            Some(AskDeed::Question(None))
        );
        for bad in [
            ask("ask_permission", json!({ "reply": "always" })),
            ask("ask_permission", json!({})),
            ask("ask_question", json!({ "answers": "はい" })),
            browser(json!({})),
            browser(json!({ "done": false, "reason": "あ".repeat(MAX_REQUEST + 1) })),
            json!({ "kind": "ask_browser", "agent": "a1", "done": true }),
            json!({ "kind": "ask_browser", "agent": "", "card": "7", "done": true }),
            json!({ "kind": "ask_elicitation", "agent": "a1", "card": "e", "reply": "send" }),
            json!({ "kind": "ask_elicitation", "agent": "a1", "card": "e", "reply": "open" }),
            json!({ "kind": "ask_login", "agent": "a1", "card": "e" }),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
        // 確認を断るときの理由は、書いてあれば添える
        let deny = |reason: Value| {
            let message = json!({ "type": "permission", "agent": "a1", "id": "x", "reply": "deny", "reason": reason });
            parse_command(&message)
        };
        assert!(matches!(
            deny(json!("本番なので")),
            Some(Command::Permission { reply: PermissionReply::Deny(Some(reason)), .. }) if reason == "本番なので"
        ));
        for none in [Value::Null, json!("  ")] {
            assert!(matches!(
                deny(none),
                Some(Command::Permission {
                    reply: PermissionReply::Deny(None),
                    ..
                })
            ));
        }
    }

    #[test]
    fn チャンネルの操作の依頼は_形の合う物だけを受ける() {
        let parse = |message: Value| parse_channel_request(&message).map(|request| request.deed);
        let create = |members: Value| json!({ "kind": "channel_create", "name": "app", "folder": "/Users/a/app", "master": "d-1", "members": members });
        assert_eq!(
            parse(create(json!([{ "definition": "d-2", "count": 2 }]))),
            Some(ChannelDeed::Create(ChannelDraft {
                name: "app".to_owned(),
                folder: "/Users/a/app".to_owned(),
                folders: Vec::new(),
                master: "d-1".to_owned(),
                members: vec![("d-2".to_owned(), 2)],
            }))
        );
        assert_eq!(
            parse(json!({ "kind": "channel_open", "channel": null })),
            Some(ChannelDeed::Open { channel: None })
        );
        // 2 つ目以降の作業フォルダは、項目が無ければ（以前の画面）変えない。
        let save = |folders: Value| {
            let mut message =
                json!({ "kind": "channel_save", "channel": "c1", "name": "a", "folder": "/a" });
            if !folders.is_null() {
                message["folders"] = folders;
            }
            match parse(message) {
                Some(ChannelDeed::Save { folders, .. }) => folders,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(save(Value::Null), None);
        assert_eq!(save(json!(["/b"])), Some(vec!["/b".to_owned()]));
        for bad in [
            create(json!([{ "definition": "d-2", "count": 51 }])),
            create(json!([{ "definition": "../d", "count": 1 }])),
            create(json!([{ "definition": "d-2", "count": -1 }])),
            json!({ "kind": "channel_save", "channel": "c1", "name": "a", "folder": "" }),
            json!({ "kind": "channel_save", "channel": "c1", "name": "a", "folder": "/a", "folders": [""] }),
            json!({ "kind": "channel_save", "channel": "c1", "name": "a", "folder": "/a", "folders": "/b" }),
            json!({ "kind": "channel_hears_all", "channel": "c1" }),
            json!({ "kind": "channel_archive" }),
            json!({ "kind": "channel_delete", "channel": "c1" }),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
    }

    #[test]
    fn チャンネルのメンバーの頼みを読み_形の違う物は断る() {
        let parse = |message: Value| parse_member_request(&message);
        let choices = parse(json!({ "kind": "member_choices", "agent": "channel:c1" })).unwrap();
        assert_eq!(
            (choices.channel.as_str(), &choices.deed),
            ("c1", &MemberDeed::Choices)
        );
        let add = json!({ "kind": "member_add", "agent": "thread:c1:p1", "definition": "d-1" });
        assert_eq!(
            parse(add).unwrap().deed,
            MemberDeed::Add(MemberSource::Definition("d-1".to_owned()))
        );
        let file = json!({ "kind": "member_add", "agent": "channel:c1", "persona": "a:b" });
        assert_eq!(
            parse(file).unwrap().deed,
            MemberDeed::Add(MemberSource::Persona("a:b".to_owned()))
        );
        for bad in [
            json!({ "kind": "member_add", "agent": "channel:c1" }),
            json!({ "kind": "member_add", "agent": "channel:c1", "definition": "../d" }),
            json!({ "kind": "member_add", "agent": "channel:c1", "definition": "d", "persona": "p" }),
            json!({ "kind": "member_add", "agent": "channel:c1", "persona": "" }),
            json!({ "kind": "member_add", "agent": "a1", "definition": "d-1" }),
            json!({ "kind": "member_choices", "agent": "view:inbox" }),
            json!({ "kind": "member_nope", "agent": "channel:c1" }),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
    }

    #[test]
    fn エージェント定義の頼みは_形の合う物だけを受ける() {
        let parse = |message: Value| parse_definition_request(&message).map(|request| request.deed);
        let draft = json!({
            "kind": "def_save", "agent": null, "definition": "d-1", "version": null, "name": "reviewer",
            "icon": "template:3", "prompt": "", "connection": "claude", "model": "opus",
            "effort": null, "context_size": 200_000,
        });
        assert!(matches!(
            parse(draft.clone()),
            Some(DefinitionDeed::Save(DefinitionDraft {
                version: None,
                context_size: Some(200_000),
                ..
            }))
        ));
        assert_eq!(
            parse(json!({ "kind": "def_list" })),
            Some(DefinitionDeed::List)
        );
        assert_eq!(
            parse(json!({ "kind": "def_open", "definition": null })),
            Some(DefinitionDeed::Open { id: None })
        );
        assert_eq!(
            parse(json!({ "kind": "def_delete", "definition": "d-1" })),
            Some(DefinitionDeed::Delete {
                id: "d-1".to_owned()
            })
        );
        assert_eq!(
            parse(json!({ "kind": "def_models", "connection": "claude" })),
            Some(DefinitionDeed::Models {
                connection: "claude".to_owned(),
                reload: false
            })
        );
        for bad in [
            json!({ "kind": "def_delete" }),
            json!({ "kind": "def_delete", "definition": "../a" }),
            json!({ "kind": "def_nai", "definition": "d-1" }),
            json!({ "kind": "def_open", "definition": "../d" }),
            json!({ "kind": "def_models", "connection": null }),
        ] {
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
        for (key, value) in [
            ("definition", json!(null)),
            ("name", json!(3)),
            ("name", json!("a".repeat(MAX_DEFINITION_FIELD + 1))),
            ("prompt", json!(null)),
            ("model", json!("")),
            ("icon", json!(["template:3"])),
            ("context_size", json!(-1)),
            ("context_size", json!("200000")),
        ] {
            let mut bad = draft.clone();
            bad[key] = value;
            assert_eq!(parse(bad.clone()), None, "{bad}");
        }
    }

    #[test]
    fn 出す投稿の数は_開いている画面の頼みのうち多い方で_上限を超えない() {
        let app = AppSide::default();
        let viewing = app.link().viewing;
        assert_eq!(app.depth("channel:c1"), FIRST_POSTS);
        for (connection, depth) in [(1, 120), (2, 80)] {
            viewing.update(connection, |seen| {
                seen.agent = Some("channel:c1".to_owned());
                seen.depth = depth;
            });
        }
        assert_eq!(app.depth("channel:c1"), 120);
        assert_eq!(app.depth("channel:c2"), FIRST_POSTS);
        viewing.update(1, |seen| seen.depth = usize::MAX);
        assert_eq!(app.depth("channel:c1"), MAX_POSTS);
    }
}
