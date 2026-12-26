//! 投稿。チャンネルに加えて保存し、メンションした相手とスレッドの参加者に届けます。

use super::{AddedPost, Core, PostImages, Shown, inline_images};
use crate::{
    channel::{self, Channel, Member, Post, PostQuote},
    judge::UserText,
    runtime,
    store::{Delivery, DeliveryReason},
    tools::truncate_chars,
};
use std::{collections::HashMap, path::PathBuf};

thread_local! {
    /// 本文の頭（解く分だけ）と、そこから作った書き出し。描くたびに Markdown を解き直さない（画面は 1 本の糸で描く）。
    static PREVIEWS: std::cell::RefCell<HashMap<String, String>> = Default::default();
    /// この糸で、書き出しを作った（Markdown を解いた）回数。
    #[cfg(test)]
    pub(crate) static PREVIEWS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Core {
    /// 画像を添えて投稿します。画像はデータ領域の置き場に写し、メンションした相手にはその依頼の間だけ見せます。
    /// 置き場に書けなかった画像は添えません。引用した投稿は、届ける相手（本文でメンションした相手と、メンションの無い
    /// 投稿を聞くスレッドの参加者・マスター）への文に添えます。引用しただけでは、だれにも届けません。別の場所の投稿の引用は付けません。
    pub(crate) fn publish_with_images(
        &mut self,
        index: usize,
        author: Member,
        post: NewPost,
        shown: &Shown,
    ) -> (String, Vec<Member>) {
        let NewPost {
            text,
            parts,
            parent,
            images,
            files,
            quote,
        } = post;
        let mut quote =
            quote.filter(|quote| self.channels[index].can_quote(quote, parent.as_deref()));
        // 予約した投稿など、しばらく手元に無かった引用の元が、その間に消えていることもある。
        if let Some(quote) = &mut quote {
            crate::part::drop_gone(&quote.post, &mut quote.part, |post| self.post_gone(post));
        }
        let mut candidates = self.mention_candidates(index);
        if author != Member::User {
            // エージェントは自分以外のメンバーと、人にメンションできる。
            candidates.retain(|(_, member)| member != &author);
            candidates.push((self.user_name().to_owned(), Member::User));
        }
        let mut mentions = channel::parse_mentions(&text, &candidates);
        // 人は前に使った名前でも拾う（前の名前を覚えているエージェントがいる）。
        if author != Member::User
            && !mentions.contains(&Member::User)
            && channel::mentions_past_name(&text, &self.free_user_names(index))
        {
            mentions.push(Member::User);
        }
        let (id, saved) = self.add_post(
            index,
            AddedPost {
                author: author.clone(),
                text: text.clone(),
                parent: parent.clone(),
                mentions: mentions.clone(),
                images,
                files: files.clone(),
                quote: quote.clone(),
            },
        );
        // この投稿で始まる作業が、元の人の依頼をたどれるようにする（届けるより先に）。人の投稿は、前の依頼の取り消しかも
        // しれないので、だれにも届かない物も記録する。
        let place = crate::work_words::Place::Thread {
            channel: self.channels[index].id.clone(),
            root: parent.clone().unwrap_or_else(|| id.clone()),
        };
        match &author {
            Member::User => {
                let said = crate::work_words::Said::text(&parts, &text);
                self.works.log.say(Some(&id), vec![place], said);
            }
            Member::Agent(key) => {
                if let Some(writer) = self.agent_index(key) {
                    self.works.posted(&id, &self.agents[writer].work, place);
                }
            }
        }
        let channel = &self.channels[index];
        let root_post = parent.as_deref().and_then(|root| channel.find_any(root));
        let place = self.place_of(index, parent.as_deref());
        let header = self
            .l
            .t("mention_header")
            .replace("{place}", &place)
            .replace("{from}", &self.member_name(&author));
        // スレッドの中なら、そのスレッドのここまでの投稿を渡す（ほかのスレッドやチャンネルは渡さない）。
        // 受け取る人の会話にもう入っている投稿は省くので、ここでは投稿だけ集め、文は受け取る人ごとに作る。
        let earlier: Option<Vec<Post>> = root_post.map(|root| {
            let mut posts = channel.thread_any(&root.id);
            posts.retain(|post| post.id != id);
            posts
        });
        // 引用した投稿は、本文のすぐ前（文の中の位置 `at`）に、始める直前に入れる（`deliver_unless`）。どの投稿への返信かが
        // 要点なので、もう会話にあっても省かない。
        let quoted = |at: usize| -> Vec<crate::handover::Quoted> {
            quote
                .iter()
                .map(|quote| {
                    crate::handover::Quoted::new(quote.post.clone(), parent.is_some(), at)
                        .of_part(quote.part)
                })
                .collect()
        };
        let prompt = self.mention_prompt(index, &id, parent.as_deref(), &text, (&saved, &files));
        let head = format!("[{header}]\n");
        let delivery = Delivery {
            parts,
            header,
            text: text.clone(),
            prompt: format!("{head}{prompt}"),
            channel: channel.id.clone(),
            post: id.clone(),
            images: saved,
            after_update: false,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: vec![id.clone()],
            quotes: quoted(head.len()),
            reason: DeliveryReason::Mention,
        };
        self.save_channel(index);
        let earlier_posts = earlier.as_deref().unwrap_or_default();
        let followers = self.thread_followers(index, &author, &mentions, earlier_posts);
        // メンションした相手と、メンションが無くてもメンションと同じに届けるスレッドの参加者。
        let direct: Vec<Member> = match &followers {
            Followers::Direct(agents) => agents
                .iter()
                .map(|&agent| Member::Agent(self.agents[agent].key.clone()))
                .collect(),
            Followers::Shared(_) => Vec::new(),
        };
        for member in mentions.iter().chain(&direct) {
            match member {
                Member::Agent(key) => {
                    if let Some(target) = self.agent_index(key) {
                        let mut delivery = delivery.clone();
                        if let Some(earlier) = &earlier {
                            // 履歴にもう入っている投稿を省くので、履歴を読んでから。
                            self.read_conversation(target);
                            let (thread, read) =
                                self.thread_for_agent(target, &self.channels[index], earlier);
                            delivery.read_posts.extend(read);
                            delivery.prompt = format!("{head}{thread}{prompt}");
                            delivery.quotes = quoted(head.len() + thread.len());
                        }
                        self.deliver(target, delivery, shown);
                    }
                }
                Member::User => self.notify_user(
                    index,
                    (parent.clone(), place.clone()),
                    &author,
                    &text,
                    shown,
                ),
            }
        }
        // 何人もいるスレッドの参加者と、「メンション以外にも反応する」チャンネルのマスターには、メンションの無い投稿として
        // 届ける（作業中なら、ほかのメンションと同じく受け箱に積む）。マスターがスレッドの参加者なら、届けるのは 1 回だけ。
        let mut listeners: Vec<(usize, bool)> = match &followers {
            Followers::Shared(agents) => agents.iter().map(|&agent| (agent, true)).collect(),
            Followers::Direct(_) => Vec::new(),
        };
        if let Some(master) = self.unmentioned_listener(index, &author, &mentions)
            && !followers.agents().contains(&master)
        {
            listeners.push((master, false));
        }
        let earlier: Vec<Post> = earlier.unwrap_or_default();
        for (listener, in_thread) in listeners {
            let header = self
                .l
                .t("unmentioned_header")
                .replace("{place}", &place)
                .replace("{from}", &self.member_name(&author));
            let head = format!("[{header}]\n");
            // 受け箱に積むなら（`deliver_unless` と同じ条件）、受け箱の最後の束にもう入っている投稿（まとめた投稿と
            // 添えた履歴）はスレッドの履歴から省き、同じ履歴を束の中で 1 回だけにする。上限で次の束になったときも、
            // 省いた履歴はすぐ前の束にあり、その束から順に届くので抜けない。
            let queues = self.queues_delivery(listener);
            let bundled: Vec<String> = match self.agents[listener].inbox.back() {
                Some(Delivery {
                    reason:
                        DeliveryReason::Unmentioned {
                            included, thread, ..
                        },
                    channel,
                    ..
                }) if queues && *channel == delivery.channel && *thread == in_thread => {
                    included.clone()
                }
                _ => Vec::new(),
            };
            let fresh: Vec<Post> = earlier
                .iter()
                .filter(|post| !bundled.contains(&post.id))
                .cloned()
                .collect();
            let (thread, read) = if fresh.is_empty() {
                (String::new(), Vec::new())
            } else {
                self.read_conversation(listener);
                self.thread_for_agent(listener, &self.channels[index], &fresh)
            };
            let mut included: Vec<String> = earlier.iter().map(|post| post.id.clone()).collect();
            included.push(id.clone());
            let mut delivery = delivery.clone();
            delivery.read_posts.extend(read);
            // 案内（`unmentioned_note`）は始めるときに 1 回だけ添える（受け箱でまとめても重ならない）。
            delivery.prompt = format!("{head}{thread}{prompt}");
            delivery.quotes = quoted(head.len() + thread.len());
            delivery.header = header;
            delivery.reason = DeliveryReason::Unmentioned {
                posts: vec![id.clone()],
                included,
                thread: in_thread,
            };
            self.deliver(listener, delivery, shown);
        }
        (id, mentions)
    }

    /// メンションした相手に渡す、投稿の本文と案内（返す場所・読み方）。
    pub(crate) fn mention_prompt(
        &self,
        index: usize,
        post: &str,
        parent: Option<&str>,
        text: &str,
        (images, files): (&[String], &[PathBuf]),
    ) -> String {
        let mut prompt = text.to_owned();
        let count = inline_images(images);
        if count > 0 {
            prompt.push_str(&format!(
                "\n\n[{}]",
                self.l
                    .t("post_images_attached")
                    .replace("{count}", &count.to_string())
            ));
        }
        prompt.push_str(&self.files_for_agent(images));
        prompt.push_str(&self.linked_for_agent(files));
        // 返す場所をモデルに伝える。チャンネル直下の投稿には、その投稿のスレッドで返すよう案内する。
        let thread = parent.unwrap_or(post);
        prompt.push_str(&format!(
            "{MENTION_GUIDE}\"{}\" and thread \"{thread}\". Your normal reply stays in your own chat and is not posted. {}. To see who is here, call list_members. For background, look back with read_channel (the channel's recent top-level posts, newest first), read_thread (a whole thread) or search_posts (search by words). The user is @{}.]",
            self.channels[index].name,
            crate::handover::mention_mark(post),
            self.user_name()
        ));
        prompt
    }

    /// スレッドの中の、人のメンションの無い投稿を届けるエージェント。`earlier` はそのスレッドのここまでの投稿で、だれかが
    /// 一度でもメンションした相手のうち、今もチャンネルにいる（アーカイブしていない）エージェントです。
    /// - だれかにメンションした投稿は、今どおりその相手にだけ届けます（何人もいるスレッドで、相手を絞れるように）。
    /// - エージェントの投稿は届けません（エージェントどうしで反応し続けないため）。
    /// - ツールを使えないモデルは、返事がいつも自動で投稿され、自分への投稿かを選べないので、ツールを使える参加者がいれば
    ///   外します（メンションすれば届く）。
    pub(crate) fn thread_followers(
        &self,
        channel: usize,
        author: &Member,
        mentions: &[Member],
        earlier: &[Post],
    ) -> Followers {
        if *author != Member::User || !mentions.is_empty() {
            return Followers::Direct(Vec::new());
        }
        let present = self.mention_candidates(channel);
        let agents: Vec<usize> = channel::mentioned_agents(earlier)
            .into_iter()
            .filter(|key| {
                let member = Member::Agent((*key).to_owned());
                present.iter().any(|(_, candidate)| *candidate == member)
            })
            .filter_map(|key| self.agent_index(key))
            .collect();
        let able: Vec<usize> = agents
            .iter()
            .copied()
            .filter(|&agent| {
                self.agent_connection(agent).is_none_or(|(profile, model)| {
                    crate::provider::accepts_tools(profile.kind, &model)
                })
            })
            .collect();
        if agents.len() == 1 || able.is_empty() {
            Followers::Direct(agents)
        } else {
            Followers::Shared(able)
        }
    }

    /// メンションの無い投稿を届けるチャンネルマスター（`agents` の位置）。チャンネルの「メンション以外にも反応する」が
    /// 入で、人の投稿で、だれにもメンションしていないときだけ。エージェントの投稿は届けません（マスター自身の投稿や、
    /// エージェントどうしの投稿に反応し続けないため）。
    pub(crate) fn unmentioned_listener(
        &self,
        channel: usize,
        author: &Member,
        mentions: &[Member],
    ) -> Option<usize> {
        let channel = &self.channels[channel];
        if !channel.master_hears_all || *author != Member::User || !mentions.is_empty() {
            return None;
        }
        self.agent_index(&channel.master)
            .filter(|&master| !self.agents[master].archived)
    }

    /// メンションに添える、スレッドのここまでの投稿。受け取るエージェントの会話にもう入っている投稿
    /// （前に渡した投稿・read_thread で読んだ投稿・自分で投稿したもの）は省き、新しい投稿だけを渡します。
    /// 最適化圧縮で会話を消したあとは、会話に何も無いので、また全部（上限まで）を渡します。
    /// 文と、この依頼が渡ればモデルが読んだことになる投稿の ID（文に入れた投稿と、もう会話にあるので省いた投稿。上限で
    /// 省いた投稿は入れない）を返します。
    pub(crate) fn thread_for_agent(
        &self,
        index: usize,
        channel: &Channel,
        earlier: &[Post],
    ) -> (String, Vec<String>) {
        let agent = &self.agents[index];
        let known = |post: &Post| post_in_history(&agent.history, post, &agent.key);
        let (old, new): (Vec<&Post>, Vec<&Post>) = earlier.iter().partition(|post| known(post));
        let omitted = old.len();
        let skipped = new.len().saturating_sub(MAX_THREAD_POSTS);
        let mut text = format!("{}\n", self.l.t("thread_posts"));
        if omitted > 0 {
            text.push_str(&format!(
                "{}\n",
                self.l
                    .t("thread_posts_known")
                    .replace("{count}", &omitted.to_string())
            ));
        }
        if skipped > 0 {
            text.push_str(&format!(
                "{}\n",
                self.l
                    .t("thread_posts_skipped")
                    .replace("{count}", &skipped.to_string())
            ));
        }
        for post in &new[skipped..] {
            text.push_str(&self.post_for_agent(channel, post));
        }
        text.push_str(&format!("\n{}\n", self.l.t("thread_new_post")));
        let read = old
            .iter()
            .chain(&new[skipped..])
            .map(|post| post.id.clone())
            .collect();
        (text, read)
    }

    /// チャンネルの中の場所の名前（スレッドならその呼び名 `thread_label` を添えます）。
    pub(crate) fn place_of(&self, index: usize, root: Option<&str>) -> String {
        let channel = &self.channels[index].name;
        match root.and_then(|root| self.thread_label(index, root, PLACE_THREAD_CHARS)) {
            Some(thread) => self
                .l
                .t("thread_place")
                .replace("{channel}", channel)
                .replace("{root}", &thread),
            None => format!("#{channel}"),
        }
    }

    /// スレッド（根の ID）の呼び名の正本。人が付けた名前があればそれ（投稿は読まない）、無ければ根の投稿の書き出しを
    /// `max` 字まで。根を消していれば「削除されました」、文が無ければ（画像だけなど）「スレッド」。
    /// 名前も無く、根の投稿も見つからなければ `None`。
    pub(crate) fn thread_label(&self, index: usize, root: &str, max: usize) -> Option<String> {
        if let Some(name) = self.thread_names.get(root) {
            return Some(name.to_owned());
        }
        let channel = &self.channels[index];
        let counts = channel.counts();
        // 返信があれば、その位置から前へ探す（毎フレームの一覧が、行ごとに全部の投稿を頭から探さない）。
        let post = match counts.thread(root).and_then(|fold| fold.last.as_ref()) {
            Some(last) => channel.find_back(root, last.at),
            None => channel.find_any(root),
        }?;
        if post.deleted() {
            return Some(self.l.t("post_deleted"));
        }
        Some(match body_preview(&post.text) {
            text if text.is_empty() => self.l.t("tab_thread"),
            text => truncate_chars(&text, max),
        })
    }
}

/// これから投稿する物（`publish_with_images`）。
pub(crate) struct NewPost {
    pub text: String,
    /// 人の投稿なら、`text` を書いた人ごとに分けた物。
    pub parts: UserText,
    /// スレッドの根の投稿の ID（チャンネル直下なら `None`）。
    pub parent: Option<String>,
    pub images: PostImages,
    /// エージェントが付けたファイルの絶対パス（`Post::files`）。
    pub files: Vec<PathBuf>,
    pub quote: Option<PostQuote>,
}

/// スレッドの中のメンションの無い投稿を届ける参加者（`agents` の位置）と、その届け方（`thread_followers`）。
pub(crate) enum Followers {
    /// メンションと同じに届ける（相手が 1 人に決まるか、返すかを選べないモデルだけ）。
    Direct(Vec<usize>),
    /// メンションの無い投稿として届ける（何人もいるので、自分への投稿でなければ返さなくてよい）。
    Shared(Vec<usize>),
}

impl Followers {
    pub(crate) fn agents(&self) -> &[usize] {
        match self {
            Self::Direct(agents) | Self::Shared(agents) => agents,
        }
    }
}

/// メンションで渡した投稿の本文のすぐあとに続く案内の頭（`publish_with_images`）。
pub(crate) const MENTION_GUIDE: &str =
    "\n\n[To answer in this place, call post_message with channel ";

/// メンションで渡す、スレッドのここまでの投稿の数の上限（超えた分は古いものから省き、read_thread で読めます）。
pub(crate) const MAX_THREAD_POSTS: usize = 50;

/// 投稿が、エージェントの会話（モデルに渡す履歴）にもう入っているか。渡した投稿と read_thread などで読んだ投稿は
/// `[投稿の ID]` の見出しと全文の形で（`handover::holds_post`。ツールで読んだ投稿に既読を付けるかも、同じ所で決める）、
/// メンションされた投稿は本文とその ID を添えて入り（`holds_mention`）、自分の投稿は post_message の呼び出しの本文として
/// 入ります。途中で切れた投稿と、渡したあとに直した投稿は、今の全文がまだ入っていないので偽です。
pub(crate) fn post_in_history(history: &[runtime::Message], post: &Post, me: &str) -> bool {
    let body = if post.deleted() {
        String::new()
    } else {
        crate::handover::quoted(&post.text)
    };
    let holds = |text: &str| crate::handover::holds_post(text, &post.id, &body);
    let own = post.author == Member::Agent(me.to_owned());
    history.iter().any(|message| match message {
        runtime::Message::User(text) | runtime::Message::Skill { prompt: text, .. } => {
            holds(text) || holds_mention(text, post)
        }
        runtime::Message::Tool { content, .. } => holds(content),
        runtime::Message::Assistant { calls, .. } => {
            own && calls.iter().any(|call| {
                call.name == "post_message"
                    && call.arguments["text"].as_str().map(str::trim) == Some(post.text.trim())
            })
        }
    })
}

/// `text` に、メンションで渡した投稿が今の本文のまま入っているか。本文は、見出しかスレッドの投稿の次の行から始まり、画像の
/// 一言（あれば）と案内が続く。消した投稿は、本文を比べない。
pub(crate) fn holds_mention(text: &str, post: &Post) -> bool {
    let mark = crate::handover::mention_mark(&post.id);
    text.match_indices(&mark).any(|(at, _)| {
        // この投稿の案内の手前まで。束なら、前の投稿の分を除く。
        let Some(end) = text[..at].rfind(MENTION_GUIDE) else {
            return false;
        };
        let own = &text[..end];
        let start = own
            .rfind(MENTION_GUIDE)
            .map_or(0, |previous| previous + MENTION_GUIDE.len());
        let own = &own[start..];
        let body = format!("\n{}", post.text);
        post.deleted() || own.ends_with(&body) || own.contains(&format!("{body}\n\n["))
    })
}

/// 場所の名前（「#チャンネル › スレッド「…」」）に入れる、名前の無いスレッドの書き出しの字数の上限。
pub(crate) const PLACE_THREAD_CHARS: usize = 30;

/// 覚えておく書き出しの数（あふれたら全部忘れて覚え直す。描く行は限られるので、すぐ埋まり直す）。
pub(crate) const PREVIEW_LIMIT: usize = 1_024;

/// 受信箱とスレッドの一覧の行、スレッドの呼び名に出す、本文の頭。Markdown の記号を外し（`crate::markdown_text::plain_head`）、
/// 改行と続く空白を 1 つの空白にして、つなげて出します（1 行目が宛先の「@user」だけの投稿でも、中身が見えるように）。
/// 長い本文でも頭だけを読み、1 度作った物は覚えて使います。
pub(crate) fn body_preview(text: &str) -> String {
    // 覚えの鍵は、解く分に 1 字足した頭（ちょうどの長さの本文と、もっと長い本文を取り違えない）。
    let head = crate::markdown_text::plain_source(text);
    if let Some(made) = PREVIEWS.with(|made| made.borrow().get(head).cloned()) {
        return made;
    }
    #[cfg(test)]
    PREVIEWS_MADE.with(|made| made.set(made.get() + 1));
    let (plain, cut) = crate::markdown_text::plain_head(head);
    let mut preview = one_line(&plain);
    // 本文の続きがあるのに、記号を外すと上限より短くなった。
    if cut && !preview.is_empty() && !preview.ends_with('…') {
        preview.push('…');
    }
    PREVIEWS.with(|made| {
        let mut made = made.borrow_mut();
        if made.len() >= PREVIEW_LIMIT {
            made.clear();
        }
        made.insert(head.to_owned(), preview.clone());
    });
    preview
}

/// 改行と続く空白を 1 つの空白にして、頭の `BODY_PREVIEW_CHARS` 字までをつなげます（長ければ「…」）。
pub(crate) fn one_line(text: &str) -> String {
    let mut preview = String::new();
    let mut count = 0;
    let mut gap = false;
    for c in text.trim_start().chars() {
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        // 間の空白も字数に入れる。空白と次の字が入りきらなければ、空白を残さずそこで切る。
        let gap = std::mem::take(&mut gap);
        let added = 1 + usize::from(gap);
        if count + added > BODY_PREVIEW_CHARS {
            preview.push('…');
            break;
        }
        if gap {
            preview.push(' ');
        }
        preview.push(c);
        count += added;
    }
    preview
}

/// 1 行の行に出す本文の頭の字数の上限（行の幅で切るので、広いウィンドウでも足りる分だけ）。
pub(crate) const BODY_PREVIEW_CHARS: usize = 200;
