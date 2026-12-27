//! エージェントへの依頼を始める処理。Mac の入力欄とスマホで同じです。
//!
//! 添付を保存先に置いて送る形にし、すぐ始められないとき（`Hold`）は受け箱に積みます。

use super::{ChatItem, Core, Shown};
use crate::{
    attachment::Image,
    judge::Task,
    mcp, persona,
    post_file::{self, Copying, State},
    runtime::Request,
    scheduled::By,
    store::{self, Delivery, DeliveryReason, NoticeKind},
};

/// 順番を待つ依頼に添えた画像の写しの頭（始めたら消す）。
pub(crate) const QUEUE_HEAD: &str = "queued";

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
        if let Some(list) = self.review_comments.get_mut(key) {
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
            &crate::skills::Roots::of(&workspace, &agent.added_folders),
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
