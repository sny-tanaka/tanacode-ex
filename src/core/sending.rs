//! エージェントへの依頼を始める処理。Mac の入力欄とスマホで同じです。
//!
//! 添付を保存先に置いて送る形にし、すぐ始められないとき（`Hold`）は受け箱に積みます。

use super::{
    ChatItem, Core, Effect, InputEffect, InputPlace, Returned, ReturnedFiles, ReturnedInput, Shown,
    WaitingSkill,
};
use crate::{
    attachment::Image,
    channel::PostQuote,
    judge::{InsertedText, Task, TextPart, UserText},
    mcp, persona,
    post_file::{self, Copying, State},
    review::ReviewComment,
    runtime::Request,
    scheduled::By,
    store::{self, Delivery, DeliveryReason, NoticeKind},
};

/// 入力欄に書いた物。画面が 1 つにまとめて渡します。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Written {
    /// 打った本文（貼り付けのチップの中身は入らない）。コマンドと `@サーバー:URI` は、これだけから読む。
    pub body: String,
    /// `body` のうち、人が打っていない部分（分けられない文なら `None`）。
    pub inserted: InsertedText,
    /// 貼り付けのチップの中身。
    pub pastes: Vec<String>,
    pub items: Vec<Attachment>,
    pub quote: Option<PostQuote>,
}

impl Written {
    /// 送る文 `text` を、書いた人ごとに分けます。貼り付けのチップの中身は、人が貼り付けて送った文とし、`comments` に
    /// 引用したコードは引用とします。
    pub(crate) fn split(&self, text: &str, comments: &[ReviewComment]) -> UserText {
        let Some(mut inserted) = self.inserted.clone() else {
            return UserText::Unknown;
        };
        inserted.extend(self.pastes.iter().cloned().map(TextPart::Pasted));
        inserted.extend(comments.iter().map(ReviewComment::part));
        UserText::split(text, &inserted)
    }
}

/// 送る文: 本文に、貼り付けた文を貼った順に続けます（間は空行 1 つ。エージェントに届く中身を欠かさない）。
/// 本文が空なら貼り付けた文だけ。
pub(crate) fn with_pastes(text: &str, pastes: &[String]) -> String {
    std::iter::once(text)
        .chain(pastes.iter().map(String::as_str))
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 入力欄から送った結果（`Core::submit`）。
#[derive(Debug, PartialEq)]
enum Sent {
    Started,
    /// すぐ始められないので、受け箱に積んだ。
    Queued(Hold),
    /// 送らなかった（理由は知らせてある）。
    Refused,
    /// 候補に無い `/mcp__…` なので、MCP の接続を待つ。
    Connecting,
    /// 組み込みのコマンド（まだ動かしていない）。
    Builtin(crate::commands::Builtin),
    OutputStyle(String),
}

/// 順番を待つ依頼に添えた画像の写しの頭（始めたら消す）。
pub(crate) const QUEUE_HEAD: &str = "queued";
/// 予約した投稿に添えた物の頭（投稿した後も、投稿が同じ名前を指す）。
pub(crate) const SCHEDULED_HEAD: &str = "scheduled";

/// 入力欄に添えた物。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Attachment {
    /// 依頼に中身を添えられる画像。
    Image(Image),
    /// 置き場に写したファイル（写している途中の物も）。
    File(Copying),
}

impl From<Image> for Attachment {
    fn from(image: Image) -> Self {
        Self::Image(image)
    }
}

impl Attachment {
    /// 下書きの印に使う、名前・大きさ・写し終えたか。
    pub(crate) fn signature(&self) -> (&str, u64, bool) {
        match self {
            Self::Image(image) => (&image.name, image.data.len() as u64, true),
            Self::File(file) => (
                file.stored_name(),
                file.info().map_or(0, |info| info.size),
                file.state() == State::Ready,
            ),
        }
    }

    /// ファイルとして読んだ物が、依頼に中身を添えられる画像だったなら画像にした物。断られて欄に戻ることもあるので、
    /// 元の物からは取り出しません。
    pub(crate) fn settled(&self) -> Self {
        match self {
            Self::File(file) if file.state() == State::Ready => {
                file.image().map_or_else(|| self.clone(), Self::Image)
            }
            _ => self.clone(),
        }
    }

