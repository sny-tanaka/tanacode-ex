//! 依頼とツールの結果が、モデルに実際に渡ったかの控え。
//!
//! 会話（`Message` の列）に入れただけでは、モデルに渡ったとは言えません（CLI を起こす途中で止めた・つながらなかった、など）。
//! 渡ったと分かる所は接続ごとに違うので、アダプターがこの控えに知らせ、共通の Runtime と画面はその結果だけを見ます。
//!
//! - モデルが答え始めたら（[`Handover::answering`]）、依頼と、それまでに会話に入ったツールの結果は渡った。入っていた投稿に
//!   既読を付け、渡し終えた分を控えから外す（途中で圧縮が入っても、同じ文をもう一度渡さない）。
//! - 会話を丸ごと送る接続（API）は、応答が始まった後でも、会話が長すぎると断ることがある。そのときは会話を作り直すので、
//!   消えると取り戻せない物（前の依頼までに渡らなかった文、ツールで読んだ投稿の既読、知らせ）は、応答を最後まで
//!   読めたら（[`Handover::read_through`]）届いたとする。途中で止めたか失敗しても、作り直さなければ会話に全部残るので、
//!   作業の終わりに届いたとする。
//! - 例外は 1 つだけ。CLI が依頼を受け取り、答え始める前に人が止めて、CLI がターンを自分で終えたときも、渡ったとする
//!   （文が CLI の会話に残り、次の依頼で必ず読まれるため）。
//! - それより前に終わった依頼は [`Undelivered`] として残し、次の依頼で渡す。Provider 側の会話を続けるときは、抜けた
//!   分だけを依頼の前に添える（会話の写しから始め直すと、長い会話を毎回送り直すことになるため）。
//! - いつまでも持ち越すのは、人が止めた・つながらない・未ログイン（401）・混雑と利用枠（429・529）のときだけ。ほかの失敗まで
//!   持ち越すと、中身のせいで断られた物で次の依頼も断られ続ける。わけはアダプターが型（[`Cause`]）で返し、ここでは誤りの文の字を見ない。
//! - ツールの結果に添えた、終わったコマンドの知らせも、モデルが次に発言するまでは「渡す途中」として持つ。その前に終わり、
//!   どちらの会話にも残っていなければ、届いていないことに戻す。残ったか分からないときも戻す（失うより二重に届くほうを選ぶ）。
//! - 文が会話のどこにあるかは、字ではなく `Message` の位置（[`Undelivered::at`]）で持つ。

use crate::attachment::Image;
use crate::background::Notice;
use crate::channel::PART_KEY;
use crate::part::Part;
use crate::runtime::{Message, UiEvent, UiSender};
use crate::steer::News;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// 依頼の前に添える文（会話の写しと、前に渡らなかった文を合わせた物）の字の数の上限。
pub(crate) const CARRY_LIMIT: usize = 120_000;
/// わけを見分けられない失敗が、同じ控えを添えてこの回数続いたら、控えを捨てる。
const MAX_UNKNOWN_FAILURES: u32 = 2;
/// 控えに持つ依頼の数の上限。超えたら古い物から外す。
const MAX_ITEMS: usize = 20;

/// 依頼が失敗したわけ（アダプターが見分ける。`provider::cause_of`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// 依頼の中身のせいで断られた（形・大きさ・読めない画像など）。同じ物を送り直しても断られる。
    Content,
    /// 依頼の中身のうち、会話がコンテキストの大きさを超えたと接続先が知らせた。会話を減らすまで断られる。控えの扱いは
    /// `Content` と同じ。
    ContextFull,
    /// 中身に関わらないと分かる失敗（応答が無かった・401・429 と利用枠・529）。何度でも持ち越す。
    Elsewhere,
    /// 中身に関わらない見込みが高いが、言い切れない（サーバーの不調・途中の切断・支払い）。会話を減らしても直らないとみなす。
    /// 画像を読めないモデルを 5xx で断る接続先もあるので、控えの扱いは `Unknown` と同じ。
    LikelyElsewhere,
    /// どちらか見分けられない（ほかの番号・わけの分からない失敗）。
    Unknown,
}

impl Cause {
    /// 待つかログインし直せば直る見込みで、会話を減らしても直らない失敗か。
    pub(crate) fn outside_conversation(self) -> bool {
        matches!(self, Self::Elsewhere | Self::LikelyElsewhere)
    }
}

/// 依頼の終わり方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Provider がターンを自分で終えた（受け取った依頼は、Provider 側の会話に残っている）。
    Settled,
    /// 途中で手放した（人が止めた・区切りで止めた）。
    Stopped,
    Failed(Cause),
}

/// モデルに本文が渡った、1 つのチャンネルの投稿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PostsRead {
    /// チャンネルの ID。
    pub channel: String,
    /// 投稿の ID（人の投稿のほかに、エージェントの投稿も入る）。
    pub posts: Vec<String>,
}

/// ツールの結果に全文を出した投稿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShownPost {
    /// チャンネルの ID。
    pub channel: String,
    pub id: String,
    /// 結果に書いた本文の形（`quoted`）。
    pub body: String,
}

/// ツールの結果（`tools::ToolResult`）に添える、全文を出した投稿の並び。ほとんどの結果には無いので、箱に入れて
/// 結果の大きさを抑えます。
pub(crate) struct ShownPosts(pub Vec<ShownPost>);

/// エージェントに渡す文に投稿の本文を書く形（1 行ずつ `> ` を付ける）。
pub(crate) fn quoted(text: &str) -> String {
    text.lines().map(|line| format!("> {line}\n")).collect()
}

/// `text` に、投稿 `id` の全文（見出しの行 `[ID] 書いた人` と、続く本文 `body`）が入っているか。「もう会話にある」投稿と、
/// ツールで読んだ投稿の両方をここで決めます。途中で切れた物は、全文を読んでいないので入りません。
pub(crate) fn holds_post(text: &str, id: &str, body: &str) -> bool {
    let mark = format!("[{id}]");
    text.match_indices(&mark).any(|(at, _)| {
        let rest = text[at..].split_once('\n').map_or("", |(_, rest)| rest);
        rest.starts_with(body.trim_end())
    })
}

/// 接続に渡らないまま終わった依頼。次の依頼で渡す。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Undelivered {
    /// 依頼の文。
    pub prompt: String,
    /// 人に見せる、依頼の短い文（渡すのをやめたと知らせるとき）。
    pub label: String,
    /// 依頼に入っていた投稿（投稿の依頼でなければ `None`）。
    pub posts: Option<PostsRead>,
    /// 依頼に添えた画像の、置き場（`post_images/`）のファイルの名前。投稿の画像か、エージェントとの会話の添付を指し、この
    /// 控えのための写しは作らない。
    pub images: Vec<String>,
    /// 文が入っている、会話（`Message` の列）の中の位置。会話に無ければ（圧縮で消えたなど）`None`。
    pub at: Option<usize>,
    /// この控えを添えた依頼が、わけの分からない失敗をした回数。
    pub failures: u32,
    /// `prompt` に入れる、引用した投稿（位置の順）。依頼が動いている間だけ開いた形で、控えに残すときは閉じる（`finish`）。
    pub quotes: Vec<Quoted>,
}

impl Undelivered {
    /// 引用 `quotes`（開いた形）の入った文 `whole` を、この依頼の文の中に探して、位置を合わせて持ちます。`whole` は、メモや
    /// 画像の一言などを前後に添えても、そのままの形で依頼の文に入っています。
    pub(crate) fn place_quotes(&mut self, whole: &str, mut quotes: Vec<Quoted>) {
        let Some(start) = self.prompt.find(whole) else {
            return;
        };
        for quote in &mut quotes {
            quote.at += start;
        }
        self.quotes = quotes;
    }

    /// モデルが読んだことになる投稿（全文を入れた引用の、元の投稿も入る）。
    fn read(self) -> Option<PostsRead> {
        let mut read = self.posts?;
        for quote in self.quotes {
            if quote.whole && !read.posts.contains(&quote.post) {
                read.posts.push(quote.post);
            }
        }
        Some(read)
    }
}

/// 前の依頼までに渡らなかった分と、置き場から読み直したその画像。
#[derive(Default)]
pub(crate) struct Carried {
    items: Vec<Undelivered>,
    /// 画像と、置き場の名前（古い順）。
    images: Vec<(String, Image)>,
    /// 中身を読まなかった、`images` より古い画像の置き場の名前（古い順）。ファイルの場所で渡す。
    older: Vec<String>,
    /// 画像の置き場。
    dir: PathBuf,
    /// 元のファイルがもう無い（読めない）画像の数。
    gone: usize,
}

impl Carried {
    #[cfg(test)]
    pub(crate) fn load(items: Vec<Undelivered>, dir: Option<&Path>) -> Self {
        Self::load_newest(items, dir, crate::attachment::MAX_IMAGES)
    }

    /// `dir` は画像の置き場。画面の糸で呼ぶので、中身を読むのは新しい方から `count` 枚までにする（それより古い物は、
    /// どうせ中身では添えないので、名前だけを持つ）。
    pub(crate) fn load_newest(items: Vec<Undelivered>, dir: Option<&Path>, count: usize) -> Self {
        let (mut images, mut older, mut gone) = (Vec::new(), Vec::new(), 0);
        for name in items.iter().flat_map(|item| &item.images).rev() {
            let path = dir
                .filter(|_| crate::post_image::valid_name(name))
                .map(|dir| dir.join(name));
            if images.len() < count {
                match path.and_then(|path| crate::attachment::load(&path).ok()) {
                    Some(image) => images.push((name.clone(), image)),
                    None => gone += 1,
                }
            } else if path.is_some_and(|path| path.is_file()) {
                older.push(name.clone());
            } else {
                gone += 1;
            }
        }
        images.reverse();
        older.reverse();
        Self {
            items,
            images,
            older,
            dir: dir.map(Path::to_path_buf).unwrap_or_default(),
            gone,
        }
    }
}

