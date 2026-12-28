//! 一覧と受信箱、エディタ、ターミナル、ブラウザ（段階 5 の A）が使う、公開する項目。

use super::{AgentHead, Public};
use crate::{
    app_update::Updater,
    browser::Browsers,
    channel::{Channel, Member},
    context_view::Knowledge,
    core::{
        Agent, ArchiveKind, Archived, ChatItem, Core, MAX_TITLE_CHARS, MasterSwapBlock, Preparing,
        TurnKind, first_line, permission_summary, permission_title_key,
    },
    l10n::L10n,
    permission::PermissionDetail,
    provider::LiveSlot,
    remote_browser::Mirrored,
    review::ReviewComment,
    saved::Saved,
    terminal::Place,
    tools::truncate_chars,
    work_folder::{self, WorkFolder},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

public_part! {
    ListsPublic {
        /// 後で見る投稿。
        saved: Arc<Saved> = kept(saved),
        /// アーカイブしたチャンネル（アーカイブした時刻、ID、名前）。
        closed_channels: Arc<Vec<(u64, String, String)>> = with {
            make: Core::closed_channels,
            same: |old: &Arc<_>, core: &Core| Arc::ptr_eq(old, &core.closed_channels())
        },
        /// `closed_channels` を、まだ一度も読めていないか。
        closed_unread: bool = with {
            make: Core::closed_channels_unread,
            same: |old: &bool, core: &Core| *old == core.closed_channels_unread()
        },
        /// `closed_channels` を読めず、読み直しを待っているか。
        closed_failed: bool = with {
            make: Core::closed_channels_failed,
            same: |old: &bool, core: &Core| *old == core.closed_channels_failed()
        },
        /// 開いているアーカイブの一覧と、その中身。
        archive_list: Arc<Option<(ArchiveKind, Archived)>> = kept(archive_list),
        /// node_modules を準備している worktree のエージェント（ID）と、その様子。
        preparing_worktrees: Arc<HashSet<String>> = kept(preparing_worktrees),
        preparing_notes: Arc<HashMap<String, Preparing>> = kept(preparing_notes),
        /// 片付けている worktree のエージェント（ID）。
        cleaning_worktrees: Arc<HashSet<String>> = kept(cleaning_worktrees),
        /// エージェント（ID）ごとの、次の依頼に添えるレビューのコメント。
        review_comments: Arc<HashMap<String, Vec<ReviewComment>>> = kept(review_comments),
        /// 投稿の検索の後に削除した、読み込んだ範囲より前の投稿（ID）。
        deleted_far: Arc<HashSet<String>> = kept(deleted_far),
        /// エクスプローラーに出す、エージェントが読み書きしたファイル。
        file_marks: Arc<FileMarks> = kept(file_marks),
        /// アプリの更新。
        updater: Option<Arc<Updater>> = copied(updater),
        /// スマホに映しているブラウザのタブ。
        mirrored: Mirrored = with {
            make: |core: &Core| core.remote_app.mirrored().clone(),
            same: |old: &Mirrored, core: &Core| old == core.remote_app.mirrored()
        },
        /// Claude Code の CLI のバージョン（`claude_version::Watch::known`）。
        claude_version: Option<Option<String>> = with {
            make: |core: &Core| core.claude_version.known().cloned(),
            same: |old: &Option<_>, core: &Core| old.as_ref() == core.claude_version.known()
        },
    }
}

agent_part! {
    ListsAgent {
        copied {
            /// 今の作業の様子。
            current_label: String,
            /// 立ち上げたままの CLI。開いているかは変わり続けるので、描くときにここから読む。
            live: LiveSlot,
            /// 今の依頼の元になった投稿（チャンネルと投稿の ID）。
            origin_post: Option<(String, String)>,
            /// 今の依頼にまとめた、ほかの投稿（ID）。
            origin_bundle: Vec<String>,
            /// 読み書きした（しようとした）、作業フォルダの外のファイル。
            outside_files: Vec<crate::outside_reads::Entry>,
        }
        made {
            waits_only_for_login: bool = Agent::waits_only_for_login,
            waits_only_for_secret: bool = Agent::waits_only_for_secret,
            /// 依頼の作業をしている（圧縮などではない）。
            works: bool = |agent| agent.busy && agent.turn == TurnKind::Work,
            /// 会話の履歴を入れ替えた回数。
            history_rev: u64 = |agent| agent.history.rev(),
            /// 投稿ではない、今の依頼の題。
            run_title: Option<String> = run_title,
            /// 会話で人の答えを待っている物。
            awaits: Option<AwaitText> = AwaitText::of,
        }
        live {
        }
    }
}

/// 会話から作った、エージェントが読み書きしたファイル（`context_view::files`）。会話の全体を見て作るので、画面が
/// 出しているエージェントの分だけを、頼まれたときに作ります。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FileMarks {
    /// エージェントの ID、会話の履歴を入れ替えた回数（`ListsAgent::history_rev`）、作業フォルダ。
    pub of: Option<(String, u64, PathBuf)>,
    pub files: HashMap<PathBuf, Knowledge>,
}

