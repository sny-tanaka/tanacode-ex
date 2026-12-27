//! エージェントが人に頼む確認、質問、入力。きっかけの投稿があればスレッドにカードを出し、無ければ会話に出します。

use super::{
    Agent, Asked, CardPost, Core, Effect, PendingElicitation, Shown, first_line, master_note_text,
    permission_summary, permission_title_key, with_master_note,
};
use crate::core::ListsEffect;
use crate::{
    channel::{Member, Post},
    permission::{PermissionAnswer, PermissionDetail, PermissionRequest},
    question,
    remote_push::Waiting,
    store,
    tools::truncate_chars,
};

/// スマホの画面からカードに答えるときの ID。内容だけで作ると、同じ内容のカードが続いたときに、前のカードへ遅れて届いた回答が
/// 次のカードに効いてしまうので、カードの通し番号も入れます。番号は起動のたびに最初へ戻るので、起動ごとの値 `run` も入れます。
/// 出している間は変わりません。
pub(crate) fn remote_card_id(run: &str, number: u64, content: &[&str]) -> String {
    let number = number.to_string();
    let mut parts = vec![run, number.as_str()];
    parts.extend(content);
    crate::remote_app::fingerprint(&parts)
}

/// 起動ごとに違う値（`remote_card_id`）。
pub(crate) fn this_run() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(store::new_id)
}

/// スマホで MCP サーバーの質問に答えるときの印。
pub(crate) fn elicitation_id(pending: &PendingElicitation) -> String {
    let request = &pending.request;
    let content = [
        request.server.as_str(),
        &request.message,
        &format!("{:?}", request.mode),
    ];
    remote_card_id(this_run(), pending.number, &content)
}

impl Core {
    /// エージェントが内蔵ブラウザで人に頼んでいる操作を、一覧の印に写します。新しく頼まれたら、チャンネルの作業ならスレッドに
    /// 投稿して知らせます。続けて画面が、選んでいるエージェントの物ならブラウザのタブを出します（`ListsEffect::BrowserAsked`）。
    pub(crate) fn sync_browser_asks(&mut self, shown: &Shown) {
        for index in 0..self.agents.len() {
            let ask = self.browsers.ask(&self.agents[index].key);
            let id = ask.as_ref().map(|ask| ask.id);
            if self.agents[index].browser_ask == id {
                continue;
            }
            self.agents[index].browser_ask = id;
            self.agents[index].browser_post = None;
            if let Some(ask) = ask {
                let agent = self.agents[index].key.clone();
                self.effects
                    .push(Effect::Lists(ListsEffect::BrowserAsked { agent }));
                let body = format!(
                    "{}: {}",
                    self.l.t("browser_ask_notice"),
                    truncate_chars(first_line(&ask.message), 200)
                );
                let origin = self.agents[index].origin_post.clone();
                let waits = Waiting::Browser {
                    agent: self.agents[index].key.clone(),
                    id: ask.id,
                };
                if let Some((card, _)) =
                    self.post_card(index, origin, &body, Asked::Open(waits), shown)
                {
                    self.agents[index].browser_post = Some((ask.id, card));
                }
            }
        }
    }

    /// MCP サーバーが閉じて、待つ側がいなくなった入力の頼みを、黙って片付けます。
    /// 確認と質問のカードは、人が答えるまで残します（時間で取り下げない）。
    pub(crate) fn drop_closed_elicitations(&mut self) {
        let closed = |agent: &Agent| {
            (agent.pending_elicitation.as_ref())
                .is_some_and(|pending| pending.request.answer.is_closed())
        };
        for index in 0..self.agents.len() {
            if closed(&self.agents[index]) {
                self.agents[index].pending_elicitation = None;
            }
        }
    }