/// 依頼の終わりに残った物（[`Handover::finish`]）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Left {
    /// 渡らなかった依頼。
    pub items: Vec<Undelivered>,
    /// `items` の最後の依頼に添えた画像のうち、まだどこにも保存されていない物。
    pub unsaved: Vec<Image>,
    /// 断られたので渡すのをやめた依頼の短い文（`Undelivered::label`）。
    pub dropped: Vec<String>,
    /// 控えの上限（`MAX_ITEMS`）を超えたので外した依頼の短い文。
    pub overflowed: Vec<String>,
    /// 外した依頼（`dropped`・`overflowed`）に入っていた投稿の ID。受け箱で待つ依頼からも、`unread` で
    /// 外します。
    pub forgotten: Vec<String>,
}

/// 依頼（文は `prompt`）が渡ればモデルが読んだことになる投稿 `posts` から、会話から外した投稿 `forgotten` を外します。「もう会話に
/// ある」と省いて文に入れなかった投稿は、もう読まれないためです。文に入っている投稿は残します。
pub(crate) fn unread(posts: &mut Vec<String>, prompt: &str, forgotten: &[String]) {
    posts.retain(|id| !forgotten.contains(id) || gives_post(prompt, id));
}

/// メンションの案内に書く、渡した投稿の ID。
pub(crate) fn mention_mark(id: &str) -> String {
    format!("This post's ID is \"{id}\"")
}

/// `text` が投稿 `id` を渡しているか（見出しの `[ID] 書いた人` か、メンションの案内）。返す場所として書いただけの ID は数えません。
fn gives_post(text: &str, id: &str) -> bool {
    listed_post(text, id).is_some() || text.contains(&mention_mark(id))
}

/// `text` のうち、投稿 `id` の見出しの行（`[ID] 書いた人`）と、続く本文（`quoted`）。
fn listed_post<'a>(text: &'a str, id: &str) -> Option<&'a str> {
    let post = &text[text.find(&format!("[{id}] "))?..];
    let mut lines = post.split_inclusive('\n');
    let head = lines.next()?.len();
    let body: usize = lines
        .take_while(|line| line.starts_with("> "))
        .map(str::len)
        .sum();
    Some(&post[..head + body])
}

/// 依頼の文に入れる、引用した投稿。待つ間と控えの間は ID と入れる位置だけを持ち（閉じた形）、依頼を始める直前に、そのときの
/// 元の投稿の中身を文に入れます（開いた形）。だから、待つ間に元を直しても消しても、渡るのは今の中身です。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Quoted {
    /// 元の投稿の ID（依頼の投稿と同じチャンネルの物）。`direct` なら、会話の行の ID。
    pub post: String,
    /// 投稿ではなく、エージェントとの 1 対 1 の会話の行を引用したか。
    pub direct: bool,
    /// スレッドの中の返信に付けた引用か。
    pub in_thread: bool,
    /// 一部だけの引用なら、引用した所（字は持たない）。
    pub part: Option<Part>,
    /// 依頼の文の中の、入れる位置（バイト）。
    pub at: usize,
    /// 文に入れてある中身の長さ（バイト）。閉じた形では 0。
    len: usize,
    /// 入れた中身が、元の投稿の全文か（渡ったら元の投稿にも既読を付ける）。
    whole: bool,
}

impl Quoted {
    pub(crate) fn new(post: String, in_thread: bool, at: usize) -> Self {
        Self {
            post,
            direct: false,
            in_thread,
            part: None,
            at,
            len: 0,
            whole: false,
        }
    }

    /// 引用した所（一部だけの引用でなければ `None`）を付けます。
    pub(crate) fn of_part(mut self, part: Option<Part>) -> Self {
        self.part = part;
        self
    }

    /// エージェントとの 1 対 1 の会話の行 `id` の引用。
    pub(crate) fn entry(id: String, at: usize) -> Self {
        Self {
            direct: true,
            ..Self::new(id, false, at)
        }
    }
}

/// 引用（位置の順）の中身を文に入れます。`show` は、入れる文と、それが元の投稿の全文かを返します。
pub(crate) fn open_quotes(
    prompt: &mut String,
    quotes: &mut [Quoted],
    mut show: impl FnMut(&Quoted) -> (String, bool),
) {
    let mut added = 0;
    for quote in quotes {
        quote.at += added;
        // 保存した位置が文に合わないときは、入れない（文を壊さない）。
        if quote.len > 0 || !prompt.is_char_boundary(quote.at) {
            continue;
        }
        let (text, whole) = show(quote);
        prompt.insert_str(quote.at, &text);
        quote.len = text.len();
        quote.whole = whole;
        added += text.len();
    }
}

/// 文に入れた引用の中身を外し、ID と位置だけの形に戻します。
fn close_quotes(prompt: &mut String, quotes: &mut [Quoted]) {
    let mut removed = 0;
    for quote in quotes {
        quote.at -= removed;
        if quote.len == 0 {
            continue;
        }
        prompt.replace_range(quote.at..quote.at + quote.len, "");
        removed += quote.len;
        quote.len = 0;
        quote.whole = false;
    }
}

/// 控え `items` の引用を開きます。会話 `history` に残っている同じ文も、同じ中身にそろえます。会話の文を見つけられなければ、
/// 会話には無い物として、依頼の前に添え直します（`Handover::lend`）。
pub(crate) fn open_carried(
    items: &mut [Undelivered],
    history: &mut [Message],
    mut show: impl FnMut(&str, &Quoted) -> (String, bool),
) {
    for item in items.iter_mut().filter(|item| !item.quotes.is_empty()) {
        let channel = item.posts.as_ref().map_or("", |read| &read.channel);
        let closed = item.prompt.clone();
        open_quotes(&mut item.prompt, &mut item.quotes, |quote| {
            show(channel, quote)
        });
        item.at = item
            .at
            .filter(|&at| replace_request(history, at, &closed, &item.prompt));
    }
}

/// 渡らずに残った控えの引用を閉じます。会話に入れた文からも中身を外します。上限で切って渡した文（`cut` の元の文と、切った
/// あとの文）は、切れた引用だけを外せないので、文ごと会話から外して、次の依頼で添え直します。
fn close_carried(items: &mut [Undelivered], history: &mut [Message], cut: &[(String, String)]) {
    for item in items.iter_mut().filter(|item| !item.quotes.is_empty()) {
        let opened = item.prompt.clone();
        close_quotes(&mut item.prompt, &mut item.quotes);
        item.at = item.at.filter(|&at| {
            let closed = replace_request(history, at, &opened, &item.prompt);
            if !closed {
                let mark = "[This message never reached you. It is sent again later.]";
                let _ = cut
                    .iter()
                    .filter(|(whole, _)| *whole == opened)
                    .any(|(_, short)| replace_request(history, at, short, mark));
            }
            closed
        });
    }
}

const QUOTES_KEY: &str = "quotes";
const DIRECT_KEY: &str = "direct";

/// 保存する形 `value`（JSON の組）に、引用（閉じた形）を足します。引用が無ければ、何も足しません。
pub(crate) fn add_quotes(value: &mut Value, quotes: &[Quoted]) {
    if !quotes.is_empty() {
        value[QUOTES_KEY] = quotes
            .iter()
            .map(|quote| {
                let mut value =
                    json!({ "post": quote.post, "in_thread": quote.in_thread, "at": quote.at });
                if quote.direct {
                    value[DIRECT_KEY] = json!(true);
                }
                if let Some(part) = quote.part {
                    value[PART_KEY] = part.to_value();
                }
                value
            })
            .collect();
    }
}

/// `add_quotes` で足した引用（前の版の保存には無い）。
pub(crate) fn quotes_from_value(value: &Value) -> Vec<Quoted> {
    crate::store::list(&value[QUOTES_KEY], |quote| {
        let post = quote["post"]
            .as_str()
            .filter(|id| crate::store::valid_id(id))?;
        let in_thread = quote["in_thread"].as_bool().unwrap_or_default();
        Some(Quoted {
            direct: quote[DIRECT_KEY].as_bool().unwrap_or_default(),
            part: Part::from_value(&quote[PART_KEY]),
            ..Quoted::new(post.to_owned(), in_thread, quote["at"].as_u64()? as usize)
        })
    })
}

pub(crate) fn undelivered_to_value(items: &[Undelivered]) -> Value {
    items
        .iter()
        .map(|item| {
            let mut value = json!({
                "prompt": item.prompt,
                "label": item.label,
                "channel": item.posts.as_ref().map(|read| &read.channel),
                "posts": item.posts.as_ref().map(|read| &read.posts),
                "images": item.images,
                "at": item.at,
                "failures": item.failures,
            });
            add_quotes(&mut value, &item.quotes);
            value
        })
        .collect()
}

pub(crate) fn undelivered_from_value(value: &Value) -> Vec<Undelivered> {
    let texts = |value: &Value| crate::store::list(value, |id| id.as_str().map(str::to_owned));
    crate::store::list(value, |item| {
        Some(Undelivered {
            prompt: item["prompt"].as_str()?.to_owned(),
            label: item["label"].as_str().unwrap_or_default().to_owned(),
            posts: item["channel"].as_str().map(|channel| PostsRead {
                channel: channel.to_owned(),
                posts: texts(&item["posts"]),
            }),
            images: texts(&item["images"]),
            at: item["at"].as_u64().map(|at| at as usize),
            failures: item["failures"].as_u64().unwrap_or_default() as u32,
            quotes: quotes_from_value(item),
        })
    })
}

/// 前に渡らなかった文（控えの番号と文。古い順）を、`limit` 字に収めます。新しい方から残し、入り切らない文は頭だけを残して、
/// 切ったことを書き添えます。返すのは、文の並びと、切った控えの番号と切ったあとの文。
pub(crate) fn fit(
    texts: Vec<(usize, String)>,
    limit: usize,
) -> (Vec<String>, Vec<(usize, String)>) {
    let mut room = limit;
    let mut kept = Vec::new();
    let mut cut = Vec::new();
    for (index, text) in texts.into_iter().rev() {
        let length = text.chars().count();
        if length <= room {
            room -= length;
            kept.push(text);
            continue;
        }
        let head: String = text.chars().take(room).collect();
        let short = format!(
            "{head}\n[{} characters of this message were cut because of the size limit.]",
            length - room
        );
        cut.push((index, short.clone()));
        kept.push(short);
        room = 0;
    }
    kept.reverse();
    (kept, cut)
}

