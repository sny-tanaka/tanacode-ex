//! 作業中に送られた依頼を、作業の切れ目（ツールの結果をモデルに返す直前）で届けるための決まり。
//!
//! - 依頼は最後まで順番待ち（`Agent::inbox`）に置き、切れ目ごとに 1 件だけ選びます（[`pick`]）。
//! - 途中で届けるのは、人が書いた、今の作業と同じ場所の依頼だけです。ほかの場所の依頼・予約・ほかのエージェントの投稿は、
//!   今の作業に混ざらないよう作業の後に始めます。
//! - 渡した依頼は、モデルの会話に入ったと分かったとき（[`News::Arrived`]）に順番待ちから外れます。入らなかったと分かれば
//!   順番待ちに戻ります（[`News::Returned`]）。CLI が落ちたときなど、どちらか分からなければ（[`News::Unknown`]）自動では
//!   送り直さず、もう一度送るかを人が選びます。だから失わず、二重にも届きません。
//!
//! ここは画面にも通信にも触らない判断だけを持ちます。順番待ちの書き換えは `core::steering`、切れ目の判断は `runtime` です。

use crate::handover::Undelivered;
use crate::judge::Added;
use crate::store::{Delivery, DeliveryReason};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// 依頼を書いた場所。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// エージェントとの 1 対 1 の会話。
    Conversation,
    /// チャンネルのスレッド（チャンネルの ID と根の投稿の ID）。
    Thread { channel: String, root: String },
}

/// 順番待ちの依頼を、今の作業から見た種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    /// 途中で届けられる。
    Steers,
    /// 同じ場所の依頼だが、途中では届けられない。後ろの同じ場所の依頼も、追い越さないよう待つ。
    Blocks,
    /// 別の場所の依頼。追い越してよい。
    Elsewhere,
    /// 質問や確認への回答など、アプリの知らせ。始まるまで何も届けない。
    Notice,
}

/// 依頼を誰が書いたか（`judge::Task` から決める）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Writer {
    User,
    Agent,
    /// アプリの知らせと、質問への回答。
    Notice,
}

impl Writer {
    pub(crate) fn of(task: &crate::judge::Task) -> Self {
        use crate::judge::Task;
        match task {
            Task::User(_) => Self::User,
            Task::OtherAgent(_) | Task::OwnNote => Self::Agent,
            Task::App | Task::Resume | Task::Answers(_) => Self::Notice,
        }
    }
}

/// 依頼の投稿が全部同じスレッドにあれば、その場所。1 対 1 の依頼なら会話。
pub(crate) fn place(
    delivery: &Delivery,
    root_of: impl Fn(&str, &str) -> Option<String>,
) -> Option<Place> {
    if delivery.typed().is_some() || delivery.channel.is_empty() {
        return Some(Place::Conversation);
    }
    let posts = match &delivery.reason {
        DeliveryReason::Unmentioned { posts, .. } => posts.as_slice(),
        _ => std::slice::from_ref(&delivery.post),
    };
    let mut roots = posts.iter().map(|post| root_of(&delivery.channel, post));
    let first = roots.next()??;
    roots
        .all(|root| root.as_ref() == Some(&first))
        .then(|| Place::Thread {
            channel: delivery.channel.clone(),
            root: first,
        })
}

/// 中身をモデルに見せる画像の、置き場での名前。ほかのファイルは、場所が依頼の文に入っています。
pub(crate) fn shown_images(delivery: &Delivery) -> impl Iterator<Item = &String> {
    delivery
        .images
        .iter()
        .filter(|name| !crate::post_file::is_file(name))
}

/// 始めるときの処理（スキル・MCP の prompt と resource・アップデートの待ち）が不要な依頼か。`images` は、画像を添えた依頼も
/// 途中で届けられる接続とモデルか。
fn plain(delivery: &Delivery, images: bool) -> bool {
    (images || shown_images(delivery).next().is_none())
        && delivery.skill.is_none()
        && delivery.mcp_prompt.is_none()
        && delivery.mcp_resources.is_empty()
        && !delivery.after_update
        && !delivery.text.trim_start().starts_with('/')
        && delivery.typed().is_none_or(|typed| typed.leaving.is_none())
}

fn fit(work: &Place, at: Option<&Place>, writer: Writer, delivery: &Delivery, images: bool) -> Fit {
    if writer == Writer::Notice {
        return Fit::Notice;
    }
    // 会話の入力欄から送った依頼は、スレッドの作業中でも、その会話に出ている今の作業への依頼とみなす。
    let here = at == Some(work) || at == Some(&Place::Conversation);
    match (here, writer) {
        (false, _) => Fit::Elsewhere,
        (true, Writer::User) if plain(delivery, images) => Fit::Steers,
        (true, _) => Fit::Blocks,
    }
}