    /// 画像の中身（テストで確かめる）。
    #[cfg(test)]
    pub(crate) fn image(&self) -> Option<&Image> {
        match self {
            Self::Image(image) => Some(image),
            Self::File(_) => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn file(&self) -> Option<&Copying> {
        match self {
            Self::Image(_) => None,
            Self::File(file) => Some(file),
        }
    }
}

/// 送るために置き場に置いた物。始められなかったら、`Core::take_back` で元に戻せます。
#[derive(Default)]
pub(crate) struct Placed {
    /// 置き場の名前（添えた順）。
    pub names: Vec<String>,
    /// 名前を変えたファイルの、前の名前（画像は `None`）。`names` と同じ並び。
    pub before: Vec<Option<String>>,
}

/// エージェントに送る形にした依頼（`Core::outgoing`）。
pub(crate) struct Outgoing {
    /// 一言を足す前の文（受け箱に積むときに持たせ、取り消したら入力欄に戻す）。
    pub text: String,
    /// 会話に出す文（添えた画像の名前の一言を足した物。ファイルはすぐ後ろの行に記録する）。
    pub shown: String,
    /// モデルに渡す文（ファイルの場所の案内を足した物）。
    pub prompt: String,
    /// 会話の題のもと。
    pub title: String,
    /// `text` を、書いた人ごとに分けた物（送る側が決める。決めなければ分けられない文）。
    pub parts: crate::judge::UserText,
    pub request: Request,
    pub placed: Placed,
}

/// 人の依頼を、今は始めずに受け箱に取っておくわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// アップデートの区切りを待つ間。
    Update,
    /// worktree の node_modules を用意している間。
    Worktree,
    /// 作業中。
    Busy,
    /// 手は空いているが、受け箱に先に待っている依頼がある（追い越さない）か、前に落ちたアプリの CLI を止めている途中。
    Behind,
}

/// 受け箱に取っておく人の依頼が、文のほかに呼んだ物（始めるときに Runtime へ渡す）。
#[derive(Default)]
pub(crate) struct Called {
    pub skill: Option<crate::skills::Invoked>,
    pub mcp_prompt: Option<mcp::PromptCall>,
    pub resources: Vec<mcp::ResourceMention>,
    /// 引用した会話の行。
    pub quote: Option<crate::channel::PostQuote>,
}

/// 作業フォルダ `workspace` の人格 `persona` の定義で決まる、使ってよいツール（定義が無ければ、すべて）。
pub(crate) fn persona_tools(
    persona: Option<&str>,
    workspace: Option<&std::path::Path>,
) -> persona::ToolPolicy {
    workspace
        .zip(persona)
        .and_then(|(workspace, name)| persona::find(workspace, name))
        .map(|found| found.tools)
        .unwrap_or_default()
}

impl Core {
    /// 入力欄の物を送ります。始めたか受け箱に積んだときのほかは、直して送れるよう、文と添付を入力欄の前に戻します。
    pub(super) fn send_written(&mut self, agent: &str, written: Written, shown: &Shown) {
        use crate::commands::Builtin;
        let index = self.agent_index(agent);
        let Some(index) = index.filter(|&index| !self.agents[index].archived) else {
            self.refuse(self.l.t("send_archived"));
            return self.give_back(agent, written);
        };
        // 前に送った文がまだ接続を待っていれば、この送信に置き換える。
        self.agents[index].connect_wait = None;
        let command = |written: Written| Written {
            // コマンドは文だけを消し、チップなどは残す。
            body: String::new(),
            inserted: Some(Vec::new()),
            ..written
        };
        match self.submit(index, &written, false, shown) {
            Sent::Started => self.settle_sent(index, None),
            Sent::Queued(hold) => self.settle_sent(index, Some(hold)),
            Sent::Refused => self.give_back(agent, written),
            Sent::Connecting => {
                self.give_back(agent, written.clone());
                let written = Box::new(written);
                self.agents[index].connect_wait = Some(written.clone());
                self.tell_input(InputEffect::Waiting {
                    agent: agent.to_owned(),
                    written,
                });
            }
            Sent::Builtin(builtin) => {
                self.give_back(agent, command(written));
                match builtin {
                    Builtin::Compact => {
                        if let Err(key) = self.start_compact(index, shown) {
                            self.refuse(self.l.t(key));
                        }
                    }
                    Builtin::Export => self.tell_input(InputEffect::OpenExport {
                        agent: agent.to_owned(),
                    }),
                    Builtin::OutputStyle => self.output_style_command(index, ""),
                    Builtin::ReloadPlugins => {
                        self.reload_plugins(index);
                        self.agents[index].latest += 1;
                    }
                }
            }
            Sent::OutputStyle(name) => {
                self.give_back(agent, command(written));
                self.output_style_command(index, &name);
            }
        }
    }

    /// 送った後の片付け。添えたレビューのコメントを消します。
    fn settle_sent(&mut self, index: usize, hold: Option<Hold>) {
        let key = &self.agents[index].key;
        if self.review_comments.contains_key(key) {
            self.review_comments.remove(key);
        }
        if hold == Some(Hold::Worktree) {
            self.inform(self.l.t("worktree_preparing_queued"));
        }
    }

    fn tell_input(&mut self, effect: InputEffect) {
        self.effects.push(Effect::Input(effect));
    }

    /// 断った物を、入力欄の前に戻します（待つ間に書いた文は、後ろに残る）。
    fn give_back(&mut self, agent: &str, written: Written) {
        self.tell_input(InputEffect::Return(Box::new(ReturnedInput {
            place: InputPlace::Agent(agent.to_owned()),
            at: Returned::Front,
            text: written.body,
            inserted: written.inserted,
            pastes: written.pastes,
            files: ReturnedFiles::Held(written.items),
            quote: written.quote,
        })));
    }

