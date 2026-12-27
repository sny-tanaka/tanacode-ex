//! スマホからの依頼と投稿。
//!
//! 送る物ごとの印（`PhoneRequest::token`）と結果を覚え、送り直しで 2 度始めないようにします。

use crate::{
    channel::{Member, PostQuote},
    core::{Attachment, Called, ChatItem, Core, NewPost, PostImages, Shown},
    post_file::{self, Copying},
    remote_app::{PhoneFile, PhonePlace, PhoneRequest, SendOutcome},
};

/// スマホからの依頼の結果を覚えておく数（同じ印の依頼が、もう一度届いたときに返す）。
const PHONE_SENDS_KEPT: usize = 200;

impl Core {
    /// スマホからの依頼を送り、どうなったかを返事します。印（`PhoneRequest::token`）を覚えておき、同じ印の依頼がもう一度
    /// 届いたら、始めずに前の結果を返します。つながりが切れたあとは、受け取っていたかだけを聞かれる（`PhoneRequest::ask`）。
    /// 断った物は覚えません（わけが無くなれば、送り直して始められる）。
    pub(super) fn answer_phone_request(
        &mut self,
        index: Option<usize>,
        request: &PhoneRequest,
        shown: &Shown,
    ) {
        let known = request.token.as_ref().and_then(|token| {
            let (_, outcome) = self.phone.sends.iter().find(|(known, _)| known == token)?;
            Some(outcome.clone())
        });
        let outcome = known.unwrap_or_else(|| {
            let outcome = match index {
                _ if request.ask => SendOutcome::Unknown,
                _ if let Some(place) = PhonePlace::parse(&request.agent) => {
                    self.post_from_phone(&place, request, shown)
                }
                Some(index) => self.send_from_phone_quoting(
                    index,
                    (&request.text, request.quote.clone()),
                    request.inserted.as_deref(),
                    &request.files,
                    shown,
                ),
                None => SendOutcome::refused(self.l.t("remote_app_not_found")),
            };
            // 受け取っていないと答えた印も覚える（切れる前に送った同じ依頼が、あとから届いても始めない。スマホは、新しい印で
            // 送り直す）。
            if let Some(token) = &request.token
                && !matches!(outcome, SendOutcome::Refused { .. })
            {
                self.phone.sends.push_back((token.clone(), outcome.clone()));
                if self.phone.sends.len() > PHONE_SENDS_KEPT {
                    self.phone.sends.pop_front();
                }
            }
            outcome
        });
        // 返事を待たない以前のバージョンの画面からの依頼は、断った理由を Mac で知らせる。
        if !request.answer.send(outcome.clone())
            && request.token.is_none()
            && let SendOutcome::Refused { reason, .. } = outcome
        {
            self.refuse(reason);
        }
    }

    /// スマホからの投稿。Mac の入力欄と同じ道で投稿し、メンションした相手に届けます。始められなければ、写しを送る前の形に
    /// 残してわけを返します（スマホは文と添付を入力欄に残す）。
    fn post_from_phone(
        &mut self,
        place: &PhonePlace,
        request: &PhoneRequest,
        shown: &Shown,
    ) -> SendOutcome {
        let found = place
            .posts()
            .and_then(|(channel, root)| Some((self.phone_channel(channel)?, root)));
        let Some((index, root)) = found else {
            return SendOutcome::refused(self.l.t("remote_app_not_found"));
        };
        let gone = |root: &str| {
            self.channels[index]
                .find_any(root)
                .is_none_or(|post| post.parent.is_some())
        };
        if root.is_some_and(gone) {
            return SendOutcome::refused(self.l.t("remote_app_not_found"));
        }
        let (items, shown_once) = match self.phone_attachments(&request.files) {
            Ok(found) => found,
            Err(refused) => return refused,
        };
        let Some(placed) = self.place_attachments("post", &items) else {
            return SendOutcome::refused(self.l.t("post_images_failed"));
        };
        self.publish_with_images(
            index,
            Member::User,
            NewPost {
                text: request.text.clone(),
                parts: request.parts(),
                parent: root.map(str::to_owned),
                images: PostImages::Saved(placed.names),
                files: Vec::new(),
                quote: request.quote.clone(),
            },
            shown,
        );
        shown_once.iter().for_each(|file| file.discard());
        SendOutcome::Started
    }