fn encoded_len(image: &Image) -> u64 {
    crate::attachment::encoded_len(image.data.len() as u64)
}

/// 前に渡らなかった文（`fit` の並び）を、`text` の前に添えます。
pub(crate) fn with_missed(texts: &[String], text: &str) -> String {
    if texts.is_empty() {
        return text.to_owned();
    }
    format!(
        "Earlier messages to you were stopped before they reached you. Read them now, together with the message after them.\n\n\
         {MISSED_HEAD}{}{MISSED_TAIL}{text}",
        texts.join(MISSED_BETWEEN)
    )
}

const MISSED_HEAD: &str = "<undelivered>\n";
const MISSED_BETWEEN: &str = "\n\n---\n\n";
const MISSED_TAIL: &str = "\n</undelivered>\n\n";

/// 会話の位置 `at` の文のうち、依頼 1 つの文 `whole` を `short` に替えます。依頼の文は、会話の文の頭か、`with_missed` の区切りの
/// あとから始まるので、ほかの文の途中に出る同じ字は替えません。
fn replace_request(history: &mut [Message], at: usize, whole: &str, short: &str) -> bool {
    let Some(Message::User(text) | Message::Skill { prompt: text, .. }) = history.get_mut(at)
    else {
        return false;
    };
    let start = text
        .match_indices(whole)
        .map(|(start, _)| start)
        .find(|start| {
            *start == 0
                || [MISSED_HEAD, MISSED_BETWEEN, MISSED_TAIL]
                    .iter()
                    .any(|mark| text[..*start].ends_with(mark))
        });
    if let Some(start) = start {
        text.replace_range(start..start + whole.len(), short);
    }
    start.is_some()
}

/// 控えから外した依頼 `items` の文を、会話からも外して印に替えます（残すと、渡っていない投稿を「もう会話にある」と数え、既読も
/// 付ける）。`cut` は、この依頼に切って添えた控えの元の文と切ったあとの文。入っていた投稿の ID を `forgotten` に足し、人に知らせる
/// 短い文を返します。
fn forget(
    history: &mut [Message],
    cut: &[(String, String)],
    items: impl IntoIterator<Item = Undelivered>,
    forgotten: &mut Vec<String>,
) -> Vec<String> {
    items
        .into_iter()
        .map(|item| {
            if let Some(at) = item.at {
                let mark = format!(
                    "[This message ({} characters) was removed because it never reached you.]",
                    item.prompt.chars().count()
                );
                let shorts = cut.iter().filter(|(whole, _)| *whole == item.prompt);
                let _ = std::iter::once(&item.prompt)
                    .chain(shorts.map(|(_, short)| short))
                    .any(|text| replace_request(history, at, text, &mark));
            }
            forgotten.extend(item.posts.into_iter().flat_map(|read| read.posts));
            item.label
        })
        .collect()
}

/// 1 つの依頼の控え。既定（`default`）は何も控えない（子エージェントなど）。
#[derive(Clone, Default)]
pub(crate) struct Handover(Option<Arc<Mutex<State>>>);

struct State {
    tx: UiSender,
    /// 前の依頼までに渡らなかった分。
    carried: Carried,
    /// `carried` を、この依頼で渡す（`lend`）。圧縮だけの依頼と、スマホ・claude.ai から来たターンを引き取る依頼では渡さず、
    /// そのまま次の依頼へ残す。
    lent: bool,
    /// `carried` のうち、上限で切って渡した物（番号と、切ったあとの文）。全文を読んでいないので、既読を付けない。
    cut: Vec<(usize, String)>,
    /// 渡し終えた控えのうち、切って渡した物（会話の中の位置・元の文・切ったあとの文）。会話の文もそろえて切り、「もう会話に
    /// ある」と数えないようにする（`finish`）。
    shortened: Vec<(usize, String, String)>,
    /// この依頼。
    request: Option<Undelivered>,
    /// この依頼に添えた画像のうち、まだどこにも保存されていない物。
    unsaved: Vec<Image>,
    /// Provider 側の会話に、取りやめた最適化圧縮の仕上げの依頼が残っている（`ProviderSession::wrap_up_left`）。
    wrap_up_left: bool,
    /// この依頼の文を組んだ（`wrap_up_left` なら、取りやめたと伝える文を添えた）。
    wrap_up_told: bool,
    /// 接続が依頼を受け取った。
    taken: bool,
    /// モデルに渡った。
    delivered: bool,
    /// 会話を丸ごと送る接続が答えを始め、まだ最後まで読んでいない。
    answer_open: bool,
    /// ツールの結果に出したが、まだ結果が会話に入っていない投稿。
    held: Vec<ShownPost>,
    /// 結果が会話に入り、モデルの次の答えを待っている投稿。
    recorded: Vec<ShownPost>,
    /// ツールの結果に添え、モデルが読んだとまだ分からない知らせ。
    news: Vec<HeldNews>,
    /// 作業の切れ目で会話に足し、まだモデルに届いていない依頼（会話の中の位置と中身。1 件だけ）。
    steered: Option<(usize, Undelivered)>,
    /// 作業の途中で会話に入り、モデルがまだ読み終えていない依頼の文（1 件だけ）。会話を作り直すときに、全文を添え直す。
    unread_steer: Option<String>,
    /// 作業の途中で、会話を自分で持つ接続（CLI）に渡し、届いたとまだ分からない依頼（1 件だけ）。
    passed: Option<Passed>,
    /// 渡した途中の依頼のうち、届いた物に添えてあった画像。
    arrived_images: Vec<Image>,
}

/// ツールの結果に添えて渡す途中の、終わったコマンドの知らせ。捨てると、届いていないことに戻る（[`Notice`]）。
struct HeldNews {
    notice: Notice,
    text: String,
    place: Place,
}

/// 次の依頼で、モデルが読む会話。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NextTalk {
    /// 続ける CLI の会話。`clean` は、CLI がターンを自分で終えたか。
    Cli { clean: bool },
    /// こちらの会話の写し（長い結果は途中で切れる）。
    Copy,
    /// こちらの会話の全体（API の接続）。
    Whole,
}

/// 渡す途中の知らせが、CLI の会話に入ったか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    /// まだ分からない。
    Unknown,
    /// 結果が CLI の出力に出た。モデルが次に発言すれば、読んだと分かる。
    Shown,
    /// CLI の会話に入った。CLI がターンを自分で終えれば、止めても残る。
    Kept,
}

/// CLI に渡した途中の依頼。
struct Passed {
    request: Undelivered,
    images: Vec<Image>,
    /// 判定に見せる途中の追加。届かずに戻すときに外す。
    added: crate::judge::AddedNow,
    /// CLI に書いた。書く前に終わったなら、届いていないと分かる。
    written: bool,
}

impl State {
    fn tell(&self, posts: impl IntoIterator<Item = PostsRead>) {
        for read in posts {
            let _ = self.tx.send(UiEvent::PostsRead(read));
        }
    }

    /// 依頼と、この依頼で渡す控えが、モデルに渡った。投稿を知らせ、渡し終えた分を外す。
    fn deliver(&mut self) {
        if !self.delivered {
            self.deliver_carried();
        }
        self.deliver_request();
    }

    /// この依頼がモデルに渡った。
    fn deliver_request(&mut self) {
        if std::mem::replace(&mut self.delivered, true) {
            return;
        }
        if self.wrap_up_told {
            self.wrap_up_left = false;
        }
        let read = self.request.take().and_then(Undelivered::read);
        self.unsaved = Vec::new();
        self.tell(read);
    }

    /// 前の依頼までに渡らなかった分がモデルに渡った。
    fn deliver_carried(&mut self) {
        let mut read = Vec::new();
        if self.lent {
            let items = std::mem::take(&mut self.carried.items);
            for (index, item) in items.into_iter().enumerate() {
                match self.cut.iter().find(|(cut, _)| *cut == index) {
                    Some((_, short)) => self
                        .shortened
                        .extend(item.at.map(|at| (at, item.prompt, short.clone()))),
                    None => read.extend(item.read()),
                }
            }
        }
        self.tell(read);
    }

    /// 作業の切れ目で会話に足した依頼がモデルに渡った。
    fn deliver_steered(&mut self) {
        if let Some((_, request)) = self.steered.take() {
            self.unread_steer = Some(request.prompt.clone());
            let _ = self.tx.send(UiEvent::Steer(News::Arrived));
            self.tell(request.read());
        }
    }

    /// 会話を丸ごと送る接続の答えが閉じた。送った物は、すべて渡った。
    fn close_answer(&mut self) {
        if std::mem::take(&mut self.answer_open) {
            self.deliver_carried();
            self.flush_tools();
            self.unread_steer = None;
        }
    }

    fn flush_tools(&mut self) {
        let mut read: Vec<PostsRead> = Vec::new();
        for post in self.recorded.drain(..) {
            match read.iter_mut().find(|read| read.channel == post.channel) {
                Some(read) => read.posts.push(post.id),
                None => read.push(PostsRead {
                    channel: post.channel,
                    posts: vec![post.id],
                }),
            }
        }
        self.tell(read);
        for held in self
            .news
            .extract_if(.., |held| held.place != Place::Unknown)
        {
            held.notice.delivered();
        }
    }
}