    /// 入力欄の文を、時刻を指定して送るよう予約します。予約には文だけを保存するので、貼り付けのチップは本文に戻します。
    pub(super) fn schedule_written(&mut self, agent: &str, written: Written, at: u64) {
        let index = self.agent_index(agent);
        let Some(index) = index.filter(|&index| !self.agents[index].archived) else {
            self.refuse(self.l.t("send_archived"));
            return self.give_back(agent, written);
        };
        // 同じ文が接続を待っていれば、予約とは別に送らないよう、待つのをやめる。
        self.agents[index].connect_wait = None;
        let text = with_pastes(&written.body, &written.pastes);
        // 人が入力欄で打った文の `@サーバー:URI` も、入力欄から送るのと同じく拾い、予約に持たせる。
        let resources = self.typed_resource_mentions(index, &written.body);
        let now = store::now_secs();
        let Ok(message) = self.scheduled.add(agent, &text, at, By::User, now) else {
            self.refuse(self.l.t("schedule_past"));
            return self.give_back(agent, written);
        };
        let parts = written.split(&text, &[]);
        self.scheduled.set_parts(&message.id, &parts);
        if !resources.is_empty() {
            self.scheduled.set_resources(&message.id, &resources);
        }
        if let Some(quote) = &written.quote {
            self.scheduled.set_quote(&message.id, quote);
        }
        let text = self.l.t("schedule_added");
        let text = text.replace("{time}", &super::post_clock(at, now));
        self.effects.push(Effect::Success(text));
    }

    /// アプリが組んだ文（ウォークスルーの質問など）をすぐ送ります。動いている間と、先に待っている依頼がある間（追い越さない）
    /// は、送らずに入力欄に入れておきます。
    pub(super) fn send_prompt(
        &mut self,
        agent: &str,
        prompt: String,
        parts: UserText,
        shown: &Shown,
    ) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        let found = &self.agents[index];
        if found.busy || found.archived || !found.inbox.is_empty() {
            self.tell_input(InputEffect::Return(Box::new(ReturnedInput {
                place: InputPlace::Agent(agent.to_owned()),
                at: Returned::Back,
                text: prompt,
                inserted: parts.inserted(),
                pastes: Vec::new(),
                files: ReturnedFiles::Held(Vec::new()),
                quote: None,
            })));
            self.inform(self.l.t("prompt_moved_to_input"));
            return;
        }
        let item = ChatItem::User(prompt.clone());
        let request = Request::Prompt(prompt.clone());
        match self.start_run(index, item, request, &prompt, Task::User(parts), shown) {
            Ok(()) => self.agents[index].latest += 1,
            Err(key) => self.refuse(self.l.t(key)),
        }
    }

    /// MCP の接続が終わったエージェントの、待っていた文を送り直します（今度は、つないだサーバーの prompts で引数を当てる。
    /// 無い物と、必須が足りない物は、知らせて入力欄に残す）。欄を書き換えていれば、画面が先に待つのをやめています。
    /// 送り直せないときは、欄に残っている文を後で送れます。
    pub(crate) fn resend_connected(&mut self, shown: &Shown) {
        for agent in std::mem::take(&mut self.mcp_connected) {
            let Some(index) = self.agent_index(&agent) else {
                continue;
            };
            let mut sent = None;
            // 待つ間にサーバーを止めていれば（オフライン・アーカイブ）、もう待っていない。
            if let Some(written) = self.agents[index].connect_wait.take() {
                if shown.selected.as_ref() != Some(&agent) {
                    let text = self.l.t("mcp_prompt_not_resent");
                    self.inform(text.replace("{agent}", &self.agents[index].name));
                } else {
                    let hold = match self.submit(index, &written, true, shown) {
                        Sent::Started => Some(None),
                        Sent::Queued(hold) => Some(Some(hold)),
                        _ => None,
                    };
                    if let Some(hold) = hold {
                        self.settle_sent(index, hold);
                        sent = Some(written);
                        // スマホへの公開は、この回ではもう済んでいる。
                        self.wake_after(std::time::Duration::ZERO);
                    }
                }
            }
            self.tell_input(InputEffect::WaitEnded { agent, sent });
        }
    }

