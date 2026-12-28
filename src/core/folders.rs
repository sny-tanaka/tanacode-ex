//! チャンネルの 2 つ目以降の作業フォルダ（`Channel::folders`）の設定と、エージェントごとの働く場所の用意。

use super::Core;
use crate::{
    work_folder::{self, WorkFolder},
    worktree,
};
use std::path::{Path, PathBuf};

/// 同じフォルダを指しているか（シンボリックリンクをたどって比べる）。
fn same_place(one: &Path, other: &Path) -> bool {
    one == other
        || one
            .canonicalize()
            .ok()
            .zip(other.canonicalize().ok())
            .is_some_and(|(one, other)| one == other)
}

/// worktree の中の、最上位から見て `inner` の場所（空のパスをつなぐと末尾に / が付くので、最上位なら何もつながない）。
fn within(worktree: PathBuf, inner: &Path) -> PathBuf {
    if inner.as_os_str().is_empty() {
        worktree
    } else {
        worktree.join(inner)
    }
}

impl Core {
    /// チャンネルの 2 つ目以降の作業フォルダを `folders` に替え、参加中のエージェントの働く場所をそろえます（次の依頼から
    /// 使えます）。`folders` は呼ぶ側が `work_folder::check` で確かめた物です。場所を用意できなかったフォルダは注意として
    /// 知らせます。
    pub(crate) fn set_channel_folders(&mut self, channel: usize, folders: Vec<PathBuf>) {
        if self.channels[channel].folders == folders {
            return;
        }
        self.channels[channel].folders = folders;
        self.channels[channel].updated_at = crate::store::now_secs();
        self.save_channel(channel);
        let members: Vec<usize> = (self.channels[channel].members.iter())
            .filter_map(|key| self.agent_index(key))
            .collect();
        let mut problems = Vec::new();
        for index in members {
            problems.extend(self.sync_work_folders(index));
        }
        // 外したフォルダの投稿のリンクを読み直す。
        self.post_files.lock().refresh();
        if !problems.is_empty() {
            self.warn(problems.join("\n"));
        }
    }

    /// エージェント `index` の働く場所（`Agent::work_folders`）を、属するチャンネルの 2 つ目以降の作業フォルダにそろえて
    /// 保存します。まだ場所が無いフォルダは用意し、外されたフォルダの worktree は渡さない物として残します。
    /// 用意できなかったフォルダの知らせを返します。
    pub(crate) fn sync_work_folders(&mut self, index: usize) -> Vec<String> {
        let Some(channel) = self.channel_index(&self.agents[index].channel) else {
            return Vec::new();
        };
        let sources = self.channels[channel].folders.clone();
        let mut left = self.agents[index].work_folders.clone();
        let mut next: Vec<WorkFolder> = Vec::new();
        let mut problems = Vec::new();
        for source in &sources {
            let known = left.iter().position(|folder| folder.source == *source);
            if let Some(known) = known.map(|at| left.remove(at))
                // もとのフォルダも無いとき（外付けのディスクを外したなど）は、戻ったら使えるよう残す。
                && (known.path.is_dir() || !source.is_dir())
            {
                next.push(WorkFolder {
                    active: true,
                    ..known
                });
                continue;
            }
            let placed = if source.is_dir() {
                let used: Vec<WorkFolder> = next.iter().chain(&left).cloned().collect();
                self.place_work_folder(channel, index, source, &used)
            } else {
                Err(self.l.t("channel_folder_gone"))
            };
            match placed {
                Ok(folder) => next.push(folder),
                Err(error) => problems.push(
                    self.l
                        .t("channel_folder_worktree_failed")
                        .replace("{name}", &self.agents[index].name)
                        .replace("{folder}", &source.display().to_string())
                        .replace("{error}", &error),
                ),
            }
        }
        // 外したフォルダは、作った worktree だけを覚えておく。
        next.extend(
            left.into_iter()
                .filter(|folder| folder.branch.is_some())
                .map(|folder| WorkFolder {
                    active: false,
                    ..folder
                }),
        );
        if self.agents[index].work_folders != next {
            let agent = &mut self.agents[index];
            agent.work_folders = next;
            let folders = agent.other_folders();
            let moved = crate::outside_reads::drop_added(&mut agent.outside_files, &folders);
            self.save_agent(index);
            if moved {
                self.save_outside_files(index);
            }
        }
        problems
    }

