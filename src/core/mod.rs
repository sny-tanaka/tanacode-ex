//! 画面から切り離すデータと処理（`docs/core-separation.md`）。
//!
//! - ここでは egui と eframe を使いません。画面に出す物は [`Effect`] で頼みます。
//! - `TanacodeApp` が 1 つだけ持ち、同じ状態を画面側には置きません。
//! - 移したのは設定、データベース、予約のデータ（段階 1）と、チャンネルと投稿（段階 2 の途中）です。エージェントと、
//!   開いている場所はまだ画面側にあるので、必要な値は引数で受け取ります。

mod clock;
mod posts;
mod schedule;
mod settings;
mod viewing;

pub(crate) use clock::{Clock, SYNC_TICK};
pub(crate) use posts::{AddedPost, PostChangeError, PostImages, PrefixEdit};
pub(crate) use schedule::ScheduleChange;
pub(crate) use viewing::{ViewedPlace, Viewing};

use crate::{
    channel::{Channel, PostArchive},
    db::{self, Db},
    memo::MemoStore,
    post_window::Worker,
    runtime::PostsRead,
    saved::Saved,
    scheduled::{Message, Origin, Scheduled, ScheduledPost},
    settings::Settings,
    status::{Presence, UserStatus},
    store::StoredTemplate,
    thread_name::ThreadNames,
    workflow::WorkflowStore,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

/// Mac の画面とスマホのどちらからでも頼める操作。
#[derive(Debug)]
pub(crate) enum Command {
    /// エージェント定義を保存する（同じ ID なら置き換える）。
    SaveTemplate(Box<StoredTemplate>),
    DeleteTemplate {
        id: String,
    },
    /// 予約したメッセージを、時刻を待たずに送る。
    SendScheduled {
        id: String,
    },
    /// 予約した投稿を、時刻を待たずに投稿する。
    SendScheduledPost {
        id: String,
    },
}

/// 画面だけができることの依頼。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// 失敗をトーストで知らせる。
    Failure(Failure),
}

/// 失敗の内容。文にするのは、画面の言語を知っている側です。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    /// 何に失敗したか（文言の ID）。
    pub key: &'static str,
    /// エラーの内容。
    pub detail: String,
}

/// 起動時に開いた保存先と、読み込んだデータ。
pub(crate) struct Stored {
    pub db: Option<Db>,
    pub data_dir: Option<PathBuf>,
    pub settings: Settings,
    pub templates: Vec<StoredTemplate>,
    pub memo: MemoStore,
    pub workflows: WorkflowStore,
    pub scheduled: Scheduled,
    /// 開いているチャンネル。投稿は DB と同じ（まだ書いていない変更は無い）。
    pub channels: Vec<Channel>,
    pub saved: Saved,
    pub thread_names: ThreadNames,
    pub post_archive: PostArchive,
}