    /// 入力欄から送られた物 `written` で、エージェント `current` の作業を始めるか、すぐ始められなければ受け箱に積みます。断った
    /// 理由はここで知らせます。`resent` は、MCP の接続を待って送り直している文か（まだ候補に無くても、もう接続を待たない）。
    fn submit(
        &mut self,
        current: usize,
        written: &Written,
        resent: bool,
        shown_now: &Shown,
    ) -> Sent {
        let Written {
            body,
            pastes,
            items,
            quote,
            ..
        } = written;
        let quote = quote.clone();
        // コードへのレビューコメントを添える。
        let key = &self.agents[current].key;
        let comments = self.review_comments.get(key).cloned().unwrap_or_default();
        let comments = comments.as_slice();
        // 貼り付けのチップは本文に戻して送る（会話にも、エージェントにも中身が届く）。
        let text = with_pastes(body, pastes);
        if text.trim().is_empty() && comments.is_empty() && items.is_empty() {
            return Sent::Refused;
        }
        let copying = |item: &Attachment| matches!(item, Attachment::File(file) if file.state() != State::Ready);
        if items.iter().any(copying) {
            self.inform(self.l.t("attach_copying_wait"));
            return Sent::Refused;
        }
        let items: Vec<Attachment> = items.iter().map(Attachment::settled).collect();
        let shown = crate::review::compose(&text, comments, &self.l.t("review_prompt"));
        let parts = written.split(&shown, comments);
        // `/コマンド` は送るときに中身へ置き換える（会話には打ったとおりに出す）。コマンドかは打った本文だけで見る
        // （チップの中身が「/」で始まってもコマンドにしない）。組み込みのコマンドではチップを残す。
        let expanded = self.expand_command(current, body);
        if let Some(key) = self.command_refusal(current, expanded.as_ref()) {
            self.refuse(self.l.t(key));
            return Sent::Refused;
        }
        let mut invoked_skill = None;
        let mut invoked_prompt = None;
        let model_text = match expanded {
            Some(crate::commands::Expansion::Builtin(builtin)) => return Sent::Builtin(builtin),
            Some(crate::commands::Expansion::OutputStyle(name)) => return Sent::OutputStyle(name),
            Some(crate::commands::Expansion::Skill { mut invoked }) => {
                // 呼んだスキルは依頼と一緒に渡し、Runtime が `use_skill` と同じ確認と許しを通し、本文を引数と変数で埋めて
                // `` !`cmd` `` を動かす（渡すのは始める直前）。モデルに渡す文は、Runtime が作る本文の後ろに足す物だけ。
                invoked.args = invoked
                    .args
                    .as_deref()
                    .map(|args| with_pastes(args, pastes));
                invoked_skill = Some(invoked);
                String::new()
            }
            // 設定の `skillOverrides: off` のスキルは使えない。送らずに知らせる（入力欄は残す）。
            Some(crate::commands::Expansion::Unavailable(name)) => {
                self.refuse(self.l.t("skill_unavailable").replace("{name}", &name));
                return Sent::Refused;
            }
            // MCP の prompt は依頼と一緒に渡し、Runtime が `prompts/get` で取った文を依頼の文にする。モデルに渡す文は、
            // その後ろに足す物（レビューのコメントなど）だけ。
            Some(crate::commands::Expansion::McpPrompt { command, args }) => {
                // 貼り付けのチップは、スキルと同じく後ろの文に戻してから引数に当てる（最後の引数に入る）。
                let call = crate::mcp::PromptCall::Typed {
                    command,
                    args: with_pastes(&args, pastes),
                };
                // つないだサーバーの物なら、ここで引数を当てる。必須が足りなければ送らずに知らせる（入力欄は残す）。
                // 候補に無い物は、まだつないでいないサーバーの物かもしれないので、ただの文として送らず、先につないで
                // から送り直す（`resend_connected`。そのときに同じく引数を当て、足りなければ送る前に知らせる）。つないでも
                // 無ければ、無いと知らせる。すぐ始められない間（作業中など）は、呼んだ物ごと受け箱に積み、始めるときに
                // Runtime がつないでから探す。
                let held = self.hold_of(current).is_some();
                invoked_prompt = Some(
                    match call.clone().resolve(&self.agents[current].mcp.prompts()) {
                        Ok(invoked) => crate::mcp::PromptCall::Known(invoked),
                        Err(crate::mcp::ResolveError::Missing { command, missing }) => {
                            self.refuse(
                                self.l
                                    .t("mcp_prompt_missing")
                                    .replace("{command}", &command)
                                    .replace("{arguments}", &missing.join(", ")),
                            );
                            return Sent::Refused;
                        }
                        Err(crate::mcp::ResolveError::NotFound(_)) if held => call,
                        Err(crate::mcp::ResolveError::NotFound(command)) => {
                            if !resent
                                && (self.agents[current].mcp_connecting
                                    || self.start_mcp_connect(current))
                            {
                                // つなぎが起動の確認のカードで止まっているなら、「つないでいます」でなく、答えるよう知らせる。
                                let key = if self.agents[current].pending_permission.is_some() {
                                    "mcp_prompt_answer_card"
                                } else {
                                    "mcp_prompt_connecting"
                                };
                                self.inform(self.l.t(key));
                                return Sent::Connecting;
                            }
                            self.refuse(
                                self.l
                                    .t("mcp_prompt_not_found")
                                    .replace("{command}", &command),
                            );
                            return Sent::Refused;
                        }
                    },
                );
                String::new()
            }
            None => text,
        };
        // 人が入力欄で書いた `@サーバー:URI` を拾い、構造で Runtime へ渡す（確認なしで読むのは、ここで拾った物だけ。
        // 打った文だけを見て、貼り付けのチップの中身は拾わない）。
        let mentioned_resources = self.typed_resource_mentions(current, body);
        let prompt = crate::review::compose(&model_text, comments, &self.l.t("review_prompt"));
        let Some(mut outgoing) = self.outgoing(shown, prompt, items) else {
            return Sent::Refused;
        };
        outgoing.parts = parts.clone();
        // すぐ始められない間は、断らずに受け箱に取っておく。
        if let Some(hold) = self.hold_of(current) {
            let called = Called {
                skill: invoked_skill,
                mcp_prompt: invoked_prompt,
                resources: mentioned_resources,
                quote,
            };
            if !self.queue_held(current, hold, outgoing, called) {
                return Sent::Refused;
            }
            return Sent::Queued(hold);
        }
        let Outgoing {
            shown,
            prompt,
            title,
            mut request,
            placed,
            ..
        } = outgoing;
        let quotes = super::closed_quote(quote.as_ref());
        self.open_request(current, &mut request, quotes.clone());
        // `/名前` で呼んだスキルは、この依頼にだけ渡す。確認のカードを待つことになったら、同じ依頼を始め直せるよう
        // 依頼の中身も持っておく（`UiEvent::SkillWaiting` が届いたら、待っている物にする）。
        if let Some(invoked) = &invoked_skill {
            self.agents[current].sent_skill = Some(WaitingSkill {
                invoked: invoked.clone(),
                shown: shown.clone(),
                parts: parts.clone(),
                prompt: prompt.clone(),
                quotes,
                images: match &request {
                    Request::WithImages { images, .. } => images.clone(),
                    _ => Vec::new(),
                },
                resources: mentioned_resources.clone(),
                behind: false,
                awaiting: None,
            });
        }
        self.agents[current].invoked_skill = invoked_skill;
        self.agents[current].invoked_prompt = invoked_prompt;
        self.agents[current].mentioned_resources = mentioned_resources;
        match self.start_run(
            current,
            ChatItem::User(shown),
            request,
            &title,
            Task::User(parts),
            shown_now,
        ) {
            Ok(()) => {
                self.agents[current].latest += 1;
                // 人がいま始めた作業への中断は、前の作業への続けての押しではないので、すぐ受ける。
                self.agents[current].follows_stop = false;
                self.mark_run_quote(current, quote);
                self.show_attached(current, placed.names);
                // 人が先に送ったので、利用枠の再開の予約は消す（止まればまた入れる）。
                self.cancel_agent_resumes(current);
                Sent::Started
            }
            Err(key) => {
                self.take_back(&placed);
                self.agents[current].invoked_skill = None;
                self.agents[current].invoked_prompt = None;
                self.agents[current].sent_skill = None;
                self.refuse(self.l.t(key));
                Sent::Refused
            }
        }
    }