fn run_title(agent: &Agent) -> Option<String> {
    match agent.items.get(agent.run_item?)? {
        ChatItem::User(text) | ChatItem::Mention { text, .. } => {
            Some(truncate_chars(first_line(text), MAX_TITLE_CHARS))
        }
        _ => None,
    }
}

/// エージェントが人に待っている物の要約（受信箱の行の本文）。文言は、出すときの言語で作ります。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AwaitText {
    /// そのまま出す文（説明、質問、MCP の質問）。
    Text(String),
    /// 説明の無い許可。
    Permission(PermissionDetail),
    /// ログインを待つサーバー。
    Login(String),
    /// キーを待つサーバー。
    Secret(String),
    /// ブラウザでの操作。依頼の文は、出すときに内蔵ブラウザから読む。
    Browser,
}

impl AwaitText {
    /// 許可は説明か対象（コマンド・パスなど）、質問は最初の問い、MCP の質問は文、ログインとキーはサーバーの名前。
    /// 見る順は、会話の下に出すカードの順（許可 → 質問 → MCP の質問 → ログイン → キー → ブラウザ）。
    pub(in crate::core) fn of(agent: &Agent) -> Option<Self> {
        if !agent.waits_for_human() {
            return None;
        }
        if let Some(pending) = (agent.pending_permission.as_ref()).filter(|held| !held.to_master) {
            return Some(match &pending.description {
                Some(description) => Self::Text(description.clone()),
                None => Self::Permission(pending.detail.clone()),
            });
        }
        let question = agent.pending_question.as_ref();
        if let Some(question) = question.and_then(|pending| pending.request.questions.first()) {
            return Some(Self::Text(question.question.clone()));
        }
        if let Some(pending) = &agent.pending_elicitation {
            return Some(Self::Text(pending.request.message.clone()));
        }
        if let Some(server) = agent.login_cards.first() {
            return Some(Self::Login(server.clone()));
        }
        if let Some(card) = agent.secret_cards.first() {
            return Some(Self::Secret(card.server.clone()));
        }
        Some(Self::Browser)
    }

    /// 画面に出す文。`agent` は、待っているエージェントの ID。
    pub(in crate::core) fn text(&self, l: &L10n, browsers: &Browsers, agent: &str) -> String {
        match self {
            Self::Text(text) => text.clone(),
            // 知らせの要約（`permission_summary`）と同じ決まった名前にする。ただしコマンドは全文を出さず、名前だけにする
            // （ターミナルへ打つ文字は、`permission_summary` でも名前だけ）。
            Self::Permission(detail @ PermissionDetail::Command { .. }) => {
                l.t(permission_title_key(detail))
            }
            Self::Permission(detail) => permission_summary(detail, l),
            Self::Login(server) => l.t("inbox_await_login").replace("{server}", server),
            Self::Secret(server) => l.t("inbox_await_secret").replace("{server}", server),
            // 依頼の文が取れない（ブラウザの側で終わった直後など）か空なら、種類に合った決まった文にする（空の行にしない）。
            Self::Browser => browsers
                .ask(agent)
                .map(|ask| ask.message)
                .filter(|message| !message.trim().is_empty())
                .unwrap_or_else(|| l.t("inbox_await_browser")),
        }
    }
}

/// 内蔵ブラウザのタブの持ち主。チャンネルのメンバーと、最後にチャンネルのユーザー。`live` は、アーカイブしていないか。
fn browser_owners(channel: &Channel, live: impl Fn(&str) -> bool) -> Vec<(String, Member)> {
    let members = channel.members.iter().filter(|key| live(key));
    members
        .map(|key| (key.clone(), Member::Agent(key.clone())))
        .chain([(format!("channel:{}", channel.id), Member::User)])
        .collect()
}

