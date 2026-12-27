//! 会話を読む側の操作。

use crate::{
    core::{Core, Effect, ExportDialog, Failure, Shown, entry, tasks::TaskId},
    elicitation,
    permission::{PermissionAnswer, Remembered},
    question,
    runtime::Request,
};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum TalkCommand {
    /// エージェント（ID）の会話を中央に出した。会話を読み、未読を消す。
    Open(String),
    /// エージェント（ID）の会話を、メモリに無ければ読む。
    Read(String),
    /// エージェント（ID）の、MCP サーバーの質問のカード（番号）に答える。ページを開くことに同意したら、そのページを開く。
    AnswerElicitation {
        agent: String,
        card: u64,
        reply: elicitation::Reply,
    },
    /// エージェント（ID）の、実行の許可のカード（番号）に答える。
    AnswerPermission {
        agent: String,
        card: u64,
        answer: PermissionAnswer,
    },
    /// エージェント（ID）の、質問のカード（番号）に答える。
    AnswerQuestion {
        agent: String,
        card: u64,
        answers: Vec<question::Answer>,
    },
    /// エージェント（ID）の質問（番号）を、答えずに取り下げる。
    DismissQuestion { agent: String, card: u64 },
    /// エージェント（ID）の会話の行（`ChatItems::serials` の番号）に、引用とメニューが指すための ID を付ける。
    /// 引用するなら（`quoted`）、その場で保存する。
    NameItem {
        agent: String,
        row: u64,
        id: String,
        quoted: bool,
    },
    /// エージェント（ID）の CLI を立ち上げておくか。
    SetOnline { agent: String, online: bool },
    /// エージェント（ID）の名前を変える。変えられたら [`TalkEffect::Renamed`] で返し、変えられなければ理由を知らせる。
    Rename { agent: String, name: String },
    /// 動いているタスクを止める。
    StopTask(TaskId),
    /// エージェント（ID）の「今後は聞かない」とした物を取り消す。
    ForgetPermission { agent: String, item: Remembered },
    /// エージェント（ID）の「フォルダの外」の一覧から、ファイルを外す。
    DismissOutside { agent: String, path: PathBuf },
    /// エージェント（ID）に、追加フォルダを足す。
    AddFolder { agent: String, path: PathBuf },
    /// エージェント（ID）の会話を書き出す。`from` と `to` は、範囲の人の発言の番号（0 から）。
    Export {
        agent: String,
        from: usize,
        to: usize,
        options: crate::export::Options,
    },
    /// エージェント（ID）の会話を圧縮する。
    Compact(String),
    /// エージェント（ID）の会話を、最終更新なしで再開する。
    Reset(String),
}

/// 画面だけができることの依頼。`src/screen_effects/talk.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TalkEffect {
    /// 会話の行に付けるよう頼まれた ID `id` より先に、`named` が付いていた。欄の引用とメニューを `named` に替える。
    ItemNamed {
        agent: String,
        id: String,
        named: String,
    },
    /// 投稿（ID）のカードに答えたので、書きかけの回答を捨てる。
    CardAnswered(String),
    /// エージェント（ID）の名前を変えたので、名前の入力欄を閉じる。
    Renamed(String),
    /// 書き出した HTML を保存する。
    Exported { name: String, html: String },
}