    /// 入力欄の `/output-style [名前]`。名前が無ければ使えるスタイルと今のスタイルを会話に出し、あれば（大文字と小文字を
    /// 区別せずに）選んで、作業フォルダの `.claude/settings.local.json` に書く（Claude Code と同じ。次の依頼から効く）。
    fn output_style_command(&mut self, index: usize, name: &str) {
        let Some(workspace) = self.agents[index].workspace.clone() else {
            self.refuse(self.l.t("channel_folder_choose"));
            return;
        };
        let roots = crate::skills::Roots::of(&workspace, &self.agents[index].other_folders());
        let styles = crate::output_styles::discover(&roots);
        let current = crate::output_styles::active(&roots)
            .map(|style| style.name)
            .unwrap_or_else(|| crate::output_styles::DEFAULT_NAME.to_owned());
        let name = name.trim();
        let (text, kind) = if name.is_empty() {
            let names: Vec<String> = std::iter::once(crate::output_styles::DEFAULT_NAME.to_owned())
                .chain(styles.iter().map(|style| style.name.clone()))
                .collect();
            (
                self.l
                    .t("output_style_list")
                    .replace("{current}", &current)
                    .replace("{styles}", &names.join(", ")),
                NoticeKind::Info,
            )
        } else {
            let chosen = if name.eq_ignore_ascii_case(crate::output_styles::DEFAULT_NAME) {
                Some(crate::output_styles::DEFAULT_NAME.to_owned())
            } else {
                crate::output_styles::find_ignoring_case(&styles, name)
                    .map(|style| style.name.clone())
            };
            match chosen {
                None => (
                    self.l.t("output_style_unknown").replace("{name}", name),
                    NoticeKind::Error,
                ),
                Some(chosen) => match crate::output_styles::save_choice(&workspace, &chosen) {
                    Ok(()) => {
                        let mut text = self.l.t("output_style_set").replace("{name}", &chosen);
                        // 管理者の設定の `outputStyle` がいちばん先、次にプラグインが決めたスタイル（`force-for-plugin`）が、
                        // 選んだ物より先に効く（`output_styles::active` と同じ順）。
                        if let Some(managed) = crate::output_styles::managed_name(&roots) {
                            text.push(' ');
                            text.push_str(
                                &self.l.t("output_style_managed").replace("{name}", &managed),
                            );
                        } else if let Some(forced) =
                            styles.iter().find(|style| style.force_for_plugin)
                        {
                            text.push(' ');
                            text.push_str(
                                &self
                                    .l
                                    .t("output_style_forced")
                                    .replace("{name}", &forced.name),
                            );
                        }
                        (text, NoticeKind::Info)
                    }
                    Err(error) => (
                        self.l
                            .t("output_style_save_failed")
                            .replace("{reason}", &error),
                        NoticeKind::Error,
                    ),
                },
            }
        };
        self.agents[index]
            .items
            .push(ChatItem::Notice { text, kind });
        self.agents[index].latest += 1;
    }

