//! エージェントのツールからの依頼（投稿、スタンプ、投稿の変更、スレッドの名前、読むこと、マスターへの確認）。

use super::{ChatItem, ChatItems, Core, Effect, NewPost, PostChangeError, PostImages, Shown};
use crate::core::ChannelsEffect;
use crate::{
    channel::{self, Channel, Member, Post, PostQuote},
    judge::UserText,
    permission::PermissionDetail,
    runtime,
    stamp::{self, Stamp},
    store::{self, Delivery, DeliveryReason},
    tools::ToolResult,
};
use std::{collections::HashSet, path::PathBuf};

/// メモリに持つ範囲より前の投稿も読む物（エージェントの履歴のツール）が、投稿をどこから読むか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PostSource {
    /// DB（保存した正本。手元に読んでいない投稿もある）。
    Saved,
    /// 手元の投稿（保存しないとき・読む前に書けなかったとき）。範囲を縮めていれば、範囲の中はメモリから、範囲より前は DB
    /// から（縮める前に書いた物なので古くない）合わせて読む。
    Held,
}

/// エージェントの投稿を読む依頼の 1 回で、チャンネルごとに投稿をどこから読むか。
pub(crate) struct PostSources {
    /// 保存しているか（DB から読めるか）。
    pub saved: bool,
    /// 読む前に書けなかったチャンネル（の位置）。DB の中身が手元より古いので、手元から読む（前と同じ答えにする）。
    pub unwritten: HashSet<usize>,
}

impl PostSources {
    pub(crate) fn of(&self, channel: usize) -> PostSource {
        if self.saved && !self.unwritten.contains(&channel) {
            PostSource::Saved
        } else {
            PostSource::Held
        }
    }
}

/// エージェントが投稿に付けた物。
pub(crate) struct AgentAttached {
    /// 内容を保存先にコピーし、メンションした相手のモデルにも見せる画像。
    pub images: Vec<crate::attachment::Image>,
    /// パスだけを持つファイル。
    pub files: Vec<PathBuf>,
}

impl From<Vec<crate::attachment::Image>> for AgentAttached {
    fn from(images: Vec<crate::attachment::Image>) -> Self {
        Self {
            images,
            files: Vec::new(),
        }
    }
}

impl Core {
    /// 同じチャンネルにいるエージェントを名前で探します（アーカイブしたものも含めます）。
    pub(crate) fn visible_agent(&self, index: usize, name: &str) -> Result<usize, ToolResult> {
        let me = &self.agents[index].key;
        let mut visible: Vec<usize> = Vec::new();
        for channel in &self.channels {
            if channel.archived || !channel.members.contains(me) {
                continue;
            }
            for key in &channel.members {
                if let Some(other) = self.agent_index(key)
                    && other != index
                    && !visible.contains(&other)
                {
                    visible.push(other);
                }
            }
        }
        if let Some(&found) = visible
            .iter()
            .find(|&&other| self.agents[other].name == name)
        {
            return Ok(found);
        }
        if self.agents[index].name == name {
            return Err(ToolResult::error("自分自身の会話は読めません。"));
        }
        let names: Vec<String> = visible
            .iter()
            .map(|&other| format!("@{}", self.agents[other].name))
            .collect();
        Err(ToolResult::error(format!(
            "@{name} は同じチャンネルにいません。読めるエージェント: {}",
            if names.is_empty() {
                "なし".to_owned()
            } else {
                names.join(", ")
            }
        )))
    }

    pub(crate) fn joined_channel(&self, index: usize, channel: &str) -> Result<usize, ToolResult> {
        let key = &self.agents[index].key;
        let joined: Vec<usize> = (0..self.channels.len())
            .filter(|&c| !self.channels[c].archived && self.channels[c].members.contains(key))
            .collect();
        if let Some(target) = joined
            .iter()
            .copied()
            .find(|&c| self.channels[c].name == channel)
        {
            return Ok(target);
        }
        let names: Vec<String> = joined
            .iter()
            .map(|&c| format!("#{}", self.channels[c].name))
            .collect();
        let names = if names.is_empty() {
            "なし".to_owned()
        } else {
            names.join(", ")
        };
        Err(ToolResult::error(format!(
            "#{channel} に参加していません。参加しているチャンネル: {names}"
        )))
    }

    /// エージェントからの投稿の依頼を受けます。参加しているチャンネルにだけ投稿できます。
    pub(crate) fn agent_post(
        &mut self,
        index: usize,
        channel: &str,
        thread: Option<String>,
        text: String,
        images: Vec<crate::attachment::Image>,
        shown: &Shown,
    ) -> ToolResult {
        self.agent_post_quoting(index, channel, (thread, None), text, images, shown)
    }

