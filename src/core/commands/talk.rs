//! 会話を読む側の操作。

use crate::{
    core::{Core, Effect, Failure, Shown},
    elicitation,
};

#[derive(Debug)]
pub(crate) enum TalkCommand {
    /// エージェント（ID）の、MCP サーバーの質問のカード（番号）に答える。ページを開くことに同意したら、そのページを開く。
    AnswerElicitation {
        agent: String,
        card: u64,
        reply: elicitation::Reply,
    },
}

/// 画面だけができることの依頼。`src/screen_effects/talk.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TalkEffect {
    /// 投稿（ID）のカードに答えたので、書きかけの回答を捨てる。
    CardAnswered(String),
}

impl Core {
    pub(super) fn run_talk(
        &mut self,
        command: TalkCommand,
        _shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            TalkCommand::AnswerElicitation { agent, card, reply } => {
                self.answer_elicitation(&agent, card, reply);
            }
        }
        Ok(())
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
