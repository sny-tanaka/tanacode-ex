//! エージェントとチャンネルの増減（作成、アーカイブ、復元）と、マスターの交代。

use super::{Agent, ArchivedAgent, Core, Effect, Failure, Shown};
use crate::{
    avatar_id::Avatar,
    channel::{self, Channel},
    persona::{self, Persona},
    runtime,
    scheduled::By,
    settings::Settings,
    store::{self, StoredTemplate},
    tools::ToolResult,
    worktree,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// 作ったエージェントと、知らせておくこと。
pub(crate) struct Invited {
    /// 作ったエージェント（`agents` の位置）。
    pub index: usize,
    /// 作業フォルダが git のリポジトリでなく、チャンネルマスターと同じフォルダを共有している。
    pub shared: bool,
    /// 場所を用意できなかった、2 つ目以降の作業フォルダの知らせ。
    pub problems: Vec<String>,
}

impl Invited {
    /// 作ったときに添える注意（無ければ `None`）。
    pub(crate) fn note(&self, l: &crate::l10n::L10n) -> Option<String> {
        let shared = self.shared.then(|| l.t("worktree_not_repo"));
        let lines: Vec<String> = shared.into_iter().chain(self.problems.clone()).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// アーカイブしたチャンネルを戻せなかったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RestoreRefusal {
    /// 古いアーカイブとして裏で消している最中（終わるまで待つ）。
    Deleting,
    /// チャンネルマスターの worktree を削除している最中（終わるまで待つ）。知らせる文を持つ。
    MasterCleaning(String),
    /// もう無いか、もう開いている。
    Unavailable,
}

/// チャンネルマスターを今は交代できない理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MasterSwapBlock {
    /// 前のマスターか新しいマスターが作業中（走っている作業に、前の役目の指示とツールが残る）。
    Busy,
    /// 新しいマスターの worktree を用意している途中（終わるまで指示を待たせている）。
    Preparing,
}

impl MasterSwapBlock {
    /// 押せない理由の文言のキー（ツールチップと注意の知らせ）。
    pub(crate) fn note_key(self) -> &'static str {
        match self {
            Self::Busy => "master_swap_busy",
            Self::Preparing => "master_swap_preparing",
        }
    }

    /// 右クリックのメニューの行の右に出す、短い押せない理由のキー。
    pub(crate) fn menu_note_key(self) -> &'static str {
        match self {
            Self::Busy => "menu_note_busy",
            Self::Preparing => "menu_note_preparing",
        }
    }
}

/// 続けて行った 2 つの保存の結果をまとめます。両方失敗したら、後の失敗を残します。
pub(crate) fn later_failure<E>(first: Result<(), E>, second: Result<(), E>) -> Result<(), E> {
    second.and(first)
}

/// 設定に残した作業フォルダ（まだあるものだけ）。
pub(crate) fn settings_workspace(settings: &Settings) -> Option<PathBuf> {
    settings.workspace.clone().filter(|path| path.is_dir())
}

/// 投稿の、以前のバージョンの答えを待っていた計画のカードを閉じます（`at` は閉じた時刻、`note` は閉じたわけの文）。閉じたカードを
/// 出したエージェントを `notes` に足し、1 枚でも閉じたら真（保存し直す）。
fn close_past_plans(
    posts: &mut crate::channel_counts::Posts,
    at: u64,
    note: &str,
    notes: &mut HashSet<String>,
) -> bool {
    // 閉じたカードがあるときだけ、投稿の並びの番号を進める（起動のたびに全部のチャンネルを書き直さない）。
    posts.update_each(
        |post| post.card.is_some(),
        |post| {
            let Some(card) = post.card.as_mut() else {
                return false;
            };
            let closed = card.close_past_plan(at, note);
            if closed {
                notes.insert(card.agent.clone());
            }
            closed
        },
    )
}

/// 名前の重なりを調べる相手。
pub(crate) struct NamedAgent<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub channel: &'a str,
    pub archived: bool,
}

/// `Core::name_taken` の中身（`except` はエージェントの ID）。画面は、公開した状態で調べます。
pub(crate) fn name_taken<'a>(
    (name, channel): (&str, &str),
    except: Option<&str>,
    user: &str,
    agents: impl Iterator<Item = NamedAgent<'a>>,
    archived: &HashMap<String, ArchivedAgent>,
) -> bool {
    let mut kept = false;
    let mut used = false;
    for agent in agents {
        if Some(agent.key) == except {
            kept |= agent.name == name;
        } else {
            used |= !agent.archived && agent.channel == channel && agent.name == name;
        }
    }
    name == user
        || (!kept && channel::same_name(name, user))
        || used
        // 消したエージェント（名簿）の名前は取っておかない（戻せないので、新しいエージェントに使ってよい）。
        || archived.iter().any(|(key, agent)| {
            !agent.departed
                && agent.channel == channel
                && agent.name == name
                && except != Some(key.as_str())
        })
}

impl Core {
    /// チャンネル（ID）の中で、まだ使っていないエージェントの名前（claude、claude-2、…）。
    pub(crate) fn next_agent_name(&self, channel: &str) -> String {
        (1..)
            .map(|n| {
                if n == 1 {
                    "claude".to_owned()
                } else {
                    format!("claude-{n}")
                }
            })
            .find(|name| !self.name_taken(name, channel, None))
            .unwrap_or_default()
    }

    /// 名前が、自分の名前か、チャンネル（ID）の `except` 以外のエージェント（アーカイブしたものも含む）に
    /// 使われているか。エージェントの名前は、同じチャンネルの中でだけ重ならなければよい。自分の名前とは、大文字と小文字・
    /// 全角と半角の違いを除いて比べる（`channel::same_name`）。ただし `except` のエージェントが今の名前のままなら、以前のバージョンから
    /// 自分と似た名前でも使い続けられる。
    pub(crate) fn name_taken(&self, name: &str, channel: &str, except: Option<usize>) -> bool {
        name_taken(
            (name, channel),
            except.map(|index| self.agents[index].key.as_str()),
            self.user_name(),
            self.agents.iter().map(|agent| NamedAgent {
                key: &agent.key,
                name: &agent.name,
                channel: &agent.channel,
                archived: agent.archived,
            }),
            &self.archived_agents,
        )
    }

