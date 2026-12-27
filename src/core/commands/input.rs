//! 入力欄から送る側の操作。

use crate::{
    attachment::MAX_IMAGES,
    channel::PostQuote,
    core::{
        Attachment, Core, Effect, Failure, NotSaved, QueueEnd, ScheduleChange, Shown, Written,
        of_delivery,
    },
    judge::{TextPart, UserText},
    remote_app::QueueAction,
    scheduled::By,
    store::{self, Delivery},
};
use std::{collections::HashSet, path::PathBuf};

/// 画面が自分で下書きを保存している間、終わるのを待つ上限。
const DRAFT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// 並びが動いた直後や次の作業が始まった直後に、続けて押した 2 回目を受けない時間（秒）。
pub(crate) const CLICK_SHIELD_SECS: f64 = 0.8;

#[derive(Debug)]
pub(crate) enum InputCommand {
    /// 予約したメッセージを、時刻を待たずに送る。
    SendScheduled { id: String },
    /// 下書きを保存する（前の物は、すべて置き換える）。
    SaveDrafts {
        /// 内容を取り出した順番（`SaveOrder::number`）。
        number: u64,
        drafts: Vec<crate::db::StoredDraft>,
        /// 入力欄に戻した画像の、保存先に残っている写しの名前。
        returned: Vec<String>,
        /// 下書きの画像を、すべてファイルに書けた。
        written: bool,
    },
    /// 入力欄の物を送る。`at` は、押した画面の時刻。結果は [`InputEffect::Sent`] で届く。
    Send {
        agent: String,
        written: Written,
        at: f64,
    },
    /// 入力欄の文を、時刻 `at`（UNIX 秒）に送るよう予約する。結果は [`InputEffect::Sent`] で届く。
    Schedule {
        agent: String,
        written: Written,
        at: u64,
    },
    /// アプリが組んだ文をすぐ送る（作業中なら、入力欄に入れる）。
    SendPrompt {
        agent: String,
        prompt: String,
        parts: UserText,
        at: f64,
    },
    /// MCP の接続を待つ文を、欄の今の中身に合わせる。欄の文を書き換えたら `None` で、待つのをやめる。
    ChangeWaiting {
        agent: String,
        written: Option<Written>,
    },
    /// 出しているエージェントの MCP のサーバーを、依頼を待たずにつなぐ。
    ConnectMcp { agent: String },
    /// 予約の時刻を変える。
    MoveScheduled { id: String, at: u64 },
    /// 予約を取り消す。人が入れた物は、入力欄に戻す。
    CancelScheduled { id: String },
    /// 順番待ちの依頼 `id` を取り消し、入力欄に戻す。`attached` は、欄に今ある添付の数。
    CancelQueued {
        agent: String,
        id: String,
        attached: usize,
    },
    /// 失敗して止めている依頼を始める（`id` は先頭の依頼）。
    StartQueued { agent: String, id: String },
    /// 届いたか分からない依頼を、もう一度送る。
    ResendQueued { agent: String, id: String },
    /// 途中で止まった作業を続けるか、そのままにするか。
    AnswerOffer { agent: String, resume: bool },
    /// 入力欄から作業 `run` を中断する。`held` は、キーを押し続けている間のくり返し。`at` は、押した画面の時刻。
    Stop {
        agent: String,
        run: String,
        held: bool,
        at: f64,
    },
    /// 最初の案内で選んだ作業フォルダを、既定にする。
    SetFirstFolder(PathBuf),
}

/// 画面だけができることの依頼。`src/screen_effects/input.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputEffect {
    /// 送信、投稿、予約を受け取り終えた。断った物は、先に [`InputEffect::Return`] で前に戻してある。
    Sent(InputPlace),
    /// 欄に戻した文 `written` は、MCP の接続を待っている。欄を書き換えたら [`InputCommand::ChangeWaiting`] で伝える。
    Waiting {
        agent: String,
        written: Box<Written>,
    },
    /// 接続を待つのが終わった。`sent` は、送った物（送らなかったら `None`）。
    WaitEnded {
        agent: String,
        sent: Option<Box<Written>>,
    },
    /// 会話の書き出しのダイアログを開く。
    OpenExport { agent: String },
    /// 予約が変わったので、予約から作った文を捨てる。
    ScheduleChanged(ScheduleChange),
    /// 取り消した物か断った物を、入力欄に戻す。画面は、受け取ったその場で下書きに保存する。
    Return(Box<ReturnedInput>),
}

/// 入力欄に戻す物。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReturnedInput {
    pub place: InputPlace,
    pub at: Returned,
    pub text: String,
    /// `text` のうち、人が打っていない部分（分けられない文なら `None`）。
    pub inserted: Option<Vec<TextPart>>,
    /// 貼り付けのチップの中身。
    pub pastes: Vec<String>,
    pub files: ReturnedFiles,
    /// 欄に別の引用があれば、欄の物を残す。
    pub quote: Option<PostQuote>,
}