    /// 投稿（`thread` があればそのスレッドへの返信）に、引用（投稿の ID）を付けます。
    pub(crate) fn agent_post_quoting(
        &mut self,
        index: usize,
        channel: &str,
        (thread, quote): (Option<String>, Option<String>),
        text: String,
        attached: impl Into<AgentAttached>,
        shown: &Shown,
    ) -> ToolResult {
        let AgentAttached { images, files } = attached.into();
        let key = self.agents[index].key.clone();
        let target = match self.joined_channel(index, channel) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let parent = match thread {
            Some(id) => match self.channels[target].root_of(&id) {
                Some(root) => Some(root),
                None => {
                    return ToolResult::error(format!(
                        "#{channel} にスレッド {id} が見つかりません。"
                    ));
                }
            },
            None => None,
        };
        // エージェントからの引用は、全体だけ。
        let quote = quote.map(PostQuote::whole);
        if let Some(quote) = &quote
            && let Err(reason) = self.check_agent_quote(target, quote, parent.as_deref())
        {
            return ToolResult::error(format!("{reason}投稿はしていません。"));
        }
        let (wanted, linked) = (images.len(), files.len());
        let (id, mentions) = self.publish_with_images(
            target,
            Member::Agent(key),
            NewPost {
                // エージェントの投稿。
                parts: UserText::Unknown,
                text,
                parent: parent.clone(),
                images: PostImages::New(images),
                files,
                quote,
            },
            shown,
        );
        let attached = self.channels[target]
            .find(&id)
            .map_or(0, |post| post.images.len());
        let channel_id = self.channels[target].id.clone();
        let agent = &mut self.agents[index];
        if agent
            .waiting_post
            .as_ref()
            .is_some_and(|(waiting, _)| *waiting == channel_id)
        {
            agent.waiting_post = None;
        }
        let place = match &parent {
            Some(root) => format!("#{channel} のスレッド {root}"),
            None => format!("#{channel}"),
        };
        let delivered: Vec<String> = mentions
            .iter()
            .map(|member| self.member_name(member))
            .collect();
        let delivered = if delivered.is_empty() {
            "なし（メンションがないためメモとして残りました）".to_owned()
        } else {
            delivered.join(", ")
        };
        let images = match (wanted, attached) {
            (0, _) => String::new(),
            (wanted, attached) if attached == wanted => {
                format!("。画像 {attached} 枚を添付しました")
            }
            (wanted, attached) => {
                format!("。画像は {wanted} 枚のうち {attached} 枚しか添付できませんでした")
            }
        };
        let files = if linked == 0 {
            String::new()
        } else {
            format!("。ファイル {linked} 件を添付しました")
        };
        ToolResult::ok(format!(
            "{place} に投稿しました。投稿の ID: {id}。送信先: {delivered}{images}{files}"
        ))
    }

    /// エージェントが指した引用を付けられるか。付けられなければ、わけと直し方を返します（引用を落として投稿すると、
    /// エージェントは付いたと思い続けるので、断る）。`parent` は投稿するスレッドの根です。
    pub(crate) fn check_agent_quote(
        &self,
        index: usize,
        quote: &PostQuote,
        parent: Option<&str>,
    ) -> Result<(), String> {
        let channel = &self.channels[index];
        let (name, id) = (&channel.name, &quote.post);
        let Some(post) = channel.find_any(id) else {
            return Err(format!("#{name} に、引用する投稿 {id} が見つかりません。"));
        };
        if post.deleted() {
            return Err(format!("引用する投稿 {id} は削除されています。"));
        }
        if channel.can_quote(quote, parent) {
            return Ok(());
        }
        let place = match &post.parent {
            Some(root) => format!(
                "スレッド {root} の返信です。引用する場合は、thread に {root} を指定してください。"
            ),
            None => format!(
                "チャンネル直下の投稿です。引用する場合は、thread を省略するか、thread に {id} を指定してください。"
            ),
        };
        Err(format!(
            "引用できるのは、投稿するのと同じ場所の投稿だけです。{id} は{place}"
        ))
    }

    /// エージェントからのスタンプの依頼を受けます。参加しているチャンネルの投稿にだけ付けられます。
    pub(crate) fn agent_react(
        &mut self,
        index: usize,
        request: &runtime::ReactRequest,
        shown: &Shown,
    ) -> ToolResult {
        let target = match self.joined_channel(index, &request.channel) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let key = self.agents[index].key.clone();
        let on = !request.remove;
        match self.react(
            target,
            &request.post,
            &request.stamp,
            Member::Agent(key),
            on,
            shown,
        ) {
            Ok(true) if on => ToolResult::ok(format!(
                "投稿 {} に「{}」を付けました。",
                request.post, request.stamp
            )),
            Ok(true) => ToolResult::ok(format!(
                "投稿 {} から「{}」を外しました。",
                request.post, request.stamp
            )),
            Ok(false) => ToolResult::ok("変更はありません（既にその状態です）。"),
            Err(error) => ToolResult::error(error),
        }
    }

    /// 投稿にスタンプを付けます（`on` が偽なら外す）。付けたスタンプは、その意味を添えて投稿したエージェントに
    /// 届けます（自分の投稿に付けたときと、外したときは届けません）。変わったら真を返します。
    pub(crate) fn react(
        &mut self,
        index: usize,
        post: &str,
        name: &str,
        by: Member,
        on: bool,
        shown: &Shown,
    ) -> Result<bool, String> {
        let Some(stamp) = stamp::find(&self.settings.stamps, name) else {
            let names: Vec<String> = self
                .agent_stamps()
                .into_iter()
                .map(|stamp| stamp.name)
                .collect();
            return Err(format!(
                "スタンプ「{name}」はありません。使えるスタンプ: {}",
                names.join(", ")
            ));
        };
        // エージェントは、メモリに持つ範囲の外の古い投稿にもスタンプを付けられる。
        let changed = self.change_post(index, post, |target| {
            if target.deleted() {
                return (None, false);
            }
            let (reacted, modified) = channel::react_post(target, &stamp.name, &by, on);
            (Some(reacted), modified)
        });
        let changed = match changed {
            Ok(changed) => changed.flatten(),
            Err(error) => return Err(error.for_agent(&format!("スタンプを付ける投稿 {post} "))),
        };
        let Some(changed) = changed else {
            return Err(format!(
                "#{} に投稿 {post} が見つかりません。",
                self.channels[index].name
            ));
        };
        if changed {
            self.channels[index].updated_at = store::now_secs();
            self.save_channel(index);
            if on {
                self.deliver_reaction(index, post, &stamp, &by, shown);
            }
        }
        Ok(changed)
    }