    /// スマホから届いたファイルを、送る物の形にします（送ったあとに捨てる写しも返す。小さな画像は中身を取り出すので、写しは
    /// 不要になる）。1 つでも写しが消えていれば、送らずに断ります。
    pub(super) fn phone_attachments(
        &self,
        files: &[PhoneFile],
    ) -> Result<(Vec<Attachment>, Vec<Copying>), SendOutcome> {
        // 1 つでも消えていれば送らない（黙って減らさない）。どれが消えたかを返し、スマホに中身を送り直してもらう。
        let missing: Vec<String> = files
            .iter()
            .filter(|file| file.opened.is_none())
            .map(|file| file.stored.clone())
            .collect();
        if !missing.is_empty() {
            let names: Vec<&str> = missing
                .iter()
                .map(|name| post_file::display_name(name))
                .collect();
            let reason = self
                .l
                .t("phone_send_missing")
                .replace("{names}", &names.join(", "));
            return Err(SendOutcome::Refused { reason, missing });
        }
        let (mut items, mut shown_once) = (Vec::new(), Vec::new());
        for file in files.iter().filter_map(|file| file.opened.clone()) {
            match file.take_image() {
                Some(image) => {
                    items.push(Attachment::Image(image));
                    shown_once.push(file);
                }
                None => items.push(Attachment::File(file)),
            }
        }
        Ok((items, shown_once))
    }

    /// スマホの画面からの依頼を送り、どうなったかを返します。`inserted` は `text` の中の、人が打っていない部分です
    /// （分けられない文なら `None`）。小さな画像は、Mac の入力欄で添えたときと同じく中身を見せます。
    /// 作業中・アップデートや worktree の用意を待つ間・先に待っている依頼があるときは、Mac の入力欄と同じく受け箱に積みます
    /// （理由は `Hold`）。始められなければ、コピーを送る前の形に戻して理由を返します（スマホは文と添付を入力欄に残し、
    /// そのまま送り直せる）。
    pub(crate) fn send_from_phone_quoting(
        &mut self,
        index: usize,
        (text, quote): (&str, Option<PostQuote>),
        inserted: Option<&[crate::judge::TextPart]>,
        files: &[PhoneFile],
        shown: &Shown,
    ) -> SendOutcome {
        // 作業中の `/compact` などは、Mac の入力欄と同じく積まずに断る（スマホは文を入力欄に残す）。
        let command = self.expand_command(index, text);
        if let Some(key) = self.command_refusal(index, command.as_ref()) {
            return SendOutcome::refused(self.l.t(key));
        }
        let (items, shown_once) = match self.phone_attachments(files) {
            Ok(found) => found,
            Err(refused) => return refused,
        };
        // 行へのコメントを添える（`/コマンド` には添えず、次の依頼まで残す）。
        let key = self.agents[index].key.clone();
        let comments = match &command {
            None => self.review_comments.get(&key).cloned().unwrap_or_default(),
            Some(_) => Vec::new(),
        };
        if text.is_empty() && items.is_empty() && comments.is_empty() {
            return SendOutcome::refused(self.l.t("phone_comments_gone"));
        }
        let body = crate::review::compose(text, &comments, &self.l.t("review_prompt"));
        let code = comments.iter().map(crate::review::ReviewComment::part);
        let parts = match inserted {
            Some(inserted) => {
                let inserted: Vec<_> = inserted.iter().cloned().chain(code).collect();
                crate::judge::UserText::split(&body, &inserted)
            }
            None => crate::judge::UserText::Unknown,
        };
        let Some(mut out) = self.outgoing(body.clone(), body, items) else {
            return SendOutcome::refused(self.l.t("post_images_failed"));
        };
        out.parts = parts;
        // スマホの画面で人が打った文の `@サーバー:URI` も、入力欄と同じく拾って構造で渡す（確認なしで読む）。置けなかった
        // 依頼の物を、別の依頼に残さないよう、置いたあとに拾う。
        let resources = self.typed_resource_mentions(index, text);
        if let Some(hold) = self.hold_of(index) {
            let called = Called {
                resources,
                quote,
                ..Called::default()
            };
            if !self.queue_held(index, hold, out, called) {
                return SendOutcome::refused(self.l.t("post_images_failed"));
            }
            self.drop_sent_comments(&key, comments.len());
            // 画像は受け箱の写しに移したので、届いた物はもう使わない。
            shown_once.iter().for_each(Copying::discard);
            let agent = &self.agents[index];
            let queued = agent.inbox.back().and_then(|last| last.typed());
            return SendOutcome::Queued {
                id: queued.map(|typed| typed.id.clone()).unwrap_or_default(),
                seq: agent.queue_seq,
            };
        }
        self.open_request(
            index,
            &mut out.request,
            super::super::closed_quote(quote.as_ref()),
        );
        self.agents[index].mentioned_resources = resources;
        let item = ChatItem::User(out.shown);
        let task = crate::judge::Task::User(out.parts);
        if let Err(key) = self.start_run(index, item, out.request, &out.title, task, shown) {
            self.take_back(&out.placed);
            return SendOutcome::refused(self.l.t(key));
        }
        self.agents[index].latest += 1;
        self.mark_run_quote(index, quote);
        self.show_attached(index, out.placed.names);
        self.drop_sent_comments(&key, comments.len());
        // 中身を渡した画像の写しは、もう使わない。
        shown_once.iter().for_each(Copying::discard);
        SendOutcome::Started
    }
}
