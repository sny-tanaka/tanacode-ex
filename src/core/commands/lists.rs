//! 一覧と受信箱、エディタ、ターミナル、ブラウザからの操作。

use std::{path::PathBuf, sync::PoisonError};

use crate::{
    channel::Member,
    core::{
        ArchiveCause, ArchiveKind, Archived, Core, Effect, Failure, RestoreRefusal, Shown,
        public::FileMarks,
    },
    db::{Db, Hit},
    post_search::{MAX_HITS, Slot},
    review::ReviewComment,
    scm_tree::ScmLayout,
    shared::Kept,
    status::UserStatus,
    store,
};

#[derive(Debug)]
pub(crate) enum ListsCommand {
    /// 「後で見る」の投稿を完了にする（`done` が偽なら、まだの物に戻す）。
    SetSavedDone {
        post: String,
        done: bool,
    },
    /// 投稿を「後で見る」から外す。
    RemoveSaved {
        post: String,
    },
    /// 受信箱に出す、読み込んだ範囲より前の投稿の本文を、別のスレッドで読む（チャンネルと投稿の ID）。
    ReadInboxBodies {
        wanted: Vec<(String, Vec<String>)>,
    },
    /// ユーザーのステータスを変える（取り込み中なら、終わりの時刻も）。
    SetStatus {
        status: UserStatus,
        until: Option<u64>,
    },
    ArchiveAgent {
        agent: String,
        cause: ArchiveCause,
    },
    ArchiveChannel {
        channel: String,
    },
    /// チャンネルのマスターを `agent` に交代する。
    MakeMaster {
        channel: String,
        agent: String,
    },
    /// エージェントの今の設定を、エージェント定義として残す。
    SaveAsTemplate {
        agent: String,
    },
    /// アーカイブの一覧を開く（`None` なら閉じる）。
    ShowArchive(Option<ArchiveKind>),
    /// 開いているアーカイブの一覧を読み直す。
    ReadArchive,
    /// アーカイブの一覧から戻す。
    RestoreAgent {
        agent: String,
    },
    RestoreChannel {
        channel: String,
    },
    /// アーカイブしたエージェントの worktree を片付ける。
    CleanUpWorktree {
        agent: String,
    },
    /// 語 `query` で、チャンネル `channels`（ID）の投稿を探し、結果を `ticket`（回の番号と置く所）に置く。
    SearchPosts {
        query: String,
        channels: Vec<String>,
        author: Option<Member>,
        ticket: (u64, Slot),
    },
    /// ソース管理の変更の見せ方を選ぶ。
    SetScmLayout(ScmLayout),
    /// 次の依頼に添えるコメントを加える。
    AddReviewComment {
        agent: String,
        comment: ReviewComment,
    },
    /// コメントを外す。`position` は、頼んだときの一覧の中の位置。
    RemoveReviewComment {
        agent: String,
        position: usize,
        comment: ReviewComment,
    },
    /// ページで使った 1Password のアイテムを、次からも使うかに答える。
    AnswerCredentialOffer {
        agent: String,
        offer: u64,
        used: bool,
    },
    /// エージェントが作業フォルダ `root` で読み書きしたファイルを、会話から作る。
    ReadFileMarks {
        agent: String,
        root: PathBuf,
    },
}

/// 画面だけができることの依頼。`src/screen_effects/lists.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListsEffect {
    /// エージェントが内蔵ブラウザの操作を頼んだので、選んでいるエージェントならブラウザのタブを出す。
    BrowserAsked { agent: String },
    /// スマホが作業フォルダ `folder` のファイルを変えたので、エディタとエクスプローラーに反映する。
    FilesChanged {
        folder: Option<PathBuf>,
        change: crate::remote_contents::Change,
    },
    /// レビューのコメントを外したことを、「元に戻す」付きのトーストで知らせる。
    ReviewCommentRemoved {
        agent: String,
        comment: ReviewComment,
        position: usize,
    },
}