    /// エージェントの投稿に付いたスタンプを、その名前と意味を添えて書き手のエージェントに届けます。
    pub(crate) fn deliver_reaction(
        &mut self,
        index: usize,
        post: &str,
        stamp: &Stamp,
        by: &Member,
        shown: &Shown,
    ) {
        let channel = &self.channels[index];
        let Some(target) = channel.find_any(post) else {
            return;
        };
        let Member::Agent(key) = &target.author else {
            return;
        };
        // 自分の投稿に付けたときと、チャンネルを抜けた（アーカイブした）エージェントには届けない。
        if &target.author == by || !channel.members.contains(key) {
            return;
        }
        let Some(agent) = self.agent_index(key) else {
            return;
        };
        let parent = target.parent.clone();
        let thread = parent.clone().unwrap_or_else(|| target.id.clone());
        let quoted: String = target
            .text
            .lines()
            .map(|line| format!("> {line}\n"))
            .collect();
        let channel_name = channel.name.clone();
        let channel_id = channel.id.clone();
        let place = self.place_of(index, parent.as_deref());
        let header = self
            .l
            .t("reaction_header")
            .replace("{place}", &place)
            .replace("{from}", &self.member_name(by))
            .replace("{stamp}", &stamp.label(&self.l));
        let text = format!("{}: {}", stamp.label(&self.l), stamp.shown_meaning(&self.l));
        let prompt = format!(
            "[{header}]\n{}\n{quoted}\nStamp \"{}\" means: {}\n\n[Take the stamp as that response to your post and act on it. To answer in this place, call post_message with channel \"{channel_name}\" and thread \"{thread}\". Your normal reply stays in your own chat and is not posted. The user is @{}.]",
            self.l.t("reaction_your_post"),
            stamp.name,
            stamp.meaning,
            self.user_name()
        );
        let delivery = Delivery {
            parts: Default::default(),
            header,
            text,
            prompt,
            channel: channel_id,
            post: post.to_owned(),
            images: Vec::new(),
            after_update: false,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason: DeliveryReason::Mention,
        };
        self.deliver(agent, delivery, shown);
    }

    /// エージェントからの、自分の投稿を直すか消す依頼を受けます。直してもメンションは送り直しません。
    pub(crate) fn agent_change(
        &mut self,
        index: usize,
        request: &runtime::ChangeRequest,
    ) -> ToolResult {
        let target = match self.joined_channel(index, &request.channel) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let me = Member::Agent(self.agents[index].key.clone());
        // エージェントは、メモリに持つ範囲の外の古い自分の投稿も直せる・消せる。
        let Some(text) = &request.text else {
            return match self.delete_post(target, &request.post, &me) {
                Ok(Ok(())) => ToolResult::ok(format!("投稿 {} を削除しました。", request.post)),
                Ok(Err(error)) => ToolResult::error(error),
                Err(error) => {
                    ToolResult::error(error.for_agent(&format!("投稿 {} ", request.post)))
                }
            };
        };
        let now = store::now_secs();
        // 直したら、前の本文の訳を忘れる（`before`）。
        let changed = self.change_post(target, &request.post, |post| {
            let before = post.text.clone();
            let result = channel::edit_post(post, &me, text.clone(), now).map(|changed| {
                if changed {
                    format!(
                        "投稿 {} を編集しました（通知は再送していません）。",
                        request.post
                    )
                } else {
                    "変更はありません（本文が同じです）。".to_owned()
                }
            });
            let modified = result.is_ok() && post.text != before;
            ((result, before, modified), modified)
        });
        let (result, before, modified) = match changed {
            Ok(Some(changed)) => changed,
            Ok(None) => (
                Err(format!("投稿 {} が見つかりません。", request.post)),
                String::new(),
                false,
            ),
            // 見つからないのではなく、読めなかった・書けなかった（そう返す）。
            Err(error) => (
                Err(error.for_agent(&format!("投稿 {} ", request.post))),
                String::new(),
                false,
            ),
        };
        match result {
            Ok(message) => {
                if modified {
                    self.channels[target].updated_at = now;
                }
                self.save_channel(target);
                if modified {
                    self.forget_translation(&before);
                }
                ToolResult::ok(message)
            }
            Err(error) => ToolResult::error(error),
        }
    }

    /// エージェントからの、スレッドの名前を付ける・変更する・削除する依頼を受けます。参加しているチャンネルのスレッドだけが
    /// 対象です。人が付けた名前は、変更も削除もしません（エージェントが付けた名前は、ほかのエージェントも変更できます）。
    pub(crate) fn agent_name_thread(
        &mut self,
        index: usize,
        request: &runtime::NameThreadRequest,
    ) -> ToolResult {
        let target = match self.joined_channel(index, &request.channel) {
            Ok(target) => target,
            Err(error) => return error,
        };
        let channel = &self.channels[target];
        // 元の投稿を削除して返信も無いスレッドは、画面に出ないので対象にしない。
        let Some(root) = channel
            .root_of(&request.thread)
            .filter(|root| channel.lists_root(root))
        else {
            return ToolResult::error(format!(
                "#{} にスレッド {} が見つかりません。",
                channel.name, request.thread
            ));
        };
        let name = crate::thread_name::normalize(&request.name);
        let current = self.thread_names.get(&root);
        if current == name.as_deref() {
            return ToolResult::ok(match current {
                Some(name) => {
                    format!("変更はありません（スレッド {root} の名前は既に「{name}」です）。")
                }
                None => format!("変更はありません（スレッド {root} に名前はありません）。"),
            });
        }
        if let Some(current) = current
            && self.thread_names.named_by_user(&root)
        {
            return ToolResult::error(format!(
                "スレッド {root} の名前「{current}」はユーザーが付けたため、変更も削除もできません。変更が必要なときは、ユーザーに依頼してください。"
            ));
        }
        let done = match &name {
            Some(name) => format!("スレッド {root} の名前を「{name}」にしました。"),
            None => format!("スレッド {root} の名前を削除しました。"),
        };
        if self.save_thread_name(target, &root, name, true) {
            ToolResult::ok(done)
        } else {
            ToolResult::error("スレッドの名前を保存できませんでした。もう一度お試しください。")
        }
    }