    /// 実行許可の確認を、きっかけの投稿のスレッドにカードを付けて投稿し、エージェントへすぐ返事をします。
    /// 同じ中身の確認がまだ答えを待っていれば、投稿し直さずに返事だけします。きっかけの投稿が無い
    /// （セッションの画面から直接頼まれた）ときは、そのまま返します（セッションの画面のカードに出す）。
    pub(crate) fn post_permission_card(
        &mut self,
        index: usize,
        request: PermissionRequest,
        shown: &Shown,
    ) -> Option<PermissionRequest> {
        let Some(target) = self.origin_channel(index) else {
            return Some(request);
        };
        let key = self.agents[index].key.clone();
        // 答えを待つカードは、メモリに持つ範囲の中は手元の全部を見て（前と同じ）、範囲より前は要約が控えた答え待ちのカード（消した
        // 投稿も、書いた人によらず入れる）の位置から読む口で引く（範囲より前の投稿はなめない。全部をなめた答えと同じ）。
        let same = |post: &Post| {
            // MCP の起動は、消した投稿のカードを待っているとみなさない（`delete_post` が待ちを外すので、新しいカードで聞く）。
            let launch = matches!(request.detail, PermissionDetail::McpServer { .. });
            !(launch && post.deleted()) && post.card.as_ref().is_some_and(|card| {
                card.waiting()
                    && card.agent == key
                    && matches!(&card.kind, crate::card::CardKind::Permission { detail, skill_call, .. }
                        // 保存で値を伏せて見せられなくなったカードは、同じ頼みでも新しいカードで値を見せる。
                        if detail.same_request(&request.detail)
                            && !detail.needs_another_look()
                            && *skill_call == request.skill_call)
            })
        };
        let channel = &self.channels[target];
        let first = channel.posts.first();
        let waiting = channel.posts.iter().any(same)
            || (first > 0
                && channel
                    .prefix
                    .merged()
                    .waiting_cards()
                    .any(|(spot, agent)| {
                        *agent == key && channel.find_any(&spot.id).is_some_and(|post| same(&post))
                    }));
        let PermissionRequest {
            agent,
            description,
            detail,
            answer,
            route: _,
            master_note,
            skill_call,
        } = request;
        if !waiting {
            let summary = truncate_chars(
                first_line(
                    description
                        .as_deref()
                        .unwrap_or(&permission_summary(&detail, &self.l)),
                ),
                200,
            );
            let text = format!("{}: {summary}", self.l.t("card_permission"));
            // マスターが人に回した理由は、カードの説明に 1 行添える（要約の文は今までどおり）。
            let description = with_master_note(description, master_note.as_ref(), &self.l);
            let origin = self.agents[index].origin_post.clone();
            let card = crate::card::Card {
                agent: key,
                label: agent,
                origin: origin.as_ref().map(|(_, post)| post.clone()),
                kind: crate::card::CardKind::Permission {
                    description,
                    detail,
                    skill_call,
                },
                answered: None,
            };
            self.post_card(index, origin, &text, Asked::Card(Box::new(card)), shown);
        }
        let _ = answer.send(PermissionAnswer::Pending);
        None
    }

    /// 質問を、きっかけの投稿のスレッドにカードを付けて投稿し、エージェントへすぐ返事をします。
    /// きっかけの投稿が無いときは、そのまま返します（セッションの画面のカードに出す）。
    pub(crate) fn post_question_card(
        &mut self,
        index: usize,
        request: question::QuestionRequest,
        shown: &Shown,
    ) -> Option<question::QuestionRequest> {
        if self.origin_channel(index).is_none() {
            return Some(request);
        }
        let question::QuestionRequest {
            agent,
            questions,
            master_note,
            answer,
        } = request;
        let summary = questions
            .iter()
            .map(|question| question.question.clone())
            .collect::<Vec<_>>()
            .join(" / ");
        let text = format!(
            "{}: {}",
            self.l.t("card_question"),
            truncate_chars(&summary, 200)
        );
        // チャンネルマスターに聞いたが人に回ったときは、そのわけを本文の先頭に 1 行添える（確認のカードと同じ）。
        let text = match &master_note {
            Some(note) => format!("{}\n{text}", master_note_text(note, &self.l)),
            None => text,
        };
        let origin = self.agents[index].origin_post.clone();
        let card = crate::card::Card {
            agent: self.agents[index].key.clone(),
            label: agent,
            origin: origin.as_ref().map(|(_, post)| post.clone()),
            kind: crate::card::CardKind::Question { questions },
            answered: None,
        };
        self.post_card(index, origin, &text, Asked::Card(Box::new(card)), shown);
        let _ = answer.send(question::Reply::Pending);
        None
    }

