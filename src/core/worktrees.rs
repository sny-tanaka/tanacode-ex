//! エージェントの worktree の用意（node_modules）と片付け。始める条件と、結果の反映を受け持ちます。
//! 失われる作業の判定と控えの作成は `crate::worktree` が行います。

use crate::{l10n::L10n, worktree};
use std::path::PathBuf;

/// 裏で node_modules を用意している様子（エージェントのキーと、出来事）。
pub(crate) type WorktreePrepare = (String, PrepareEvent);

/// node_modules を用意している間の出来事。
pub(crate) enum PrepareEvent {
    /// install を流し始めた（worktree からの相対のフォルダとコマンド）。
    Installing(String, &'static str),
    /// 用意が終わった。
    Done(crate::node_modules::Prepared),
}

/// node_modules を用意している間の様子。文にしないで持ち、一覧の行に出すときに、そのときの言語の文言にします
/// （用意の途中で言語を変えても、前の言語の文が残らないように）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Preparing {
    /// 元のフォルダから写している。
    Copying,
    /// install を流している（worktree からの相対のフォルダとコマンド）。
    Installing(String, &'static str),
}

impl Preparing {
    pub(crate) fn text(&self, l: &L10n) -> String {
        match self {
            Self::Copying => l.t("worktree_preparing_row"),
            Self::Installing(dir, command) => {
                let at = if dir.is_empty() {
                    l.t("worktree_top_dir")
                } else {
                    dir.clone()
                };
                let what = l
                    .t("worktree_command_at")
                    .replace("{command}", command)
                    .replace("{dir}", &at);
                l.t("worktree_installing").replace("{command}", &what)
            }
        }
    }
}

/// 裏で片付けた worktree の結果（エージェントのキーと、片付けた結果）。
pub(crate) type WorktreeCleanup = (String, CleanupOutcome);

/// worktree の片付けの結果。
pub(crate) enum CleanupOutcome {
    /// 片付けを流した（片付けた・断った）。
    Ran(Result<worktree::Removal, worktree::RemoveError>),
    /// 古いアーカイブを消す前の片付けで、消す直前に確かめ直したら、ほかのものがその worktree を使っていたので
    /// 片付けずに残した。
    InUse,
}

/// 古いアーカイブを消す前の片付けで、worktree を消す直前に確かめ直すための材料（`Db::workspace_in_use` に渡す）。
pub(crate) struct InUseCheck {
    pub db_path: PathBuf,
    /// 一緒に消すエージェント。
    pub deleting: Vec<String>,
    /// チャンネルごと消すときのチャンネル。
    pub channel: Option<String>,
}

/// install の終わり方の短い説明（失敗の知らせに添える）。
pub(crate) fn install_end_text(end: crate::node_modules::InstallEnd, l: &L10n) -> String {
    use crate::node_modules::InstallEnd;
    match end {
        InstallEnd::Exited(code) => l
            .t("worktree_install_exit")
            .replace("{code}", &code.to_string()),
        InstallEnd::TimedOut => l.t("worktree_install_timed_out").replace(
            "{minutes}",
            &(crate::node_modules::INSTALL_TIMEOUT.as_secs() / 60).to_string(),
        ),
        InstallEnd::NotStarted => l.t("worktree_install_not_started"),
        InstallEnd::NotMarked => l.t("worktree_install_not_marked"),
    }
}

/// worktree に node_modules を用意したことの知らせ（何も写さず install もしなかったら `None`）。
pub(crate) fn prepared_text(
    prepared: &crate::node_modules::Prepared,
    name: &str,
    l: &L10n,
) -> Option<String> {
    let separator = l.t("list_separator");
    let place = |dir: &str| {
        if dir.is_empty() {
            "node_modules".to_owned()
        } else {
            format!("{dir}/node_modules")
        }
    };
    let at = |dir: &str| {
        if dir.is_empty() {
            l.t("worktree_top_dir")
        } else {
            dir.to_owned()
        }
    };
    let mut parts = Vec::new();
    if !prepared.cloned.is_empty() {
        let paths: Vec<String> = prepared.cloned.iter().map(|dir| place(dir)).collect();
        parts.push(
            l.t("worktree_prepared_cloned")
                .replace("{paths}", &paths.join(&separator)),
        );
    }
    let not_copied = prepared.not_copied();
    if !not_copied.is_empty() {
        let paths: Vec<String> = not_copied.iter().map(|dir| place(dir)).collect();
        parts.push(
            l.t("worktree_prepared_not_copied")
                .replace("{paths}", &paths.join(&separator)),
        );
    }
    let (ok, failed): (Vec<_>, Vec<_>) = prepared.installs.iter().partition(|install| install.ok());
    if !ok.is_empty() {
        let commands: Vec<String> = ok
            .iter()
            .map(|install| {
                l.t("worktree_command_at")
                    .replace("{command}", install.command)
                    .replace("{dir}", &at(&install.dir))
            })
            .collect();
        parts.push(
            l.t("worktree_prepared_installed")
                .replace("{commands}", &commands.join(&separator)),
        );
    }
    if !failed.is_empty() {
        let commands: Vec<String> = failed
            .iter()
            .map(|install| {
                l.t("worktree_command_failed_at")
                    .replace("{command}", install.command)
                    .replace("{dir}", &at(&install.dir))
                    .replace("{code}", &install_end_text(install.end, l))
            })
            .collect();
        parts.push(
            l.t("worktree_prepared_install_failed")
                .replace("{commands}", &commands.join(&separator)),
        );
    }
    if parts.is_empty() {
        return None;
    }
    parts.insert(0, l.t("worktree_prepared").replace("{name}", name));
    Some(parts.join("\n"))
}

/// worktree を片付けたことの知らせ。何を残したか（未コミットの変更の控え・手元にしか無いコミットのあるブランチ）を添える。
pub(crate) fn cleanup_text(removal: &worktree::Removal, name: &str, l: &L10n) -> String {
    let mut parts = vec![l.t("worktree_cleaned").replace("{name}", name)];
    if let Some(backup) = &removal.backup {
        parts.push(l.t("worktree_cleaned_backup").replace("{ref}", backup));
    }
    for branch in &removal.branches {
        match branch {
            worktree::BranchFate::Kept(branch, count) => parts.push(
                l.t("worktree_cleaned_kept_branch")
                    .replace("{branch}", branch)
                    .replace("{count}", &count.to_string()),
            ),
            worktree::BranchFate::InUse(branch) => {
                parts.push(
                    l.t("worktree_cleaned_in_use_branch")
                        .replace("{branch}", branch),
                );
            }
            worktree::BranchFate::Deleted(_) => {}
        }
    }
    parts.join("\n")
}