impl Core {
    pub(super) fn run_lists(
        &mut self,
        command: ListsCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            ListsCommand::SetSavedDone { post, done } => {
                self.set_saved_done(&post, done);
            }
            ListsCommand::RemoveSaved { post } => self.forget_saved_post(&post),
            ListsCommand::ReadInboxBodies { wanted } => self.send_inbox_bodies(wanted),
            ListsCommand::SetStatus { status, until } => {
                self.presence.set(status, until);
                self.sync_status(shown);
            }
            ListsCommand::ArchiveAgent { agent, cause } => {
                if let Some(index) = self.open_agent_index(&agent) {
                    self.archive_with_undo(index, cause, shown);
                }
            }
            ListsCommand::ArchiveChannel { channel } => {
                if let Some(index) = self.channel_index(&channel) {
                    self.archive_channel_with_undo(index, shown);
                }
            }
            ListsCommand::MakeMaster { channel, agent } => {
                let places = (self.channel_index(&channel), self.open_agent_index(&agent));
                if let (Some(channel), Some(agent)) = places {
                    self.make_master_with_undo(channel, agent);
                }
            }
            ListsCommand::SaveAsTemplate { agent } => {
                if let Some(index) = self.open_agent_index(&agent) {
                    self.save_as_template(index);
                }
            }
            ListsCommand::ShowArchive(kind) => {
                let list = kind.map(|kind| self.load_archive(kind));
                self.archive_list = Kept::new(list);
            }
            ListsCommand::ReadArchive => self.read_archive_list(),
            // 断られたときも読み直す。画面は、一覧が新しくなるまで同じ行を押せないようにしている。
            ListsCommand::RestoreAgent { agent } => {
                self.restore_agent(&agent);
                self.read_archive_list();
            }
            ListsCommand::RestoreChannel { channel } => {
                if self.restore_channel(&channel) == Err(RestoreRefusal::Deleting) {
                    self.warn(self.l.t("archive_restore_deleting"));
                }
                self.read_archive_list();
            }
            ListsCommand::CleanUpWorktree { agent } => {
                self.cleanup_worktree(&agent, None);
                self.read_archive_list();
            }
            ListsCommand::SearchPosts {
                query,
                channels,
                author,
                ticket,
            } => self.search_posts(query, channels, author, ticket),
            ListsCommand::SetScmLayout(layout) => {
                if self.settings.scm_layout != Some(layout) {
                    self.settings.scm_layout = Some(layout);
                    return self.save_settings();
                }
            }
            ListsCommand::AddReviewComment { agent, comment } => {
                if self.agent_index(&agent).is_some() {
                    self.review_comments.entry(agent).or_default().push(comment);
                }
            }
            ListsCommand::RemoveReviewComment {
                agent,
                position,
                comment,
            } => self.remove_review_comment(agent, position, comment),
            ListsCommand::AnswerCredentialOffer { agent, offer, used } => {
                let Some(link) = self.browsers.answer_offer(&agent, offer, used) else {
                    return Ok(());
                };
                let mut links = self.settings.credential_links.clone();
                links.push(link);
                self.settings.credential_links = crate::onepassword::clean_links(links);
                self.browsers
                    .set_credential_links(&self.settings.credential_links);
                return self.save_settings();
            }
            ListsCommand::ReadFileMarks { agent, root } => {
                if let Some(index) = self.agent_index(&agent) {
                    let history = &self.agents[index].history;
                    let files = crate::context_view::files(history, &root);
                    let of = Some((agent, history.rev(), root));
                    self.file_marks = Kept::new(FileMarks { of, files });
                }
            }
        }
        Ok(())
    }

    /// 検索の結果の投稿を、検索の後に削除したか（`crate::post_search::hit_deleted`）。
    pub(in crate::core) fn search_hit_deleted(&self, hit: &Hit) -> bool {
        crate::post_search::hit_deleted(&self.channels, &self.deleted_far, hit)
    }

    /// コメントを外します。一覧はスマホでも変わるので、位置だけでなく中身も同じ物を外し、もう無ければ何もしません。
    fn remove_review_comment(&mut self, agent: String, position: usize, comment: ReviewComment) {
        let Some(list) = self.review_comments.get(&agent) else {
            return;
        };
        let position = if list.get(position) == Some(&comment) {
            position
        } else if let Some(moved) = list.iter().position(|one| *one == comment) {
            moved
        } else {
            return;
        };
        if let Some(list) = self.review_comments.get_mut(&agent) {
            list.remove(position);
        }
        self.effects
            .push(Effect::Lists(ListsEffect::ReviewCommentRemoved {
                agent,
                comment,
                position,
            }));
    }

    /// 語 `query` で、チャンネル `channels`（ID）の投稿を探し始めます（Mac の「検索」のタブと、スマホの検索で同じ）。
    pub(in crate::core) fn search_posts(
        &mut self,
        query: String,
        channels: Vec<String>,
        author: Option<Member>,
        (generation, slot): (u64, Slot),
    ) {
        let put = move |hits| {
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some((generation, hits));
            crate::wake::wake();
        };
        let Some(db) = &self.db else {
            return put(Vec::new());
        };
        if let Some(path) = db.file_path() {
            // ふつうは、データベースのファイルを読むだけの接続で、別のスレッドで探す。
            std::thread::spawn(move || {
                let hits = Db::open_reader(&path)
                    .and_then(|db| db.search(&query, &channels, author.as_ref(), MAX_HITS));
                put(hits.unwrap_or_default());
            });
            return;
        }
        // ファイルの無いデータベース（メモリの上。テストとスクリーンショット）は、その場で探す。
        match db.search(&query, &channels, author.as_ref(), MAX_HITS) {
            Ok(hits) => put(hits),
            Err(error) => {
                put(Vec::new());
                self.fail("post_search_failed", error);
            }
        }
    }

    /// 作業フォルダの無いチャンネルに、マスターのフォルダを決めておきます（以前のバージョンのデータ。起動時に 1 度）。
    pub(crate) fn pin_channel_folders(&mut self) {
        for index in 0..self.channels.len() {
            if self.channels[index].workspace.is_some() {
                continue;
            }
            let master = self.agent_index(&self.channels[index].master);
            let folder = master.and_then(|master| self.agents[master].workspace.clone());
            if folder.is_some() {
                self.channels[index].workspace = folder;
                self.save_channel(index);
            }
        }
    }

    /// アーカイブしていないエージェント（ID）の位置。
    fn open_agent_index(&self, key: &str) -> Option<usize> {
        self.agent_index(key)
            .filter(|&index| !self.agents[index].archived)
    }

    /// 開いているアーカイブの一覧を読み直します。
    fn read_archive_list(&mut self) {
        let Some((kind, _)) = &*self.archive_list else {
            return;
        };
        let list = self.load_archive(kind.clone());
        self.archive_list = Kept::new(Some(list));
    }

    /// アーカイブの一覧を読みます。読めなければ知らせ、0 件とはせずに、開いている同じ一覧の前の中身を残します。
    fn load_archive(&mut self, kind: ArchiveKind) -> (ArchiveKind, Archived) {
        let list = match self.read_archived(&kind) {
            Ok(list) => list,
            Err(error) => {
                self.fail("archive_read_failed", error);
                let shown = self.archive_list.as_ref().as_ref();
                let shown = shown.filter(|(shown, _)| *shown == kind);
                let before = match (shown, &kind) {
                    (Some((_, list)), _) => list.clone(),
                    // 左の列の数のために、前に読めた物。
                    (None, ArchiveKind::Channels) => Archived::of_channels(&self.closed_channels()),
                    (None, ArchiveKind::Agents(_)) => Archived::default(),
                };
                Archived {
                    failed: true,
                    ..before
                }
            }
        };
        (kind, list)
    }

    /// 「後で見る」の投稿を完了にするか、まだの物に戻します（知らせる時刻は残る）。もう外れていれば何もせず、偽を返します。
    pub(in crate::core) fn set_saved_done(&mut self, post: &str, done: bool) -> bool {
        let Some(channel) = self.saved.get(post).map(|item| item.channel.clone()) else {
            return false;
        };
        let now = store::now_secs();
        if done {
            self.saved.done(post, now);
        } else {
            self.saved.save(post, &channel, now);
        }
        self.save_saved();
        true
    }
}
