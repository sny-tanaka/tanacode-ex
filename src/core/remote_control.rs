//! Remote Control（スマホの Claude アプリと claude.ai）から来た依頼の引き取りと、セッションの ID の保存。

use super::{ChatItem, Core, Failure, Shown, remote_note};
use crate::{
    judge::{Task, UserText},
    runtime::Request,
    work_words::Said,
};

impl Core {
    /// 作業中に、スマホの Claude アプリか claude.ai から来た依頼（文が届いていなければ空）を記録します。
    pub(crate) fn log_remote(&self, index: usize, prompt: &str) {
        let place = self.agents[index].chat_place();
        let said = Said::text(&UserText::Unknown, prompt);
        self.works.log.say(None, vec![place], said);
    }

    /// 手が空いているエージェントの、引き取りを待っているスマホ・claude.ai からの依頼を引き取ります。
    pub(crate) fn adopt_waiting_remote(&mut self, shown: &Shown) {
        for index in 0..self.agents.len() {
            self.adopt_remote_request(index, shown);
        }
    }

    /// 引き取りを待っているスマホ・claude.ai からの依頼（置き場の読み手に尋ねる。写しは持たない）を、この会話の依頼
    /// として引き取ります（CLI はもうそのターンを始めている）。始めたら真。
    /// 作業中は引き取らない（作業が終わったとき、報告・受け箱より先に引き取る）。人の答えを待っている・止めずに
    /// アップデートの区切りを待っているときも、ふつうの依頼と同じく引き取る。断るのはアーカイブしたエージェントだけ
    /// （読み手が来たことと答えを補足の行で知らせ、そのターンのツールは理由の結果で断る）。
    /// 始められないとき（worktree の用意の途中など）は、そのまま待たせ、次の出来事の処理でもう一度試す。
    /// 終了してよいと決めた後は引き取らない。
    pub(crate) fn adopt_remote_request(&mut self, index: usize, shown: &Shown) -> bool {
        let agent = &self.agents[index];
        if agent.busy || self.quit.leaving {
            return false;
        }
        let Some(prompt) = agent.live.waiting_remote() else {
            return false;
        };
        if agent.archived {
            agent
                .live
                .decline_remote(crate::provider::Refusal::Archived);
            return false;
        }
        // 補足の行は「来ました」だけにし、依頼の文は人の発言の吹き出しに 1 回だけ出す。文が届いていなければ、
        // 文言の鍵の印だけを置く（画面の文言を会話の記録に入れない。出すときに今の言葉で引く）。
        let (item, title) = if prompt.trim().is_empty() {
            (remote_note("remote_request_unknown"), String::new())
        } else {
            self.agents[index].items.push(remote_note("remote_prompt"));
            (ChatItem::User(prompt.clone()), prompt.clone())
        };
        let shown_aside = !title.is_empty();
        match self.start_run(
            index,
            item,
            Request::Remote(prompt),
            &title,
            Task::User(UserText::own(&title)),
            shown,
        ) {
            Ok(()) => true,
            Err(_) => {
                if shown_aside {
                    self.agents[index].items.pop();
                }
                false
            }
        }
    }

    /// 会話に Remote Control の補足の行を足します（見出しは文言の鍵）。
    pub(crate) fn push_remote_note(&mut self, index: usize, key: &'static str) {
        self.agents[index].items.push(remote_note(key));
    }

    /// Remote Control でつないだセッションの ID を、エージェントごとに保存します（アプリを起こし直しても付け直す）。
    /// `None` なら消す。
    pub(crate) fn save_remote_session(&mut self, index: usize, id: Option<&str>) {
        let _ = self.try_save_remote_session(index, id);
    }

    pub(crate) fn try_save_remote_session(
        &mut self,
        index: usize,
        id: Option<&str>,
    ) -> Result<(), Failure> {
        // エージェントの行がまだ無ければ先に書く（ID の列はエージェントの行に持つ）。
        if id.is_some() {
            self.save_agent(index);
        }
        let key = self.agents[index].key.clone();
        if let Some(db) = self.db.as_mut()
            && let Err(error) = db.save_remote_session(&key, id)
        {
            return Err(self.save_failed(error));
        }
        Ok(())
    }

    /// 保存した Remote Control のセッションの ID を消します（置き場と DB。次は新しいセッションへつなぐ）。
    pub(crate) fn forget_remote_session(&mut self, index: usize) {
        let _ = self.try_forget_remote_session(index);
    }

    pub(crate) fn try_forget_remote_session(&mut self, index: usize) -> Result<(), Failure> {
        self.agents[index].live.restore_remote_session(None);
        self.try_save_remote_session(index, None)
    }
}