    /// エージェント `index` が、チャンネルの 1 つ目の作業フォルダでそのまま（worktree を作らずに）働いているか。
    fn works_in_place(&self, channel: usize, index: usize) -> bool {
        let agent = &self.agents[index];
        let channel = &self.channels[channel];
        if agent.branch.is_some() {
            return false;
        }
        let Some(workspace) = &agent.workspace else {
            return true;
        };
        // git のフォルダなのに worktree が無いのは、交代した前のマスター。
        channel.master == agent.key
            || (channel.workspace.as_ref() == Some(workspace)
                && self.rt.block_on(worktree::repo_root(workspace)).is_some())
    }

    /// フォルダ `source` で、エージェント `index` が働く場所を用意します。チャンネルマスターはフォルダそのもの、ほかの
    /// エージェントは、git のリポジトリなら専用の worktree です。同じリポジトリの worktree をもう使っていれば（1 つ目の
    /// 作業フォルダか `used`）、その中の同じ場所を使います。
    fn place_work_folder(
        &mut self,
        channel: usize,
        index: usize,
        source: &Path,
        used: &[WorkFolder],
    ) -> Result<WorkFolder, String> {
        if self.works_in_place(channel, index) {
            return Ok(WorkFolder::in_place(source));
        }
        let Some(root) = self.rt.block_on(worktree::repo_root(source)) else {
            return Ok(WorkFolder::in_place(source));
        };
        let real = source
            .canonicalize()
            .unwrap_or_else(|_| source.to_path_buf());
        let real_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let inner = real.strip_prefix(&real_root).unwrap_or(Path::new(""));
        // git に入っていないフォルダ（無視しているデータなど）は worktree に出てこないので、そのまま使う。
        if !self.rt.block_on(worktree::tracks(&root, inner)) {
            return Ok(WorkFolder::in_place(source));
        }
        let agent = &self.agents[index];
        let main = agent.branch.as_ref().and(agent.workspace.as_deref());
        let main = main.and_then(worktree::containing);
        let known = main
            .into_iter()
            .chain(used.iter().filter_map(WorkFolder::worktree))
            .filter(|path| path.is_dir())
            .find(|path| worktree::root_of(path).is_some_and(|of| same_place(&of, &root)));
        if let Some(known) = known {
            let path = within(known, inner);
            if path.is_dir() {
                return Ok(WorkFolder {
                    source: source.to_path_buf(),
                    path,
                    branch: None,
                    active: true,
                });
            }
        }
        let name = format!("{}-{}", agent.name, &agent.key[..6.min(agent.key.len())]);
        let created = self
            .rt
            .block_on(worktree::create_unused(&root, &name))
            .map_err(|error| error.to_string())?;
        let key = self.agents[index].key.clone();
        self.start_prepare(&key, created.root.clone(), created.path.clone());
        Ok(WorkFolder {
            source: source.to_path_buf(),
            path: within(created.path, inner),
            branch: Some(created.branch),
            active: true,
        })
    }

    /// 1 つ目の作業フォルダを `workspace` に替えたあと、一緒には設定できなくなったフォルダ（同じ物・中の物・含む物）を
    /// 2 つ目以降から外します。
    pub(crate) fn drop_overlapping_folders(&mut self, channel: usize) {
        let target = &self.channels[channel];
        let main = target.workspace.as_deref();
        let kept: Vec<PathBuf> = (target.folders.iter())
            .filter(|folder| {
                !folder.is_dir() || work_folder::check(main, std::slice::from_ref(*folder)).is_ok()
            })
            .cloned()
            .collect();
        self.set_channel_folders(channel, kept);
    }
}