    /// エージェントの名前として使えるか確かめ、使えなければ理由を返します。
    pub(crate) fn check_name(
        &self,
        name: &str,
        channel: &str,
        except: Option<usize>,
    ) -> Result<(), String> {
        if !channel::valid_name(name) {
            Err(self.l.t("name_invalid"))
        } else if self.name_taken(name, channel, except) {
            Err(self.l.t("name_taken"))
        } else {
            Ok(())
        }
    }

    /// チャンネル（ID）の中で、`base` が空いていればそのまま、使われていれば `base-2`、`base-3`、… のうち
    /// 空いている名前。
    pub(crate) fn free_name(&self, base: &str, channel: &str) -> String {
        (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base}-{n}")
                }
            })
            .find(|name| channel::valid_name(name) && !self.name_taken(name, channel, None))
            .unwrap_or_else(|| self.next_agent_name(channel))
    }

    /// セッションの名前を変えます。使えない名前や、ほかのセッションと重なる名前なら変えずに理由を出します。
    pub(crate) fn rename_agent(&mut self, index: usize, name: &str) -> bool {
        let name = name.trim().trim_start_matches('@');
        let home = self.agents[index].channel.clone();
        if let Err(reason) = self.check_name(name, &home, Some(index)) {
            self.refuse(reason);
            return false;
        }
        if let Err(error) = self.write_agent_name(index, name) {
            self.fail("agent_save_failed", error);
            return false;
        }
        true
    }

    /// チャンネル（ID）にセッションを足して、その位置を返します（選びも、メンバーにもしません）。
    pub(crate) fn add_agent(&mut self, workspace: Option<PathBuf>, channel: &str) -> usize {
        // 今までの会話の行を、このエージェントが加わる前の物として時刻を決めておく（同じ名前を招き直したとき、前の行の
        // メンションを今の人と取り違えない）。加わった時刻（`Agent::new`）より後の時刻が付かないよう、先に行う。
        for agent in &mut self.agents {
            agent.stamp_items();
        }
        let mut agent = Agent::new(self.next_agent_id, self.next_agent_name(channel), workspace);
        agent.channel = channel.to_owned();
        self.next_agent_id += 1;
        self.agents.push(agent);
        self.agents.len() - 1
    }

    /// テンプレの設定（人格・アイコン・接続とモデル・ツール）を、作ったエージェントに写します。名前は変えません。
    pub(crate) fn apply_template(&mut self, index: usize, template: &StoredTemplate) {
        let agent = &mut self.agents[index];
        agent.persona = template.persona.clone();
        agent.persona_prompt = template.persona_prompt.clone();
        agent.icon = template.icon.as_deref().and_then(Avatar::from_id);
        agent.connection = template
            .connection_id
            .clone()
            .filter(|id| !id.is_empty())
            .zip(
                template
                    .model
                    .clone()
                    .filter(|model| !model.trim().is_empty()),
            );
        agent.builtins = crate::provider::Builtins::from_off(&template.builtins_off);
        agent.context_size = template.context_size;
        agent.effort = template.effort.clone();
    }

    /// `add_member` の中身。知らせは出さず、作れなかった理由を返します（エージェントの道具からも使う）。
    pub(crate) fn try_add_member(
        &mut self,
        channel: usize,
        template: Option<&str>,
        name: Option<String>,
    ) -> Result<Invited, String> {
        let template = match template {
            Some(id) => match self.template(id).cloned() {
                Some(template) => Some(template),
                None => return Err(self.l.t("template_missing")),
            },
            None => None,
        };
        let name = name
            .map(|name| name.trim().trim_start_matches('@').to_owned())
            .filter(|name| !name.is_empty())
            .or_else(|| {
                let home = self.channels[channel].id.clone();
                template
                    .as_ref()
                    .map(|template| self.free_name(&template.name, &home))
            });
        let invited = self.try_invite_new_agent(channel, None, name)?;
        if let Some(template) = template {
            self.apply_template(invited.index, &template);
            self.save_agent(invited.index);
        }
        Ok(invited)
    }

    /// チャンネルに、テンプレからエージェントを 1 人作って入れます（`template` が `None` なら何も設定しない）。
    /// 名前を入れなければ、テンプレの名前（重なれば番号つき）にします。作れたら、その位置を返します。
    /// 人の操作から呼ぶので、作れなかった理由と注意はトーストで知らせます。
    pub(crate) fn add_member(
        &mut self,
        channel: usize,
        template: Option<&str>,
        name: Option<String>,
    ) -> Option<usize> {
        let result = self.try_add_member(channel, template, name);
        self.notify_invited(result)
    }

    /// 人の操作でエージェントを作った結果を知らせます（作れなければ理由、共有のフォルダなら注意）。
    pub(crate) fn notify_invited(&mut self, result: Result<Invited, String>) -> Option<usize> {
        match result {
            Ok(invited) => {
                if let Some(note) = invited.note(&self.l) {
                    self.warn(note);
                }
                Some(invited.index)
            }
            Err(reason) => {
                self.refuse(reason);
                None
            }
        }
    }

    /// セッションをチャンネルに招きます。
    pub(crate) fn invite(&mut self, channel: usize, agent: usize) {
        let key = self.agents[agent].key.clone();
        if self.agents[agent].archived || self.channels[channel].members.contains(&key) {
            return;
        }
        self.channels[channel].members.push(key);
        self.save_channel(channel);
        // 参加したセッションは、何も頼んでいなくても残す。
        self.save_agent(agent);
    }

    /// `invite_new_agent` の中身。知らせは出さず、作れなかった理由を返します（エージェントの道具からも使う）。
    pub(crate) fn try_invite_new_agent(
        &mut self,
        channel: usize,
        persona: Option<Persona>,
        name: Option<String>,
    ) -> Result<Invited, String> {
        let name = match name.map(|name| name.trim().trim_start_matches('@').to_owned()) {
            Some(name) if !name.is_empty() => {
                let home = self.channels[channel].id.clone();
                self.check_name(&name, &home, None)?;
                Some(name)
            }
            _ => None,
        };
        let Some(workspace) = self.channel_workspace(&self.channels[channel]) else {
            return Err(self.l.t("channel_folder_choose"));
        };
        let workspace = Some(workspace);
        let home = self.channels[channel].id.clone();
        let name = match (name, &persona) {
            (Some(name), _) => name,
            (None, Some(persona)) => self.free_name(&persona.agent_name_base(), &home),
            (None, None) => self.next_agent_name(&home),
        };
        let key = store::new_id();
        let repo = workspace
            .as_deref()
            .and_then(|folder| self.rt.block_on(worktree::repo_root(folder)));
        let mut shared = false;
        let (workspace, branch) = match (workspace, repo) {
            (Some(folder), Some(_)) => {
                // 名前を変えたりアーカイブしたりしても重ならないよう、ID の頭を添える。
                let worktree_name = format!("{name}-{}", &key[..6]);
                match self.rt.block_on(worktree::create(&folder, &worktree_name)) {
                    Ok(created) => {
                        // node_modules を元のフォルダから用意する（裏で。終わるまで、このエージェントには指示を送らない）。
                        self.start_prepare(&key, created.root.clone(), created.path.clone());
                        (Some(created.path), Some(created.branch))
                    }
                    Err(error) => {
                        return Err(format!("{}: {error}", self.l.t("worktree_failed")));
                    }
                }
            }
            (folder, _) => {
                shared = folder.is_some();
                (folder, None)
            }
        };
        let index = self.add_agent(workspace, &home);
        let agent = &mut self.agents[index];
        agent.key = key;
        agent.name = name;
        agent.branch = branch;
        if let Some(persona) = persona {
            agent.persona = Some(persona.name);
            agent.persona_prompt = persona.prompt;
        }
        self.invite(channel, index);
        let problems = self.sync_work_folders(index);
        Ok(Invited {
            index,
            shared,
            problems,
        })
    }

    /// チャンネルマスターに返す、作ったエージェントの知らせ。
    pub(crate) fn created_text(&self, channel_name: &str, created: Invited) -> String {
        let agent = &self.agents[created.index];
        let mut text = format!("#{channel_name} に @{} を作成しました。", agent.name);
        match &agent.branch {
            Some(branch) => text.push_str(&format!(
                "専用の worktree に作成しました。ブランチは {branch} です。"
            )),
            None => text.push_str(
                "作業フォルダが git リポジトリではないため、worktree を使わず同じフォルダに作成しました。",
            ),
        }
        let more: Vec<String> = (agent.work_folders.iter())
            .filter(|folder| folder.active)
            .map(|folder| match &folder.branch {
                Some(branch) => format!("{}（ブランチ {branch}）", folder.path.display()),
                None => folder.path.display().to_string(),
            })
            .collect();
        if !more.is_empty() {
            text.push_str(&format!(
                "2 つ目以降の作業フォルダでは、次の場所で働きます: {}。",
                more.join(", ")
            ));
        }
        for problem in &created.problems {
            text.push_str(&format!("{problem} "));
        }
        text.push_str("作業を依頼するときはメンションしてください。");
        text
    }

    /// チャンネルマスターからの、エージェントを作るかアーカイブする依頼に答えます。自分のチャンネルだけを変えられます。
    pub(crate) fn agent_manage(
        &mut self,
        index: usize,
        kind: &runtime::ManageKind,
        shown: &mut Shown,
    ) -> ToolResult {
        let Some(channel) = self.mastered_channel(index) else {
            return ToolResult::error(
                "エージェントの作成とアーカイブができるのは、チャンネルマスターだけです。",
            );
        };
        let channel_name = self.channels[channel].name.clone();
        match kind {
            runtime::ManageKind::Create {
                name,
                persona: _,
                template: Some(wanted),
            } => {
                let Some(template) = self
                    .templates
                    .iter()
                    .find(|template| template.name == *wanted)
                    .map(|template| template.id.clone())
                else {
                    let names: Vec<String> =
                        self.templates.iter().map(|t| t.name.clone()).collect();
                    let names = if names.is_empty() {
                        "なし".to_owned()
                    } else {
                        names.join(", ")
                    };
                    return ToolResult::error(format!(
                        "エージェント定義 {wanted} が見つかりません。使えるエージェント定義: {names}"
                    ));
                };
                match self.try_add_member(channel, Some(&template), name.clone()) {
                    Ok(created) => ToolResult::ok(self.created_text(&channel_name, created)),
                    Err(reason) => {
                        ToolResult::error(format!("エージェントを作成できませんでした: {reason}"))
                    }
                }
            }
            runtime::ManageKind::Create { name, persona, .. } => {
                let persona = match persona {
                    Some(wanted) => {
                        let workspace = self.agent_channel_folder(index);
                        let found = workspace
                            .as_deref()
                            .and_then(|workspace| persona::find(workspace, wanted));
                        match found {
                            Some(found) => Some(found),
                            None => {
                                let names: Vec<String> = workspace
                                    .as_deref()
                                    .map(persona::load)
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|persona| persona.name)
                                    .collect();
                                let names = if names.is_empty() {
                                    "なし".to_owned()
                                } else {
                                    names.join(", ")
                                };
                                return ToolResult::error(format!(
                                    "人格 {wanted} が見つかりません。使える人格: {names}"
                                ));
                            }
                        }
                    }
                    None => None,
                };
                match self.try_invite_new_agent(channel, persona, name.clone()) {
                    Ok(created) => ToolResult::ok(self.created_text(&channel_name, created)),
                    Err(reason) => {
                        ToolResult::error(format!("エージェントを作成できませんでした: {reason}"))
                    }
                }
            }
            runtime::ManageKind::Archive { name } => {
                let key = self.agents[index].key.clone();
                let target = self.channels[channel].members.iter().find_map(|member| {
                    self.agent_index(member)
                        .filter(|&found| self.agents[found].name == *name)
                });
                let Some(target) = target else {
                    return ToolResult::error(format!("#{channel_name} に @{name} はいません。"));
                };
                if self.agents[target].key == key {
                    return ToolResult::error("自分はアーカイブできません。");
                }
                if self.agents[target].busy {
                    return ToolResult::error(format!(
                        "@{name} は作業中のため、アーカイブできません。"
                    ));
                }
                if !self.archive_agent(target, shown) {
                    return ToolResult::error(format!("@{name} をアーカイブできませんでした。"));
                }
                ToolResult::ok(format!(
                    "@{name} をアーカイブし、#{channel_name} から外しました。"
                ))
            }
        }
    }

    /// エージェント `agent` をチャンネル `channel` のマスターにできるか。交代の操作を出さないとき（もうマスター・
    /// そのチャンネルのメンバーでない・アーカイブ済み）は `None`、出すが今は押せないときは `Some(Err(理由))`。
    pub(crate) fn master_swap_check(
        &self,
        channel: usize,
        agent: usize,
    ) -> Option<Result<(), MasterSwapBlock>> {
        let target = &self.agents[agent];
        let channel = &self.channels[channel];
        let old = self.agent_index(&channel.master);
        super::public::master_swap_check(
            channel,
            (&target.key, &target.channel, target.archived),
            target.busy || old.is_some_and(|old| self.agents[old].busy),
            self.preparing_worktrees.contains(&target.key),
        )
    }

    /// チャンネルマスターを `agent` に交代し、前のマスター（キー）を返します。交代の操作を出さない相手なら `None`、
    /// 今は交代できなければ `Some(Err(理由))`（何も変えない）。
    /// 入れ替えるのは `Channel::master` だけで、マスターの指示・ツール・確認の受付・印は、次の作業から
    /// `mastered_channel` で付け替わります（CLI も含め、システムプロンプトは作業ごとに渡し直している）。
    /// 両者の作業フォルダ・worktree・会話も、チャンネルの作業フォルダ（`Channel::workspace`）もそのままにします。
    /// 前のマスターの受付で待っていた確認は、交代を理由に人に出し直します（取り消しても戻さない）。
    pub(crate) fn swap_master(
        &mut self,
        channel: usize,
        agent: usize,
    ) -> Option<Result<String, MasterSwapBlock>> {
        if let Err(block) = self.master_swap_check(channel, agent)? {
            return Some(Err(block));
        }
        let previous = self.channels[channel].master.clone();
        if let Some(old) = self.agent_index(&previous) {
            self.agents[old]
                .desk
                .fail_all(crate::master_ask::Fallback::MasterReplaced);
        }
        let key = self.agents[agent].key.clone();
        let target = &mut self.channels[channel];
        target.master = key.clone();
        // メンバーの頭はいつもマスター（一覧とメンバーのダイアログの並び）。
        target.members.retain(|member| member != &key);
        target.members.insert(0, key);
        target.updated_at = store::now_secs();
        self.save_channel(channel);
        Some(Ok(previous))
    }

    /// マスターの交代を取り消します（前のマスターに戻す）。戻せなければ、知らせる文言のキーを返します。
    /// 今のマスターが、そのトーストで替えた相手でなければ（そのあとにまた交代した）戻しません。
    pub(crate) fn undo_master_swap(
        &mut self,
        channel: &str,
        previous: &str,
        replaced_by: &str,
    ) -> Result<(), &'static str> {
        let Some(channel) = self.channel_index(channel) else {
            return Err("master_swap_undo_gone");
        };
        if self.channels[channel].master != replaced_by {
            return Err("master_swap_undo_changed");
        }
        let Some(previous) = self.agent_index(previous) else {
            return Err("master_swap_undo_gone");
        };
        match self.swap_master(channel, previous) {
            Some(Ok(_)) => Ok(()),
            Some(Err(block)) => Err(block.note_key()),
            // 前のマスターがアーカイブされた・チャンネルから外れたなど、交代の相手にできない。
            None => Err("master_swap_undo_gone"),
        }
    }

    /// セッションを完了として閉じます。閉じると、属するチャンネルから抜けます（過去の投稿は残ります）。
    /// 動いているセッションと、チャンネルマスターは閉じません。データは消さずに残します。
    /// 閉じたら真を返します。見ていたエージェントなら、属するチャンネルへ移ります。
    pub(crate) fn archive_agent(&mut self, index: usize, shown: &mut Shown) -> bool {
        let key = self.agents[index].key.clone();
        if self.agents[index].busy {
            self.refuse(self.l.t("archive_busy"));
            return false;
        }
        if self.channels.iter().any(|channel| channel.master == key) {
            self.refuse(self.l.t("archive_master"));
            return false;
        }
        self.put_away(index);
        self.schedule_auto_cleanup(&key, None);
        // その作業フォルダの言語サーバーを止める（同じ作業フォルダを使うほかのエージェントがいれば残す）。
        self.release_language_servers(index);
        for channel in 0..self.channels.len() {
            if self.channels[channel].members.contains(&key) {
                self.channels[channel]
                    .members
                    .retain(|member| member != &key);
                self.save_channel(channel);
            }
        }
        if shown.conversation.as_ref() == Some(&key) {
            self.leave_archived(index, shown);
        }
        true
    }

    /// 見ていたエージェントをアーカイブしたので、属するチャンネル（無ければ先頭）へ移ります。移る先はここで 1 度だけ決め、
    /// 続く処理が使う `shown` と、画面への依頼の両方に使います。
    fn leave_archived(&mut self, index: usize, shown: &mut Shown) {
        let home = self.channel_index(&self.agents[index].channel);
        self.show_channel(home.unwrap_or_default(), shown);
    }

    /// 出していた物が無くなったので、`index` 番目のチャンネルを出します（チャンネルが無ければ何もしない）。
    fn show_channel(&mut self, index: usize, shown: &mut Shown) {
        let Some(channel) = self.channels.get(index) else {
            return;
        };
        let id = channel.id.clone();
        shown.show_channel(&id, &channel.master, self.viewing.focused);
        // 続けて届く投稿を未読の線や知らせの片付けに巻き込まないよう、今の様子で決める。
        let unread = self.open_channel_top(index);
        self.effects.push(Effect::ChannelShown {
            channel: id,
            unread,
        });
    }

    /// 出しているのが、一覧から外すチャンネル `channel` か、アーカイブしたエージェントの会話か。
    fn shows_closing(&self, channel: &str, shown: &Shown) -> bool {
        let conversation = shown.conversation.as_deref();
        let agent = conversation.and_then(|key| self.agent_index(key));
        agent.is_some_and(|index| self.agents[index].archived)
            || (shown.screen.as_ref()).is_some_and(|place| place.channel == channel)
    }

    /// 人の操作でエージェントをアーカイブし、「元に戻す」付きのトーストを出します（確認は出さない）。
    /// 「チャンネルから外す」も同じ操作で、トーストの文だけを変えます。
    pub(crate) fn archive_with_undo(
        &mut self,
        index: usize,
        cause: ArchiveCause,
        shown: &mut Shown,
    ) -> bool {
        let key = self.agents[index].key.clone();
        let home = self.agents[index].channel.clone();
        let position = self
            .channels
            .iter()
            .find(|channel| channel.id == home)
            .and_then(|channel| channel.members.iter().position(|member| member == &key));
        if !self.archive_agent(index, shown) {
            return false;
        }
        let agent = &self.agents[index];
        let text = match cause {
            ArchiveCause::Archive => self.l.t("archived_agent").replace("{name}", &agent.name),
            ArchiveCause::RemoteArchived => self
                .l
                .t("remote_archived_agent_toast")
                .replace("{name}", &agent.name),
            ArchiveCause::RemoveFromChannel => {
                let channel = self
                    .channels
                    .iter()
                    .find(|channel| channel.id == home)
                    .map(|channel| channel.name.as_str())
                    .unwrap_or_default();
                self.l
                    .t("removed_from_channel")
                    .replace("{name}", &agent.name)
                    .replace("{channel}", channel)
            }
        };
        // worktree は「元に戻す」を押せなくなってから消すことを知らせる。
        let text = if self.archived_worktree(&key).is_some() {
            format!("{text}\n{}", self.l.t("archived_worktree_removes"))
        } else {
            text
        };
        self.effects.push(Effect::AgentArchived {
            agent: key,
            position,
            cause,
            text,
        });
        true
    }

    /// Remote Control のセッションが、ほかから終えられた。保存した ID を消し、Claude アプリでアーカイブされたと
    /// 分かればこちらもアーカイブし（決め: アーカイブは両側でそろえる）、分からなければオフラインにします。
    pub(super) fn remote_ended(
        &mut self,
        index: usize,
        end: crate::provider::RemoteEnd,
        shown: &mut Shown,
    ) {
        self.forget_remote_session(index);
        // 作業中・マスターのエージェントはアーカイブできない。誤りは出さず、下のオフラインの知らせ 1 つにまとめる。
        let key = self.agents[index].key.clone();
        let archivable =
            !self.agents[index].busy && !self.channels.iter().any(|channel| channel.master == key);
        if end == crate::provider::RemoteEnd::Archived
            && archivable
            && self.archive_with_undo(index, ArchiveCause::RemoteArchived, shown)
        {
            self.push_remote_note(index, "remote_archived_agent");
            return;
        }
        // アーカイブか分からない（ほかの端末で終えただけかもしれない）・アーカイブできない（作業中・マスター）ときは、
        // オフラインにする（次の依頼で起こして、新しいセッションへつなぐ）。
        crate::provider::close_live(
            &self.agents[index].live,
            crate::provider::CloseCause::RemoteEnded,
        );
        // オフラインにしたら、MCP のサーバーも止める（CLI と同じく、次の依頼でまたつなぐ）。
        self.agents[index].stop_mcp();
        self.push_remote_note(index, "remote_ended_offline");
        let text = self
            .l
            .t("remote_ended_offline_toast")
            .replace("{name}", &self.agents[index].name);
        self.inform(text);
    }

    /// エージェントにアーカイブの印を付け、動いている物と待っている物を片付けて保存します。1 人のアーカイブと、チャンネルの
    /// アーカイブの両方で使います。言語サーバーは、一緒に閉じる全員に印を付けてから、呼ぶ側が止めます。
    fn put_away(&mut self, index: usize) {
        let key = self.agents[index].key.clone();
        self.agents[index].archived = true;
        self.agents[index].early_judged.clear();
        // `/名前` のスキルの確認を待っていた依頼は始めない（戻したときに、思わぬときに始まらないように）。
        self.drop_waiting_skills(index);
        // プラグインのコマンドの確認も捨てて知らせる（戻したときに、思わぬフォルダで動かさない）。
        self.drop_plugin_commands(index);
        // MCP のログイン・キーを待つ印を消す（アーカイブしたエージェントは起こさない）。
        self.agents[index].mcp_waits = crate::mcp_tools::McpWaits::default();
        // 立ち上げたままの CLI を閉じる（元に戻したら、次の依頼で `--resume` で起こし直す）。
        crate::provider::close_live(
            &self.agents[index].live,
            crate::provider::CloseCause::Archived,
        );
        // MCP のサーバーも止める（元に戻したら、次の依頼でまたつなぐ）。
        self.agents[index].stop_mcp();
        // Remote Control のセッションにも付け直さない（戻したら、新しいセッションへつなぐ）。
        self.forget_remote_session(index);
        // 利用枠からの再開は取り消す（何日もあとに戻したときに、すぐ送られないように）。
        // エージェントが自分で入れた起こしは、前からの動きのまま残す（裏のコマンドの知らせも同じく残し、戻したら届く）。
        self.cancel_agent_resumes(index);
        // monitor は止める（Claude Code でもセッションが終わると止まる。止まったことでは起こさない）。まだ届けていない
        // 行の知らせは予約に残し、戻したら届ける。プラグインの monitor は、戻したあとの次の依頼で始め直す。裏のコマンドは
        // 前からの動きのまま動かし続け、終わった知らせは戻したときに届く。
        self.background.stop_monitors(&key);
        // アップデートのあとに続ける予約も外す（送られないまま残ると、受け箱を止め続ける）。
        self.drop_update_resume(&key);
        // 途中で止まった作業を「続ける」予約と、その帯も外す（何日もあとに戻したときに、すぐ送られないように）。
        for message in self.scheduled.list(Some(&key)) {
            if message.by == By::Resume {
                self.scheduled.remove(&message.id);
            }
        }
        self.agents[index].resume_offer = false;
        // マスターだった受付に待っている確認があれば、すぐ人に出し直す。
        self.agents[index]
            .desk
            .fail_all(crate::master_ask::Fallback::MasterArchived);
        self.agents[index].updated_at = store::now_secs();
        self.save_agent(index);
        self.archived_agents.insert(
            key.clone(),
            ArchivedAgent {
                name: self.agents[index].name.clone(),
                channel: self.agents[index].channel.clone(),
                icon: self.agents[index].icon.as_ref().map(Avatar::id),
                left_at: self.agents[index].updated_at,
                departed: false,
                folders: (
                    self.agents[index].workspace.clone(),
                    self.agents[index].other_folders(),
                ),
            },
        );
    }

    /// アーカイブしたエージェントを、属するチャンネルに戻します。チャンネルが開いていなければ戻しません。
    /// 閉じている間も名前は取ってありますが、万一ほかに使われていれば、番号を付けた名前にします。
    pub(crate) fn restore_agent(&mut self, key: &str) -> bool {
        // worktree を片付けている間は戻さない（消している最中のフォルダで動き出し、終わったときに作業フォルダを外してしまう）。
        if self.cleaning_worktrees.contains(key) {
            self.warn(self.cleaning_restore_text(key));
            return false;
        }
        // 古いアーカイブとして裏で消している最中も戻さない（戻す保存が消したあとに届くと、行だけが作り直されるため）。
        if self.delete_in_progress(crate::archive_retention::Kind::Agent, key) {
            self.warn(self.l.t("archive_restore_deleting"));
            return false;
        }
        let index = match self.agent_index(key) {
            Some(index) => index,
            None => {
                let Some(stored) = self.db.as_ref().and_then(|db| db.agent(key).ok().flatten())
                else {
                    return false;
                };
                let mut agent = Agent::from_stored(self.next_agent_id, stored, &self.l);
                if let Some(read) = self
                    .db
                    .as_ref()
                    .and_then(|db| db.agent_conversation(key).ok())
                {
                    agent.item_times = crate::shared::Kept::new(read.times);
                }
                if let Some(mut undelivered) = self.db.as_ref().and_then(|db| db.undelivered().ok())
                {
                    agent.undelivered = undelivered.remove(key).unwrap_or_default();
                }
                if let Some(sessions) = self.db.as_ref().and_then(|db| db.remote_sessions().ok()) {
                    agent
                        .live
                        .restore_remote_session(sessions.get(key).cloned());
                }
                self.next_agent_id += 1;
                self.agents.push(agent);
                self.agents.len() - 1
            }
        };
        let home = self.agents[index].channel.clone();
        let Some(channel) = self.channels.iter().position(|open| open.id == home) else {
            return false;
        };
        self.archived_agents.remove(key);
        let name = self.agents[index].name.clone();
        if !channel::valid_name(&name) || self.name_taken(&name, &home, Some(index)) {
            self.agents[index].name = self.free_name(&name, &home);
        }
        self.agents[index].archived = false;
        self.agents[index].updated_at = store::now_secs();
        if !self.channels[channel]
            .members
            .iter()
            .any(|member| member == key)
        {
            self.channels[channel].members.push(key.to_owned());
        }
        self.save_channel(channel);
        // まだ何も頼んでいないエージェントでも、閉じた印を消すために書き直す。
        self.save_agent(index);
        // アーカイブ中に変わったチャンネルの作業フォルダにそろえる（片付けた worktree は、ここで作り直す）。
        let problems = self.sync_work_folders(index);
        if !problems.is_empty() {
            self.warn(problems.join("\n"));
        }
        // アーカイブ中に「送る」のまま残った予約を、戻したのですぐ見回り直す（予約は毎秒は見回らない）。
        self.rewake_held_news(index);
        true
    }

    /// アーカイブしたチャンネルを一覧に戻します。断ったわけを返し、知らせは呼ぶ側が出します（元に戻すから呼ぶときに知らせを重ねない）。
    pub(crate) fn restore_channel(&mut self, id: &str) -> Result<(), RestoreRefusal> {
        // 古いアーカイブとして裏で消している最中は戻さない（戻す保存が消したあとに届くと、チャンネルの行だけが
        // 作り直され、会話・メンバー・メモの無い形で戻ってしまう）。worktree を片付けている間と同じく、待つよう知らせる。
        if self.delete_in_progress(crate::archive_retention::Kind::Channel, id) {
            return Err(RestoreRefusal::Deleting);
        }
        self.closed_channels.forget();
        // 古いアーカイブを消す設定の、数と名前も数え直す。
        self.prune_preview.forget();
        let Some(mut channel) = self
            .db
            .as_ref()
            .and_then(|db| db.channel(id).ok().flatten())
            .filter(|channel| channel.archived)
        else {
            return Err(RestoreRefusal::Unavailable);
        };
        if self.channels.iter().any(|open| open.id == channel.id) {
            return Err(RestoreRefusal::Unavailable);
        }
        // マスターを戻せないまま開くと新しいマスターを作ってしまうので、削除が終わるまでチャンネルを戻さない。
        if self.cleaning_worktrees.contains(&channel.master) {
            let name = self.agent_name(&channel.master);
            let text = self.l.t("worktree_cleaning_restore_channel");
            return Err(RestoreRefusal::MasterCleaning(
                text.replace("{name}", &name),
            ));
        }
        let base = channel.name.clone();
        channel.name = (1..)
            .map(|n| {
                if n == 1 {
                    base.clone()
                } else {
                    format!("{base}-{n}")
                }
            })
            .find(|name| !self.channels.iter().any(|open| &open.name == name))
            .unwrap_or_default();
        channel.archived = false;
        channel.updated_at = store::now_secs();
        let members = std::mem::take(&mut channel.members);
        let master = channel.master.clone();
        channel.archive = self.post_archive.clone();
        // 戻すときも、全部を読んだまま、裏の糸で要約を作ってから範囲を縮める（起動時と同じ）。
        if self.post_archive.is_open() {
            self.shrink_wanted.insert(channel.id.clone());
        }
        self.channels.push(channel);
        let index = self.channels.len() - 1;
        for member in members {
            self.restore_agent(&member);
        }
        // チャンネルマスターを戻せなければ、作り直す。
        if !self.channels[index].members.contains(&master) {
            let workspace = self.channels[index]
                .workspace
                .clone()
                .or_else(|| settings_workspace(&self.settings));
            let agent = self.add_agent(workspace, id);
            let key = self.agents[agent].key.clone();
            self.channels[index].master = key.clone();
            self.channels[index].members.insert(0, key);
            self.save_agent(agent);
            self.sync_work_folders(agent);
        } else {
            // 戻した順に並んだメンバーの頭に、チャンネルマスターを置く。
            let members = &mut self.channels[index].members;
            members.retain(|member| member != &master);
            members.insert(0, master);
        }
        self.close_past_plans(index);
        self.save_channel(index);
        Ok(())
    }

    /// チャンネルの、以前のバージョンのプランモードの答えを待っていた計画のカードを閉じた記録にし（`Card::close_past_plan`）、
    /// 閉じたら保存します。カードを出したエージェントには、次の依頼に 1 回だけ、プランモードが無くなったことを添えます。
    pub(crate) fn close_past_plans(&mut self, index: usize) {
        let note = self.l.t("plan_mode_removed");
        let closed = close_past_plans(
            &mut self.channels[index].posts,
            store::now_secs(),
            &note,
            &mut self.plan_mode_notes,
        );
        if closed {
            self.save_channel(index);
        }
    }

    /// エージェント `index` の作業フォルダの言語サーバーを、裏で止めます（アーカイブしたとき。同じ作業フォルダを
    /// 使うほかのエージェントがいれば止めない）。
    pub(crate) fn release_language_servers(&self, index: usize) {
        let Some(workspace) = self.agents[index].workspace.clone() else {
            return;
        };
        self.release_workspace_servers(&workspace, Some(index));
    }

    /// 作業フォルダ `workspace` の言語サーバーを、エージェント `except` のほかに使う人がいなければ裏で止めます
    /// （アーカイブしたとき・作業フォルダを付け替えて前のフォルダを手放したとき）。
    pub(crate) fn release_workspace_servers(&self, workspace: &Path, except: Option<usize>) {
        if self.workspace_shared(workspace, except) {
            return;
        }
        let workspace = workspace.to_path_buf();
        // 一覧からはすぐ外し（このあと頼まれても、止めている物は起こさない）、止めるのは裏で。
        let retired = self.lsp.retire_workspace(&workspace);
        if retired.is_empty() {
            return;
        }
        let manager = self.lsp.clone();
        self.rt.spawn(async move {
            manager.stop_servers(retired).await;
        });
    }

    /// チャンネルを作り、マスター（`master` のエージェント定義から作る）と、`members` の定義と人数のエージェントを入れて、
    /// その位置を返します。`name` と `workspace`、2 つ目以降の作業フォルダ `folders` は、呼ぶ側が確かめた物です。
    pub(crate) fn add_channel(
        &mut self,
        name: String,
        workspace: PathBuf,
        folders: Vec<PathBuf>,
        master: Option<&str>,
        members: &[(String, usize)],
    ) -> usize {
        let mut channel = Channel::new(name, String::new());
        channel.workspace = Some(workspace.clone());
        channel.folders = folders;
        let id = channel.id.clone();
        // チャンネルマスターは、チャンネルの作業フォルダそのもので働く。
        let agent = self.add_agent(Some(workspace.clone()), &id);
        if let Some(template) = master.and_then(|id| self.template(id)).cloned() {
            let name = self.free_name(&template.name, &id);
            self.agents[agent].name = name;
            self.apply_template(agent, &template);
        }
        let key = self.agents[agent].key.clone();
        channel.master = key.clone();
        channel.members = vec![key];
        channel.archive = self.post_archive.clone();
        self.channels.push(channel);
        let index = self.channels.len() - 1;
        // 外部キーのため、チャンネルを先に書く。
        self.save_channel(index);
        self.save_agent(agent);
        // マスターはどのフォルダもそのまま使うので、用意に失敗することは無い。
        self.sync_work_folders(agent);
        for (source, count) in members {
            for _ in 0..*count {
                self.add_member(index, Some(source), None);
            }
        }
        let _ = self.change_settings(|settings| settings.workspace = Some(workspace));
        index
    }

    /// チャンネルを完了として閉じ、そのエージェントも一緒にアーカイブします。エージェントのだれかが動いている間は閉じません。
    /// 閉じたら一覧から外して真を返します（データは残す）。見ていたチャンネルなら、移る先をここで決め、`shown` を移して画面に
    /// 頼みます。
    pub(crate) fn archive_channel(&mut self, index: usize, shown: &mut Shown) -> bool {
        self.closed_channels.forget();
        // 古いアーカイブを消す設定の、数と名前も数え直す。
        self.prune_preview.forget();
        let members: Vec<usize> = self.channels[index]
            .members
            .iter()
            .filter_map(|key| self.agent_index(key))
            .collect();
        if members.iter().any(|&member| self.agents[member].busy) {
            self.refuse(self.l.t("archive_busy"));
            return false;
        }
        // メンバーの並びは、戻すときのために残す。
        self.channels[index].archived = true;
        self.channels[index].updated_at = store::now_secs();
        self.save_channel(index);
        for &member in &members {
            self.put_away(member);
        }
        let id = self.channels[index].id.clone();
        for &member in &members {
            let key = self.agents[member].key.clone();
            self.schedule_auto_cleanup(&key, Some(&id));
        }
        // メンバーの作業フォルダの言語サーバーを止める（1 対 1 のアーカイブと同じ。全員にアーカイブの印を付けてから
        // 見るので、ほかのチャンネルで同じフォルダを使う人がいるときだけ残る）。
        for &member in &members {
            self.release_language_servers(member);
        }
        let viewed = self.shows_closing(&self.channels[index].id, shown);
        self.channels.remove(index);
        if self.channels.is_empty() {
            // 最初の案内に戻り、そこからダイアログで作る。
            shown.conversation = None;
            shown.screen = None;
            shown.place = None;
            self.effects.push(Effect::ChannelsGone);
        } else if viewed {
            self.show_channel(0, shown);
        }
        true
    }

    /// 戻したエージェントを、チャンネルのメンバーの中の、元の位置に置きます。
    pub(crate) fn place_member(&mut self, key: String, position: usize) {
        let Some(index) = self.agent_index(&key) else {
            return;
        };
        let home = &self.agents[index].channel;
        if let Some(channel) = self.channels.iter().position(|open| &open.id == home) {
            let members = &mut self.channels[channel].members;
            members.retain(|member| member != &key);
            members.insert(position.min(members.len()), key);
            self.save_channel(channel);
        }
    }

    /// チャンネル（ID）の、アーカイブしたエージェントの数。
    pub(crate) fn archived_agent_count(&self, channel: &str) -> usize {
        self.archived_agents
            .values()
            .filter(|agent| !agent.departed && agent.channel == channel)
            .count()
    }

    /// 編集のダイアログの中身を、エージェントに写して保存します。
    pub(crate) fn apply_agent_edit(
        &mut self,
        index: usize,
        edited: &StoredTemplate,
    ) -> rusqlite::Result<()> {
        let connection = edited
            .connection_id
            .clone()
            .filter(|id| !id.is_empty())
            .zip(
                edited
                    .model
                    .clone()
                    .filter(|model| !model.trim().is_empty()),
            );
        self.change_agent(index, |agent| {
            agent.name = plain_name(&edited.name);
            agent.icon = edited.icon.as_deref().and_then(Avatar::from_id);
            agent.connection = connection;
            if edited.persona_prompt != agent.persona_prompt {
                // 指示を直したら、定義のファイルから読み直さず、直した指示を使う。
                agent.persona_prompt = edited.persona_prompt.clone();
                agent.persona = None;
            }
            agent.effort = edited.effort.clone();
            agent.context_size = edited.context_size;
        })
    }

    /// エージェントの名前を変えて書きます（使える名前かは呼ぶ側が確かめる）。書けなければ変えずに失敗を返します。
    pub(in crate::core) fn write_agent_name(
        &mut self,
        index: usize,
        name: &str,
    ) -> rusqlite::Result<()> {
        self.change_agent(index, |agent| agent.name = plain_name(name))
    }

    /// `change_agent` と同じ。書けなければ、失敗を知らせます。
    pub(in crate::core) fn change_agent_or_tell(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut Agent),
    ) -> Result<(), Failure> {
        self.change_agent(index, change)
            .map_err(|error| self.fail("agent_save_failed", error))
    }

    /// エージェントの設定を `change` で変え、1 回で書きます。書けなければ設定を元に戻し、失敗を知らせずに返します。
    /// 接続が替わったときの片付けは、書けてから行います（書けなかったのに動いている CLI を閉じないため）。
    pub(in crate::core) fn change_agent(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut Agent),
    ) -> rusqlite::Result<()> {
        let connection = |core: &Self| core.agent_connection(index).map(|(profile, _)| profile.id);
        let used = connection(self);
        let before = AgentConfig::of(&self.agents[index]);
        change(&mut self.agents[index]);
        // 接続の側で続いている会話は、別の接続では続けられない。
        let moved = connection(self) != used;
        if moved {
            self.agents[index].provider_session = None;
        }
        if let Err(error) = self.write_agent(index) {
            before.restore(&mut self.agents[index]);
            return Err(error);
        }
        if self.agents[index].connection != before.connection {
            self.agents[index].forget_model_sizes();
        }
        if self.agents[index].context_size != before.context_size {
            // 決め直した大きさを、次の依頼を待たずに画面と圧縮の目安に使う。
            self.agents[index].context_window = None;
        }
        if moved {
            // 設定は保存できたので、ここでの失敗は知らせるだけにする。
            let _ = self.leave_connection(index);
        }
        Ok(())
    }
}

