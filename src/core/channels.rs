//! チャンネルの作成と編集。

use super::{Core, Effect, Failure, Shown};
use crate::{
    channel::{self, Channel},
    store::{self, StoredTemplate},
    work_folder,
};
use std::path::{Path, PathBuf};

/// チャンネルを作るダイアログの書きかけ。
#[derive(Clone, Debug, Default)]
pub(crate) struct ChannelDraft {
    pub name: String,
    /// チャンネルの作業フォルダ（必須）。
    pub workspace: Option<PathBuf>,
    /// 2 つ目以降の作業フォルダ。
    pub folders: Vec<PathBuf>,
    /// チャンネルマスターを作るテンプレの ID（必須。選ぶまでダイアログの次へ進めない）。
    pub master: Option<String>,
    /// ほかに参加させるエージェント。テンプレの ID ごとの人数（同じテンプレから何人でも）。
    pub members: Vec<(String, usize)>,
    /// 作れなかった理由（文言のキー）。
    pub problem: Option<&'static str>,
    /// Slack と同じく 2 段で作る。false は名前・フォルダ・マスター、true はエージェントの追加。
    pub adding: bool,
}

/// まだ使っていないチャンネルの名前（general、channel-2、…）。
pub(crate) fn next_channel_name<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    (1..)
        .map(|n| {
            if n == 1 {
                "general".to_owned()
            } else {
                format!("channel-{n}")
            }
        })
        .find(|name| !names.contains(&name.as_str()))
        .unwrap_or_default()
}

/// `Core::check_channel_draft` の中身。`taken` は、その名前のチャンネルがあるかを答えます。
pub(crate) fn check_channel_draft(
    draft: &ChannelDraft,
    taken: impl FnOnce(&str) -> bool,
    templates: &[StoredTemplate],
) -> Result<(String, PathBuf), &'static str> {
    let name = draft.name.trim().trim_start_matches('#').to_owned();
    if !channel::valid_name(&name) {
        return Err("channel_name_invalid");
    }
    if taken(&name) {
        return Err("channel_name_taken");
    }
    let Some(workspace) = draft.workspace.clone().filter(|path| path.is_dir()) else {
        return Err("channel_folder_choose");
    };
    work_folder::check(Some(&workspace), &draft.folders)?;
    if let Some(id) = &draft.master
        && !templates.iter().any(|template| &template.id == id)
    {
        return Err("template_missing");
    }
    Ok((name, workspace))
}

impl Core {
    /// まだ使っていないチャンネルの名前（general、channel-2、…）。
    pub(crate) fn next_channel_name(&self) -> String {
        next_channel_name(self.channels.iter().map(|channel| channel.name.as_str()))
    }