/// 新しいターミナルを開ける場所。チャンネルの作業フォルダと、別のフォルダを持つメンバー（名前、作業フォルダ、2 つ目以降の
/// 作業フォルダ）。
fn terminal_places<'a>(
    l: &L10n,
    channel: &Channel,
    members: impl Iterator<Item = (&'a str, Option<&'a PathBuf>, &'a [WorkFolder])>,
) -> Vec<Place> {
    let folder = channel.workspace.clone().unwrap_or_else(home);
    let mut places = vec![Place {
        tag: None,
        label: l.t("terminal_in_channel").replace("{name}", &channel.name),
        cwd: folder.clone(),
    }];
    let all: Vec<&Path> = std::iter::once(&folder)
        .chain(&channel.folders)
        .map(PathBuf::as_path)
        .collect();
    let in_folder = |name: &str, source: &Path| {
        l.t("terminal_in_folder")
            .replace("{name}", name)
            .replace("{folder}", &work_folder::label(source, &all))
    };
    for more in &channel.folders {
        places.push(Place {
            tag: Some(work_folder::label(more, &all)),
            label: in_folder(&format!("#{}", channel.name), more),
            cwd: more.clone(),
        });
    }
    for (name, workspace, others) in members {
        // チャンネルの作業フォルダと同じフォルダ（worktree を持たないマスターなど）は並べない。
        if let Some(workspace) = workspace.filter(|workspace| **workspace != folder) {
            let name = format!("@{name}");
            places.push(Place {
                label: l.t("terminal_in_agent").replace("{name}", &name),
                tag: Some(name),
                cwd: workspace.clone(),
            });
        }
        // 専用の worktree だけを並べる（フォルダそのもので働くなら、上のチャンネルの行と同じ）。
        for other in others {
            if other.active && other.path != other.source {
                let name = format!("@{name}");
                places.push(Place {
                    label: in_folder(&name, &other.source),
                    tag: Some(name),
                    cwd: other.path.clone(),
                });
            }
        }
    }
    places
}