impl Handover {
    /// `carried` は前の依頼までに渡らなかった分。`request` は、画面が作ったこの依頼（文・入っている投稿・投稿の画像の名前。
    /// 会話に入れる前に止めても失わないよう、始めから控える）。文の無い依頼（圧縮など）と、控えない依頼（その時だけ意味の
    /// ある物・アプリが入れた再開の文）では `None`。
    pub(crate) fn new(tx: UiSender, carried: Carried, request: Option<Undelivered>) -> Self {
        Self(Some(Arc::new(Mutex::new(State {
            tx,
            carried,
            lent: false,
            cut: Vec::new(),
            shortened: Vec::new(),
            request,
            unsaved: Vec::new(),
            wrap_up_left: false,
            wrap_up_told: false,
            taken: false,
            delivered: false,
            answer_open: false,
            held: Vec::new(),
            recorded: Vec::new(),
            news: Vec::new(),
            steered: None,
            unread_steer: None,
            passed: None,
            arrived_images: Vec::new(),
        }))))
    }

    fn state(&self) -> Option<MutexGuard<'_, State>> {
        self.0.as_ref().map(|state| {
            state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        })
    }

    // ---- Runtime が呼ぶ ----

    /// この依頼に添える画像。始めから控えていた投稿の画像が先頭に並び、そのあとはどこにも保存されていない物なので、
    /// 渡らなかったときのために持っておく。
    pub(crate) fn attached(&self, images: &[Image]) {
        if let Some(mut state) = self.state() {
            let stored = state.request.as_ref().map_or(0, |item| item.images.len());
            state.unsaved = images.get(stored..).unwrap_or_default().to_vec();
        }
    }

    /// この依頼は、受け箱に戻るか、確認の答えを待って始め直す。控えにも残すと二重に渡るので、外す。
    pub(crate) fn withdraw(&self) {
        if let Some(mut state) = self.state() {
            state.request = None;
            state.unsaved = Vec::new();
        }
    }

    /// 依頼を会話の位置 `at` に入れる（`prompt` はメモなどを添えたあとの文）。
    pub(crate) fn entered(&self, prompt: &str, at: usize) {
        if let Some(mut state) = self.state()
            && let Some(request) = state.request.as_mut()
        {
            let whole = std::mem::replace(&mut request.prompt, prompt.to_owned());
            let quotes = std::mem::take(&mut request.quotes);
            request.place_quotes(&whole, quotes);
            request.at = Some(at);
        }
    }

    /// 前の依頼までに渡らなかった画像の、合わせた大きさ（base64 にしたあとのバイト）。
    pub(crate) fn carried_bytes(&self) -> u64 {
        self.state().map_or(0, |state| {
            let images = state.carried.images.iter();
            images.map(|(_, image)| encoded_len(image)).sum()
        })
    }

    /// 前の依頼までに渡らなかった分を、この依頼で渡す。会話（`history`。この依頼はまだ入っていない）に文が残っていない物は、
    /// 依頼の文 `prompt` の前に添えて返す（残っている物は、会話ごと渡るか、アダプターが `missed` で添える）。画像は、この
    /// 依頼に添える画像 `images` の先頭に並べ、どの依頼の画像かを文で添える（あとはふだんの依頼の画像と同じに渡る）。1 つの
    /// 依頼に添えられる枚数（`attachment::MAX_IMAGES`）と、接続の残り `room`（base64 にしたあとのバイト。`None` なら全部入る）を
    /// 超える分は、古い物から、ふだんの大きな画像と同じくファイルの場所で渡す。
    pub(crate) fn lend(
        &self,
        history: &[Message],
        prompt: String,
        images: &mut Vec<Image>,
        room: Option<u64>,
    ) -> String {
        let Some(mut state) = self.state() else {
            return prompt;
        };
        if state.carried.items.is_empty() {
            return prompt;
        }
        state.lent = true;
        let mut lost = Vec::new();
        for (index, item) in state.carried.items.iter_mut().enumerate() {
            let present = item
                .at
                .and_then(|at| history.get(at))
                .is_some_and(|message| message.user_text().is_some());
            if !present {
                // この依頼の文と一緒に、会話に入る。
                item.at = Some(history.len());
                lost.push((index, item.prompt.clone()));
            }
        }
        let (texts, cut) = fit(lost, CARRY_LIMIT);
        state.cut.extend(cut);
        let mut prompt = with_missed(&texts, &prompt);
        let mut note = Vec::new();
        let mut held = std::mem::take(&mut state.carried.images);
        // 前に添えた文も、頼みの大きさに入る。
        let added: u64 = texts
            .iter()
            .map(|text| crate::request_room::text_bytes(text))
            .sum();
        let mut room = room.map(|room| room.saturating_sub(added));
        let count = held
            .iter()
            .rev()
            .take(crate::attachment::MAX_IMAGES.saturating_sub(images.len()))
            .take_while(|(_, image)| {
                room.as_mut().is_none_or(|room| {
                    let left = room.checked_sub(encoded_len(image));
                    *room = left.unwrap_or_default();
                    left.is_some()
                })
            })
            .count();
        let shown = held.split_off(held.len() - count);
        if !shown.is_empty() {
            note.push(format!(
                "The first {} attached image(s) belong to the earlier message(s) that were stopped before they reached you.",
                shown.len()
            ));
            images.splice(0..0, shown.into_iter().map(|(_, image)| image));
        }
        let files: Vec<String> = state
            .carried
            .older
            .iter()
            .chain(held.iter().map(|(name, _)| name))
            .map(|name| crate::post_file::line_for_agent(&state.carried.dir, name))
            .collect();
        if !files.is_empty() {
            note.push(format!(
                "{} more image(s) of those message(s) are given as files, listed below. Open them with {}.",
                files.len(),
                crate::tools::READ_FILE
            ));
        }
        if state.carried.gone > 0 {
            note.push(format!(
                "{} image(s) of the earlier message(s) that were stopped before they reached you no longer exist, so only the text is given.",
                state.carried.gone
            ));
        }
        if !note.is_empty() {
            prompt.push_str(&format!("\n\n[{}]", note.join(" ")));
        }
        for file in files {
            prompt.push_str(&format!("\n{file}"));
        }
        prompt
    }

    /// Provider 側の会話に、取りやめた圧縮の仕上げの依頼が残っているか。
    pub(crate) fn wrap_up_left(&self) -> bool {
        self.state().is_some_and(|state| state.wrap_up_left)
    }

    pub(crate) fn set_wrap_up_left(&self, left: bool) {
        if let Some(mut state) = self.state() {
            state.wrap_up_left = left;
        }
    }

    /// CLI に渡す文を組む。`resumed`（CLI 側の会話の続き）で仕上げの依頼が残っていれば、取りやめたと伝える文を返す。
    pub(crate) fn tell_wrap_up(&self, resumed: bool) -> Option<&'static str> {
        let mut state = self.state()?;
        state.wrap_up_told = true;
        (resumed && state.wrap_up_left).then_some(crate::compact::WRAP_UP_CANCELLED)
    }

    /// 会話を置き換えて、この依頼の文と、この依頼で渡す控えの文を、どれも会話の `at` の位置に入れ直した。
    pub(crate) fn requests_moved(&self, at: usize) {
        if let Some(mut state) = self.state() {
            if let Some(request) = state.request.as_mut() {
                request.at = Some(at);
            }
            if state.lent {
                for item in &mut state.carried.items {
                    item.at = Some(at);
                }
            }
        }
    }

    /// 圧縮で会話を置き換えた（CLI の会話も捨てた）。前に渡らなかった文も会話から消えたので、次に渡すときは文を添え直す。
    /// モデルが読んだと分からない知らせも消えたので、届いていないことに戻す。
    pub(crate) fn history_replaced(&self) {
        let lost = self.state().map(|mut state| {
            for item in &mut state.carried.items {
                item.at = None;
            }
            // 読んだ投稿の本文も会話から消えたので、既読を付けない。
            state.answer_open = false;
            state.held = Vec::new();
            state.recorded = Vec::new();
            state.unread_steer = None;
            std::mem::take(&mut state.news)
        });
        drop(lost);
    }

    /// モデルが読み終えていない、途中の依頼の文。
    pub(crate) fn unread_steer(&self) -> Option<String> {
        self.state()?.unread_steer.clone()
    }

    /// ツールの結果に出した投稿を控える（結果を接続に返す前に呼ぶ）。
    pub(crate) fn hold(&self, posts: Option<Box<ShownPosts>>) {
        if let (Some(mut state), Some(posts)) = (self.state(), posts) {
            state.held.extend(posts.0);
        }
    }

    /// ツールの結果に添える知らせを、渡す途中の物として控える（結果を接続に返す前に呼ぶ）。何も控えない依頼なら、そのまま返す。
    pub(crate) fn hold_news(&self, notice: Notice) -> Option<Notice> {
        let Some(mut state) = self.state() else {
            return Some(notice);
        };
        state.news.push(HeldNews {
            text: notice.text(),
            notice,
            place: Place::Unknown,
        });
        None
    }

    /// 知らせ `text` を添えた結果を、接続に返せなかった。
    pub(crate) fn news_unsent(&self, text: &str) {
        let unsent = self.state().and_then(|mut state| {
            let at = state.news.iter().position(|held| held.text == text)?;
            Some(state.news.remove(at))
        });
        drop(unsent);
    }

    /// 作業が終わった。モデルが読む前に終わった知らせのうち、次の依頼で読む会話 `next` に残っていない物を、届いていない
    /// ことに戻す。`history` は、こちらの会話。
    pub(crate) fn settle_news(&self, next: NextTalk, history: &[Message]) {
        let held = self
            .state()
            .map(|mut state| std::mem::take(&mut state.news))
            .unwrap_or_default();
        for item in held {
            let holds = |whole: bool| {
                history.iter().any(|message| {
                    matches!(message, Message::Tool { content, .. }
                        if content.contains(&item.text)
                            && (whole || crate::provider::copied_whole(content)))
                })
            };
            let left = match next {
                NextTalk::Cli { clean } => clean && item.place == Place::Kept,
                NextTalk::Copy => holds(false),
                NextTalk::Whole => holds(true),
            };
            if left {
                item.notice.delivered();
            }
        }
    }

    /// 作業の切れ目で届ける依頼を、会話の終わりに足します。
    pub(crate) fn steer(&self, request: Undelivered, history: &mut Vec<Message>) {
        if let Some(mut state) = self.state() {
            let at = history.len();
            history.push(Message::User(request.prompt.clone()));
            state.steered = Some((at, request));
        }
    }

    /// 切れ目で足した依頼がまだ届いていなければ、会話から外します。外したかを返します。
    pub(crate) fn unsteer(&self, history: &mut Vec<Message>) -> bool {
        let steered = self.state().and_then(|mut state| state.steered.take());
        let Some((at, request)) = steered else {
            return false;
        };
        if history.get(at).and_then(Message::user_text) == Some(request.prompt.as_str()) {
            history.remove(at);
        }
        true
    }

    /// 作業の切れ目で、CLI に渡す依頼を控えます。このあとの行方は、アダプターが下の `passed_*` で知らせます。
    pub(crate) fn pass(
        &self,
        request: Undelivered,
        images: Vec<Image>,
        added: crate::judge::AddedNow,
    ) {
        if let Some(mut state) = self.state() {
            state.passed = Some(Passed {
                request,
                images,
                added,
                written: false,
            });
        }
    }

    /// CLI に届いた途中の依頼の画像を取り出します（会話を圧縮して続けるとき、始めた依頼の画像と一緒に渡し直す）。
    pub(crate) fn take_arrived_images(&self) -> Vec<Image> {
        self.state()
            .map(|mut state| std::mem::take(&mut state.arrived_images))
            .unwrap_or_default()
    }

    /// 依頼が終わった。渡らずに残った物を返す。止めたのに会話にまだ入っていない依頼の文は、`history` に足す。
    pub(crate) fn finish(&self, end: End, history: &mut Vec<Message>) -> Left {
        // 届く前に終わった途中の依頼は、順番待ちに残っている（画面が戻す）ので、会話には残さない。
        self.unsteer(history);
        // アダプターが行方を知らせる前に、手放されたか落ちた。
        self.passed_unknown();
        let Some(mut state) = self.state() else {
            return Left::default();
        };
        // 答え始める前に人が止めても、CLI が受け取っていてターンを自分で終えたなら、文は CLI の会話に残り、次の依頼で必ず
        // 読まれるので、渡ったとする（「答え始めたら渡った」の、ただ 1 つの例外）。
        if state.taken && end == End::Settled {
            state.deliver();
        }
        state.close_answer();
        for (at, whole, short) in std::mem::take(&mut state.shortened) {
            replace_request(history, at, &whole, &short);
        }
        let mut left = Left {
            items: std::mem::take(&mut state.carried.items),
            ..Left::default()
        };
        if state.delivered {
            close_carried(&mut left.items, history, &[]);
            return left;
        }
        let lent = state.lent && !left.items.is_empty();
        let cut: Vec<(String, String)> = std::mem::take(&mut state.cut)
            .into_iter()
            .filter_map(|(index, short)| Some((left.items.get(index)?.prompt.clone(), short)))
            .collect();
        let mut request = state.request.take();
        match end {
            End::Settled | End::Stopped => {
                if let Some(request) = request.as_mut().filter(|request| request.at.is_none()) {
                    request.at = Some(history.len());
                    history.push(Message::User(request.prompt.clone()));
                }
            }
            // 会話に入れる前の失敗（スキルが無い・断られたなど）は、もう一度渡しても同じなので残さない。
            End::Failed(_) if request.as_ref().is_some_and(|request| request.at.is_none()) => {
                request = None;
            }
            End::Failed(Cause::Elsewhere) => {}
            // 控えを添えていたなら、断られたのは控えのせいかもしれないので、控えだけを捨てて、この依頼は残す（この依頼の
            // せいなら、次に断られたときに捨てる）。
            End::Failed(Cause::Content | Cause::ContextFull) if lent => {
                let dropped = left.items.drain(..);
                left.dropped = forget(history, &cut, dropped, &mut left.forgotten);
            }
            // 文は会話に残す（次の依頼で、会話ごとか、会話の写しで渡る。写しから落ちたら `left_out`）。
            End::Failed(Cause::Content | Cause::ContextFull) => request = None,
            End::Failed(Cause::Unknown | Cause::LikelyElsewhere) if lent => {
                for item in &mut left.items {
                    item.failures += 1;
                }
                let (dropped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut left.items)
                    .into_iter()
                    .partition(|item| item.failures >= MAX_UNKNOWN_FAILURES);
                left.items = kept;
                left.dropped = forget(history, &cut, dropped, &mut left.forgotten);
            }
            End::Failed(Cause::Unknown | Cause::LikelyElsewhere) => {}
        }
        if let Some(request) = request {
            left.items.push(request);
            left.unsaved = std::mem::take(&mut state.unsaved);
        }
        let excess = left.items.len().saturating_sub(MAX_ITEMS);
        let excess = left.items.drain(..excess);
        left.overflowed = forget(history, &cut, excess, &mut left.forgotten);
        for item in &mut left.items {
            if let Some(read) = &mut item.posts {
                unread(&mut read.posts, &item.prompt, &left.forgotten);
            }
        }
        close_carried(&mut left.items, history, &cut);
        left
    }

    // ---- アダプターが呼ぶ ----

    /// 前の依頼までに渡らなかった文のうち、会話の位置 `before` より前にある物（控えの番号と文。古い順）。CLI に渡す文に
    /// 会話のその部分が入らないとき、依頼の前に添える。渡し終えた分は入らない。
    pub(crate) fn missed(&self, before: usize) -> Vec<(usize, String)> {
        let Some(state) = self.state().filter(|state| state.lent) else {
            return Vec::new();
        };
        state
            .carried
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.at.is_some_and(|at| at < before))
            .map(|(index, item)| (index, item.prompt.clone()))
            .collect()
    }

    /// `missed` の文のうち、上限で切った物（`fit` の返す番号）。
    pub(crate) fn mark_cut(&self, cut: Vec<(usize, String)>) {
        if let Some(mut state) = self.state() {
            state.cut.extend(cut);
        }
    }

    /// これまでの会話 `earlier` のうち、写しに入れて渡す文は `sent` だけ（古い分は落ち、長い結果は途中で切れる）。全文が `sent` に
    /// 残っていない投稿は、「もう会話にある」と依頼の文から省いていてもモデルに渡らないので、既読の対象から外す（断られた依頼の
    /// 投稿など。前に渡っていれば、もう既読が付いている）。
    pub(crate) fn left_out(&self, earlier: &[Message], sent: &str) {
        let Some(mut state) = self.state() else {
            return;
        };
        let State {
            carried,
            lent,
            cut,
            request,
            ..
        } = &mut *state;
        let items = if *lent {
            carried.items.as_mut_slice()
        } else {
            &mut []
        };
        // 依頼の文と、添える控えの文も渡る（切った物は、全文が渡らない）。
        let prompts: Vec<String> = items
            .iter()
            .enumerate()
            .filter(|(index, _)| cut.iter().all(|(cut, _)| cut != index))
            .map(|(_, item)| item)
            .chain(request.as_ref())
            .map(|item| item.prompt.clone())
            .collect();
        let lost = |id: &str| {
            let mut given = earlier
                .iter()
                .filter_map(|message| match message {
                    Message::User(text)
                    | Message::Skill { prompt: text, .. }
                    | Message::Tool { content: text, .. } => Some(text),
                    Message::Assistant { .. } => None,
                })
                .filter(|text| gives_post(text, id))
                .peekable();
            // 案内は本文のあとに続き、写しは頭を残して切るので、案内が残っていれば本文も残っている。
            given.peek().is_some()
                && !sent.contains(&mention_mark(id))
                && !given.any(|text| listed_post(text, id).is_some_and(|post| sent.contains(post)))
        };
        for item in items.iter_mut().chain(request.as_mut()) {
            if let Some(read) = &mut item.posts {
                read.posts
                    .retain(|id| prompts.iter().any(|text| gives_post(text, id)) || !lost(id));
            }
        }
    }

    /// この依頼の文を、会話の終わり（`to`）へ動かした。
    pub(crate) fn moved(&self, to: usize) {
        if let Some(mut state) = self.state() {
            let Some(from) = state.request.as_ref().and_then(|request| request.at) else {
                return;
            };
            let State {
                carried, request, ..
            } = &mut *state;
            // 依頼の文に添えた、前に渡らなかった文も一緒に動く。
            for item in carried.items.iter_mut().chain(request.as_mut()) {
                if item.at == Some(from) {
                    item.at = Some(to);
                }
            }
        }
    }

    /// 接続が依頼を受け取った（まだモデルが答え始めたとは限らない）。Provider がこのままターンを終えれば、依頼は Provider
    /// 側の会話に残る。
    pub(crate) fn taken(&self) {
        if let Some(mut state) = self.state() {
            state.taken = true;
        }
    }

    /// 会話に足した行（`added`）に入っているツールの結果を、渡す途中の物として控える。
    pub(crate) fn recorded(&self, added: &[Message]) {
        let Some(mut state) = self.state() else {
            return;
        };
        for held in &mut state.news {
            let shown = |message: &Message| matches!(message, Message::Tool { content, .. } if content.contains(&held.text));
            if held.place == Place::Unknown && added.iter().any(shown) {
                held.place = Place::Shown;
            }
        }
        if state.held.is_empty() {
            return;
        }
        let (recorded, held) = std::mem::take(&mut state.held)
            .into_iter()
            .partition(|post| {
                added.iter().any(|message| {
                    matches!(message, Message::Tool { content, .. }
                        if holds_post(content, &post.id, &post.body))
                })
            });
        state.held = held;
        state.recorded.extend::<Vec<ShownPost>>(recorded);
    }

    /// CLI の会話に `text` が入った。中に知らせがあれば、CLI がターンを自分で終える限り、止めても残る。
    pub(crate) fn news_entered(&self, text: &str) {
        if let Some(mut state) = self.state() {
            for held in &mut state.news {
                if text.contains(&held.text) {
                    held.place = Place::Kept;
                }
            }
        }
    }

    /// 出力に出た結果は CLI の会話に残る（そう確かめた CLI だけが呼ぶ）。
    pub(crate) fn shown_is_kept(&self) {
        if let Some(mut state) = self.state() {
            for held in &mut state.news {
                if held.place == Place::Shown {
                    held.place = Place::Kept;
                }
            }
        }
    }

    /// 添え書きを受け取ったかを出力に出さない CLI で、モデルが次に発言する。渡した知らせは読んだとみなす。
    pub(crate) fn assume_shown(&self) {
        if let Some(mut state) = self.state() {
            for held in &mut state.news {
                if held.place == Place::Unknown {
                    held.place = Place::Shown;
                }
            }
        }
    }

    /// モデルが次の答えを出し始めた（ここまでに会話に入ったツールの結果は渡った）。
    pub(crate) fn spoke(&self) {
        if let Some(mut state) = self.state() {
            state.flush_tools();
        }
    }

    /// モデルがこの依頼に答え始めた。
    pub(crate) fn answering(&self) {
        if let Some(mut state) = self.state() {
            state.deliver();
            state.flush_tools();
            state.deliver_steered();
            state.unread_steer = None;
        }
    }

    /// 途中の依頼を CLI に書いた。
    pub(crate) fn passed_written(&self) {
        if let Some(passed) = self
            .state()
            .as_mut()
            .and_then(|state| state.passed.as_mut())
        {
            passed.written = true;
        }
    }

    /// 途中の依頼を CLI に書いて、行方を待っているか。
    pub(crate) fn passed_is_written(&self) -> bool {
        self.state()
            .as_ref()
            .and_then(|state| state.passed.as_ref())
            .is_some_and(|passed| passed.written)
    }

    /// 途中の依頼が CLI の会話に入った。こちらの会話にも、その位置に足します。
    pub(crate) fn passed_arrived(&self, history: &mut Vec<Message>) {
        let Some(mut state) = self.state() else {
            return;
        };
        if let Some(Passed {
            request, images, ..
        }) = state.passed.take()
        {
            state.arrived_images.extend(images);
            history.push(Message::User(request.prompt.clone()));
            state.unread_steer = Some(request.prompt.clone());
            let _ = state.tx.send(UiEvent::Steer(News::Arrived));
            state.tell(request.read());
        }
    }

    /// 途中の依頼は CLI の会話に入らなかった。順番待ちに戻します。`refused` なら、この作業ではもう渡しません。
    pub(crate) fn passed_back(&self, refused: bool) {
        self.passed_ends(News::Returned { refused });
    }

    /// 途中の依頼は、今の作業には届けられない。順番待ちに戻し、作業の後に回します。
    pub(crate) fn passed_later(&self) {
        self.passed_ends(News::Later);
    }

    fn passed_ends(&self, news: News) {
        let Some(mut state) = self.state() else {
            return;
        };
        if let Some(passed) = state.passed.take() {
            passed.added.take_back();
            let _ = state.tx.send(UiEvent::Steer(news));
        }
    }

    /// 途中の依頼が届いたか、もう分からない。人が選ぶまで送り直さず、許可の根拠からも外します。書く前なら順番待ちに戻します。
    pub(crate) fn passed_unknown(&self) {
        let written = match self
            .state()
            .as_ref()
            .and_then(|state| state.passed.as_ref())
        {
            Some(passed) => passed.written,
            None => return,
        };
        if !written {
            return self.passed_back(false);
        }
        if let Some(mut state) = self.state() {
            if let Some(passed) = state.passed.take() {
                passed.added.doubt();
            }
            let _ = state.tx.send(UiEvent::Steer(News::Unknown));
        }
    }

    /// 会話を丸ごと送る接続（API）が、`history` を受け付けて答えを始めた。
    /// 会話を作り直すと取り戻せない物は、答えを最後まで読むまで決めない。
    pub(crate) fn accepted(&self, history: &[Message]) {
        self.recorded(history);
        if let Some(mut state) = self.state() {
            state.deliver_request();
            state.deliver_steered();
            state.answer_open = true;
        }
    }

    /// 会話を丸ごと送る接続の答えを、最後まで読んだ。
    pub(crate) fn read_through(&self) {
        if let Some(mut state) = self.state() {
            state.close_answer();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(posts: &[&str]) -> PostsRead {
        PostsRead {
            channel: "c".to_owned(),
            posts: posts.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    fn told(rx: &std::sync::mpsc::Receiver<UiEvent>) -> Vec<PostsRead> {
        rx.try_iter()
            .filter_map(|event| match event {
                UiEvent::PostsRead(read) => Some(read),
                _ => None,
            })
            .collect()
    }

    fn request(prompt: &str, id: &str) -> Undelivered {
        Undelivered {
            prompt: prompt.to_owned(),
            label: prompt.to_owned(),
            posts: Some(read(&[id])),
            ..Undelivered::default()
        }
    }

    fn png(tail: &str) -> Image {
        Image {
            name: "a.png".to_owned(),
            media_type: "image/png",
            data: [b"\x89PNG\r\n\x1a\n", tail.as_bytes()].concat(),
        }
    }

    /// 前の控え `items` を添えて、依頼 `next` を会話に入れた所まで進める。
    fn start(
        tx: &UiSender,
        items: Vec<Undelivered>,
        next: Undelivered,
        history: &mut Vec<Message>,
    ) -> Handover {
        let prompt = next.prompt.clone();
        let handover = Handover::new(tx.clone(), Carried::load(items, None), Some(next));
        handover.entered(&prompt, history.len());
        let prompt = handover.lend(history, prompt, &mut Vec::new(), None);
        history.push(Message::User(prompt));
        handover
    }

    #[test]
    fn 会話を減らしても直らない失敗を_わけで見分ける() {
        for (cause, outside) in [
            (Cause::Elsewhere, true),
            (Cause::LikelyElsewhere, true),
            (Cause::Content, false),
            (Cause::ContextFull, false),
            (Cause::Unknown, false),
        ] {
            assert_eq!(cause.outside_conversation(), outside, "{cause:?}");
        }
    }

    #[test]
    fn 渡らなかった依頼は次に持ち越し_答え始めたら両方の投稿を1回だけ知らせて控えから外す() {
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let first = Handover::new(tx.clone(), Carried::default(), Some(request("1", "p-1")));
        // 会話に入れる前に止めたら、会話に足す。
        let left = first.finish(End::Stopped, &mut history);
        assert_eq!(history.last().and_then(Message::user_text), Some("1"));
        assert_eq!(left.items[0].at, Some(0));
        let items = undelivered_from_value(&undelivered_to_value(&left.items));
        assert_eq!(items, left.items);
        let second = start(&tx, items, request("2", "p-2"), &mut history);
        // 文は会話に残っているので添えず、会話の写しに入らないときだけアダプターが添える。
        assert_eq!(history.last().and_then(Message::user_text), Some("2"));
        assert!(second.missed(0).is_empty());
        assert_eq!(second.missed(1), [(0, "1".to_owned())]);
        second.taken();
        assert!(told(&rx).is_empty(), "まだモデルに渡っていない");
        second.answering();
        assert_eq!(told(&rx), [read(&["p-1"]), read(&["p-2"])]);
        assert!(second.missed(1).is_empty(), "渡し終えた文をまた渡す");
        // 渡ったあとの失敗では、持ち越さない。
        let left = second.finish(End::Failed(Cause::Unknown), &mut history);
        assert_eq!(left, Left::default());
        assert!(told(&rx).is_empty());
    }

    #[test]
    fn 渡らなかった依頼の画像は_次の依頼の画像の先頭に並べ_無くなった分は文で伝える() {
        let dir = tempfile::tempdir().unwrap();
        let saved = crate::post_image::save(dir.path(), "post", &[png("元")]).unwrap();
        let (tx, rx) = crate::wake::channel();
        let mut history = Vec::new();
        let first = Undelivered {
            images: saved.clone(),
            ..request("1", "p-1")
        };
        let first = Handover::new(tx.clone(), Carried::default(), Some(first));
        // 投稿の画像は名前で指し、保存されていない画像だけを中身で返す。
        first.attached(&[png("元"), png("貼った")]);
        let left = first.finish(End::Stopped, &mut history);
        assert_eq!(left.items[0].images, saved);
        assert_eq!(left.unsaved, [png("貼った")]);
        let mut items = left.items;
        items[0].images.push("gone-1.png".to_owned());

        let carried = Carried::load(items, Some(dir.path()));
        let next = Handover::new(tx, carried, None);
        let mut images = vec![png("次")];
        let prompt = next.lend(&history, "2".to_owned(), &mut images, None);
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].data, png("元").data);
        assert!(prompt.contains("The first 1 attached image(s)"), "{prompt}");
        assert!(prompt.contains("1 image(s) of the earlier"), "{prompt}");
        next.answering();
        assert_eq!(told(&rx), [read(&["p-1"])]);
    }

    #[test]
    fn 控えを貸さない依頼ではそのまま残し_圧縮で会話から消えたら次に文を添える() {
        let (tx, rx) = crate::wake::channel();
        let mut history = vec![Message::User("1".to_owned())];
        let items = vec![Undelivered {
            at: Some(0),
            images: vec!["a.png".to_owned()],
            ..request("1", "p-1")
        }];
        let compact = Handover::new(tx.clone(), Carried::load(items, None), None);
        compact.answering();
        assert!(compact.missed(1).is_empty());
        history = vec![Message::User("まとめ".to_owned())];
        compact.history_replaced();
        let left = compact.finish(End::Settled, &mut history);
        assert!(told(&rx).is_empty());
        assert_eq!(left.items[0].at, None);
        let next = start(&tx, left.items, request("2", "p-2"), &mut history);
        let sent = history.last().and_then(Message::user_text).unwrap();
        assert!(sent.contains("<undelivered>\n1\n</undelivered>"), "{sent}");
        // この依頼の文と一緒に渡るので、アダプターは重ねて添えない。
        assert!(next.missed(1).is_empty());
    }

    #[test]
    fn 受け取られただけの依頼は_provider_がターンを終えたら渡ったとし_手放したら持ち越す() {
        for (end, left) in [(End::Settled, 0), (End::Stopped, 1)] {
            let (tx, rx) = crate::wake::channel();
            let mut history = Vec::new();
            let handover = start(&tx, Vec::new(), request("頼む", "p-1"), &mut history);
            handover.taken();
            assert_eq!(handover.finish(end, &mut history).items.len(), left);
            assert_eq!(told(&rx).len(), 1 - left);
            assert_eq!(history.len(), 1);
        }
    }

    #[test]
    fn 失敗のわけで持ち越すかを決め_捨てた控えには既読を付けない() {
        let (tx, rx) = crate::wake::channel();
        let run = |items: Vec<Undelivered>, cause| {
            let mut history = Vec::new();
            let handover = start(&tx, items, request("2", "p-2"), &mut history);
            handover.taken();
            handover.finish(End::Failed(cause), &mut history)
        };
        let prompts = |left: &Left| -> Vec<String> {
            left.items.iter().map(|item| item.prompt.clone()).collect()
        };
        let old = || vec![request("1", "p-1")];
        // 控えを添えていなければ、中身のせいで断られた依頼だけを残さない。
        assert!(run(Vec::new(), Cause::Content).items.is_empty());
        assert_eq!(prompts(&run(Vec::new(), Cause::Elsewhere)), ["2"]);
        assert_eq!(prompts(&run(Vec::new(), Cause::Unknown)), ["2"]);
        // 控えを添えていたら、控えを捨てて知らせ、この依頼は残す。
        let left = run(old(), Cause::Content);
        assert_eq!(
            (prompts(&left), left.dropped),
            (vec!["2".to_owned()], vec!["1".to_owned()])
        );
        // 見分けられない失敗は、続けて 2 回で捨てる（回数は保存した控えから続ける）。
        let left = run(old(), Cause::Unknown);
        assert_eq!(prompts(&left), ["1", "2"]);
        assert!(left.dropped.is_empty());
        let saved = undelivered_from_value(&undelivered_to_value(&left.items));
        let left = run(saved, Cause::Unknown);
        assert_eq!(left.dropped, ["1"]);
        assert_eq!(prompts(&left), ["2", "2"]);
        // 中身に関わらない失敗は、何度でも残す。数の上限を超えたら、古い物から外して知らせる。
        let mut left = Left {
            items: old(),
            ..Left::default()
        };
        for _ in 1..MAX_ITEMS {
            left = run(left.items, Cause::Elsewhere);
            assert!(left.overflowed.is_empty() && left.dropped.is_empty());
        }
        assert_eq!(left.items.len(), MAX_ITEMS);
        let left = run(left.items, Cause::Elsewhere);
        assert_eq!(left.items.len(), MAX_ITEMS);
        assert_eq!(left.overflowed, ["1"]);
        assert!(told(&rx).is_empty());
    }

    #[test]
    fn 控えから外した依頼の文は_会話からも外し_もう会話にあると数えない() {
        let (tx, rx) = crate::wake::channel();
        let post = |n: usize| (format!("p-{n}"), quoted(&format!("本文 {n}")));
        let ask = |n: usize| {
            let (id, body) = post(n);
            request(&format!("[{id}] 人\n{body}"), &id)
        };
        let holds = |history: &[Message], n: usize| {
            let (id, body) = post(n);
            history
                .iter()
                .filter_map(Message::user_text)
                .any(|text| holds_post(text, &id, &body))
        };
        // 控えの文が、前の会話に残っているときと、圧縮で消えて今回の文に添えたとき。
        for present in [true, false] {
            let before = |count: usize| {
                let history: Vec<Message> = (0..count)
                    .filter(|_| present)
                    .map(|n| Message::User(ask(n).prompt))
                    .collect();
                let items: Vec<Undelivered> = (0..count)
                    .map(|n| Undelivered {
                        at: present.then_some(n),
                        ..ask(n)
                    })
                    .collect();
                (history, items)
            };
            // 断られて捨てた。
            let (mut history, items) = before(2);
            let handover = start(&tx, items, ask(2), &mut history);
            let left = handover.finish(End::Failed(Cause::Content), &mut history);
            assert_eq!((left.items.len(), left.dropped.len()), (1, 2));
            let known: Vec<bool> = (0..3).map(|n| holds(&history, n)).collect();
            assert_eq!(known, [false, false, true], "{history:?}");
            // 数の上限を超えて外した。残した控えの文は、そのまま。
            let (mut history, items) = before(MAX_ITEMS);
            let handover = start(&tx, items, ask(MAX_ITEMS), &mut history);
            let left = handover.finish(End::Stopped, &mut history);
            assert_eq!(left.overflowed.len(), 1);
            let known: Vec<bool> = (0..=MAX_ITEMS).map(|n| holds(&history, n)).collect();
            assert!(!known[0] && known[1..].iter().all(|known| *known));
        }
        assert!(told(&rx).is_empty());
    }

    #[test]
    fn 控えを捨てたら_その投稿を省いた依頼が渡っても_文に入っていなければ既読を付けない() {
        let (tx, rx) = crate::wake::channel();
        let ask = |text: &str, posts: &[&str]| Undelivered {
            posts: Some(read(posts)),
            ..request(text, "")
        };
        let mut history = vec![Message::User("[p-1] 人\n> 1\n".to_owned())];
        let dropped = Undelivered {
            at: Some(0),
            failures: MAX_UNKNOWN_FAILURES - 1,
            ..ask("[p-1] 人\n> 1\n", &["p-1"])
        };
        // 2 つ目は 1 つ目を「もう会話にある」と省いた。返す場所として、1 つ目の ID だけを書いている。
        let next = ask(
            &format!("2 thread \"p-1\". {}", mention_mark("p-2")),
            &["p-2", "p-1"],
        );
        let handover = start(&tx, vec![dropped], next, &mut history);
        let left = handover.finish(End::Failed(Cause::Unknown), &mut history);
        assert_eq!(left.dropped.len(), 1);
        assert_eq!(left.forgotten, ["p-1"]);
        let last = start(&tx, left.items, ask("3", &["p-3"]), &mut history);
        last.answering();
        assert_eq!(told(&rx), [read(&["p-2"]), read(&["p-3"])]);
    }

    #[test]
    fn 画像は今回の分と合わせて上限までを添え_超えた分は古い物からファイルの場所で渡す() {
        let dir = tempfile::tempdir().unwrap();
        let max = crate::attachment::MAX_IMAGES;
        let all: Vec<Image> = (0..max).map(|n| png(&n.to_string())).collect();
        let names = crate::post_image::save(dir.path(), "post", &all).unwrap();
        // 会話の添付（`~` の入る名前）も、控えの画像なら読む。
        let (chat, written) = crate::post_file::keep_image(Some(dir.path()), &png("貼った"));
        written.unwrap();
        let item = Undelivered {
            images: names.iter().cloned().chain([chat]).collect(),
            ..request("1", "p-1")
        };
        let (tx, _rx) = crate::wake::channel();
        let handover = Handover::new(tx, Carried::load(vec![item], Some(dir.path())), None);
        let mut images = vec![png("今回")];
        let prompt = handover.lend(&[], "2".to_owned(), &mut images, None);
        assert_eq!(images.len(), max);
        assert_eq!(images[max - 1], png("今回"));
        assert_eq!(images[max - 2].data, png("貼った").data);
        // 控えの 11 枚のうち 9 枚を添え、古い 2 枚は場所で渡す。
        for (index, name) in names.iter().enumerate() {
            assert_eq!(prompt.contains(name.as_str()), index < 2, "{prompt}");
        }
        assert!(prompt.contains("2 more image(s)"), "{prompt}");
    }

    #[test]
    fn 控えの画像は新しい方から要る枚数だけ読み_古い物は名前だけで場所を渡す() {
        let dir = tempfile::tempdir().unwrap();
        let all: Vec<Image> = (0..4).map(|n| png(&n.to_string())).collect();
        let names = crate::post_image::save(dir.path(), "post", &all).unwrap();
        // 古い 1 枚は、読めば画像でないと分かる物、もう 1 枚は消えた物。どちらも中身は読まない。
        std::fs::write(dir.path().join(&names[0]), "画像ではない").unwrap();
        crate::post_image::remove(dir.path(), &names[1..2]);
        let item = Undelivered {
            images: names.clone(),
            ..request("1", "p-1")
        };
        let load = |count| Carried::load_newest(vec![item.clone()], Some(dir.path()), count);
        let carried = load(2);
        let read: Vec<&String> = carried.images.iter().map(|(name, _)| name).collect();
        assert_eq!(read, [&names[2], &names[3]]);
        assert_eq!(
            (carried.older.as_slice(), carried.gone),
            (&names[..1], 1),
            "読まない物は、あるかだけを見る"
        );
        assert!(load(0).images.is_empty());
        let (tx, _rx) = crate::wake::channel();
        let mut images = Vec::new();
        let handover = Handover::new(tx, carried, None);
        let prompt = handover.lend(&[], "2".to_owned(), &mut images, None);
        assert_eq!(images.len(), 2);
        assert!(prompt.contains(&names[0]), "{prompt}");
        assert!(prompt.contains("1 more image(s)"), "{prompt}");
        assert!(prompt.contains("1 image(s) of the earlier"), "{prompt}");
    }

    #[test]
    fn 控えない依頼は_止めても失敗しても残さない() {
        let (tx, _rx) = crate::wake::channel();
        for end in [End::Stopped, End::Failed(Cause::Elsewhere)] {
            let mut history = Vec::new();
            let carried = Carried::load(vec![request("1", "p-1")], None);
            let handover = Handover::new(tx.clone(), carried, None);
            handover.entered("続けて", 0);
            let prompt = handover.lend(&history, "続けて".to_owned(), &mut Vec::new(), None);
            history.push(Message::User(prompt));
            let left = handover.finish(end, &mut history);
            let prompts: Vec<&str> = left.items.iter().map(|item| item.prompt.as_str()).collect();
            assert_eq!(prompts, ["1"], "元の依頼だけを残す");
        }
    }

    #[test]
    fn 会話に入る前に終わった依頼の画像は_ほかの控えに付けない() {
        let (tx, _rx) = crate::wake::channel();
        let carried = || Carried::load(vec![request("1", "p-1")], None);
        // 会話に入れる前に断られたスキル。
        let refused = Handover::new(tx.clone(), carried(), Some(request("/deploy", "p-2")));
        refused.attached(&[png("貼った")]);
        let mut history = Vec::new();
        let left = refused.finish(End::Failed(Cause::Unknown), &mut history);
        assert_eq!(left.items, [request("1", "p-1")]);
        assert!(left.unsaved.is_empty() && history.is_empty());
        // 受け箱に戻る依頼・確認の答えを待つ依頼。
        let waiting = Handover::new(tx, carried(), Some(request("/deploy", "p-2")));
        waiting.attached(&[png("貼った")]);
        waiting.withdraw();
        let left = waiting.finish(End::Settled, &mut history);
        assert_eq!(left.items, [request("1", "p-1")]);
        assert!(left.unsaved.is_empty() && history.is_empty());
    }

    #[test]
    fn 上限を超える控えは新しい方を残して切り_切ったことを書いて既読を付けない() {
        let (texts, cut) = fit(
            vec![
                (0, "あ".repeat(5)),
                (1, "い".repeat(5)),
                (2, "う".repeat(5)),
            ],
            7,
        );
        assert!(texts[0].starts_with("\n[5 characters"), "{texts:?}");
        assert!(texts[1].starts_with("いい\n[3 characters"), "{texts:?}");
        assert_eq!(texts[2], "う".repeat(5));
        let numbers: Vec<usize> = cut.iter().map(|(index, _)| *index).collect();
        assert_eq!(numbers, [1, 0]);
        let (tx, rx) = crate::wake::channel();
        let items = vec![
            request(&"長".repeat(CARRY_LIMIT), "p-1"),
            request("短い", "p-2"),
        ];
        let mut history = Vec::new();
        let handover = start(&tx, items, request("次", "p-3"), &mut history);
        let sent = history[0].user_text().unwrap();
        assert!(sent.chars().count() < CARRY_LIMIT + 1_000);
        assert!(sent.contains("[2 characters of this message were cut"));
        handover.answering();
        assert_eq!(told(&rx), [read(&["p-2"]), read(&["p-3"])]);
    }

    /// 引用が 2 つ入る依頼（閉じた形。「頭」のあとと「束」のあとに入る）。
    fn quoting() -> Undelivered {
        let prompt = "頭本文\n束本文".to_owned();
        let second = prompt.find("束").unwrap() + "束".len();
        Undelivered {
            quotes: vec![
                Quoted::new("q-1".to_owned(), false, "頭".len()),
                Quoted::new("q-2".to_owned(), false, second),
            ],
            prompt,
            posts: Some(read(&["p-1"])),
            ..Undelivered::default()
        }
    }

    /// 引用の中身（1 つ目は全文、2 つ目は途中まで）。`word` で中身を変える。
    fn shown(word: &'static str) -> impl FnMut(&str, &Quoted) -> (String, bool) {
        move |_, quote| (format!("<{}{word}>", quote.post), quote.post == "q-1")
    }

    #[test]
    fn 引用は渡らなければ_id_と位置に戻り_次は会話の文ごと今の中身になる() {
        let closed = quoting();
        // 保存して読み戻しても同じ。引用の無い控えには、引用の欄を書かない。
        let value = undelivered_to_value(std::slice::from_ref(&closed));
        assert_eq!(
            undelivered_from_value(&value),
            std::slice::from_ref(&closed)
        );
        let plain = undelivered_to_value(&[request("頼む", "p-1")]);
        assert!(plain[0].get(QUOTES_KEY).is_none());

        let mut items = vec![closed.clone()];
        open_carried(&mut items, &mut [], shown("前"));
        let opened = items.remove(0);
        assert_eq!(opened.prompt, "頭<q-1前>本文\n束<q-2前>本文");
        // 前後に添え物の付いた文で会話に入り、渡らずに終わる。
        let (tx, rx) = crate::wake::channel();
        let handover = Handover::new(tx, Carried::default(), Some(opened.clone()));
        let entered = format!("メモ\n{}\n[画像]", opened.prompt);
        handover.entered(&entered, 0);
        let mut history = vec![Message::User(entered)];
        let left = handover.finish(End::Failed(Cause::Elsewhere), &mut history);
        assert!(told(&rx).is_empty());
        let bare = format!("メモ\n{}\n[画像]", closed.prompt);
        assert_eq!(history, [Message::User(bare.clone())]);
        assert_eq!((&left.items[0].prompt, left.items[0].at), (&bare, Some(0)));

        // 次の依頼では、会話に残った文と控えの両方に、そのときの中身が入る。渡ったら、全文を入れた元だけを読んだとする。
        let mut items = left.items;
        open_carried(&mut items, &mut history, shown("後"));
        let now = "メモ\n頭<q-1後>本文\n束<q-2後>本文\n[画像]";
        assert_eq!(history, [Message::User(now.to_owned())]);
        let (tx, rx) = crate::wake::channel();
        let handover = Handover::new(tx, Carried::load(items, None), None);
        handover.lend(&history, "次".to_owned(), &mut Vec::new(), None);
        handover.answering();
        assert_eq!(told(&rx), [read(&["p-1", "q-1"])]);
        assert!(handover.finish(End::Settled, &mut history).items.is_empty());
        assert_eq!(history, [Message::User(now.to_owned())]);
    }

    #[test]
    fn 引用のある控えを上限で切って渡したときは_会話から文ごと外して添え直す() {
        let mut items = vec![quoting()];
        items[0].prompt.push_str(&"長".repeat(CARRY_LIMIT));
        open_carried(&mut items, &mut [], shown("秘密"));
        let (tx, _rx) = crate::wake::channel();
        let handover = Handover::new(tx, Carried::load(items, None), None);
        let sent = handover.lend(&[], "次".to_owned(), &mut Vec::new(), None);
        assert!(sent.contains("<q-1秘密>"));
        let mut history = vec![Message::User(sent)];
        let left = handover.finish(End::Stopped, &mut history);
        let Message::User(text) = &history[0] else {
            panic!("依頼の文のはず");
        };
        assert!(!text.contains("秘密") && text.ends_with('次'), "{text}");
        assert_eq!(left.items[0].at, None);
        assert!(!left.items[0].prompt.contains("秘密"));
    }

    #[test]
    fn 保存した位置が文に合わない引用は_入れずに文をそのまま残す() {
        let mut item = quoting();
        item.quotes[0].at = 1;
        item.quotes[1].at = 10_000;
        let mut items = vec![item];
        open_carried(&mut items, &mut [], shown("前"));
        assert_eq!(items[0].prompt, quoting().prompt);
        close_carried(&mut items, &mut [], &[]);
        assert_eq!(items[0].prompt, quoting().prompt);
    }

    #[test]
    fn ツールで読んだ投稿は_全文が会話に入り_次の答えが始まってから知らせる() {
        let (tx, rx) = crate::wake::channel();
        let handover = Handover::new(tx, Carried::default(), None);
        let shown = |id: &str, text: &str| ShownPost {
            channel: "c".to_owned(),
            id: id.to_owned(),
            body: quoted(text),
        };
        handover.hold(Some(Box::new(ShownPosts(vec![
            shown("p-1", "短い"),
            shown("p-2", "長い\n本文"),
        ]))));
        handover.recorded(&[Message::Tool {
            id: "t".to_owned(),
            name: "read_thread".to_owned(),
            // 2 つ目は途中で切れている。
            content: "[p-1] @user\n> 短い\n\n[p-2] @user\n> 長い".to_owned(),
            is_error: false,
            attachments: Vec::new(),
        }]);
        assert!(told(&rx).is_empty(), "まだモデルに渡っていない");
        handover.answering();
        assert_eq!(told(&rx), [read(&["p-1"])]);
    }

    /// 会話を丸ごと送る接続（API）は、答えの途中でも会話が長すぎると断る。会話を作り直したら、読んだことにしない。
    #[test]
    fn api_の答えは_最後まで読むか作業が終わるまで_ツールで読んだ投稿を知らせない() {
        let answered = |then: &dyn Fn(&Handover)| {
            let (tx, rx) = crate::wake::channel();
            let handover = Handover::new(tx, Carried::default(), Some(request("依頼", "p-0")));
            handover.hold(Some(Box::new(ShownPosts(vec![ShownPost {
                channel: "c".to_owned(),
                id: "p-1".to_owned(),
                body: quoted("本文"),
            }]))));
            handover.accepted(&[Message::Tool {
                id: "t".to_owned(),
                name: "read_thread".to_owned(),
                content: "[p-1] @user\n> 本文".to_owned(),
                is_error: false,
                attachments: Vec::new(),
            }]);
            // 依頼の文は、会話を作り直しても添え直すので、答え始めたら渡ったとする。
            assert_eq!(told(&rx), [read(&["p-0"])]);
            then(&handover);
            told(&rx)
        };
        let finish = |handover: &Handover| {
            handover.finish(End::Stopped, &mut Vec::new());
        };
        assert_eq!(answered(&Handover::read_through), [read(&["p-1"])]);
        // 途中で止めても、会話は残る。
        assert_eq!(answered(&finish), [read(&["p-1"])]);
        let replaced = |handover: &Handover| {
            handover.history_replaced();
            handover.accepted(&[]);
            handover.read_through();
            finish(handover);
        };
        assert_eq!(answered(&replaced), []);
    }
}
