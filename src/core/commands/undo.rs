//! 「元に戻す」付きのトーストの操作。トーストが出ている間にほかの操作で状態が変わっていれば、上書きしません。

use crate::{
    archive_retention::Kind,
    channel_memo,
    core::{Core, Effect, Failure, RestoreRefusal, Shown},
    onepassword::CredentialLink,
    review::ReviewComment,
};

/// 取り消しできる操作。確認を出さずにすぐ行い、「元に戻す」付きのトーストを出します。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UndoAction {
    /// アーカイブしたエージェント（キー）と、チャンネルのメンバーの中の元の位置。戻すと、その位置に戻す。
    ArchivedAgent {
        key: String,
        position: Option<usize>,
    },
    /// アーカイブしたチャンネル（ID）と、一覧の中の元の位置。戻すと、一緒にアーカイブしたエージェントも戻す。
    ArchivedChannel { id: String, position: usize },
    /// 消す自作のスタンプ（名前）。トーストが消えるまでは隠すだけで、消えたときに本当に消す。
    RemoveStamp(String),
    /// 消した（閉じた）エージェントのメモのカード。
    RemovedCard(i64),
    /// 消した（閉じた）チャンネルの概要のカード。
    RemovedChannelCard(i64),
    /// チャンネルマスターを交代したチャンネル（ID）と、前のマスター・このトーストで替えた相手（キー）。戻すと、
    /// 今のマスターがまだ替えた相手のときだけ、前のマスターに戻す（両者が作業中でなければ。人に回った確認はそのまま）。
    MasterSwapped {
        channel: String,
        previous: String,
        replaced_by: String,
    },
    /// 外した 1Password のアイテムのリンクと、一覧の中の元の位置。
    RemovedCredentialLink {
        link: CredentialLink,
        position: usize,
    },
    /// 外した、内蔵ブラウザでエージェントに許す先（戻すと、また足す）。
    RemovedBrowserHost(String),
    /// 外した、確認なしに書いてよいフォルダ（戻すと、また足す）。
    RemovedOutputFolder(String),
    /// 消したレビューのコメント（エージェントのキーごと）と、一覧の中の元の位置。
    RemovedReviewComment {
        agent: String,
        comment: ReviewComment,
        position: usize,
    },
}

#[derive(Debug)]
pub(crate) enum UndoCommand {
    /// 「元に戻す」を押した。
    Undo(UndoAction),
    /// 押さないままトーストが消えた。
    Expired(UndoAction),
}

impl Core {
    pub(super) fn run_undo(
        &mut self,
        command: UndoCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            UndoCommand::Undo(action) => self.undo(action, shown),
            // ほかの操作は、行ったときに済んでいる。
            UndoCommand::Expired(action) => {
                if let UndoAction::RemoveStamp(name) = action {
                    self.commit_removed_stamp(&name);
                }
                Ok(())
            }
        }
    }

    fn undo(&mut self, action: UndoAction, shown: &mut Shown) -> Result<(), Failure> {
        match action {
            UndoAction::ArchivedAgent { key, position } => self.undo_agent(key, position),
            UndoAction::ArchivedChannel { id, position } => {
                self.undo_channel(&id, position, shown);
            }
            UndoAction::RemoveStamp(name) => self.keep_stamp(&name),
            UndoAction::RemovedCard(card) => {
                if let Err(error) = self.memo.set_card_removed(card, false) {
                    return Err(self.save_failed(error));
                }
            }
            UndoAction::RemovedChannelCard(card) => {
                if let Err(error) = channel_memo::set_removed_by_user(&self.memo, card, false) {
                    return Err(self.save_failed(error));
                }
            }
            UndoAction::MasterSwapped {
                channel,
                previous,
                replaced_by,
            } => {
                if let Err(key) = self.undo_master_swap(&channel, &previous, &replaced_by) {
                    self.warn(self.l.t(key));
                }
            }
            UndoAction::RemovedCredentialLink { link, position } => {
                let mut links = self.settings.credential_links.clone();
                // 同じサイトを登録し直していたら、上書きしない。
                if !links.iter().any(|existing| existing.site == link.site) {
                    links.insert(position.min(links.len()), link);
                    return self.set_credential_links(links);
                }
            }
            UndoAction::RemovedBrowserHost(host) => {
                let mut hosts = self.settings.browser_hosts.clone();
                hosts.push(host);
                // 一度保存できた書き方なので、断られることは無い。
                let _ = self.set_browser_hosts(&hosts);
            }
            UndoAction::RemovedOutputFolder(folder) => {
                let mut folders = self.settings.output_folders.clone();
                folders.push(folder);
                self.set_output_folders(&folders);
            }
            UndoAction::RemovedReviewComment {
                agent,
                comment,
                position,
            } => {
                let list = self.review_comments.entry(agent).or_default();
                list.insert(position.min(list.len()), comment);
            }
        }
        Ok(())
    }

    fn undo_agent(&mut self, key: String, position: Option<usize>) {
        // 戻せない間は、理由だけを知らせる（`restore_agent` の後に「戻せませんでした」を重ねない）。
        if self.cleaning_worktrees.contains(&key) {
            self.warn(self.cleaning_restore_text(&key));
            return;
        }
        if self.delete_in_progress(Kind::Agent, &key) {
            self.warn(self.l.t("archive_restore_deleting"));
            return;
        }
        // アーカイブの一覧から先に戻していたら、何もしない。
        let index = self.agent_index(&key);
        if index.is_some_and(|index| !self.agents[index].archived) {
            return;
        }
        if !self.restore_agent(&key) {
            self.refuse(self.l.t("undo_failed"));
        } else if let Some(position) = position {
            self.place_member(key, position);
        }
    }

    fn undo_channel(&mut self, id: &str, position: usize, shown: &mut Shown) {
        // アーカイブの一覧から先に戻していたら、何もしない。
        if self.channel_index(id).is_some() {
            return;
        }
        match self.restore_channel(id) {
            Ok(()) => {}
            Err(RestoreRefusal::Deleting) => {
                self.warn(self.l.t("archive_restore_deleting"));
                return;
            }
            Err(RestoreRefusal::MasterCleaning(reason)) => {
                self.warn(reason);
                return;
            }
            Err(RestoreRefusal::Unavailable) => {
                self.refuse(self.l.t("undo_failed"));
                return;
            }
        }
        // 戻したチャンネルは一番後ろに入るので、元の位置へ動かす。
        if let Some(channel) = self.channels.pop() {
            let position = position.min(self.channels.len());
            self.channels.insert(position, channel);
            // 戻した所へ移る。ほかの場所を見ていても移るので、無くなった物の代わりを出す `ChannelShown` は使わない。
            let held = &self.channels[position];
            shown.show_channel(&held.id, &held.master, self.viewing.focused);
            self.effects.push(Effect::ChannelOpened(held.id.clone()));
        }
    }
}
