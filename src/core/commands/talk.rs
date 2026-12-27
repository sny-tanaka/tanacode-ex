//! 会話を読む側の操作。

use crate::{
    core::{Core, Effect, Failure, Shown},
    elicitation,
    permission::PermissionAnswer,
    question,
    runtime::Request,
};

#[derive(Debug)]
pub(crate) enum TalkCommand {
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
            TalkCommand::Compact(agent) => {
                self.compact(&agent, Request::Compact, "compact_requested", shown);
            }
            TalkCommand::Reset(agent) => {
                self.compact(&agent, Request::Reset, "compact_reset_requested", shown);
            }
        }
        Ok(())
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