    /// 投稿を消します。人が消すときも、エージェントが自分の投稿を消すときも、どの古さの投稿でも、ここを通ります。引用した側の
    /// 場所と指紋・訳・「後で見る」の印も、一緒に片付けます。消せないわけ（無い・書き手でない）は、中の `Err` で返します。
    pub(crate) fn delete_post(
        &mut self,
        index: usize,
        post: &str,
        by: &Member,
    ) -> Result<Result<(), String>, PostChangeError> {
        let now = store::now_secs();
        let changed = self.change_post(index, post, |post| {
            let deleted = channel::delete_post(post, by, now);
            let done = deleted.is_ok();
            // 答えを待っていた MCP の起動のカード（頼んだエージェントと、設定の指紋）。
            let launch = post
                .card
                .as_ref()
                .filter(|card| card.waiting())
                .and_then(|card| match &card.kind {
                    crate::card::CardKind::Permission {
                        detail:
                            PermissionDetail::McpServer {
                                fingerprint: Some(fingerprint),
                                ..
                            },
                        ..
                    } => Some((card.agent.clone(), fingerprint.clone())),
                    _ => None,
                });
            (deleted.map(|()| (post.text.clone(), launch)), done)
        })?;
        let text = match changed {
            Some(Ok((text, launch))) => {
                // 答える所が無くなったので、待つのをやめて、次の依頼でまた聞く。
                if let Some((agent, fingerprint)) = launch
                    && let Some(agent) = self.agent_index(&agent)
                {
                    self.agents[agent].mcp.withdraw_card(&fingerprint);
                }
                text
            }
            Some(Err(error)) => return Ok(Err(error)),
            None => return Ok(Err(format!("投稿 {post} が見つかりません。"))),
        };
        if *by == Member::User {
            self.works.log.deleted(post);
        }
        self.effects
            .push(Effect::Channels(ChannelsEffect::PostDeleted(
                post.to_owned(),
            )));
        self.channels[index].updated_at = now;
        // 保存した物からは、消したことを書くときに DB の側が落とす（`db` の `forget_quoted_parts`）。
        self.forget_quoted_parts(post);
        self.save_channel(index);
        self.scheduled.posts_changed_elsewhere();
        self.forget_translation(&text);
        self.forget_saved_post(post);
        Ok(Ok(()))
    }

    /// 消した投稿 `post` を引用した物（投稿、受け箱、渡らなかった依頼の控え）から、引用した所の場所と指紋を落とします（入力欄の引用は、
    /// `ChannelsEffect::PostDeleted` で画面が落とす）。走っている依頼が持つ分は、戻ってきたときに落とします（`settle_quotes`）。
    pub(crate) fn forget_quoted_parts(&mut self, post: &str) {
        let gone = |source: &str| source == post;
        for channel in &mut self.channels {
            channel.forget_quoted_parts(post);
        }
        for agent in &mut self.agents {
            let handing = agent
                .handing
                .iter_mut()
                .map(|handing| &mut handing.delivery);
            let waiting = handing
                .chain(&mut agent.unsure)
                .chain(&mut agent.inbox)
                .map(|delivery| &mut delivery.quotes);
            let kept = agent.undelivered.iter_mut().map(|item| &mut item.quotes);
            for quote in waiting.chain(kept).flatten() {
                crate::part::drop_gone(&quote.post, &mut quote.part, gone);
            }
        }
    }