/// チャンネルに属さないエージェントが、新しいターミナルを開く場所。
fn own_place(l: &L10n, workspace: Option<&PathBuf>) -> Place {
    Place {
        tag: None,
        label: l.t("terminal_new"),
        cwd: workspace.cloned().unwrap_or_else(home),
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// マスターを交代できるか。交代の相手にならなければ `None`。`target` は、相手の ID、チャンネル、アーカイブしたか。`busy` は、
/// 相手か今のマスターが作業中か。
pub(in crate::core) fn master_swap_check(
    channel: &Channel,
    (key, home, archived): (&String, &String, bool),
    busy: bool,
    preparing: bool,
) -> Option<Result<(), MasterSwapBlock>> {
    if channel.archived
        || archived
        || *home != channel.id
        || channel.master == *key
        || !channel.members.contains(key)
    {
        return None;
    }
    // 走っている作業には、前の役目の指示とツールが残る。どちらかが作業中なら、終わるまで待ってもらう。
    Some(if busy {
        Err(MasterSwapBlock::Busy)
    } else if preparing {
        Err(MasterSwapBlock::Preparing)
    } else {
        Ok(())
    })
}

impl AgentHead {
    /// 人の答えを待っているか（許可、質問、ブラウザでの操作）。
    pub(crate) fn waits_for_human(&self) -> bool {
        self.waits_for_reply || self.browser_ask.is_some()
    }

    /// 今の依頼が、`channel` のスレッド `root` の投稿から始まったか（まとめた投稿のどれかでもよい）。
    pub(crate) fn works_in(&self, channel: &Channel, root: &str) -> bool {
        self.lists.works
            && self.lists.origin_post.as_ref().is_some_and(|(id, post)| {
                *id == channel.id
                    && std::iter::once(post)
                        .chain(&self.lists.origin_bundle)
                        .any(|post| channel.root_of(post).as_deref() == Some(root))
            })
    }
}

impl Core {
    /// 内蔵ブラウザのタブの持ち主（`Public::browser_owners`）。
    pub(crate) fn browser_owners_for(
        &self,
        channel: Option<usize>,
        agent: usize,
    ) -> Vec<(String, Member)> {
        let Some(channel) = channel else {
            let agent = &self.agents[agent];
            return vec![(agent.key.clone(), Member::Agent(agent.key.clone()))];
        };
        browser_owners(&self.channels[channel], |key| self.agent_live(key))
    }

    /// ターミナルの持ち主と、新しく開ける場所（`Public::terminal_places`）。
    pub(crate) fn terminal_places_for(
        &self,
        channel: Option<usize>,
        agent: usize,
    ) -> (String, Vec<Place>) {
        let Some(channel) = channel else {
            let agent = &self.agents[agent];
            let place = own_place(&self.l, agent.workspace.as_ref());
            return (agent.key.clone(), vec![place]);
        };
        let channel = &self.channels[channel];
        let members = channel
            .members
            .iter()
            .filter_map(|key| self.agent_index(key))
            .map(|index| &self.agents[index])
            .filter(|agent| !agent.archived)
            .map(|agent| {
                let others = agent.work_folders.as_slice();
                (agent.name.as_str(), agent.workspace.as_ref(), others)
            });
        let places = terminal_places(&self.l, channel, members);
        (channel.id.clone(), places)
    }
}

impl Public {
    /// エージェント（ID）が、アーカイブも削除もされずにいるか。
    pub(crate) fn agent_live(&self, key: &str) -> bool {
        self.agent(key).is_some_and(|agent| !agent.archived)
    }

    /// 人の答えを待っているエージェント（受信箱の対応待ち）。アーカイブしたエージェントは入れません。
    pub(crate) fn awaiting_agents(&self) -> impl Iterator<Item = &Arc<AgentHead>> {
        self.agents
            .iter()
            .filter(|agent| !agent.archived && agent.waits_for_human())
    }

    /// 受信箱に並べる、エージェントの会話の対応待ち。
    pub(crate) fn agent_awaits(&self) -> Vec<crate::inbox::Item> {
        self.awaiting_agents()
            .filter_map(|agent| {
                let text = agent.lists.awaits.as_ref()?;
                let text = text.text(&self.l, &self.browsers, &agent.key);
                Some(crate::inbox::Item::agent_await(&agent.key, text))
            })
            .collect()
    }

    /// チャンネルのマスターを `agent` に交代できるか（`Core::master_swap_check` と同じ決まり）。
    pub(crate) fn master_swap_check(
        &self,
        channel: &Channel,
        agent: &AgentHead,
    ) -> Option<Result<(), MasterSwapBlock>> {
        master_swap_check(
            channel,
            (&agent.key, &agent.channel, agent.archived),
            agent.busy || self.agent(&channel.master).is_some_and(|old| old.busy),
            self.lists.preparing_worktrees.contains(&agent.key),
        )
    }

    /// 内蔵ブラウザのタブの持ち主。チャンネルが無ければ、エージェント `agent`（ID）だけ。
    pub(crate) fn browser_owners(
        &self,
        channel: Option<&Channel>,
        agent: &str,
    ) -> Vec<(String, Member)> {
        match channel {
            Some(channel) => browser_owners(channel, |key| self.agent_live(key)),
            None => vec![(agent.to_owned(), Member::Agent(agent.to_owned()))],
        }
    }

    /// ターミナルの持ち主（チャンネルかエージェントの ID）と、新しく開ける場所と、並べるエージェント。
    pub(crate) fn terminal_places(
        &self,
        channel: Option<&Channel>,
        agent: &str,
    ) -> (String, Vec<Place>, Vec<&AgentHead>) {
        let Some(channel) = channel else {
            let head = self.agent(agent).map(Arc::as_ref);
            let place = own_place(&self.l, head.and_then(|head| head.workspace.as_ref()));
            return (agent.to_owned(), vec![place], head.into_iter().collect());
        };
        let members = channel.members.iter().filter_map(|key| self.agent(key));
        let members: Vec<&AgentHead> = members
            .filter(|agent| !agent.archived)
            .map(Arc::as_ref)
            .collect();
        let folders = members.iter().map(|agent| {
            let others = agent.work_folders.as_slice();
            (agent.name.as_str(), agent.workspace.as_ref(), others)
        });
        let places = terminal_places(&self.l, channel, folders);
        (channel.id.clone(), places, members)
    }

    /// アーカイブした（チャンネルが残っている）エージェントの数。
    pub(crate) fn archived_agent_count(&self, channel: &str) -> usize {
        self.archived_agents
            .values()
            .filter(|agent| !agent.departed && agent.channel == channel)
            .count()
    }

    /// エージェントの今の作業の題。投稿の依頼なら、そのスレッドの呼び名。
    pub(crate) fn current_work(&self, agent: &AgentHead) -> Option<String> {
        let Some((channel, post)) = &agent.lists.origin_post else {
            return agent.lists.run_title.clone();
        };
        let channel = self.channel(channel)?;
        let root = channel.root_of(post)?;
        self.thread_label(channel, &root, MAX_TITLE_CHARS)
    }
}