/// 入力欄の場所。
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "チャンネルとスレッドに戻すのは B の置き換えから")
)]
pub(crate) enum InputPlace {
    /// 1 対 1 の会話（エージェントの ID）。下書きは保存しない。
    Agent(String),
    /// チャンネルの直下（チャンネルの ID）。
    Channel(String),
    /// スレッド（属するチャンネルの ID と、根の投稿の ID）。
    Thread { channel: String, root: String },
}

/// 欄に書きかけがあるときに、戻す位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Returned {
    /// 断った物。待つ間に書いた文より先に送ろうとした物なので、前に戻す。
    Front,
    /// 取り消した物。
    Back,
}

/// 戻す添付。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReturnedFiles {
    /// 保存先にある物の名前と、そのうち画像の元の名前（分からなければ空）。画面が開き直す。
    Stored {
        names: Vec<String>,
        image_names: Vec<String>,
    },
    /// まだ保存先に置いていない、欄にあった物。
    Held(Vec<Attachment>),
}

impl Core {
    pub(super) fn run_input(
        &mut self,
        command: InputCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            InputCommand::SendScheduled { id } => {
                let agent = self.scheduled.get(&id).map(|message| message.agent);
                self.send_scheduled(&id);
                // 押したら、会話を一番下へ動かす。
                if let Some(index) = agent.and_then(|agent| self.agent_index(&agent)) {
                    self.agents[index].latest += 1;
                }
            }
            InputCommand::Send { agent, written, at } => {
                shown.now = at;
                self.send_written(&agent, written, shown);
                self.effects
                    .push(Effect::Input(InputEffect::Sent(InputPlace::Agent(agent))));
            }
            InputCommand::Schedule { agent, written, at } => {
                self.schedule_written(&agent, written, at);
                self.effects
                    .push(Effect::Input(InputEffect::Sent(InputPlace::Agent(agent))));
            }
            InputCommand::SendPrompt {
                agent,
                prompt,
                parts,
                at,
            } => {
                shown.now = at;
                self.send_prompt(&agent, prompt, parts, shown);
            }
            InputCommand::ChangeWaiting { agent, written } => {
                if let Some(index) = self.agent_index(&agent)
                    && self.agents[index].connect_wait.is_some()
                {
                    self.agents[index].connect_wait = written.map(Box::new);
                }
            }
            InputCommand::ConnectMcp { agent } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.connect_mcp_on_open(index);
                }
            }
            InputCommand::MoveScheduled { id, at } => {
                if self
                    .scheduled
                    .reschedule(&id, at, store::now_secs())
                    .is_err()
                {
                    self.refuse(self.l.t("schedule_past"));
                }
            }
            InputCommand::CancelScheduled { id } => self.cancel_scheduled(&id),
            InputCommand::CancelQueued {
                agent,
                id,
                attached,
            } => self.cancel_queued(&agent, &id, attached),
            InputCommand::StartQueued { agent, id } => {
                self.on_queue(&agent, &QueueAction::Start { id });
            }
            InputCommand::ResendQueued { agent, id } => {
                self.on_queue(&agent, &QueueAction::Resend { id });
            }
            InputCommand::AnswerOffer { agent, resume } => {
                self.on_queue(&agent, &QueueAction::Offer { resume });
            }
            InputCommand::Stop {
                agent,
                run,
                held,
                at,
            } => self.stop_from_composer(&agent, &run, held, at),
            InputCommand::SaveDrafts {
                number,
                drafts,
                returned,
                written,
            } => self.save_drafts(number, &drafts, returned, written)?,
            InputCommand::SetFirstFolder(path) => {
                // 選んでいる間に最初のチャンネルができたら、そのフォルダを変えない。
                if self.channels.is_empty() {
                    self.settings.workspace = Some(path);
                    self.save_settings()?;
                }
            }
        }
        // 予約を変えていれば、すぐに一覧に出す。
        self.refresh_schedule_cache();
        Ok(())
    }

    /// 順番待ちの操作のうち、スマホと同じ物を行います。
    fn on_queue(&mut self, agent: &str, action: &QueueAction) {
        if let Some(index) = self.agent_index(agent) {
            self.answer_queue_request(index, action);
        }
    }

    /// 予約を取り消します。もう送っていれば、何もしません（文が 2 か所に出ない）。
    fn cancel_scheduled(&mut self, id: &str) {
        let parts = self.scheduled.parts(id);
        let Some(message) = self.scheduled.remove(id) else {
            return;
        };
        match message.by {
            // 再開を待って止めていた受け箱を動かす。
            By::UsageLimit | By::Update | By::Resume => self.resume_inbox = true,
            By::User => self.return_input(ReturnedInput {
                place: InputPlace::Agent(message.agent),
                at: Returned::Back,
                inserted: parts.inserted(),
                text: message.text,
                pastes: Vec::new(),
                files: ReturnedFiles::Held(Vec::new()),
                quote: message.quote,
            }),
            By::Agent | By::Background => {}
        }
    }

    /// 順番待ちの依頼を取り消し、書き直して送れるよう、文と添付を入力欄に戻します。戻すと 1 回に添えられる数を超えるなら、
    /// 何も失わないよう、取り消さずに知らせます。もう始まった物、接続に渡している途中の物、取り消した物には、何もしません
    /// （文が 2 か所に出ない）。
    fn cancel_queued(&mut self, agent: &str, id: &str, attached: usize) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        let named = |delivery: &Delivery| delivery.typed().is_some_and(|typed| typed.id == id);
        let found = &self.agents[index];
        let mut rows = found.unsure.iter().chain(&found.inbox);
        let Some(count) = rows.find(|d| named(d)).map(|d| d.images.len()) else {
            return;
        };
        // 欄が空なら、数を超えていても全部を戻す（スマホからの依頼は数で断らないので、断ると取り消せなくなる）。
        if count > 0 && attached > 0 && attached + count > MAX_IMAGES {
            let text = self.l.t("attach_restore_too_many");
            let text = text.replace("{n}", &MAX_IMAGES.to_string());
            self.effects.push(Effect::Warning(text));
            return;
        }
        // 届いたか分からない依頼は、取り消すと決まってから受け箱に移す。先に移すと、断った後に自動で始まり、2 度届く。
        self.agents[index].requeue_unsure(id);
        let inbox = &mut self.agents[index].inbox;
        let position = inbox.iter().position(named);
        let Some(delivery) = position.and_then(|position| inbox.remove(position)) else {
            return;
        };
        self.note_queue_end(id.to_owned(), QueueEnd::Cancelled);
        self.save_agent(index);
        let image_names = delivery.typed().map(|typed| typed.image_names.clone());
        self.return_input(ReturnedInput {
            place: InputPlace::Agent(agent.to_owned()),
            at: Returned::Back,
            inserted: delivery.parts.inserted(),
            pastes: Vec::new(),
            quote: of_delivery(&delivery),
            files: ReturnedFiles::Stored {
                names: delivery.images,
                image_names: image_names.unwrap_or_default(),
            },
            text: delivery.text,
        });
    }

    fn return_input(&mut self, returned: ReturnedInput) {
        self.effects
            .push(Effect::Input(InputEffect::Return(Box::new(returned))));
    }

    /// 入力欄の中断（ボタン、Esc）。止めた作業の後に次が始まった直後の中断は、前の作業へ続けて押した 2 回目なので受けません。
    /// 同じ作業への 2 回目は効かせます（待たずに CLI ごと止める）。押し続けたキーのくり返しは、その作業を押して止めていた
    /// ときだけ受けます（押しっぱなしで、始まった次の作業まで止めない）。
    fn stop_from_composer(&mut self, agent: &str, run: &str, held: bool, at: f64) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        let agent = &mut self.agents[index];
        let just_began = agent.follows_stop
            && agent
                .run_started
                .is_some_and(|started| at - started < CLICK_SHIELD_SECS);
        let carried_over = held && !agent.stop_pressed;
        // 押してから届くまでに、次の作業が始まっていた。
        let another = agent.run_id != run;
        if just_began || carried_over || another {
            return;
        }
        agent.stop_pressed = true;
        self.cancel_agent(index);
    }

    /// 下書きを保存し、どの下書きも指さなくなった画像を消します。戻した画像の写しは、画像も下書きに書けたときだけ消し、
    /// 書けなければ、書けるまで覚えておきます。
    pub(crate) fn save_drafts(
        &mut self,
        number: u64,
        drafts: &[crate::db::StoredDraft],
        returned: Vec<String>,
        written: bool,
    ) -> Result<(), Failure> {
        self.returned_images.extend(returned);
        if let Some(db) = self.db.as_mut() {
            let save = || db.save_drafts(drafts);
            match self.draft_order.save(number, DRAFT_WAIT, save) {
                Ok(()) => {}
                // 画面が、もっと新しい内容を保存した。古い内容で画像を片付けない。
                Err(NotSaved::Older) => return Ok(()),
                Err(NotSaved::Busy) => {
                    return Err(self.save_failed(self.l.t("core_drafts_busy")));
                }
                Err(NotSaved::Failed(error)) => return Err(self.save_failed(error)),
            }
        }
        let now: HashSet<String> = drafts.iter().flat_map(|d| d.images.clone()).collect();
        let before = std::mem::replace(&mut self.draft_images, now);
        let mut unused: Vec<String> = before.difference(&self.draft_images).cloned().collect();
        if written {
            unused.append(&mut self.returned_images);
        }
        if let Some(dir) = &self.post_images_dir {
            crate::post_image::remove(dir, &unused);
        }
        Ok(())
    }

    /// 予約したメッセージを、次の見回りで送ります。
    pub(in crate::core) fn send_scheduled(&mut self, id: &str) {
        self.scheduled.send_now(id);
        self.schedule_checked = 0;
    }
}