/// 入力した名前から、前後の空白と先頭の @ を除きます。
fn plain_name(name: &str) -> String {
    name.trim().trim_start_matches('@').to_owned()
}

/// エージェントの設定のうち、変更を書けなかったときに元に戻すもの。
struct AgentConfig {
    name: String,
    icon: Option<Avatar>,
    persona: Option<String>,
    persona_prompt: String,
    connection: Option<(String, String)>,
    workspace: Option<PathBuf>,
    added_folders: Vec<PathBuf>,
    provider_session: Option<runtime::ProviderSession>,
    builtins: crate::provider::Builtins,
    context_size: Option<usize>,
    effort: Option<String>,
}

impl AgentConfig {
    fn of(agent: &Agent) -> Self {
        Self {
            name: agent.name.clone(),
            icon: agent.icon.clone(),
            persona: agent.persona.clone(),
            persona_prompt: agent.persona_prompt.clone(),
            connection: agent.connection.clone(),
            workspace: agent.workspace.clone(),
            added_folders: agent.added_folders.clone(),
            provider_session: agent.provider_session.clone(),
            builtins: agent.builtins,
            context_size: agent.context_size,
            effort: agent.effort.clone(),
        }
    }

    fn restore(self, agent: &mut Agent) {
        agent.name = self.name;
        agent.icon = self.icon;
        agent.persona = self.persona;
        agent.persona_prompt = self.persona_prompt;
        agent.connection = self.connection;
        agent.workspace = self.workspace;
        agent.added_folders = self.added_folders;
        agent.provider_session = self.provider_session;
        agent.builtins = self.builtins;
        agent.context_size = self.context_size;
        agent.effort = self.effort;
    }
}

/// 人の操作でエージェントをアーカイブした理由。トーストの文を分けるためだけに使います。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArchiveCause {
    /// 「アーカイブ」を押した。
    Archive,
    /// 「チャンネルから外す」を押した（中身はアーカイブと同じ）。
    RemoveFromChannel,
    /// Claude アプリ・claude.ai でアーカイブされたので、そろえた（Remote Control）。
    RemoteArchived,
}