    /// 送る・予約する物を、置き場に `<頭>-` の名前で置きます（画像は書き、写したファイルは名前を変えるだけ）。1 つでも
    /// 置けなければ（データ領域が無いときも）、置いた分を元に戻して知らせ、`None`。
    pub(crate) fn place_attachments(&mut self, head: &str, items: &[Attachment]) -> Option<Placed> {
        let mut placed = Placed::default();
        if items.is_empty() {
            return Some(placed);
        }
        let Some(dir) = self.post_images_dir.clone() else {
            let error = self.l.t("post_images_no_store");
            self.fail("post_images_failed", error);
            return None;
        };
        let stem = format!("{head}-{}", uuid::Uuid::new_v4());
        for (index, item) in items.iter().enumerate() {
            let result = match item {
                Attachment::Image(image) => crate::post_image::save(
                    &dir,
                    &format!("{stem}-{index}"),
                    std::slice::from_ref(image),
                )
                .map(|names| (names, None)),
                Attachment::File(file) => post_file::rename(&dir, file.stored_name(), head)
                    .map(|name| (vec![name], Some(file.stored_name().to_owned()))),
            };
            match result {
                Ok((names, before)) => {
                    placed.before.extend(names.iter().map(|_| before.clone()));
                    placed.names.extend(names);
                }
                Err(error) => {
                    self.take_back(&placed);
                    self.fail("post_images_failed", error);
                    return None;
                }
            }
        }
        Some(placed)
    }

    /// 送れなかった物を、送る前の形に戻します（入力欄の添付が、また同じ写しを指す）。
    pub(crate) fn take_back(&self, placed: &Placed) {
        let Some(dir) = &self.post_images_dir else {
            return;
        };
        for (name, before) in placed.names.iter().zip(&placed.before) {
            match before {
                Some(before) => {
                    let _ = std::fs::rename(dir.join(name), dir.join(before));
                }
                None => crate::post_image::remove(dir, std::slice::from_ref(name)),
            }
        }
    }

    /// エージェントへの依頼に添えた物を入れます。画像はこの依頼の間だけ中身を見せ、ほかのファイルは置き場に残して、場所を
    /// 文で渡します。置き場に置けなければ知らせて `None`（Mac の入力欄とスマホの画面で同じ）。
    pub(crate) fn outgoing(
        &mut self,
        text: String,
        mut prompt: String,
        items: Vec<Attachment>,
    ) -> Option<Outgoing> {
        let (mut images, mut files) = (Vec::new(), Vec::new());
        for item in items {
            match item {
                Attachment::Image(image) => images.push(image),
                Attachment::File(_) => files.push(item),
            }
        }
        let placed = self.place_attachments(post_file::CHAT_HEAD, &files)?;
        let names: Vec<&str> = images.iter().map(|image| image.name.as_str()).collect();
        let shown = crate::attachment::with_note(&text, &names);
        // ファイルの名前の一言は、会話の文には入れない（すぐ後ろの行に添付を記録し、画面ではカードで出す。書き出しなどは
        // その記録から一言を足す）。会話の題は打った文から付け、文が無ければ一言にする（案内の文を題にしない）。
        let title = if prompt.trim().is_empty() {
            self.with_files_note(&shown, &placed.names)
        } else {
            prompt.clone()
        };
        prompt.push_str(&self.files_for_agent(&placed.names));
        let request = if images.is_empty() {
            Request::Prompt(prompt.clone())
        } else {
            Request::WithImages {
                prompt: prompt.clone(),
                images,
            }
        };
        Some(Outgoing {
            text,
            shown,
            prompt,
            title,
            parts: Default::default(),
            request,
            placed,
        })
    }

    /// 受け箱に積む依頼の、添えた物の置き場の名前（画像・ファイルの順）と、画像の元の名前。画像はここで置き場に写します。
    /// 写せなければ、ファイルを送る前の形に戻し、知らせて `None`。
    pub(crate) fn keep_for_queue(
        &mut self,
        outgoing: &Outgoing,
    ) -> Option<(Vec<String>, Vec<String>)> {
        let images = match &outgoing.request {
            Request::WithImages { images, .. } => images.as_slice(),
            _ => &[],
        };
        let items: Vec<Attachment> = images.iter().cloned().map(Attachment::Image).collect();
        let Some(placed) = self.place_attachments(QUEUE_HEAD, &items) else {
            self.take_back(&outgoing.placed);
            return None;
        };
        let mut names = placed.names;
        names.extend(outgoing.placed.names.iter().cloned());
        let originals = images.iter().map(|image| image.name.clone()).collect();
        Some((names, originals))
    }

    /// 送った行へのコメントを、次の依頼に添える一覧から外します。
    pub(crate) fn drop_sent_comments(&mut self, key: &str, count: usize) {
        if count > 0
            && let Some(list) = self.review_comments.get_mut(key)
        {
            list.drain(..count.min(list.len()));
        }
    }