impl Core {
    pub(super) fn run_talk(
        &mut self,
        command: TalkCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            TalkCommand::AnswerElicitation { agent, card, reply } => {
                self.answer_elicitation(&agent, card, reply);
            }
            // もう待っていないカードへの答えは、`Agent` の側で捨てる。
            TalkCommand::AnswerPermission {
                agent,
                card,
                answer,
            } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.agents[index].answer_permission(card, answer);
                }
            }
            TalkCommand::AnswerQuestion {
                agent,
                card,
                answers,
            } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.agents[index].answer_question(card, answers);
                }
            }
            TalkCommand::DismissQuestion { agent, card } => {
                if let Some(index) = self.agent_index(&agent) {
                    self.agents[index].dismiss_question(card, &self.l);
                }
            }
            TalkCommand::NameItem {
                agent,
                row,
                id,
                quoted,
            } => {
                // もう無い行への引用は、「会話に残っていない」と出る。
                if let Some(index) = self.agent_index(&agent)
                    && let Some(named) = self.agents[index].name_item(row, &id)
                {
                    if named != id {
                        let named = named.to_owned();
                        let effect = TalkEffect::ItemNamed { agent, id, named };
                        self.effects.push(Effect::Talk(effect));
                    }
                    if quoted {
                        self.save_agent(index);
                    }
                }
            }
            TalkCommand::Open(agent) => {
                if let Some(index) = self.agent_index(&agent) {
                    self.open_agent(index);
                }
            }
            TalkCommand::Read(agent) => {
                if let Some(index) = self.agent_index(&agent) {
                    self.read_conversation(index);
                }
            }
            TalkCommand::SetOnline { agent, online } => {
                if let Some(index) = self.agent_index(&agent) {
                    if !online {
                        self.go_offline(index);
                    } else if let Err(key) = self.go_online(index) {
                        self.effects.push(Effect::Error(self.l.t(key)));
                    }
                }
            }
            TalkCommand::Rename { agent, name } => {
                if let Some(index) = self.agent_index(&agent)
                    && self.rename_agent(index, &name)
                {
                    self.effects.push(Effect::Talk(TalkEffect::Renamed(agent)));
                }
            }
            TalkCommand::StopTask(id) => self.stop_task(&id),
            TalkCommand::ForgetPermission { agent, item } => {
                if let Some(index) = self.agent_index(&agent) {
                    let permissions = self.agents[index].permissions.lock();
                    permissions
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .forget(&item);
                }
            }
            TalkCommand::DismissOutside { agent, path } => {
                if let Some(index) = self.agent_index(&agent) {
                    let files = &mut self.agents[index].outside_files;
                    let before = files.len();
                    files.retain(|entry| entry.path != path);
                    if files.len() != before {
                        self.save_outside_files(index);
                    }
                }
            }
            TalkCommand::AddFolder { agent, path } => self.add_folder(&agent, &path),
            TalkCommand::Export {
                agent,
                from,
                to,
                options,
            } => {
                if let Some(agent) = self.agent_index(&agent) {
                    let entries = self.agents[agent].items.iter().map(entry).collect();
                    let entries = self.entries_with_notes(entries);
                    let dialog = ExportDialog {
                        agent,
                        from,
                        to,
                        options,
                    };
                    let (name, html) = self.export_html(&dialog, &entries);
                    let effect = TalkEffect::Exported { name, html };
                    self.effects.push(Effect::Talk(effect));
                }
            }
            TalkCommand::Compact(agent) => {
                self.compact(&agent, Request::Compact, "compact_requested", shown);
            }
            TalkCommand::Reset(agent) => {
                self.compact(&agent, Request::Reset, "compact_reset_requested", shown);
            }
        }
        Ok(())
    }

    fn add_folder(&mut self, agent: &str, path: &Path) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        let Some(workspace) = self.agents[index].workspace.clone() else {
            let text = self.l.t("added_folder_no_workspace");
            self.effects.push(Effect::Error(text));
            return;
        };
        if let Err(detail) = self.add_folder_path(index, &workspace, path) {
            self.effects.push(Effect::Failure(Failure {
                key: "added_folder_failed",
                detail,
            }));
        }
    }

    fn compact(&mut self, agent: &str, request: Request, notice: &str, shown: &Shown) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        if let Err(key) = self.start_compaction(index, request, notice, shown) {
            self.effects.push(Effect::Error(self.l.t(key)));
        }
    }

    /// もう待っていないカード（別のカードに替わった、止めている、エージェントがいない）への答えは捨てます。
    fn answer_elicitation(&mut self, agent: &str, card: u64, reply: elicitation::Reply) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        let accepted = matches!(reply, elicitation::Reply::Accept(_));
        if let Some(elicitation::Mode::Url { url, .. }) =
            self.agents[index].answer_elicitation(card, reply)
            && accepted
        {
            self.effects.push(Effect::OpenUrl(url));
        }
    }
}
