//! 作業の開始。接続とモデルを決め、エージェントに渡す物をまとめ、Runtime で依頼を始めます。

use super::{Agent, ChatItem, Core, Shown, TurnKind, first_line};
use crate::{
    ProviderKind,
    channel::Channel,
    compact, context_window,
    judge::{Task, TaskSource},
    persona,
    provider::{self, Connection},
    runtime::{self, AgentEnv, Request},
    settings::ConnectionProfile,
    stamp::{self, Stamp},
    status::UserStatus,
    store,
    tools::{self, truncate_chars},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

impl Core {
    /// セッションで依頼を始めます。会話には `item` を出し、モデルには `prompt` を渡します。
    /// `task` は `title_from`（判定に今の依頼として見せる文）を誰が書いたか。
    /// 始められないときは、理由の文言のキーを返します。
    pub(crate) fn start_run(
        &mut self,
        index: usize,
        item: ChatItem,
        prompt: Request,
        title_from: &str,
        task: Task,
        shown: &Shown,
    ) -> Result<(), &'static str> {
        // `/mcp__サーバー__プロンプト` で呼んだ prompt は、この依頼にだけ渡す。始められなかったときも残さない（残すと、
        // 次に始める別の依頼に付く）ので、どの道より先に取り出す。
        let invoked_prompt = self.agents[index].invoked_prompt.take();
        // 人が `@` で添えた resources も同じ（残すと、別の依頼で確認なしに読んでしまう）。
        let mentioned_resources = std::mem::take(&mut self.agents[index].mentioned_resources);
        // 依頼の文に入っている投稿も同じ（残すと、渡していない投稿に既読が付く）。
        let reading = self.agents[index].reading.take();
        let reading_images = std::mem::take(&mut self.agents[index].reading_images);
        let reading_quotes = self.agents[index].reading_quotes.take();
        let passing = std::mem::take(&mut self.agents[index].passing);
        let answering_member = std::mem::take(&mut self.agents[index].answering_member);
        let starting = std::mem::take(&mut self.agents[index].starting);
        // worktree の node_modules を用意している間は始めない（入力欄の字は残るので、終わってから送り直せる）。
        if self.preparing_worktrees.contains(&self.agents[index].key) {
            return Err("worktree_preparing");
        }
        // モデルに渡す履歴と会話の行は、依頼を始めるときに読む（読めなければ始めない。空の履歴で続けないため）。
        if !self.read_conversation(index) {
            return Err("conversation_load_failed");
        }
        if self.agents[index].workspace.is_none() {
            // 以前のバージョンでフォルダなしで作ったエージェントは、チャンネルの作業フォルダで働く。
            let home = self.agents[index].channel.clone();
            let folder = self
                .channels
                .iter()
                .find(|channel| channel.id == home)
                .and_then(|channel| channel.workspace.clone());
            if folder.is_some() {
                self.agents[index].workspace = folder;
                self.save_agent(index);
            }
        }
        let (workspace, connection, model) = self.launch_connection(index)?;
        let kind = connection.kind;
        let label = runtime::agent_label(kind, &model);
        // 人が会話で頼んだ作業。投稿で始めた作業は `deliver_unless` が、予約で始めた作業は送った側が決め直す。
        let steer_place =
            matches!(task, Task::User(_)).then_some(crate::steer::Place::Conversation);
        let stepped_out = self.presence.status() != UserStatus::Active;
        let own_worktree = self.own_worktree(index);
        let agent = &mut self.agents[index];
        // 入力欄の `/名前` で呼んだスキルは、この依頼にだけ渡す。
        let invoked_skill = agent.invoked_skill.take();
        let invoked = invoked_skill.is_some() || invoked_prompt.is_some();
        // 人が打った文（会話に出す行の文。知らせの行なら、題にする文）。
        let shown_text = match &item {
            ChatItem::User(text) | ChatItem::Mention { text, .. } => text.clone(),
            _ => title_from.to_owned(),
        };
        // アクティブでない間に動いたら、戻ったときに報告させる。
        agent.stepped_out |= stepped_out;
        agent.turn = if answering_member {
            TurnKind::Answering
        } else if matches!(prompt, Request::Compact | Request::Reset) {
            TurnKind::Compact
        } else {
            TurnKind::Work
        };
        // メンバーの確認への答えは人の依頼ではないので、会話の題にしない。
        if agent.title.is_none() && !answering_member && !title_from.trim().is_empty() {
            agent.title = Some(truncate_chars(first_line(title_from), MAX_TITLE_CHARS));
        }
        agent.run_item = Some(agent.items.len());
        agent.lowered_item = None;
        agent.items.push(item);
        agent.updated_at = store::now_secs();
        agent.current_label = label;
        agent.news += 1;
        agent.busy = true;
        agent.last_active = agent.updated_at;
        // キャッシュの数は、知らせが来た依頼のものだけを出す（知らせない依頼のあとに前の数を残さない）。
        agent.cache_usage = None;
        // 新しく作業を始めたので、前回の途中で止まった作業を「続ける」はもう出さない。人の依頼を帯の答えまで止めているなら残す
        // （先に始まったメンションなどで、答える前に消さない。人が答えた・送ったときは、始める前に消してある）。
        agent.resume_offer &= agent.inbox.iter().any(|queued| queued.typed().is_some());
        agent.reset_offer = false;
        agent.compact_failed = false;
        agent.origin_post = None;
        agent.origin_bundle.clear();
        agent.steer_place = steer_place;
        agent.steer_on = Some((connection.id.clone(), kind, model.clone()));
        agent.steer_later = None;
        agent.limit_resume = None;
        agent.run_started = Some(shown.now);
        agent.run_id = store::new_id();
        agent.follows_stop = std::mem::take(&mut agent.stop_pressed);
        // 依頼・メンションで始めたら、オンラインに戻る（開いたときの MCP のつなぎも、また動く）。
        agent.went_offline = false;
        // 依頼が始まった（変わり目）。前に MCP のログイン・キーのあとで起こせなかった分は、このターンのあとで試し直す。
        agent.mcp_waits.unblock();
        let (handle, token) = runtime::cancel_pair();
        agent.cancel = Some(handle);
        let (mut env, model) = self.launch_env(
            index,
            workspace,
            (&connection, model),
            own_worktree,
            title_from,
            shown,
        );
        let agent = &mut self.agents[index];
        let here = agent.chat_place();
        env.work_words = self.works.start(&task, here, starting, title_from);
        agent.work.clone_from(&env.work_words.work.id);
        env.request_from = self.agents[index].user_words.note(task, title_from);
        env.user_words = self.agents[index].user_words.clone();
        #[cfg(test)]
        {
            self.agents[index].started_with = (env.request_from, env.user_words.clone());
        }
        if let Some(channel) = &mut env.channel {
            channel.hold_reminder = answering_member;
        }
        env.skill_grants = Arc::new(crate::skills::TurnGrants::invoking(invoked_skill));
        env.invoked_prompt = Arc::new(std::sync::Mutex::new(invoked_prompt));
        env.mentioned_resources = Arc::new(std::sync::Mutex::new(mentioned_resources));
        let agent = &self.agents[index];
        let mut history = agent.history.clone();
        let provider_session = agent.provider_session.clone();
        // 途中でアプリを閉じても依頼が残るよう、送った時点で保存する（動いている印つき）。
        // メモの行はエージェントの行を指すので、動かす前に書いておく。
        self.save_agent(index);
        // 前の作業のきっかけを残さない。投稿で始めた作業なら、呼んだ側がこのあと書く。
        self.save_origin(index);
        let key = self.agents[index].key.clone();
        // 始められたので、予約で始められなかったときの知らせを次はまた出す。
        self.schedule_refused.retain(|(agent, _)| *agent != key);
        let prompt = with_plan_mode_note(&mut self.plan_mode_notes, &key, prompt);
        let text = match &prompt {
            Request::Prompt(text) | Request::WithImages { prompt: text, .. } => Some(text.as_str()),
            Request::Compact | Request::Reset | Request::Remote(_) => None,
        };
        // 文のある依頼は、どれも始めから控える（会話に入る前に止めても失わない）。`/名前` と `/mcp__…` は、呼んだ文が依頼の
        // 文に入っていないので、打った文を頭に置く。
        let mut request = text.filter(|_| !passing).map(|text| runtime::Undelivered {
            prompt: if invoked && shown_text != text {
                let whole = format!("{shown_text}\n\n{text}");
                // 引用の入った文は、入れた場所を数えるので、そのままの形で残す。
                match &reading_quotes {
                    Some(_) => whole,
                    None => whole.trim_end().to_owned(),
                }
            } else {
                text.to_owned()
            },
            label: truncate_chars(
                first_line(if shown_text.is_empty() {
                    text
                } else {
                    &shown_text
                }),
                MAX_TITLE_CHARS,
            ),
            posts: reading,
            images: reading_images,
            ..runtime::Undelivered::default()
        });
        if let (Some(request), Some((whole, quotes))) = (&mut request, reading_quotes) {
            request.place_quotes(&whole, quotes);
        }
        // 前に渡らなかった依頼の引用も、この依頼で渡すなら、今の中身を入れる（会話に残っている同じ文も）。
        let mut undelivered = self.agents[index].undelivered.clone();
        if text.is_some() {
            crate::handover::open_carried(&mut undelivered, &mut history, |channel, quote| {
                self.quoted_for_agent(index, channel, quote)
            });
        }
        // 中身を読むのは、この依頼に添えられる枚数まで（控えを渡さない依頼では読まない）。
        let room = match &prompt {
            Request::Prompt(_) => crate::attachment::MAX_IMAGES,
            Request::WithImages { images, .. } => {
                crate::attachment::MAX_IMAGES.saturating_sub(images.len())
            }
            Request::Compact | Request::Reset | Request::Remote(_) => 0,
        };
        let carried =
            runtime::Carried::load_newest(undelivered, self.post_images_dir.as_deref(), room);
        env.handover = runtime::Handover::new(env.tx.clone(), carried, request);
        self.rt.spawn(runtime::run_session(
            env,
            connection,
            model,
            prompt,
            history,
            provider_session,
            token,
        ));
        Ok(())
    }

    /// 依頼に使う作業フォルダ・接続・モデルを決めます（依頼を始めるときと、手でオンラインにするとき）。
    /// 始められないときは、理由の文言のキーを返します。
    pub(crate) fn launch_connection(
        &self,
        index: usize,
    ) -> Result<(PathBuf, Connection, String), &'static str> {
        if let Some(block) = self.setup_block(index) {
            return Err(block.key());
        }
        // `setup_block` で確かめたので、どれもある。
        let Some(workspace) = self.agents[index].workspace.clone() else {
            return Err(SetupBlock::Workspace.key());
        };
        let Some((profile, model)) = self.agent_connection(index) else {
            return Err(SetupBlock::Connection.key());
        };
        let kind = profile.kind;
        let mut connection = Connection::of(&profile, None);
        connection.builtins = self.agents[index].builtins;
        // 設定の大きさを上限として渡す。依頼を始めるときに、モデルの大きさと合わせて決め直す。
        connection.context_window = self.settings.context_window;
        // エージェントで手で決めた大きさは、読まずにそのまま使う（Ollama の num_ctx にもなる）。
        connection.context_fixed = self.agents[index].context_size;
        // エフォートは、エージェントで決めたもの、無ければ既定のエフォート（接続 → モデル → エフォート）。
        connection.effort = self.agent_effort(index, kind);
        Ok((workspace, connection, model))
    }

    /// エージェントを動かす材料（`AgentEnv`）と、人格で決まるモデルを組みます。依頼を始めるときと、手でオンラインに
    /// するときで同じものを使う（立ち上げたままの CLI の起動の中身をそろえるため）。
    pub(crate) fn launch_env(
        &mut self,
        index: usize,
        workspace: PathBuf,
        (connection, model): (&Connection, String),
        own_worktree: Option<crate::delegation::OwnWorktree>,
        title_from: &str,
        shown: &Shown,
    ) -> (AgentEnv, String) {
        let kind = connection.kind;
        // Remote Control の名前（スマホ・claude.ai の一覧で見分ける）: エージェントの名前と、チャンネルか作業フォルダの名前。
        let place = self
            .channels
            .iter()
            .find(|channel| channel.id == self.agents[index].channel)
            .map(|channel| channel.name.clone())
            .filter(|name| !name.is_empty())
            .or_else(|| {
                workspace
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        self.agents[index]
            .live
            .set_remote_name(crate::provider::remote_control_name(
                &self.agents[index].name,
                &place,
            ));
        let chosen = self.agents[index].connection.is_some();
        let agent = &mut self.agents[index];
        // 人格の定義は毎回読み直す（書き換えを次の依頼から使う）。読めた本文は予備として残し、
        // 定義が見つからなければその予備を使い、モデルとツールはアプリの設定のまま。
        // エージェントに接続先とモデルを選んであれば、人格の `model:` よりそちらを使う（人が後から選んだもの）。
        let mut model = model;
        let mut tools = persona::ToolPolicy::default();
        if let Some(found) = find_persona(agent, &workspace) {
            if !chosen {
                model = found.model_for(kind, &model);
            }
            tools = found.tools;
            agent.persona_prompt = found.prompt;
            agent.current_label = runtime::agent_label(kind, &model);
        }
        agent.replies_as_post = !crate::provider::accepts_tools(kind, &model);
        let stamps = self
            .agent_stamps(shown)
            .into_iter()
            .map(|stamp| (stamp.name, stamp.meaning))
            .collect();
        let master = self.master_prompt(index);
        let master_answers = self.master_answers_for(index);
        let judge = self.judge_seat(connection, &model);
        let role = self.agent_role(index);
        let channel = self.channel_memo_env(index);
        let compact_config = self.compact_config(index);
        let terminal_owner = self.terminal_owner(index);
        self.walkthroughs.set_comment_texts([
            self.l.t("walkthrough_comment_heading"),
            self.l.t("walkthrough_comment_summary"),
            self.l.t("walkthrough_comment_attribution"),
        ]);
        // 受け持たれていないファイルを知らせてもらうか（おすすめを止めた・出し終えたら知らせない）。
        self.refresh_lsp_unserved(index);
        let agent = &mut self.agents[index];
        agent
            .permissions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_standing(&self.settings.always_allow);
        // 設定の画面で「渡さない」にした MCP のツールは、渡さず、探しても出さず、呼べない。
        agent.mcp.set_tools_off(&self.settings.mcp_tools_off);
        let env = AgentEnv {
            // マスターにだけ、メンバーの確認に答える受付を渡す（受付はマスター 1 人に 1 つ）。
            master_desk: master.is_some().then(|| agent.desk.clone()),
            master_answers,
            judge,
            tools,
            master,
            stamps,
            persona: Some((agent.name.clone(), agent.persona_prompt.clone())),
            mcp: agent.mcp.clone(),
            lsp: self.lsp.clone(),
            lsp_unserved: agent.lsp_unserved.clone(),
            role,
            added_folders: agent
                .added_folders
                .iter()
                .filter_map(|folder| tools::check_added_folder(&workspace, folder).ok())
                .collect(),
            home: crate::delegation_facts::home_dir(),
            workspace,
            own_worktree,
            permissions: agent.permissions.clone(),
            tx: agent.tx.clone(),
            memo: Some((self.memo.clone(), agent.key.clone())),
            channel,
            request: truncate_chars(title_from, 4_000),
            // 依頼を始めるとき（`start_run`）に決める。
            request_from: TaskSource::default(),
            user_words: Default::default(),
            work_words: Default::default(),
            added: Default::default(),
            steer_waiting: agent.steer_waiting.clone(),
            // ターミナルはチャンネルの持ち物なので、同じチャンネルのターミナルを読み書きできる。
            terminals: Some((self.terminals.clone(), terminal_owner)),
            browser: Some((self.browsers.clone(), agent.key.clone())),
            background: Some((self.background.clone(), agent.key.clone())),
            walkthroughs: Some((self.walkthroughs.clone(), agent.key.clone())),
            scheduled: Some((self.scheduled.clone(), agent.key.clone())),
            status: Some(self.presence.clone()),
            compact: Some(
                compact::Compaction::new(compact_config)
                    .with_cap(self.settings.context_window)
                    .with_retry(agent.compact_retry.clone())
                    .with_attached_budget(crate::provider::attached_bytes_budget(kind)),
            ),
            workflows: Some((self.workflows.clone(), agent.key.clone())),
            generated_images: crate::settings::data_dir().map(|dir| dir.join("generated_images")),
            attached_files: self
                .post_images_dir
                .as_deref()
                .map(|dir| crate::post_file::Access::of(dir, &agent.key)),
            request_room: Default::default(),
            boundary: runtime::Boundary::default(),
            skill_grants: Default::default(),
            invoked_prompt: Default::default(),
            mentioned_resources: Default::default(),
            handover: Default::default(),
            codex_mcp: connection
                .cli
                .clone()
                .filter(|_| connection.cli_mcp && kind == ProviderKind::Codex),
            tool_groups_off: Vec::new(),
            live: Some(agent.live.clone()),
        }
        // 設定で外した群は渡さない（ツールの定義も説明も出ず、呼ばれても断る）。
        .without_tool_groups(&self.settings.tool_groups_off);
        (env, model)
    }

    /// 依頼を始めるのに足りない設定（作業フォルダ・接続・モデル）。足りていれば `None`。`start_run` と、受け箱を
    /// 止めるかの判定（`start_from_inbox`）の正本。作業フォルダは、エージェントに無ければチャンネルの作業フォルダで見る
    /// （`start_run` がそれを書き留めて使う）。
    pub(crate) fn setup_block(&self, index: usize) -> Option<SetupBlock> {
        let agent = &self.agents[index];
        let folder = agent.workspace.is_some()
            || self
                .channels
                .iter()
                .any(|channel| channel.id == agent.channel && channel.workspace.is_some());
        if !folder {
            return Some(SetupBlock::Workspace);
        }
        let Some((_, model)) = self.agent_connection(index) else {
            return Some(SetupBlock::Connection);
        };
        if model.is_empty() {
            return Some(SetupBlock::Model);
        }
        None
    }

    /// 判定役の席（設定の「判定に使うモデル」。選んでいないか、選んだ接続が消えていれば、そのエージェントの接続
    /// `connection` とモデル `model`）。
    pub(crate) fn judge_seat(
        &self,
        connection: &Connection,
        model: &str,
    ) -> crate::judge::JudgeSeat {
        let chosen = self.settings.judge_model.as_ref().and_then(|chosen| {
            self.connection_profile(&chosen.connection)
                .map(|profile| (Connection::of(profile, None), chosen.model.clone()))
        });
        match chosen {
            Some((connection, model)) => crate::judge::JudgeSeat::provider(connection, model),
            None => crate::judge::JudgeSeat::provider(connection.clone(), model.to_owned()),
        }
    }

    /// エージェントが使う接続とモデル。選んでいなければ（選んだ接続が消えていても）既定。
    /// 接続が 1 つも無ければ `None`。
    pub(crate) fn agent_connection(&self, index: usize) -> Option<(ConnectionProfile, String)> {
        if let Some((id, model)) = self
            .agents
            .get(index)
            .and_then(|agent| agent.connection.as_ref())
            && let Some(profile) = self.connection_profile(id)
        {
            return Some((profile.clone(), model.clone()));
        }
        self.default_connection()
            .map(|profile| (profile.clone(), self.model.trim().to_owned()))
    }

    /// エージェントが使うエフォート: エージェントで決めたもの、無ければ既定のエフォート（その接続で選べる値だけ）。
    pub(crate) fn agent_effort(&self, index: usize, kind: ProviderKind) -> Option<String> {
        self.agents[index]
            .effort
            .as_deref()
            .and_then(|effort| provider::clean_effort(kind, effort))
            .or_else(|| self.default_effort(kind))
    }

    /// 既定のエフォートのうち、`kind` の接続で選べるもの（選べなければモデルの既定）。
    pub(crate) fn default_effort(&self, kind: ProviderKind) -> Option<String> {
        self.settings
            .effort
            .as_deref()
            .and_then(|effort| provider::clean_effort(kind, effort))
    }

    /// エージェント（`index`）の圧縮の設定。大きさは、エージェントで手で決めたもの、最後の依頼で決まったもの、
    /// そのモデルの大きさ（`auto_context_window`）の順に選びます（依頼を始めると、Runtime が決め直します）。
    pub(crate) fn compact_config(&self, index: usize) -> compact::Config {
        let agent = self.agents.get(index);
        let window = agent
            .and_then(|agent| agent.context_size.or(agent.context_window))
            .unwrap_or_else(|| self.auto_context_window(index));
        compact::Config {
            window,
            auto_percent: self.settings.auto_compact,
        }
    }

    /// エージェント（`index`）で大きさを手で決めていないときの大きさ。前に読めたそのモデルの大きさか
    /// OpenAI の表の大きさを、アプリの設定の上限で抑えます。どちらも無ければ設定の大きさか、接続先ごとの既定。
    pub(crate) fn auto_context_window(&self, index: usize) -> usize {
        let cap = self.settings.context_window;
        match self.agent_connection(index) {
            Some((profile, model)) => context_window::choose(
                profile.kind,
                context_window::remembered(&profile.id, &model)
                    .or_else(|| crate::provider::known_context_length(profile.kind, &model)),
                cap,
            ),
            None => cap.unwrap_or_else(|| compact::default_window(ProviderKind::Ollama)),
        }
    }

    /// 専用の worktree のままなら、その名前と本体のリポジトリの最上位（`delegation_facts::agent_worktree` が確かめた物）。
    pub(crate) fn own_worktree(&self, index: usize) -> Option<crate::delegation::OwnWorktree> {
        let agent = &self.agents[index];
        let repo = self
            .channels
            .iter()
            .find(|channel| channel.id == agent.channel)
            .and_then(|channel| channel.workspace.as_deref())?;
        crate::delegation_facts::agent_worktree(
            agent.workspace.as_deref()?,
            agent.branch.as_deref()?,
            repo,
        )
    }

    /// エージェントの役割（MCP の設定のツールを渡すかに使う）。マスターならチャンネルマスター、どのチャンネル
    /// （アーカイブしたものを除く）にも入っていなければ 1 対 1 のエージェント、ほかはチャンネルのメンバー。
    pub(crate) fn agent_role(&self, index: usize) -> crate::mcp_tools::AgentRole {
        use crate::mcp_tools::AgentRole;
        if self.mastered_channel(index).is_some() {
            return AgentRole::ChannelMaster;
        }
        let key = &self.agents[index].key;
        let in_channel = self
            .channels
            .iter()
            .any(|channel| !channel.archived && channel.members.contains(key));
        if in_channel {
            AgentRole::ChannelMember
        } else {
            AgentRole::Solo
        }
    }

    /// エージェントがマスターを務めるチャンネル。
    pub(crate) fn mastered_channel(&self, index: usize) -> Option<usize> {
        let key = &self.agents[index].key;
        self.channels
            .iter()
            .position(|channel| !channel.archived && &channel.master == key)
    }

    /// メンバーの確認をチャンネルマスターに任せる材料。チャンネルのメンバーには、いつも渡します（マスターが
    /// いつも答える）。チャンネルに属さない・アーカイブしたチャンネル・マスター自身のときは `None`（人）。
    /// マスターがいなくなっていても渡し、聞いたときに「マスターがいない」として人に出す（その理由をカードに添える）。
    pub(crate) fn master_answers_for(&self, index: usize) -> Option<runtime::MasterAnswers> {
        let agent = &self.agents[index];
        let channel = self
            .channels
            .iter()
            .find(|channel| channel.id == agent.channel && !channel.archived)?;
        if channel.master == agent.key {
            return None;
        }
        let desk = self
            .agents
            .iter()
            .find(|master| master.key == channel.master && !master.archived)
            .map(|master| master.desk.clone())
            .unwrap_or_default();
        let purpose = crate::channel_memo::cards(&self.memo, &channel.id, false)
            .ok()
            .map(|cards| {
                cards
                    .iter()
                    .filter(|card| card.section == crate::channel_memo::Section::Purpose)
                    .map(|card| card.title.as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .filter(|purpose| !purpose.is_empty());
        Some(runtime::MasterAnswers {
            desk,
            member: agent.name.clone(),
            channel: channel.name.clone(),
            purpose,
            timeout: crate::master_ask::ASK_TIMEOUT,
        })
    }

    pub(crate) fn master_prompt(&self, index: usize) -> Option<String> {
        let channel = &self.channels[self.mastered_channel(index)?];
        let mut text = format!(
            "\nYou are the channel master of #{}. You manage who is in the channel and know who is free: check with list_members, create an agent with create_agent only when no current member can take the work, and archive agents that are no longer needed with archive_agent. Any agent can mention any other agent directly, so work between members does not need to go through you. You also look after tanacode-ex's own settings when the user asks: agent definitions, the presets agents are created from, called templates in the tools (list_templates, create_template, update_template, delete_template), connections (list_connections, add_connection, update_connection, remove_connection), app-wide settings (get_app_settings, update_app_settings) and the connection and model of agents in your channel (configure_agent). Each change is shown to the user on a permission card first. Never ask for or accept API keys, tokens or passwords: after add_connection, the user types the key or logs in to the CLI in the settings window.\n",
            channel.name
        );
        let templates: String = self
            .templates
            .iter()
            .map(|template| {
                let summary: String = template
                    .persona_prompt
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or_default()
                    .chars()
                    .take(120)
                    .collect();
                format!("- {}: {}\n", template.name, summary.trim())
            })
            .collect();
        text.push_str(&crate::master_ask::standing_block(
            &self.agents[index].key,
            "Agent definitions you can create agents from (create_agent with template; several agents from one definition can work in parallel), to choose from:",
            &templates,
        ));
        // 人格は、マスター自身の作業フォルダ（交代したマスターなら worktree）ではなく、チャンネルの作業フォルダから読む。
        let personas = self
            .agent_channel_folder(index)
            .as_deref()
            .map(persona::load)
            .unwrap_or_default();
        text.push_str(&crate::master_ask::personas_text(
            &self.agents[index].key,
            &personas,
        ));
        Some(text)
    }

    /// チャンネルマスターのシステムプロンプトに足す、役目の説明と使える人格の一覧。マスターでなければ `None`。
    /// エージェントから見たチャンネル（チャンネルのメモのツールと知らせに使う）。
    pub(crate) fn channel_memo_env(&self, index: usize) -> Option<crate::channel_memo::ChannelEnv> {
        let agent = &self.agents[index];
        let at = self
            .channels
            .iter()
            .position(|channel| channel.id == agent.channel)?;
        let channel = &self.channels[at];
        let members = channel
            .members
            .iter()
            .filter_map(|key| {
                self.agents
                    .iter()
                    .find(|member| member.key == *key)
                    .map(|member| (member.key.clone(), member.name.clone()))
            })
            .collect();
        Some(crate::channel_memo::ChannelEnv {
            channel: channel.id.clone(),
            name: channel.name.clone(),
            me: agent.key.clone(),
            members,
            user_name: self.user_name().to_owned(),
            past_user_names: self.free_user_names(at),
            hold_reminder: false,
        })
    }

    /// エージェントのチャンネルの作業フォルダ（人格を読む元。チャンネルマスターが新しいエージェントに付ける人格も、
    /// マスター自身の worktree ではなくここから読む）。
    pub(crate) fn agent_channel_folder(&self, index: usize) -> Option<PathBuf> {
        let home = &self.agents[index].channel;
        self.channels
            .iter()
            .find(|channel| &channel.id == home)
            .and_then(|channel| self.channel_workspace(channel))
    }

    /// チャンネルの作業フォルダ。正本は `Channel::workspace` だけで、マスターの作業フォルダでは代えません
    /// （マスターは交代すると worktree で働いていることがある）。以前のバージョンで空のまま残ったチャンネルは、起動したときに
    /// `pin_channel_folders` で書き留めます。
    pub(crate) fn channel_workspace(&self, channel: &Channel) -> Option<PathBuf> {
        channel.workspace.clone()
    }

    /// ターミナルの持ち主（チャンネルの ID。チャンネルが無ければエージェント）。
    pub(crate) fn terminal_owner(&self, agent: usize) -> String {
        let id = &self.agents[agent].channel;
        if self.channels.iter().any(|channel| &channel.id == id) {
            id.clone()
        } else {
            self.agents[agent].key.clone()
        }
    }

    /// エージェントに見せるスタンプ（ツールの説明と、名前を誤ったときの答え）。既読はアプリが付ける（`mark_posts_read`）
    /// ので入れない。
    pub(crate) fn agent_stamps(&self, shown: &Shown) -> Vec<Stamp> {
        stamp::all(&self.settings.stamps)
            .into_iter()
            .filter(|stamp| !shown.removing_stamps.contains(&stamp.name))
            .filter(|stamp| stamp.name != stamp::SEEN)
            .collect()
    }

    /// Runtime に、受け持たれていないファイルを知らせてもらうかを決め直します（止めた・出し終えたら知らせない。
    /// 知らせを受けても何もしないので、Runtime が受け持つサーバーを探す手間を省く）。
    pub(crate) fn refresh_lsp_unserved(&mut self, index: usize) {
        let off = self.settings.lsp_recommendation_off;
        let agent = &self.agents[index];
        agent
            .lsp_unserved
            .store(!off && !agent.lsp_shown, Ordering::Relaxed);
    }
}

/// 依頼を始めるのに足りない設定（何が無いか）。直すまで何度試しても始められない。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupBlock {
    /// 作業フォルダが無い（エージェントにもチャンネルにも）。
    Workspace,
    /// 接続が無い。
    Connection,
    /// モデルを決めていない。
    Model,
}

impl SetupBlock {
    /// 知らせの文言のキー。
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Workspace => "choose_first",
            Self::Connection => "missing_connection",
            Self::Model => "missing_model",
        }
    }
}

/// エージェントの人格の定義（作業フォルダ `workspace` から探す。人格の定義を探す手順は、ここ 1 か所。依頼を始めるとき
/// （`launch_env`）と、入力欄の `@` の候補と送るとき（`persona_tools`）が使う）。
pub(crate) fn find_persona(agent: &Agent, workspace: &Path) -> Option<persona::Persona> {
    agent
        .persona
        .as_ref()
        .and_then(|name| persona::find(workspace, name))
}

/// `agent` が以前のバージョンの計画のカードを閉じたエージェントなら、依頼の頭に `PLAN_MODE_REMOVED_NOTE` を 1 回だけ添えます。
/// 依頼の文を持たない物（圧縮・Remote Control）には添えず、次の依頼まで取っておきます。
pub(crate) fn with_plan_mode_note(
    notes: &mut HashSet<String>,
    agent: &str,
    request: Request,
) -> Request {
    let note = |prompt: String| format!("{PLAN_MODE_REMOVED_NOTE}\n\n{prompt}");
    match request {
        Request::Prompt(prompt) if notes.remove(agent) => Request::Prompt(note(prompt)),
        Request::WithImages { prompt, images } if notes.remove(agent) => Request::WithImages {
            prompt: note(prompt),
            images,
        },
        request => request,
    }
}

/// 以前のバージョンのプランモードで計画の承認を待っていたエージェントの、次の依頼の頭に 1 回だけ添える 1 行（モデルに見せる）。
/// 「プランモードは無くなったので、計画の承認は待たずに進めてよい」。
pub(crate) const PLAN_MODE_REMOVED_NOTE: &str = "[Plan mode no longer exists in this app, so you do not need to wait for a plan to be approved. Go ahead with the work.]";

/// セッションの名前にする、最初の依頼の文字数の上限。
pub(crate) const MAX_TITLE_CHARS: usize = 60;
