//! 画面から切り離すデータと処理（`docs/core-separation.md`）。
//!
//! - ここでは egui と eframe を使いません。画面に出す物は [`Effect`] で頼みます。
//! - `TanacodeApp` が 1 つだけ持ち、同じ状態を画面側には置きません。
//! - 移したのは設定、データベース、予約のデータです（段階 1）。チャンネルとエージェントはまだ画面側にあるので、
//!   必要な値は引数で受け取ります。

mod clock;
mod schedule;
mod settings;
mod viewing;

pub(crate) use clock::Clock;
pub(crate) use schedule::ScheduleChange;
pub(crate) use viewing::Viewing;

use crate::{
    db::Db,
    memo::MemoStore,
    scheduled::{Message, Origin, Scheduled, ScheduledPost},
    settings::Settings,
    status::{Presence, UserStatus},
    store::StoredTemplate,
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
        } = stored;
        let dir = data_dir.as_deref();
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
        let failure = Failure {
            key: "save_failed",
            detail: error.to_string(),
        };
        self.effects.push(Effect::Failure(failure.clone()));
        failure
    }
}

#[cfg(test)]
mod tests;