/// 場所が `work` の作業に、次の切れ目で届ける依頼の位置。同じ場所の依頼は追い越しません。`images` は、画像を添えた依頼も
/// 途中で届けられる接続とモデルか。
pub(crate) fn pick<'a>(
    work: &Place,
    waiting: impl IntoIterator<Item = &'a Delivery>,
    writer: impl Fn(&Delivery) -> Writer,
    root_of: impl Fn(&str, &str) -> Option<String>,
    images: bool,
) -> Option<usize> {
    let mut found = None;
    let mut blocked = false;
    for (position, delivery) in waiting.into_iter().enumerate() {
        // 保留している依頼（「開始」を待つ）があれば、人が答えるまで何も届けない。
        if delivery.typed().is_some_and(|typed| typed.held) {
            return None;
        }
        let at = place(delivery, &root_of);
        match fit(work, at.as_ref(), writer(delivery), delivery, images) {
            Fit::Notice => return None,
            Fit::Blocks => blocked = true,
            Fit::Steers if !blocked && found.is_none() => found = Some(position),
            Fit::Steers | Fit::Elsewhere => {}
        }
    }
    found
}

/// 渡している途中の依頼。順番待ちから出して持つので、取り消し・まとめ・次の作業の選択に入りません。
#[derive(Clone, Debug)]
pub(crate) struct Handing {
    pub delivery: Delivery,
    /// 順番待ちの元の位置。
    pub position: usize,
}

/// 切れ目で会話に足す依頼。
pub(crate) struct Order {
    /// モデルに渡す文と、入っている投稿。案内（[`message`]）は、接続に必要なら付いている。
    pub request: Undelivered,
    /// 添えた画像。文と必ず一緒に渡す。
    pub images: Vec<crate::attachment::Image>,
    /// 判定に見せる人の文。
    pub added: Added,
    /// 1 対 1 の依頼に添えたファイル（置き場での名前）。届いてすぐ読めるよう、渡す前から見せてよい物にする。
    pub files: Vec<String>,
    /// 圧縮のあとの再開の文に残す文（添えた物の案内つき）。判定には見せない。
    pub text: String,
}

/// Runtime から画面への知らせ。
pub(crate) enum News {
    /// 切れ目に来た。届ける依頼があれば 1 件返す。
    Next(tokio::sync::oneshot::Sender<Order>),
    /// 渡した依頼がモデルに届いた。
    Arrived,
    /// 渡した依頼は届かなかった。`refused` なら、この接続とモデルでは作業の途中に届けられない。
    Returned { refused: bool },
    /// 渡した依頼が届いたか分からない。
    Unknown,
    /// 渡した依頼は、今の作業には届けられない（足すとコンテキストに収まらない・モデルが画像を読めない）。会話が圧縮される
    /// までは選ばない。ほかの依頼は、この依頼が無くなれば届けられる。
    Later,
}

/// 途中で届ける依頼が待っているかの印。画面が毎フレーム合わせ、Runtime は立っているときだけ画面に聞きます。
#[derive(Clone, Default)]
pub(crate) struct Waiting(Arc<AtomicBool>);