    /// 人に頼むカードを、きっかけの投稿のスレッドに投稿し、人へのメンションとして知らせます。
    /// きっかけの投稿が無い（セッション画面から直接頼まれた）ときは投稿せず `None` を返します。
    pub(crate) fn post_card(
        &mut self,
        index: usize,
        origin: Option<(String, String)>,
        body: &str,
        asked: Asked,
        shown: &Shown,
    ) -> Option<(CardPost, String)> {
        let (channel, post) = origin?;
        let target = self.channels.iter().position(|c| c.id == channel)?;
        let root = self.channels[target].root_of(&post)?;
        let key = self.agents[index].key.clone();
        let text = format!("@{} {body}", self.user_name());
        // 本文にほかのエージェントの名前があっても届けないよう、メンションは人だけにする。
        let author = Member::Agent(key);
        let mentions = vec![Member::User];
        let from = author.clone();
        let parent = Some(root.clone());
        let (id, waits) = match asked {
            Asked::Card(card) => {
                let id = self.channels[target].post_card(author, text, parent, mentions, *card);
                self.works.asked(&id, &self.agents[index].work);
                (id.clone(), Waiting::Card(id))
            }
            Asked::Open(waits) => {
                let id = self.channels[target].post(author, text, parent, mentions);
                (id, waits)
            }
        };
        self.save_channel(target);
        let place = self.place_of(target, Some(&root));
        if !self.viewing_place(target, Some(&root), shown.place.as_ref()) {
            let kind = crate::notice::NotificationKind::Await;
            let mut notice =
                self.new_notice(target, (Some(root.clone()), place), &from, body, kind);
            notice.waits = Some(waits);
            self.push_notice(notice);
        }
        Some((CardPost { channel, root }, id))
    }

    /// エージェントのきっかけの投稿があるチャンネルの位置（その投稿がまだあるときだけ）。
    pub(crate) fn origin_channel(&self, index: usize) -> Option<usize> {
        let (channel, post) = self.agents[index].origin_post.as_ref()?;
        let target = self.channels.iter().position(|c| &c.id == channel)?;
        self.channels[target].root_of(post)?;
        Some(target)
    }

    /// カードを出したエージェント（保存用 ID）が、アーカイブも消しもされずにいるか（受信箱の対応待ちに入れるか）。
    pub(crate) fn agent_live(&self, key: &str) -> bool {
        self.agent_index(key)
            .is_some_and(|index| !self.agents[index].archived)
    }

    /// 人の答えを待っているエージェント（受信箱の対応待ち）。判定は `Agent::waits_for_human` に任せ、アーカイブした
    /// エージェントは入れません。数を数える所（一覧の行）と中身を作る所（`agent_awaits`）は、ここだけを使います。
    pub(crate) fn awaiting_agents(&self) -> impl Iterator<Item = &Agent> {
        self.agents
            .iter()
            .filter(|agent| !agent.archived && agent.waits_for_human())
    }

    /// エージェントの会話で人の答えを待っている物（受信箱の対応待ち）。本文は待っている物の要約（`await_summary`）。
    pub(crate) fn agent_awaits(&self) -> Vec<crate::inbox::Item> {
        self.awaiting_agents()
            .map(|agent| crate::inbox::Item::agent_await(&agent.key, self.await_summary(agent)))
            .collect()
    }

    /// エージェントが人に待っている物の要約（受信箱の行の本文）。許可は説明か対象（コマンド・パスなど）、質問は
    /// 最初の問い、MCP の質問は文、ログインとキーはサーバーの名前、ブラウザでの操作は頼みの文。
    /// 見る順は、会話の下に出すカードの順（許可 → 質問 → MCP の質問 → ログイン → キー → ブラウザ）。
    pub(crate) fn await_summary(&self, agent: &Agent) -> String {
        if let Some(pending) = &agent.pending_permission {
            // 説明が無ければ、知らせの要約（`permission_summary`）と同じ決まった名前にする。ただしコマンドは全文を
            // 出さず、決まった名前だけにする（ターミナルへ打つ字は、`permission_summary` でも名前だけ）。
            return pending
                .description
                .clone()
                .unwrap_or_else(|| match pending.detail {
                    PermissionDetail::Command { .. } => {
                        self.l.t(permission_title_key(&pending.detail))
                    }
                    _ => permission_summary(&pending.detail, &self.l),
                });
        }
        if let Some(question) = agent
            .pending_question
            .as_ref()
            .and_then(|pending| pending.request.questions.first())
        {
            return question.question.clone();
        }
        if let Some(pending) = &agent.pending_elicitation {
            return pending.request.message.clone();
        }
        if let Some(server) = agent.login_cards.first() {
            return self.l.t("inbox_await_login").replace("{server}", server);
        }
        if let Some(card) = agent.secret_cards.first() {
            return self
                .l
                .t("inbox_await_secret")
                .replace("{server}", &card.server);
        }
        // 頼みの文が取れない（ブラウザの側で終わった直後など）か空なら、種類に合った決まった文にする（空の行にしない）。
        self.browsers
            .ask(&agent.key)
            .map(|ask| ask.message)
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| self.l.t("inbox_await_browser"))
    }
}