    /// チャンネルを作るダイアログの 1 段目（名前・フォルダ・マスター）を確かめ、名前と作業フォルダを返します。使えない物が
    /// あれば、理由の文言のキーを返します。
    pub(crate) fn check_channel_draft(
        &self,
        draft: &ChannelDraft,
    ) -> Result<(String, PathBuf), &'static str> {
        let mut names = self.channels.iter().map(|channel| channel.name.as_str());
        check_channel_draft(
            draft,
            |name| names.any(|known| known == name),
            &self.templates,
        )
    }

    /// `create_channel_with` の中身。作ったチャンネルを選ばず、見ている画面は変えません（スマホからの作成でも使う）。
    pub(crate) fn make_channel(&mut self, draft: &ChannelDraft) -> Result<usize, &'static str> {
        let (name, workspace) = self.check_channel_draft(draft)?;
        let index = self.add_channel(
            name,
            workspace,
            draft.folders.clone(),
            draft.master.as_deref(),
            &draft.members,
        );
        Ok(index)
    }

    /// チャンネルの名前と作業フォルダ（`folders` は 2 つ目以降）を変えます。使えない名前かフォルダがあれば何も変えず、理由の
    /// 文言のキーを返します。
    pub(crate) fn apply_channel_edit(
        &mut self,
        index: usize,
        name: &str,
        workspace: Option<PathBuf>,
        folders: Vec<PathBuf>,
        shown: &Shown,
    ) -> Result<(), &'static str> {
        let name = name.trim().trim_start_matches('#');
        if !channel::valid_name(name) {
            return Err("channel_name_invalid");
        }
        let id = &self.channels[index].id;
        if self
            .channels
            .iter()
            .any(|channel| &channel.id != id && channel.name == name)
        {
            return Err("channel_name_taken");
        }
        let current = &self.channels[index];
        let main = workspace.as_deref().or(current.workspace.as_deref());
        // もう設定してあるフォルダが今は無くても（外付けのディスクを外したなど）、ほかの変更は保存できるようにする。
        let checked: Vec<PathBuf> = (folders.iter())
            .filter(|folder| folder.is_dir() || !current.folders.contains(folder))
            .cloned()
            .collect();
        work_folder::check(main, &checked)?;
        let renamed = current.name != name;
        let moved = workspace.filter(|path| current.workspace.as_ref() != Some(path));
        let refoldered = current.folders != folders;
        if !renamed && moved.is_none() && !refoldered {
            return Ok(());
        }
        // `folders` は新しい 1 つ目に合わせて確かめてあるので、重なりは調べ直さない。
        let previous = current.workspace.clone();
        self.change_channel(index, |channel| {
            channel.name = name.to_owned();
            if let Some(path) = &moved {
                channel.workspace = Some(path.clone());
            }
            channel.folders = folders;
            if renamed || refoldered {
                channel.updated_at = store::now_secs();
            }
        })
        .map_err(|_| "channel_save_failed")?;
        if let Some(path) = moved {
            self.channel_folder_changed(index, previous, path, shown);
        }
        if refoldered {
            self.channel_folders_changed(index);
        }
        Ok(())
    }

    /// チャンネルの設定（名前・作業フォルダ・反応の仕方）を `change` で変え、1 回で書きます。書けなければ設定を元に戻し、
    /// 失敗を知らせずに返します。
    pub(in crate::core) fn change_channel(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut Channel),
    ) -> rusqlite::Result<()> {
        let channel = &mut self.channels[index];
        let name = channel.name.clone();
        let workspace = channel.workspace.clone();
        let folders = channel.folders.clone();
        let (hears_all, updated_at) = (channel.master_hears_all, channel.updated_at);
        change(channel);
        self.write_channel(index).inspect_err(|_| {
            let channel = &mut self.channels[index];
            channel.name = name;
            channel.workspace = workspace;
            channel.folders = folders;
            channel.master_hears_all = hears_all;
            channel.updated_at = updated_at;
        })
    }

    /// チャンネルの作業フォルダを決めます。チャンネルマスターにフォルダがまだ無ければ（フォルダを決めずに始めたとき）、
    /// 同じフォルダで働かせます。新しいフォルダと重なる 2 つ目以降の作業フォルダは外します。書けなければ何も変えず、
    /// 失敗を知らせます。
    pub(crate) fn set_channel_folder(
        &mut self,
        channel: usize,
        path: PathBuf,
        shown: &Shown,
    ) -> Result<(), Failure> {
        let previous = self.channels[channel].workspace.clone();
        let folders = self.folders_beside(channel, &path);
        let refoldered = self.channels[channel].folders != folders;
        self.change_channel(channel, |channel| {
            channel.workspace = Some(path.clone());
            if refoldered {
                channel.folders = folders;
                channel.updated_at = store::now_secs();
            }
        })
        .map_err(|error| self.fail("channel_save_failed", error))?;
        self.channel_folder_changed(channel, previous, path, shown);
        if refoldered {
            self.channel_folders_changed(channel);
        }
        Ok(())
    }

    /// チャンネルの 1 つ目の作業フォルダを `path` に替えた後の片付け。
    fn channel_folder_changed(
        &mut self,
        channel: usize,
        previous: Option<PathBuf>,
        path: PathBuf,
        shown: &Shown,
    ) {
        let master = self.channels[channel].master.clone();
        if let Some(index) = self.agent_index(&master)
            && self.agents[index].workspace.is_none()
        {
            self.agents[index].workspace = Some(path.clone());
            self.save_agent(index);
        }
        let _ = self.persist(shown);
        self.release_previous_folder(previous, &path);
    }

    /// 作業フォルダを付け替えたあと、前のフォルダ `previous` をもう誰も使っていなければ、その言語サーバーを止めます。
    pub(crate) fn release_previous_folder(&self, previous: Option<PathBuf>, current: &Path) {
        if let Some(previous) = previous
            && previous != current
        {
            self.release_workspace_servers(&previous, None);
        }
    }

    /// チャンネルの「メンション以外にも反応する」を変えて保存します。次の投稿から効きます。
    pub(crate) fn set_master_hears_all(&mut self, channel: usize, on: bool) -> Result<(), Failure> {
        self.change_channel(channel, |channel| channel.master_hears_all = on)
            .map_err(|error| self.fail("channel_save_failed", error))
    }

    /// 人の操作でチャンネルをアーカイブし、「元に戻す」付きのトーストを出します（確認は出さない）。
    pub(crate) fn archive_channel_with_undo(&mut self, index: usize, shown: &mut Shown) {
        let id = self.channels[index].id.clone();
        let name = self.channels[index].name.clone();
        let has_worktree = self.channels[index]
            .members
            .iter()
            .any(|key| self.archived_worktree(key).is_some());
        self.archive_channel(index, shown);
        if !self.channels.iter().any(|channel| channel.id == id) {
            let mut text = self.l.t("archived_channel").replace("{name}", &name);
            if has_worktree {
                text = format!("{text}\n{}", self.l.t("archived_worktree_removes"));
            }
            self.effects.push(Effect::ChannelArchived {
                channel: id,
                position: index,
                text,
            });
        }
    }

    /// チャンネルマスターを `agent` に交代し、「元に戻す」付きのトーストを出します（人の操作の入口）。
    /// 今は交代できなければ、理由を注意として知らせます。
    pub(crate) fn make_master_with_undo(&mut self, channel: usize, agent: usize) {
        match self.swap_master(channel, agent) {
            None => {}
            Some(Err(block)) => self.warn(self.l.t(block.note_key())),
            Some(Ok(previous)) => {
                let text = format!(
                    "{}\n{}",
                    self.l
                        .t("master_swap_done")
                        .replace("{name}", &self.agents[agent].name)
                        .replace("{channel}", &self.channels[channel].name),
                    self.l.t("master_swap_undo_note")
                );
                let id = self.channels[channel].id.clone();
                let replaced_by = self.agents[agent].key.clone();
                self.effects.push(Effect::MasterSwapped {
                    channel: id,
                    previous,
                    replaced_by,
                    text,
                });
            }
        }
    }
}