pub(crate) struct Core {
    /// エージェントとチャンネルの保存先（SQLite）。`None` なら保存しません（テストなど）。
    pub db: Option<Db>,
    /// データ領域（消したチャンネルの画像とアバターのファイルを消すのに使う）。無ければファイルは消さない。
    pub data_dir: Option<PathBuf>,
    pub settings: Settings,
    /// 既定のモデル（既定の接続は `settings.provider`）。
    pub model: String,
    /// エージェント定義（どのチャンネルでも使える）。
    pub templates: Vec<StoredTemplate>,
    /// エージェントのメモ（データベースと同じファイルを別の接続で開いたもの）。
    pub memo: MemoStore,
    /// ワークフローの実行の保存先。
    pub workflows: WorkflowStore,
    /// 人のステータス（アクティブ・取り込み中・離席）。エージェントのループと共有します。
    pub presence: Presence,
    /// 前に見たステータス。変わったら、報告を頼むかを決めます。
    pub last_status: UserStatus,
    /// 取り込んだアイコンの画像の保存先。
    pub avatars_dir: Option<PathBuf>,
    /// 自作のスタンプの画像の保存先。
    pub stamps_dir: Option<PathBuf>,
    /// 投稿に添えた画像の保存先（`post_images/`）。
    pub post_images_dir: Option<PathBuf>,
    /// 予約したメッセージ（人のものと、エージェントが自分に入れたもの）。
    pub scheduled: Scheduled,
    /// 予約を最後に見回った時刻（秒）。
    pub schedule_checked: u64,
    /// 予約で起こす依頼を始められず、理由を会話に出した、エージェント（ID）と理由（文言の ID）の組。理由ごとに 1 回
    /// 出し、始められたらそのエージェントの組を外します（`note_start_refused`）。
    pub schedule_refused: HashSet<(String, &'static str)>,
    /// 画面に出す予約（保存先を書き換えた回数と、全員の分）。毎フレーム読まないよう取っておきます。
    pub schedule_cache: (u64, Vec<Message>),
    /// 画面に出す予約した投稿（保存先を書き換えた回数と、全チャンネルの分）。
    pub schedule_post_cache: (u64, Vec<ScheduledPost>),
    /// エージェントが自分で予約した起こしの、予約したときのきっかけの投稿（予約の ID ごと）。
    /// 起きた作業のカードを、そのスレッドに出すのに使います。保存はしません。
    pub wakeup_origins: HashMap<String, Origin>,
    /// `wakeup_origins` を最後に合わせたときの、予約を書き換えた回数。
    wakeup_revision: u64,
    /// 利用枠からの再開の予約（ID）の、並べる元の時刻と止まった順（`arrange_usage_resumes`）。保存しません。
    usage_resume_bases: HashMap<String, (u64, u64)>,
    usage_resume_seq: u64,
    /// 開いている（アーカイブしていない）チャンネル。
    pub channels: Vec<Channel>,
    /// 後で見る投稿（`crate::saved`。受信箱の「後で」に並べ、時刻が来たら知らせる）。
    pub saved: Saved,
    /// 人がスレッドに付けた名前（`crate::thread_name`。場所の名前・スレッドの見出し・スレッドの行・⌘K に出す）。
    pub thread_names: ThreadNames,
    /// メモリに持っていない投稿を読む接続。作成・復元したチャンネルにも付ける（`Channel::archive`）。
    pub post_archive: PostArchive,
    /// チャンネルごとの、最後に保存した（か DB から読んだ）ときの投稿の並びの番号（`channel_counts::Posts::rev`）。違えば
    /// まだ書いていない変更があるので、DB から投稿を読む前に書く（`flush_posts`）。
    pub saved_posts: HashMap<String, u64>,
    /// DB から投稿を読む前に書けなかったチャンネル（の ID）。書けなかった知らせを重ねない（`flush_posts`）。
    pub unflushed: HashSet<String>,
    /// 書けなかったチャンネルを、範囲の読み込みの前にもう一度書いてみてよい時刻。ほかのチャンネルの保存が書けたら今に、
    /// 書けなかったら `SYNC_TICK` 後にする（`flushed_for_window`）。
    pub unflushed_retry: HashMap<String, std::time::Instant>,
    /// 古いアーカイブとして削除したチャンネル（ID）。保存で作り直さないよう覚えておく。
    pub deleted_channels: HashSet<String>,
    /// DB を読めない・書けないので付けられなかった既読（エージェントの保存用 ID と投稿）。
    pub seen_unsaved: Vec<(String, PostsRead)>,
    /// そのあとで DB に書けた（`db_written`）。次の `handle_events` で `seen_unsaved` を付け直す。
    pub seen_retry: bool,
    /// 「もう一度依頼」で始められなかった理由（投稿とエージェントの ID ごと）。投稿の下のボタンの後ろに出す。
    pub ask_refusals: HashMap<(String, String), String>,
    /// メモリに持つ範囲より前の投稿を直すたびに進む通し番号。
    pub edit_seq: u64,
    /// この起動で削除した、メモリに持つ範囲より前の投稿の ID（検索の結果から外すため。毎フレーム DB を読まない）。
    pub deleted_far: HashSet<String>,
    /// 投稿の範囲を広げる読み込みと、範囲より前の要約の作り直しを行うスレッド（`post_window`）。
    pub window: Worker,
    /// 範囲より前の投稿を読む依頼を待っている間の、範囲より前の変更（答えを受け取るときに差し替える）。
    pub prefix_edits: Vec<PrefixEdit>,
    /// 画面がウィンドウと投稿の一覧について伝えた、見ている状態。
    pub viewing: Viewing,
    /// 画面が動いていない間も進む時計。
    pub clock: Clock,
    /// 画面がまだ受け取っていない依頼。
    effects: Vec<Effect>,
}

/// 専用のスレッドへ移せること（段階 6）を、コンパイル時に確かめます。
const _: fn() = || {
    fn sendable<T: Send>() {}
    sendable::<Core>();
};

impl Core {
    pub(crate) fn new(stored: Stored) -> Self {
        let Stored {
            db,
            data_dir,
            settings,
            templates,
            memo,
            workflows,
            scheduled,
            channels,
            saved,
            thread_names,
            post_archive,
        } = stored;
        let dir = data_dir.as_deref();
        let window = Worker::new(dir.filter(|_| db.is_some()).map(db::path_in));
        let saved_posts = channels
            .iter()
            .map(|channel| (channel.id.clone(), channel.posts.rev()))
            .collect();
        Self {
            avatars_dir: dir.map(crate::image_dirs::avatars),
            stamps_dir: dir.map(crate::image_dirs::stamps),
            post_images_dir: dir.map(crate::post_image::dir_in),
            db,
            data_dir,
            model: settings.model.clone().unwrap_or_default(),
            settings,
            templates,
            memo,
            workflows,
            presence: Presence::default(),
            last_status: UserStatus::Active,
            scheduled,
            schedule_checked: 0,
            schedule_refused: HashSet::new(),
            schedule_cache: (u64::MAX, Vec::new()),
            schedule_post_cache: (u64::MAX, Vec::new()),
            wakeup_origins: HashMap::new(),
            wakeup_revision: u64::MAX,
            usage_resume_bases: HashMap::new(),
            usage_resume_seq: 0,
            channels,
            saved,
            thread_names,
            post_archive,
            saved_posts,
            unflushed: HashSet::new(),
            unflushed_retry: HashMap::new(),
            deleted_channels: HashSet::new(),
            seen_unsaved: Vec::new(),
            seen_retry: false,
            ask_refusals: HashMap::new(),
            edit_seq: 0,
            deleted_far: HashSet::new(),
            window,
            prefix_edits: Vec::new(),
            viewing: Viewing::default(),
            clock: Clock::default(),
            effects: Vec::new(),
        }
    }