    /// 打った文 `body` が `/コマンド` なら、その中身（Mac の入力欄とスマホの画面で同じ見分け方をする）。
    pub(crate) fn expand_command(
        &self,
        index: usize,
        body: &str,
    ) -> Option<crate::commands::Expansion> {
        let agent = &self.agents[index];
        let workspace = agent
            .workspace
            .clone()
            .filter(|_| body.trim_start().starts_with('/'))?;
        let list = crate::commands::list(
            &crate::skills::Roots::of(&workspace, &agent.other_folders()),
            &agent.mcp.prompts(),
        );
        let vars = crate::skills::Vars {
            project_dir: workspace,
            ..crate::skills::Vars::default()
        };
        crate::commands::expand(body, &list, &vars)
    }

    /// 組み込みのコマンドを今は受けないわけ（文言の鍵）。積まずに知らせ、入力欄に残します。書き出しは読むだけなので、作業中でも
    /// 受けます。
    pub(crate) fn command_refusal(
        &self,
        index: usize,
        command: Option<&crate::commands::Expansion>,
    ) -> Option<&'static str> {
        use crate::commands::{Builtin, Expansion};
        let busy = self.agents[index].busy;
        match command? {
            Expansion::Builtin(Builtin::Compact) => self.compact_refusal(index),
            Expansion::Builtin(Builtin::OutputStyle | Builtin::ReloadPlugins)
            | Expansion::OutputStyle(_) => busy.then_some("command_busy"),
            _ => None,
        }
    }

    /// 会話を今は圧縮できないわけ（文言の鍵）。アップデートの区切りを待つ間は、始めてもすぐ区切りで止まるので始めない。
    pub(crate) fn compact_refusal(&self, index: usize) -> Option<&'static str> {
        if self.update_holds() {
            Some(self.hold_after().texts().compact_later)
        } else {
            self.agents[index].busy.then_some("compact_busy")
        }
    }

    /// 人が入力欄で打った文（`body`。貼り付けのチップの中身は入らない）の `@サーバー:URI` のうち、設定にある MCP サーバーの
    /// 物（`mcp::parse_resource_mentions`）。人格の定義で resources を断ったサーバーの物は入れず、「この人格では使えない」と
    /// 知らせます（依頼は送る。`@…` は字のまま届く）。
    pub(crate) fn typed_resource_mentions(
        &mut self,
        index: usize,
        body: &str,
    ) -> Vec<mcp::ResourceMention> {
        let Some(workspace) = self.agents[index].workspace.clone() else {
            return Vec::new();
        };
        let mentions = mcp::parse_resource_mentions(body);
        if mentions.is_empty() {
            return Vec::new();
        }
        let servers: Vec<String> = mcp::load(&workspace)
            .servers
            .into_iter()
            .map(|server| server.name)
            .collect();
        let tools = self.persona_tools(index);
        let (allowed, denied): (Vec<_>, Vec<_>) = mentions
            .into_iter()
            .filter(|mention| servers.contains(&mention.server))
            .partition(|mention| tools.allows_mcp_resources(&mention.server));
        if !denied.is_empty() {
            let shown: Vec<String> = denied
                .iter()
                .map(|mention| format!("@{}", mention.text()))
                .collect();
            self.refuse(
                self.l
                    .t("mcp_resource_persona_denied")
                    .replace("{mentions}", &shown.join(", ")),
            );
        }
        allowed
    }

    /// エージェントの人格の定義で決まる、使ってよいツール（定義が無ければ、すべて）。
    pub(crate) fn persona_tools(&self, index: usize) -> persona::ToolPolicy {
        let agent = &self.agents[index];
        persona_tools(agent.persona.as_deref(), agent.workspace.as_deref())
    }

    /// 人の依頼を、今は始めずに受け箱に取っておくわけ（すぐ始められるなら `None`）。
    pub(crate) fn hold_of(&self, index: usize) -> Option<Hold> {
        if self.update_holds() {
            Some(Hold::Update)
        } else if self.preparing_worktrees.contains(&self.agents[index].key) {
            Some(Hold::Worktree)
        } else if self.agents[index].busy {
            Some(Hold::Busy)
        } else if !self.agents[index].inbox.is_empty() || (self.reaping)() {
            Some(Hold::Behind)
        } else {
            None
        }
    }

    /// 人の依頼を受け箱に積みます（Mac の入力欄とスマホの画面で同じ）。アップデートの区切りを待つ間の物は、起動し直した
    /// あと（続きの予約のあと）に、worktree の用意を待つ間の物は、用意が終わったら送ります（tanacode と同じ）。作業中の物は、
    /// 今の作業が終わったら（人が中断しても）、先に待っている物から順に始めます。受け箱は
    /// 保存されるので、閉じても残ります。添えた画像も置き場に写して名前で持ちます。写せなければ、積まずに知らせて偽を返します
    /// （添付は送る前の形に戻る）。
    pub(crate) fn queue_held(
        &mut self,
        index: usize,
        hold: Hold,
        outgoing: Outgoing,
        called: Called,
    ) -> bool {
        let Some((images, image_names)) = self.keep_for_queue(&outgoing) else {
            return false;
        };
        let header = match hold {
            Hold::Update => self.hold_after().texts().queued_header,
            Hold::Worktree => "worktree_preparing_queued",
            Hold::Busy | Hold::Behind => "queued_header",
        };
        let delivery = Delivery {
            header: self.l.t(header),
            text: outgoing.text,
            parts: outgoing.parts,
            prompt: outgoing.prompt,
            channel: String::new(),
            post: String::new(),
            images,
            after_update: hold == Hold::Update,
            grant: None,
            // `/名前` の依頼は、呼んだスキルと引数ごと積む（始めるときに、Runtime が本文を作る）。
            skill: called.skill,
            typed_shown: false,
            // `/mcp__…` の依頼も、呼んだ prompt ごと積む（始めるときに、つないでから取る）。
            mcp_prompt: called.mcp_prompt,
            mcp_resources: called.resources,
            read_posts: Vec::new(),
            quotes: super::closed_quote(called.quote.as_ref()),
            reason: DeliveryReason::Typed(store::Typed::new(image_names)),
        };
        let id = delivery.typed().map(|typed| typed.id.as_str());
        let said = crate::work_words::Said::text(&delivery.parts, &delivery.text);
        let place = self.agents[index].chat_place();
        self.works.log.say(id, vec![place], said);
        self.agents[index].inbox.push_back(delivery);
        self.agents[index].queue_seq += 1;
        self.save_agent(index);
        // 人が送ったので、止めていた依頼も先頭から順に始める。
        self.release_typed(index);
        // 利用枠の再開を待つ間に人が送ったら、すぐ送るときと同じく再開の予約を消し、待っている依頼から順に始める。
        if hold == Hold::Behind {
            self.cancel_agent_resumes(index);
        }
        true
    }

    /// エージェント（`index`）の会話の圧縮を始めます（まだ会話が無ければ何もしない）。始められなければ、わけ（文言の鍵）を返します。
    pub(crate) fn start_compact(
        &mut self,
        index: usize,
        shown: &Shown,
    ) -> Result<(), &'static str> {
        self.start_compaction(index, Request::Compact, "compact_requested", shown)
    }

    /// 圧縮（`Request::Compact`）か、最終更新なしの再開（`Request::Reset`）を始めます。
    pub(crate) fn start_compaction(
        &mut self,
        index: usize,
        request: Request,
        notice: &str,
        shown: &Shown,
    ) -> Result<(), &'static str> {
        if self.agents[index].history.is_empty() {
            return Ok(());
        }
        if let Some(key) = self.compact_refusal(index) {
            return Err(key);
        }
        let item = ChatItem::Notice {
            text: self.l.t(notice),
            kind: NoticeKind::Compacted,
        };
        self.start_run(index, item, request, "", Task::App, shown)?;
        self.agents[index].latest += 1;
        Ok(())
    }

    /// 途中で止まった作業を続ける予約を入れます（1 つのエージェントに 1 つだけ）。予約は未来の時刻しか受けないので、
    /// `update_wait::RESUME_AFTER_SECS` 秒あと。
    pub(crate) fn resume_interrupted(&mut self, index: usize) {
        let key = self.agents[index].key.clone();
        let waiting = self.scheduled.list(Some(&key)).into_iter().any(|message| {
            message.by == By::Resume && message.state != crate::scheduled::State::Missed
        });
        if !waiting {
            let now = store::now_secs();
            let added = self.scheduled.add(
                &key,
                &self.l.t("interrupted_resume_prompt"),
                now + crate::update_wait::RESUME_AFTER_SECS,
                By::Resume,
                now,
            );
            if let Ok(message) = added {
                let stopped = self.agents[index].stopped.clone().unwrap_or_default();
                self.bind_resume(&message.id, stopped);
            }
            self.schedule_checked = 0;
        }
        // 続きは少しあとに始まるので、押したときに一番下へ動かしておく（始まれば、そのまま付いていく）。
        self.agents[index].latest += 1;
        // 止めていた人の依頼も、続きのあとに始められるようにする。
        self.release_typed(index);
    }

    pub(crate) fn cancel_agent(&mut self, index: usize) {
        if let Some(handle) = &self.agents[index].cancel {
            handle.cancel();
            // 今の作業のあとに引き取るはずだったスマホ・claude.ai からの依頼も、人が止めたので引き取らない（読み手が
            // 来たことと答えを補足の行に出し、そのターンのツールは「人が止めた」の結果で断る）。
            self.agents[index]
                .live
                .decline_remote(crate::provider::Refusal::Stopped);
        }
        // `/名前` のスキルの確認を待っていた依頼（と、許しのあとに受け箱に積んだ依頼）は、止めたので始めない。
        self.drop_waiting_skills(index);
        // アップデートの区切りを待つ間に人が止めたなら、起動し直したあとに続けない（人の止める意思を優先）。
        let key = self.agents[index].key.clone();
        if let Some(wait) = &mut self.update_wait {
            wait.withdraw(&key);
            self.drop_update_resume(&key);
        }
    }
}