impl Waiting {
    pub(crate) fn set(&self, waiting: bool) {
        self.0.store(waiting, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 途中で届ける依頼の頭に付ける、モデルへの案内。
const HEAD: &str = "[tanacode-ex] The user sent this message while you were working. Take it into account and continue the current work.";

/// モデルに渡す文。
pub(crate) fn message(prompt: &str) -> String {
    format!("{HEAD}\n\n{prompt}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::judge::UserText;
    use crate::store::Typed;

    /// 1 対 1 の会話で人が送った依頼。
    pub(crate) fn typed(text: &str) -> Delivery {
        Delivery {
            header: String::new(),
            text: text.to_owned(),
            parts: UserText::own(text),
            prompt: text.to_owned(),
            channel: String::new(),
            post: String::new(),
            images: Vec::new(),
            after_update: false,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason: DeliveryReason::Typed(Typed::new(Vec::new())),
        }
    }

    /// チャンネル `c` の投稿 `post` の依頼。根の ID は投稿の ID の `/` より前とする。
    fn post(post: &str, reason: DeliveryReason) -> Delivery {
        Delivery {
            channel: "c".to_owned(),
            post: post.to_owned(),
            read_posts: vec![post.to_owned()],
            reason,
            ..typed("投稿")
        }
    }

    fn unmentioned(posts: &[&str]) -> Delivery {
        post(
            posts[posts.len() - 1],
            DeliveryReason::Unmentioned {
                posts: posts.iter().map(|id| (*id).to_owned()).collect(),
                included: Vec::new(),
                thread: true,
            },
        )
    }

    fn root_of(_: &str, post: &str) -> Option<String> {
        post.split('/').next().map(str::to_owned)
    }

    fn thread(root: &str) -> Place {
        Place::Thread {
            channel: "c".to_owned(),
            root: root.to_owned(),
        }
    }

    /// 書き手は、投稿の ID に `agent` か `notice` が入っていればそれ、ほかは人。
    fn picked(work: &Place, waiting: &[Delivery]) -> Option<usize> {
        let writer = |delivery: &Delivery| {
            if delivery.post.contains("agent") {
                Writer::Agent
            } else if delivery.post.contains("notice") {
                Writer::Notice
            } else {
                Writer::User
            }
        };
        pick(work, waiting, writer, root_of, true)
    }

    #[test]
    fn 画像つきの依頼は_画像を渡せない接続とモデルでだけ作業の後に回し_ほかのファイルは止めない() {
        let with = |name: &str| Delivery {
            images: vec![name.to_owned()],
            ..typed("見て")
        };
        let file = "chat-1~a.pdf".to_owned();
        for (name, images, found) in [
            ("a.png", true, Some(0)),
            // 文だけを先に届けず、後ろの依頼も追い越さない。
            ("a.png", false, None),
            (file.as_str(), false, Some(0)),
        ] {
            let waiting = [with(name), typed("次")];
            let place = Place::Conversation;
            let picked = pick(&place, &waiting, |_| Writer::User, root_of, images);
            assert_eq!(picked, found, "{name} {images}");
        }
    }

    #[test]
    fn 途中で届けるのは_人が書いた今の作業と同じ場所の依頼だけ() {
        let mention = |id: &str| post(id, DeliveryReason::Mention);
        let talk = Place::Conversation;
        assert_eq!(picked(&talk, &[typed("追加")]), Some(0));
        // スレッドの作業中は、会話の入力欄からの依頼も、同じスレッドの返信も（メンションの有無を問わず）届ける。
        assert_eq!(picked(&thread("a"), &[typed("追加")]), Some(0));
        assert_eq!(picked(&thread("a"), &[mention("a/1")]), Some(0));
        assert_eq!(
            picked(&thread("a"), &[unmentioned(&["a/1", "a/2"])]),
            Some(0)
        );
        // 別の場所の依頼・ほかのエージェントの投稿・2 つのスレッドにまたがる束は届けない。
        assert_eq!(picked(&talk, &[mention("a/1")]), None);
        assert_eq!(picked(&thread("a"), &[mention("b/1")]), None);
        assert_eq!(picked(&thread("a"), &[mention("a/agent")]), None);
        assert_eq!(picked(&thread("a"), &[unmentioned(&["a/1", "b/1"])]), None);
        let other = Delivery {
            channel: "d".to_owned(),
            ..mention("a/1")
        };
        assert_eq!(picked(&thread("a"), &[other]), None);
    }

    #[test]
    fn 同じ場所の依頼は追い越さず_別の場所の依頼は追い越す() {
        let mention = |id: &str| post(id, DeliveryReason::Mention);
        let work = thread("a");
        assert_eq!(picked(&work, &[mention("b/1"), mention("a/1")]), Some(1));
        assert_eq!(picked(&work, &[mention("a/1"), mention("a/2")]), Some(0));
        assert_eq!(picked(&work, &[mention("a/agent"), mention("a/1")]), None);
        // 回答や確認の知らせが待っていれば、前にあっても後ろにあっても何も届けない。
        assert_eq!(picked(&work, &[mention("a/1"), mention("b/notice")]), None);
        assert_eq!(picked(&work, &[mention("b/notice"), mention("a/1")]), None);
    }

    #[test]
    fn 始めるときの処理が必要な依頼と_保留や取り消しの途中の依頼は届けない() {
        let with = |change: fn(&mut Delivery)| {
            let mut delivery = typed("追加");
            change(&mut delivery);
            delivery
        };
        fn mark(delivery: &mut Delivery, change: impl Fn(&mut Typed)) {
            if let DeliveryReason::Typed(typed) = &mut delivery.reason {
                change(typed);
            }
        }
        for delivery in [
            with(|d| d.after_update = true),
            with(|d| d.text = "/review".to_owned()),
            with(|d| d.skill = Some(crate::skills::Invoked::new("review".to_owned(), None))),
            with(|d| mark(d, |typed| typed.leaving = Some("t".to_owned()))),
        ] {
            // 後ろの依頼も、追い越さないよう待つ。
            let waiting = [delivery, typed("次")];
            assert_eq!(picked(&Place::Conversation, &waiting), None);
        }
        let held = with(|d| mark(d, |typed| typed.held = true));
        assert_eq!(picked(&Place::Conversation, &[typed("前"), held]), None);
    }
}