    /// しばらく手元に無かった依頼の引用 `quotes` を受け取るとき、その間に元の投稿が消えていれば、場所と指紋を落とします。
    pub(crate) fn settle_quotes<'a>(
        &self,
        quotes: impl IntoIterator<Item = &'a mut crate::handover::Quoted>,
    ) {
        // 1 対 1 の会話の行は、会話から無くならない（行を消す操作が無い）。
        for quote in quotes.into_iter().filter(|quote| !quote.direct) {
            crate::part::drop_gone(&quote.post, &mut quote.part, |post| self.post_gone(post));
        }
    }

    /// 消した投稿の原文の訳を、画面の覚えとデータベースから消します。
    pub(crate) fn forget_translation(&mut self, text: &str) {
        self.translations.lock().forget(text);
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.delete_translation(text)
        {
            self.fail("save_failed", error);
        }
    }

    /// エージェントの投稿を読む依頼が読むチャンネル（の位置）。投稿を読まない依頼なら空。
    pub(crate) fn read_targets(&self, index: usize, kind: &runtime::ReadKind) -> Vec<usize> {
        let joined = || -> Vec<usize> {
            let key = &self.agents[index].key;
            (0..self.channels.len())
                .filter(|&c| !self.channels[c].archived && self.channels[c].members.contains(key))
                .collect()
        };
        match kind {
            runtime::ReadKind::Channel { channel, .. }
            | runtime::ReadKind::Thread { channel, .. }
            | runtime::ReadKind::Search {
                channel: Some(channel),
                ..
            } => self
                .joined_channel(index, channel)
                .ok()
                .into_iter()
                .collect(),
            runtime::ReadKind::Mentions { .. }
            | runtime::ReadKind::Search { channel: None, .. } => joined(),
            _ => Vec::new(),
        }
    }

    /// メモリに持つ範囲の外の投稿も読む物（エージェントの履歴のツール）が、投稿をどこから読むか。保存するときは DB（正本。手元に
    /// 無い投稿もある）、保存しないとき（テストなど）と、読む前に書けなかったチャンネル（`unwritten`）は手元の投稿
    /// （範囲を縮めていれば、範囲より前は DB から合わせる。`PostSource::Held`）。
    pub(crate) fn post_sources(&self, unwritten: HashSet<usize>) -> PostSources {
        PostSources {
            saved: self.db.is_some(),
            unwritten,
        }
    }

    pub(crate) fn agent_read_from(
        &self,
        index: usize,
        kind: &runtime::ReadKind,
        sources: &PostSources,
    ) -> ToolResult {
        // 結果に全文を出した投稿（結果を受けてモデルが次の答えを始めたら、既読を付ける）。
        let mut shown = Vec::new();
        let mut show = |channel: &Channel, post: &Post| {
            if !post.deleted() {
                shown.push(crate::handover::ShownPost {
                    channel: channel.id.clone(),
                    id: post.id.clone(),
                    body: crate::handover::quoted(&post.text),
                });
            }
            self.post_for_agent(channel, post)
        };
        // 投稿を読めなかったとき（DB の誤り）の答え。
        let failed = |error: rusqlite::Error| {
            ToolResult::error(format!("投稿を読み込めませんでした: {error}"))
        };
        match kind {
            runtime::ReadKind::Agent {
                name,
                turns,
                max_chars,
            } => match self.visible_agent(index, name) {
                Ok(peer) => ToolResult::ok(self.peer_report(peer, *turns, *max_chars)),
                Err(error) => error,
            },
            runtime::ReadKind::AgentDiff { .. } => ToolResult::error("変更は別に読みます。"),
            runtime::ReadKind::Thread { channel, thread } => {
                let target = match self.joined_channel(index, channel) {
                    Ok(target) => target,
                    Err(error) => return error,
                };
                let channel = &self.channels[target];
                let (root, posts) = match self.tool_thread(sources.of(target), target, thread) {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        return ToolResult::error(format!(
                            "#{} にスレッド {thread} が見つかりません。",
                            channel.name
                        ));
                    }
                    Err(error) => return failed(error),
                };
                let mut text = format!(
                    "#{} のスレッド {root}（{} 件、古い順）\n",
                    channel.name,
                    posts.len()
                );
                if let Some(name) = self.thread_name_line(&root) {
                    text.push_str(&name);
                }
                for post in &posts {
                    text.push('\n');
                    text.push_str(&show(channel, post));
                }
                ToolResult::ok(text).with_posts(shown)
            }
            runtime::ReadKind::Members { channel } => {
                let target = match self.joined_channel(index, channel) {
                    Ok(target) => target,
                    Err(error) => return error,
                };
                let channel = &self.channels[target];
                let me = &self.agents[index].key;
                let mut text = format!("#{} のメンバー\n", channel.name);
                for key in &channel.members {
                    let Some(member) = self.agent_index(key) else {
                        continue;
                    };
                    let agent = &self.agents[member];
                    if agent.archived {
                        continue;
                    }
                    let mut notes: Vec<String> = Vec::new();
                    if key == me {
                        notes.push("あなた".to_owned());
                    }
                    if *key == channel.master {
                        notes.push("チャンネルマスター".to_owned());
                    }
                    if let Some(persona) = &agent.persona {
                        notes.push(format!("人格 {persona}"));
                    }
                    if let Some(branch) = &agent.branch {
                        notes.push(format!("ブランチ {branch}"));
                    }
                    notes.push(if agent.busy { "作業中" } else { "待機中" }.to_owned());
                    text.push_str(&format!("- @{}（{}）\n", agent.name, notes.join("、")));
                }
                text.push_str(&format!("- @{}（人）\n", self.user_name()));
                ToolResult::ok(text)
            }
            runtime::ReadKind::Mentions { limit } => {
                let key = &self.agents[index].key;
                // 同じスレッドで、このメンションより後に自分が投稿していれば答えたとみなす（`answered`）。
                let mut found: Vec<(usize, Post, bool)> = Vec::new();
                for (c, channel) in self.channels.iter().enumerate() {
                    if channel.archived || !channel.members.contains(key) {
                        continue;
                    }
                    match self.tool_mentions(sources.of(c), c, key, *limit) {
                        Ok(posts) => found.extend(
                            posts
                                .into_iter()
                                .map(|(post, answered)| (c, post, answered)),
                        ),
                        Err(error) => return failed(error),
                    }
                }
                if found.is_empty() {
                    return ToolResult::ok("あなたへのメンションはありません。");
                }
                found.sort_by_key(|(_, post, _)| std::cmp::Reverse(post.created_at));
                found.truncate(*limit);
                let mut text = format!("あなたへのメンション（{} 件、新しい順）\n", found.len());
                for (c, post, answered) in found {
                    let channel = &self.channels[c];
                    let root = post.parent.clone().unwrap_or_else(|| post.id.clone());
                    text.push_str(&format!(
                        "\n#{} のスレッド {root}（{}）\n",
                        channel.name,
                        if answered {
                            "投稿済み"
                        } else {
                            "まだ投稿していません"
                        }
                    ));
                    text.push_str(&show(channel, &post));
                }
                ToolResult::ok(text).with_posts(shown)
            }
            runtime::ReadKind::Channel {
                channel,
                limit,
                before,
            } => {
                let target = match self.joined_channel(index, channel) {
                    Ok(target) => target,
                    Err(error) => return error,
                };
                let channel = &self.channels[target];
                // 直下の投稿を新しい順に並べ、`before` があればその投稿（返信ならその根）より前から読む。
                let crate::db::TopLevelPage { posts: page, more } = match self.tool_top_level(
                    sources.of(target),
                    target,
                    before.as_deref(),
                    *limit,
                ) {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        return ToolResult::error(format!(
                            "#{} に投稿 {} が見つかりません。",
                            channel.name,
                            before.as_deref().unwrap_or_default()
                        ));
                    }
                    Err(error) => return failed(error),
                };
                if page.is_empty() {
                    return ToolResult::ok(format!(
                        "#{} の直下に、これより前の投稿はありません。",
                        channel.name
                    ));
                }
                let mut text = format!(
                    "#{} の直下の投稿（{} 件、新しい順）\n",
                    channel.name,
                    page.len()
                );
                for (post, replies) in &page {
                    text.push('\n');
                    text.push_str(&show(channel, post));
                    if let Some(name) = self.thread_name_line(&post.id) {
                        text.push_str(&name);
                    }
                    if *replies > 0 {
                        text.push_str(&format!(
                            "（スレッドの返信 {replies} 件。read_thread で読めます）\n"
                        ));
                    }
                }
                if more {
                    let oldest = &page[page.len() - 1].0.id;
                    text.push_str(&format!(
                        "\nさらに前の投稿があります。before に \"{oldest}\" を指定して読めます。\n"
                    ));
                }
                ToolResult::ok(text).with_posts(shown)
            }
            runtime::ReadKind::Search {
                query,
                channel,
                limit,
            } => {
                let key = &self.agents[index].key;
                let targets: Vec<usize> = match channel {
                    Some(channel) => match self.joined_channel(index, channel) {
                        Ok(target) => vec![target],
                        Err(error) => return error,
                    },
                    None => (0..self.channels.len())
                        .filter(|&c| {
                            !self.channels[c].archived && self.channels[c].members.contains(key)
                        })
                        .collect(),
                };
                // DB から照らすチャンネルと、手元の投稿を照らすチャンネル（保存しないとき・読む前に書けなかった
                // チャンネル。DB の全文検索は古い中身を見るため）。
                let (saved, held): (Vec<usize>, Vec<usize>) = targets
                    .iter()
                    .partition(|&&c| sources.of(c) == PostSource::Saved);
                let ids: Vec<String> = saved.iter().map(|&c| self.channels[c].id.clone()).collect();
                let mut hits: Vec<(String, Post)> = match self.db.as_ref() {
                    Some(db) if !ids.is_empty() => match db.search(query, &ids, None, *limit) {
                        Ok(hits) => hits
                            .into_iter()
                            .map(|hit| (hit.channel, hit.post))
                            .collect(),
                        Err(error) => {
                            return ToolResult::error(format!(
                                "投稿を検索できませんでした: {error}"
                            ));
                        }
                    },
                    _ => Vec::new(),
                };
                // 手元の投稿は、語をすべて含む物を新しい順（並びの逆）に照らす。
                let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
                let mut found: Vec<(String, Post)> = held
                    .iter()
                    .flat_map(|&c| {
                        let channel = &self.channels[c];
                        channel
                            .posts
                            .iter()
                            .filter(|post| !post.deleted())
                            .map(move |post| (channel.id.clone(), post.clone()))
                    })
                    .filter(|(_, post)| {
                        let text = post.text.to_lowercase();
                        !terms.is_empty() && terms.iter().all(|term| text.contains(term))
                    })
                    .collect();
                found.reverse();
                // 手元から照らすチャンネルでも、範囲より前は手元に無い。範囲より前の分は DB から照らす（縮める前に書いた物
                // なので古くない）。範囲の中の分は、上の手元の答えを使う。
                let far: Vec<usize> = held
                    .iter()
                    .copied()
                    .filter(|&c| self.channels[c].posts.first() > 0)
                    .collect();
                if let (Some(db), false) = (self.db.as_ref(), far.is_empty()) {
                    let ids: Vec<String> =
                        far.iter().map(|&c| self.channels[c].id.clone()).collect();
                    match db.search(query, &ids, None, *limit) {
                        Ok(older) => found.extend(
                            older
                                .into_iter()
                                .filter(|hit| {
                                    self.channel_index(&hit.channel).is_some_and(|c| {
                                        self.channels[c].find(&hit.post.id).is_none()
                                    })
                                })
                                .map(|hit| (hit.channel, hit.post)),
                        ),
                        Err(error) => {
                            return ToolResult::error(format!(
                                "投稿を検索できませんでした: {error}"
                            ));
                        }
                    }
                }
                // DB の答えと混ぜるときは、DB の並べ方に合わせる。部分一致なら作った時刻の新しい順（同じなら並びの逆）に
                // 混ぜる。全文検索の順位は手元の投稿には付けられないので、手元で照らした分は DB の答えの後ろに新しい順で
                // 置く（違いが残るのは、書けなかったチャンネルがあるときの並びだけ）。保存しないときは手元の分だけ。
                let mixed = !hits.is_empty() && !found.is_empty();
                hits.extend(found);
                if mixed && !crate::db::search_by_rank(query) {
                    hits.sort_by_key(|(_, post)| std::cmp::Reverse(post.created_at));
                }
                hits.truncate(*limit);
                if hits.is_empty() {
                    return ToolResult::ok(format!("「{query}」を含む投稿はありません。"));
                }
                let mut text = format!("「{query}」を含む投稿（{} 件）\n", hits.len());
                for (channel, post) in hits {
                    // 探したのは手元に開いているチャンネルだけなので、いつも見つかる。
                    let Some(at) = self.channel_index(&channel) else {
                        continue;
                    };
                    let channel = &self.channels[at];
                    let thread = post.parent.clone().unwrap_or_else(|| post.id.clone());
                    text.push_str(&format!("\n#{} スレッド {thread}\n", channel.name));
                    text.push_str(&show(channel, &post));
                }
                ToolResult::ok(text).with_posts(shown)
            }
        }
    }

    /// 読むツールの結果に添える、スレッド（根の ID）の名前の行。名前が無ければ `None`。
    fn thread_name_line(&self, root: &str) -> Option<String> {
        let name = self.thread_names.get(root)?;
        let by = if self.thread_names.named_by_user(root) {
            "。ユーザーが付けた名前です"
        } else {
            ""
        };
        Some(format!("（スレッドの名前: 「{name}」{by}）\n"))
    }

    /// スレッド `thread`（その根か返信）の根の ID と、根（あれば先頭）と消していない返信。スレッドが無ければ `None`。
    pub(crate) fn tool_thread(
        &self,
        source: PostSource,
        target: usize,
        thread: &str,
    ) -> rusqlite::Result<Option<(String, Vec<Post>)>> {
        let channel = &self.channels[target];
        match (source, self.db.as_ref()) {
            (PostSource::Saved, Some(db)) => {
                let Some(root) = db.post_root(&channel.id, thread)? else {
                    return Ok(None);
                };
                let posts = db.thread_posts(&channel.id, &root)?;
                Ok(Some((root, posts)))
            }
            // 根が範囲より前でも、根と前の返信を抜かさない（`thread_any`）。
            _ => Ok(channel.root_of(thread).map(|root| {
                let posts = channel.thread_any(&root);
                (root, posts)
            })),
        }
    }

    /// チャンネル直下の投稿を新しい順に、`before`（投稿の ID。返信ならその根）より前から `limit` 件と、それぞれの返信の
    /// 数、さらに前があるか。`before` の投稿が無ければ `None`。
    pub(crate) fn tool_top_level(
        &self,
        source: PostSource,
        target: usize,
        before: Option<&str>,
        limit: usize,
    ) -> rusqlite::Result<Option<crate::db::TopLevelPage>> {
        let channel = &self.channels[target];
        match (source, self.db.as_ref()) {
            (PostSource::Saved, Some(db)) => {
                let root = match before {
                    Some(before) => match db.post_root(&channel.id, before)? {
                        Some(root) => Some(root),
                        None => return Ok(None),
                    },
                    None => None,
                };
                db.top_level_page(&channel.id, root.as_deref(), limit)
                    .map(Some)
            }
            _ => {
                // 返信の数は、範囲より前の分も入れた数（要約から始めて範囲の中を数え足した物）。
                let counts = channel.counts();
                let replies = |id: &str| counts.thread(id).map_or(0, |fold| fold.count);
                let mut roots: Vec<&Post> = channel.top_level().collect();
                roots.reverse();
                let root = match before {
                    Some(before) => match channel.root_of(before) {
                        Some(root) => Some(root),
                        None => return Ok(None),
                    },
                    None => None,
                };
                let start = match &root {
                    Some(root) => match roots.iter().position(|post| post.id == *root) {
                        Some(at) => at + 1,
                        // 根が範囲より前: 範囲より前は DB から読む（縮める前に書いた物なので古くない）。
                        None => {
                            let Some(db) = self.db.as_ref() else {
                                return Ok(Some(crate::db::TopLevelPage {
                                    posts: Vec::new(),
                                    more: false,
                                }));
                            };
                            let page = db.top_level_page(&channel.id, Some(root), limit)?;
                            return Ok(Some(crate::db::TopLevelPage {
                                posts: page
                                    .posts
                                    .into_iter()
                                    .map(|(post, _)| {
                                        let count = replies(&post.id);
                                        (post, count)
                                    })
                                    .collect(),
                                more: page.more,
                            }));
                        }
                    },
                    None => 0,
                };
                let page = &roots[start..roots.len().min(start + limit)];
                let mut posts: Vec<(Post, usize)> = page
                    .iter()
                    .map(|post| ((*post).clone(), replies(&post.id)))
                    .collect();
                let mut more = start + page.len() < roots.len();
                // 範囲の中で足りなければ、範囲より前の続きを DB から読む（範囲の中の一番古い根より前）。
                if !more
                    && posts.len() < limit
                    && channel.posts.first() > 0
                    && let (Some(db), Some(oldest)) = (self.db.as_ref(), roots.last())
                {
                    let page =
                        db.top_level_page(&channel.id, Some(&oldest.id), limit - posts.len())?;
                    posts.extend(page.posts.into_iter().map(|(post, _)| {
                        let count = replies(&post.id);
                        (post, count)
                    }));
                    more = page.more;
                }
                Ok(Some(crate::db::TopLevelPage { posts, more }))
            }
        }
    }

    /// チャンネルの中の、エージェント `agent` へのメンション（消していない物を新しい順に `limit` 件）と、同じスレッドで
    /// そのあとに本人が投稿したか。
    pub(crate) fn tool_mentions(
        &self,
        source: PostSource,
        target: usize,
        agent: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<(Post, bool)>> {
        let channel = &self.channels[target];
        if let (PostSource::Saved, Some(db)) = (source, self.db.as_ref()) {
            return db.mentions_of(&channel.id, agent, limit);
        }
        let me = Member::Agent(agent.to_owned());
        let mut found: Vec<(usize, &Post)> = channel
            .posts
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, post)| !post.deleted() && post.mentions.contains(&me))
            .collect();
        found.sort_by_key(|(_, post)| std::cmp::Reverse(post.created_at));
        let mut mentions: Vec<(Post, bool)> = found
            .into_iter()
            .take(limit)
            .map(|(at, post)| {
                let root = post.parent.as_deref().unwrap_or(&post.id);
                let answered = channel.posts.iter().skip(at + 1).any(|other| {
                    other.author == me && !other.deleted() && other.parent.as_deref() == Some(root)
                });
                (post.clone(), answered)
            })
            .collect();
        // 範囲より前の分は DB から読む（縮める前に書いた物なので古くない）。範囲の中に本人の答えがあれば、答えたとする。
        if channel.posts.first() > 0
            && let Some(db) = self.db.as_ref()
        {
            let answered_in_window = |post: &Post| {
                let root = post.parent.as_deref().unwrap_or(&post.id);
                channel.posts.iter().any(|other| {
                    other.author == me && !other.deleted() && other.parent.as_deref() == Some(root)
                })
            };
            mentions.extend(
                db.mentions_of(&channel.id, agent, limit)?
                    .into_iter()
                    .filter(|(post, _)| channel.find(&post.id).is_none())
                    .map(|(post, answered)| {
                        let answered = answered || answered_in_window(&post);
                        (post, answered)
                    }),
            );
            mentions.sort_by_key(|(post, _)| std::cmp::Reverse(post.created_at));
            mentions.truncate(limit);
        }
        Ok(mentions)
    }

    /// エージェントの様子と、最近の会話（`read_agent`）。
    pub(crate) fn peer_report(&self, peer: usize, turns: usize, max_chars: usize) -> String {
        let agent = &self.agents[peer];
        let state = if agent.archived {
            "アーカイブ済み"
        } else if agent.pending_permission.is_some() {
            "許可の確認を待っている"
        } else if agent.waits_for_answer() {
            "ユーザーの回答を待っている"
        } else if agent.busy {
            "作業中"
        } else {
            "待機中"
        };
        let mut text = format!(
            "@{}（{state}）
",
            agent.name
        );
        if let Some(folder) = &agent.workspace {
            text.push_str(&format!(
                "フォルダ: {}
",
                folder.display()
            ));
        }
        if let Some(branch) = &agent.branch {
            text.push_str(&format!(
                "ブランチ: {branch}
"
            ));
        }
        for folder in agent.work_folders.iter().filter(|folder| folder.active) {
            text.push_str(&format!("ほかの作業フォルダ: {}", folder.path.display()));
            if let Some(branch) = &folder.branch {
                text.push_str(&format!("（ブランチ: {branch}）"));
            }
            text.push('\n');
        }
        let mut list: Vec<crate::peers::Turn> = Vec::new();
        for (at, item) in agent.items.iter().enumerate() {
            match item {
                ChatItem::User(request) => list.push(crate::peers::Turn {
                    from: "ユーザー".to_owned(),
                    request: self.asked_text(&agent.items, at, request),
                    ..Default::default()
                }),
                ChatItem::Mention { header, text, .. } => list.push(crate::peers::Turn {
                    from: header.clone(),
                    request: self.asked_text(&agent.items, at, text),
                    ..Default::default()
                }),
                ChatItem::Assistant { text, .. } => {
                    if let Some(turn) = list.last_mut() {
                        turn.responses.push(text.clone());
                    }
                }
                ChatItem::Tools(rows) => {
                    if let Some(turn) = list.last_mut() {
                        turn.tools += rows.len();
                    }
                }
                ChatItem::Notice { .. }
                | ChatItem::Thinking(_)
                | ChatItem::Aside(_)
                | ChatItem::SentFiles(_)
                | ChatItem::AttachedFiles(_) => {}
            }
        }
        let skipped = list.len().saturating_sub(turns);
        if list.is_empty() {
            text.push_str(
                "
まだ会話はありません。
",
            );
        } else {
            text.push_str(&format!(
                "
最近の依頼 {} 件（全部で {} 件）
",
                list.len() - skipped,
                list.len()
            ));
            text.push_str(&crate::peers::render_turns(&list[skipped..], max_chars));
        }
        crate::peers::cap(text)
    }

    /// 確認への答えの依頼を、そのチャンネルのマスターに新しい依頼として届けます（マスター自身の操作の確認も届ける）。マスターが作業中なら
    /// 届けずに `Busy` を返します（並べない。`master_ask::MasterLine::deliver` の前提）。
    pub(crate) fn deliver_master_ask(
        &mut self,
        index: usize,
        desk: &crate::master_ask::MasterDesk,
        id: &str,
        prompt: String,
        shown: &Shown,
    ) -> Result<(), crate::master_ask::Unavailable> {
        use crate::master_ask::Unavailable;
        let member = &self.agents[index];
        let master = self
            .channels
            .iter()
            .find(|channel| channel.id == member.channel)
            .and_then(|channel| {
                self.agents
                    .iter()
                    .position(|agent| agent.key == channel.master && !agent.archived)
            })
            // 届ける前に（中止・アーカイブで）片付けられた確認は、届けない。
            .filter(|_| desk.is_waiting(id))
            .ok_or(Unavailable::NoMaster)?;
        // 聞く側が待っている受付が、今のマスターの受付でなければ（マスターが交代したか、作り直された）届けない。
        if !self.agents[master].desk.same_as(desk) {
            return Err(Unavailable::Replaced);
        }
        if self.agents[master].busy {
            return Err(Unavailable::Busy);
        }
        // 受け箱を止めている間（アップデートの区切り・利用枠の再開などを待つ間）は、手の空いたマスターにも届けない（受け箱に
        // 積むと、聞く側があきらめたあとで古い確認が届く）。確認は、あとで `core/late_asks.rs` が届け直す。
        if self.inbox_held(master) {
            return Err(Unavailable::Stopped);
        }
        // 会話を読めないマスターにも届けない（受け箱に残すと、聞く側があきらめたあとで古い確認が届く）。
        if self.unread_stall(master, shown.now).is_some() {
            return Err(Unavailable::Stopped);
        }
        let header = self
            .l
            .t("master_ask_header")
            .replace("{member}", &self.agents[index].name);
        let delivery = Delivery {
            parts: Default::default(),
            header,
            text: prompt.clone(),
            prompt,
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
            reason: DeliveryReason::Mention,
        };
        // 確認は、受け箱で待つメンションの無い投稿より先に今始める（手が空いているのは確かめてある）。
        // 答えを待つ間だけ意味があるので、渡らなくても控えない（始めずに積んだときに、ほかの依頼へ印を残さない）。
        self.agents[master].passing = true;
        self.agents[master].answering_member = true;
        self.start_now(master, delivery, shown);
        self.agents[master].passing = false;
        self.agents[master].answering_member = false;
        // 始められなかった（接続が無いなど）なら、マスターは止まっている。
        if self.agents[master].busy {
            // 聞く側が結果を受け取る前にターンが終わっても、渡した確認として片付けられるようにする。
            desk.mark_delivered(id);
            Ok(())
        } else {
            Err(Unavailable::Stopped)
        }
    }

    /// 1 対 1 の会話の `at` 番目の依頼の文に、すぐ後ろの行に記録した添付（`ChatItem::AttachedFiles`）の名前の一言を足した
    /// 文。会話の画面はカードで出すので、文だけを出す所（ほかのエージェントに見せるやり取り）で使います。
    pub(crate) fn asked_text(&self, items: &ChatItems, at: usize, text: &str) -> String {
        match items.get(at + 1) {
            Some(ChatItem::AttachedFiles(names)) => self.with_files_note(text, names),
            _ => text.to_owned(),
        }
    }
}