    /// 操作を行います。失敗は [`Effect`] でも知らせます。
    pub(crate) fn run(&mut self, command: Command) -> Result<(), Failure> {
        match command {
            Command::SaveTemplate(template) => self.save_template(*template),
            Command::DeleteTemplate { id } => self.delete_template(&id),
            Command::SendScheduled { id } => {
                self.scheduled.send_now(&id);
                self.schedule_checked = 0;
                Ok(())
            }
            Command::SendScheduledPost { id } => {
                self.scheduled.send_post_now(&id);
                self.schedule_checked = 0;
                Ok(())
            }
        }
    }

    /// たまっている依頼を、頼んだ順に取り出します。
    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// 書き込みに失敗したことを画面に頼んで知らせ、呼び出し元にも返します。
    fn save_failed(&mut self, error: impl std::fmt::Display) -> Failure {
        self.fail("save_failed", error)
    }

    /// 失敗を画面に頼んで知らせ、呼び出し元にも返します。`key` は、何に失敗したか（文言の ID）。
    fn fail(&mut self, key: &'static str, error: impl std::fmt::Display) -> Failure {
        let failure = Failure {
            key,
            detail: error.to_string(),
        };
        self.effects.push(Effect::Failure(failure.clone()));
        failure
    }
}

#[cfg(test)]
mod tests;
