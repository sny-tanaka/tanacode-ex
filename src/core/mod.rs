//! 画面から切り離すデータと処理（`docs/core-separation.md`）。
//!
//! - ここでは egui と eframe を使いません。画面に出す物は [`Effect`] で頼みます。
//! - `TanacodeApp` が 1 つだけ持ち、同じ状態を画面側には置きません。
//! - 移したのは設定、データベース、予約のデータ（段階 1）、チャンネルと投稿（段階 2）、エージェントの会話と作業、増減、
//!   worktree（段階 3）、予約、終了、描かずに進める処理の順番（段階 4 の途中）です。開いている場所は画面側にあるので、[`Shown`] などの引数で受け取ります。

mod agent;
mod agent_tools;
mod answers;
mod archive;
mod asks;
mod attached;
mod channels;
mod clock;
mod commands;
mod config;
mod conversations;
mod definitions;
mod delivery;
mod events;
mod exports;
pub(crate) mod flow;
mod folders;
mod imports;
mod late_asks;
mod loaded;
mod local;
mod mcp_wakes;
mod members;
mod notices;
mod online;
mod phone;
mod plugins;
mod posts;
pub(crate) mod public;
mod publish;
mod queue;
mod quit;
mod quotes;
mod remote_control;
mod resumes;
mod schedule;
mod sending;
mod settings;
mod side;
mod start;
mod steering;
mod step;
pub(crate) mod tasks;
mod texts;
pub(crate) mod thread;
mod timers;
mod translations;
pub(crate) mod usage;
mod viewing;
mod window;
mod worktrees;

pub(crate) use agent::{
    Agent, Answered, ArchivedAgent, Asked, CardPost, CardRef, ChatItem, ChatItems, LOADED_AT,
    MentionNotice, NoticeTarget, PendingElicitation, PendingPermission, PendingQuestion, QueueEnd,
    SecretCard, Stall, ToolRow, ToolState, TurnKind, WaitingSkill, WorkflowView, card_description,
    chat_item, entry, folder_name, master_note_text, remote_note, short_tokens, started_in_thread,
};
pub(crate) use agent_tools::AgentAttached;
#[cfg(test)]
pub(crate) use agent_tools::PostSources;
pub(crate) use answers::CardReply;
#[cfg(test)]
pub(crate) use answers::declines;
pub(crate) use archive::{ArchiveKind, Archived, retention_label, retention_lines};
#[cfg(test)]
pub(crate) use archive::{PruneWait, gate_allows_delete};
pub(crate) use asks::{elicitation_id, remote_card_id, this_run};
pub(crate) use attached::{card_line, info_line, path_in, shown_in};
pub(crate) use channels::{ChannelDraft, check_channel_draft, next_channel_name};
pub(crate) use clock::{Clock, SYNC_TICK};
pub(crate) use commands::{
    CLICK_SHIELD_SECS, ChannelsCommand, ChannelsEffect, Command, ConnectionDraft, InputCommand,
    InputEffect, InputPlace, ListsCommand, ListsEffect, NewMember, QuitCommand, Returned,
    ReturnedFiles, ReturnedInput, SaveRefusal, Secret, SettingChange, SettingList, SettingsCommand,
    SettingsEffect, TalkCommand, TalkEffect, UndoAction, UndoCommand, WindowCommand,
};
#[cfg(test)]
pub(crate) use config::RestartReply;
pub(crate) use config::os_locales;
#[cfg(test)]
pub(crate) use conversations::{
    READ_RETRY_FIRST, READ_RETRY_MAX, RELEASE_CONVERSATION_AFTER, read_retry_wait,
};
pub(crate) use definitions::{
    InviteChoice, PersonaImport, agent_settings, blank_template, import_persona, persona_imports,
    template_avatar, template_base_name, template_name_taken,
};
#[cfg(test)]
pub(crate) use delivery::{
    MAX_BUNDLE_CHARS, MAX_BUNDLED_POSTS, UNMENTIONED_NOTE, UNMENTIONED_SEPARATOR,
};
pub(crate) use delivery::{SKILL_HEAD, of_delivery, unmentioned_note};
#[cfg(test)]
pub(crate) use events::answers_without_conversation;
pub(crate) use exports::{ExportDialog, entries_with_notes};
pub(crate) use imports::{PhoneImport, import_folder};
pub(crate) use members::{
    ArchiveCause, Invited, MasterSwapBlock, NamedAgent, RestoreRefusal, later_failure, name_taken,
    settings_workspace,
};
pub(crate) use notices::NOTICE_TEXT_CHARS;
pub(crate) use phone::{PhonePermission, card_id};
#[cfg(test)]
pub(crate) use phone::{
    REMOTE_PUBLISH_GAP, REMOTE_RESYNC_EVERY, remote_permission_id, remote_question_id,
};
#[cfg(test)]
pub(crate) use plugins::{
    CLAUDE_JSON, FolderCheck, MAX_CONCURRENT_LISTS, ProblemKey, find_offer, outcome_text,
};
pub(crate) use plugins::{
    CliError, PendingCommand, PluginFolder, ProblemLevel, RecommendAction, Section, SectionPlace,
    failure_text, plugin_sections, plugin_sections_of, short_folder_name,
};
pub(crate) use posts::{
    AddedPost, PostChangeError, PostImages, PrefixEdit, ThreadSummary, WorkEndRow, work_ends,
};
pub(crate) use public::scheduled_root;
pub(crate) use publish::{
    BODY_PREVIEW_CHARS, Followers, NewPost, PLACE_THREAD_CHARS, body_preview, one_line,
};
#[cfg(test)]
pub(crate) use publish::{PREVIEWS_MADE, post_in_history};
pub(crate) use queue::{QueueHead, ThreadNote, wait_icon};
#[cfg(test)]
pub(crate) use quit::CLEANUP_EXIT_WAIT;
pub(crate) use quit::{QuitAnswer, Unsaved};
pub(crate) use quotes::{People, QuoteView, Rows, for_phone, row_name};
#[cfg(test)]
pub(crate) use resumes::usage_limit_notice;
pub(crate) use schedule::{ScheduleChange, usage_resume_times};
pub(crate) use sending::{
    Attachment, Called, Placed, QUEUE_HEAD, SCHEDULED_HEAD, Written, persona_tools, with_pastes,
};
pub(crate) use settings::{HostsRefusal, StampDraft};
pub(crate) use side::CoreSide;
pub(crate) use start::MAX_TITLE_CHARS;
#[cfg(test)]
pub(crate) use start::{PLAN_MODE_REMOVED_NOTE, SetupBlock, with_plan_mode_note};
#[cfg(test)]
pub(crate) use texts::utc_parts;
pub(crate) use texts::{
    MAX_QUOTE_CHARS, aside_title, closed_quote, command_detail, elicitation_problem,
    failure_reason, first_line, inline_images, is_aside_like, last_reply, local_parts,
    localized_text, mention_candidates, permission_plain, permission_summary, permission_title_key,
    place, post_clock, quotable, sent_files_notice, work_end_words,
};
pub(crate) use thread::{CLOSE_WAIT, LastSave, NotSaved, STOP_WAIT, SaveOrder, Stopped};
pub(crate) use timers::background_news_text;
#[cfg(test)]
pub(crate) use timers::{
    IdleFacts, IdleStep, WALL_CLOCK_CHECK, fit_notice, idle_deadline, idle_step,
};
pub(crate) use viewing::{
    OpenConversations, ReadBottom, Screen, Shown, ShownList, ShownSpot, ViewedPlace, Viewing,
};
#[cfg(test)]
pub(crate) use window::KeptPosts;
pub(crate) use window::{ShownRange, ShownRanges, head_hidden};
use worktrees::{AutoCleanup, KeptWorktree};
#[cfg(test)]
pub(crate) use worktrees::{CleanupOutcome, InUseCheck, PrepareEvent};
pub(crate) use worktrees::{Preparing, WorktreeCleanup, WorktreePrepare};

use crate::{
    archive_retention,
    channel::{Channel, PostArchive},
    db::{self, Db},
    l10n::L10n,
    memo::MemoStore,
    post_window::{HeadJob, Worker},
    runtime::PostsRead,
    saved::Saved,
    scheduled::{Message, Origin, Scheduled, ScheduledPost},
    settings::Settings,
    shared::{Kept, Tracked},
    status::{Presence, UserStatus},
    store::StoredTemplate,
    thread_name::ThreadNames,
    workflow::WorkflowStore,
};
use archive::{ArchiveDeleted, DeleteJob, PreviewCache, PruneGate};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

/// 画面だけができることの依頼。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// 一覧と受信箱、エディタ、ターミナル、ブラウザ。
    Lists(ListsEffect),
    /// チャンネルとスレッド。
    Channels(ChannelsEffect),
    /// 会話を読む側。
    Talk(TalkEffect),
    /// 入力欄から送る側。
    Input(InputEffect),
    /// 設定とダイアログ。
    Settings(SettingsEffect),
    /// 失敗をトーストで知らせる。
    Failure(Failure),
    /// 失敗を、文にしてトーストで知らせる。
    Error(String),
    /// 失敗ではないが、知っておいてほしいことをトーストで知らせる。
    Warning(String),
    /// うまくいったことをトーストで知らせる。
    Success(String),
    /// 注意ではない知らせを、トーストで出す。
    Info(String),
    /// OS の通知を出し、押されたら `target` へ移る。
    OsNotice {
        subtitle: String,
        body: String,
        target: NoticeTarget,
    },
    /// 画面の言葉が変わったので、前の言葉で作った物を捨てる。
    LanguageChanged,
    /// 見ていたエージェントかチャンネルをアーカイブしたので、チャンネル（ID）を出す。`unread` は、移ったときの最初の未読の投稿。
    ChannelShown {
        channel: String,
        unread: Option<String>,
    },
    /// アーカイブしたエージェント（キー）の worktree を消し始めたので、「元に戻す」を閉じる。`channel` は、一緒に
    /// アーカイブしたチャンネル。
    ArchiveUndoExpired {
        agent: String,
        channel: Option<String>,
    },
    /// エージェントをアーカイブしたことを、「元に戻す」付きのトーストで知らせる。`position` は、チャンネルのメンバーの中の
    /// 元の位置。
    AgentArchived {
        agent: String,
        position: Option<usize>,
        cause: ArchiveCause,
        text: String,
    },
    /// 最後のチャンネルをアーカイブしたので、最初の案内を出す。
    ChannelsGone,
    /// チャンネル（ID）をアーカイブしたことを、「元に戻す」付きのトーストで知らせる。`position` は、一覧の中の元の位置。
    ChannelArchived {
        channel: String,
        position: usize,
        text: String,
    },
    /// チャンネル（ID）のマスターを交代したことを、「元に戻す」付きのトーストで知らせる（前のマスターと、交代した相手のキー）。
    MasterSwapped {
        channel: String,
        previous: String,
        replaced_by: String,
        text: String,
    },
    /// 自作のスタンプを隠したことを、「元に戻す」付きのトーストで知らせる。トーストが消えたら、本当に消す。
    StampRemoved { name: String, text: String },
    /// 消すのを待っていたスタンプと同じ名前の物を追加したので、「元に戻す」のトーストを消す。
    StampReplaced(String),
    /// 最初のチャンネル（ID）ができたか、アーカイブを元に戻したので開く。
    ChannelOpened(String),
    /// スマホに出す図を描いて返事をする（描き終わるまでは、まだと返す。スマホが聞き直す）。
    PhoneDiagram {
        source: String,
        answer: crate::remote_app::Answer<serde_json::Value>,
    },
    /// ユーザーの名前を変えたので、名前を決める案内を閉じる。
    UserRenamed,
    /// Mac で取り込んだ会話のエージェントを開く。`from`（頼んだときに見ていた場所）から移っていたら従わない。
    AgentSelected { agent: String, from: ShownSpot },
    /// 既定のブラウザで URL を開く。
    OpenUrl(String),
    /// 待ち合わせが長引いているので、Dock のアイコンで注意を引く。
    Attention,
    /// ウィンドウを閉じる（更新、再起動、終了の待ち合わせが済んだ）。
    CloseWindow,
    /// アーカイブしたチャンネルを削除したので、その中の下書きを捨てる。
    ChannelDeleted(String),
    /// アーカイブの一覧に出す物が変わったので、開いていれば読み直す。
    ArchiveListChanged,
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
    pub rt: tokio::runtime::Runtime,
    pub l: L10n,
    /// 開いているチャンネルに属するエージェント。
    pub agents: Vec<Agent>,
    pub archived_agents: HashMap<String, ArchivedAgent>,
    pub terminals: crate::terminal::Terminals,
    pub browsers: crate::browser::Browsers,
    pub background: crate::background::Background,
}

pub(crate) struct Core {
    /// 非同期の実行環境。エージェントより先に手放し、起動している途中の CLI の仕事を止める（先頭に置く）。
    pub rt: tokio::runtime::Runtime,
    /// エージェントとチャンネルの保存先（SQLite）。`None` なら保存しません（テストなど）。
    pub db: Option<Db>,
    /// データ領域（消したチャンネルの画像とアバターのファイルを消すのに使う）。無ければファイルは消さない。
    pub data_dir: Option<PathBuf>,
    pub settings: Kept<Settings>,
    /// 既定のモデル（既定の接続は `settings.provider`）。
    pub model: String,
    /// エージェント定義（どのチャンネルでも使える）。
    pub templates: Kept<Vec<StoredTemplate>>,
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
    pub schedule_cache: (u64, Arc<Vec<Message>>),
    /// 画面に出す予約した投稿（保存先を書き換えた回数と、全チャンネルの分）。
    pub schedule_post_cache: (u64, Vec<ScheduledPost>),
    /// エージェントが自分で予約した起こしの、予約したときのきっかけの投稿（予約の ID ごと）。
    /// 起きた作業のカードを、そのスレッドに出すのに使います。保存はしません。
    pub wakeup_origins: HashMap<String, Origin>,
    /// チャンネルマスターの答えを待っている確認のカード（保存しない）。
    pub late_cards: Vec<late_asks::LateCard>,
    /// 前に閉じたときマスターの答えを待っていたカードを、取り下げたか。
    pub late_withdrawn: bool,
    /// `wakeup_origins` を最後に合わせたときの、予約を書き換えた回数。
    wakeup_revision: u64,
    /// 利用枠からの再開の予約（ID）の、並べる元の時刻と止まった順（`arrange_usage_resumes`）。保存しません。
    usage_resume_bases: HashMap<String, (u64, u64)>,
    usage_resume_seq: u64,
    /// 開いている（アーカイブしていない）チャンネル。
    pub channels: Tracked<Channel>,
    /// 後で見る投稿（`crate::saved`。受信箱の「後で」に並べ、時刻が来たら知らせる）。
    pub saved: Kept<Saved>,
    /// 人かエージェントがスレッドに付けた名前（`crate::thread_name`。場所の名前・スレッドの見出し・スレッドの行・⌘K に出す）。
    pub thread_names: Kept<ThreadNames>,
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
    /// そのあとで DB に書けた（`db_written`）。次の `Core::step` で `seen_unsaved` を付け直す。
    pub seen_retry: bool,
    /// 「もう一度依頼」で始められなかった理由（投稿とエージェントの ID ごと）。投稿の下のボタンの後ろに出す。
    pub ask_refusals: Kept<HashMap<(String, String), String>>,
    /// メモリに持つ範囲より前の投稿を直すたびに進む通し番号。
    pub edit_seq: u64,
    /// この起動で削除した、メモリに持つ範囲より前の投稿の ID（検索の結果から外すため。毎フレーム DB を読まない）。
    pub deleted_far: Kept<HashSet<String>>,
    /// 投稿の範囲を広げる読み込みと、範囲より前の要約の作り直しを行うスレッド（`post_window`）。
    pub window: Worker,
    /// 範囲より前の投稿を読む依頼を待っている間の、範囲より前の変更（答えを受け取るときに差し替える）。
    pub prefix_edits: Vec<PrefixEdit>,
    /// 範囲に入れたい投稿（チャンネルの ID と全体の位置）。移動する先と、開くスレッドの根。範囲が届いたら外す。
    pub window_wants: Vec<(String, usize)>,
    /// 範囲を広げる待ちの世代（見ていないチャンネルの待ちを外すたびに進む。外した待ちの答えを見分けて捨てる）。
    pub window_generation: u64,
    /// 範囲の先頭の 1 つ前の投稿を読み直せなかったときの、読み直してよくなる時刻（投稿を読む接続の待ちとは別）。
    pub head_retry_at: Option<Instant>,
    /// 範囲の先頭の 1 つ前の投稿を読み直した依頼のうち、答えがまだチャンネル直下に出ない形だった物（同じ依頼を続けない）。
    pub head_settled: Option<HeadJob>,
    /// 範囲を縮めたいチャンネル（起動・アーカイブから戻したとき。全部を持ったまま、別のスレッドで要約を作ってから縮める）。
    pub shrink_wanted: HashSet<String>,
    /// 読み足して範囲が広がったチャンネル（遠い所を捨てるのを、まだ見ていない）。
    pub widened: HashSet<String>,
    /// 遠い所を捨てられるか見たいチャンネル（一番下に戻った・見なくなった・読み足してから `TRIM_AFTER` が経った）。
    pub trim_wanted: HashSet<String>,
    /// 読み足したチャンネルを、時間が経ったので捨てられるか見る時刻（この時刻まで、毎フレーム残りの時間で描き直しを
    /// 頼む。`collect_trims`）。
    pub trim_due: Option<Instant>,
    /// 遠い所を捨てる要約を作れなかった・依頼できなかったチャンネルの、依頼し直してよい時刻（`TRIM_RETRY` 後。見ている・
    /// 見ていないによらず、この時刻より前は依頼しない。読めないまま、描くたびに DB を読み直さないように）。
    pub trim_retry: HashMap<String, Instant>,
    /// 最後の回に、遠い所を捨てる処理が頼んだ一番短い待ち（テストで確かめる）。
    #[cfg(test)]
    pub trim_wait: Option<Duration>,
    /// 受信箱の本文を別のスレッドで読めなかった（続けて読めない間は、知らせを出し直さない）。
    pub inbox_read_failed: bool,
    /// アーカイブしたチャンネルの覚え（`Core::closed_channels`）。
    pub closed_channels: archive::ClosedChannels,
    /// 開いているアーカイブの一覧と、その中身。
    pub archive_list: Kept<Option<(ArchiveKind, Archived)>>,
    /// エクスプローラーに出す、エージェントが読み書きしたファイル（最後に頼まれた分）。
    pub file_marks: Kept<public::FileMarks>,
    /// 古いアーカイブを次に片付ける時刻（画面の時計）。まだ決めていなければ `None`（最初の処理で決める）。
    pub archive_prune_at: Option<f64>,
    /// 古いアーカイブを消す前に、メンバーの worktree を片付けているチャンネル（ID → 待っている片付け）。
    pub pruning: HashMap<(archive_retention::Kind, String), archive::PruneWait>,
    /// 今の片付けで消した数と、残した数（待っている片付けが無くなったら知らせる）。
    pub prune_round: archive_retention::Round,
    /// 最後に知らせた片付けの数（知らせた文ではなく数で確かめられるよう残す）。
    pub last_prune_report: Option<archive_retention::Round>,
    /// 設定の画面に出す、消すものの見通しと、数えた時刻（画面の時計）。`None` なら次に描くときに数え直す。
    pub prune_preview: PreviewCache,
    /// 消すスレッドが、自分の番で判定し直すのに使う今の設定と様子（消している間ずっと渡し直す）。
    pub prune_gate: Arc<Mutex<Option<PruneGate>>>,
    /// 消すスレッドへの送信側（1 本だけ。初めて消すときに起動する）。
    pub delete_jobs: Option<Sender<DeleteJob>>,
    /// 別のスレッドで消している最中のチャンネルとエージェント（ID）。
    pub deleting: HashSet<(archive_retention::Kind, String)>,
    /// 消した結果を受け取るチャネル。
    pub archive_deletes: (Sender<ArchiveDeleted>, Receiver<ArchiveDeleted>),
    /// 画面がウィンドウと投稿の一覧について伝えた、見ている状態。
    pub viewing: Viewing,
    pub l: L10n,
    pub agents: Tracked<Agent>,
    pub next_agent_id: u64,
    /// アーカイブした（チャンネルから抜けた）エージェント。過去の投稿の名前と、名前の重なりに使います。
    pub archived_agents: Kept<HashMap<String, ArchivedAgent>>,
    /// 作業ごとの、元になった人の依頼の記録。
    pub works: crate::work_words::Works,
    /// 最後に会話が必要だった（開いていた・動いていた）時刻（エージェントの `id` ごと）。読んだばかりの会話は無く、次の
    /// 見回りから数え始める（`release_conversations`）。毎回書くので、`Agent` には入れない（全員を比べ直すことになる）。
    pub conversations_needed: HashMap<u64, f64>,
    /// 画面に出している会話（エージェントの ID）。会話の行は、この分だけを画面に公開する。
    pub shown_talks: Vec<String>,
    /// DB から読めなかった会話（エージェントの鍵と、わけ）。見回り（`release_conversations`）とスマホの写しは読み直さず、
    /// スマホには読めなかったことを返す。開き直す（`select_agent`）と読み直す。
    pub failed_reads: HashMap<String, String>,
    /// 始められずに受け箱を止めたエージェント（キー）と、知らせたわけ。毎フレームは試さず、設定が直った・会話を読めた・
    /// 起動し直したときにまた始める（保存しない）。受け箱が空になったら外す。
    pub stalled_inboxes: HashMap<String, Stall>,
    /// 受け箱から無くなった人の依頼（ID）と、そのわけ（スマホからの取り消しに答える。保存しない）。
    pub queue_ends: VecDeque<(String, QueueEnd)>,
    /// 前に閉じたとき残っていたメンションを、まだ始めていない（起動して最初の一回で始めます）。
    pub resume_inbox: bool,
    /// MCP の接続が終わり、待っていた文をまだ送り直していないエージェントの ID。
    pub mcp_connected: Vec<String>,
    /// 最後に保存した下書きが指している画像のファイルの名前（次に保存するとき、指さなくなった物だけを消す）。
    pub draft_images: HashSet<String>,
    /// 下書きを保存する順番。コアを待てないときは、画面が自分で保存する。
    pub draft_order: SaveOrder,
    /// 入力欄に戻した画像の、保存先に残っている写しの名前。画像も下書きに書けたら消す。
    pub returned_images: Vec<String>,
    /// 以前のバージョンのプランモードの、答えを待っていた計画のカードを閉じたエージェント（保存用 ID）。次の依頼に 1 回だけ、
    /// プランモードが無くなったことを添えます（`with_plan_mode_note`）。
    pub plan_mode_notes: HashSet<String>,
    /// エージェントから人へのメンションの知らせ（新しい順）。
    pub notices: Kept<Vec<MentionNotice>>,
    /// 人へのメンションが届いたので、ウィンドウに注意を引く。
    pub attention: bool,
    /// スマホへのプッシュ通知を送る係へ知らせを渡す口（遠隔操作が動いている間だけ）。
    pub push_sender: Option<tokio::sync::mpsc::Sender<crate::remote_push::Notice>>,
    /// テストで、スマホへ渡したプッシュ通知の知らせを確かめるための控え。
    #[cfg(test)]
    pub push_notices: Vec<crate::remote_push::Notice>,
    /// 裏で node_modules を用意している worktree のエージェント（キー）と、その結果を受け取る口。用意が終わるまで、
    /// そのエージェントには指示を送らない（受け箱に取っておく）。
    pub preparing_worktrees: Kept<HashSet<String>>,
    /// 用意している間の様子（エージェントのキー → 一覧の行に出す様子。「… を流しています」など）。用意が終わるまで残す。
    pub preparing_notes: Kept<HashMap<String, Preparing>>,
    /// 用意の順番を待つ worktree（エージェントのキーごとの、元のフォルダと worktree）。
    prepare_queue: HashMap<String, Vec<(PathBuf, PathBuf)>>,
    pub worktree_prepares: (Sender<WorktreePrepare>, Receiver<WorktreePrepare>),
    /// 前に用意の途中で止まった worktree を、起動してから一度だけ調べたか。
    pub checked_interrupted_prepares: bool,
    /// 別のスレッドで片付けている worktree（エージェントのキー）と、その結果を受け取るチャネル（画面を止めないため）。
    pub cleaning_worktrees: Kept<HashSet<String>>,
    pub worktree_cleanups: (Sender<WorktreeCleanup>, Receiver<WorktreeCleanup>),
    /// worktree を片付ける順番。片付ける間だけ持ち、同じリポジトリの git を同時に動かさない。
    worktree_turn: Arc<tokio::sync::Mutex<()>>,
    /// アーカイブしたエージェントの worktree を削除できなかったわけ（鍵ごと）。
    pub cleanup_failures: HashMap<String, String>,
    /// worktree を自動で消す予定（エージェントのキーごと）。
    auto_cleanups: HashMap<String, AutoCleanup>,
    /// 自動では消さずに残し、まだ知らせていない worktree。
    auto_kept: Vec<KeptWorktree>,
    /// 「再起動して更新」を押したとき作業中のエージェントがいたので、区切りで止まるのを待っている。
    pub update_wait: Option<crate::update_wait::UpdateWait>,
    /// 区切りで止まり、アップデートのあとに続けるエージェント（閉じる直前に予約を入れる）。
    pub update_resumes: Vec<String>,
    /// 前に落ちたアプリが残したプロセスを、まだ止めている途中か（`leftover::reaping`。テストで差し替える）。
    pub reaping: fn() -> bool,
    /// アプリが開いたターミナル。エージェントも利用者も同じものを使います。
    pub terminals: crate::terminal::Terminals,
    /// 内蔵ブラウザ（最初にツールを使ったときに起動します）。
    pub browsers: crate::browser::Browsers,
    /// 裏で動かしているコマンド。
    pub background: crate::background::Background,
    /// エージェントごとのウォークスルー。
    pub walkthroughs: crate::walkthrough::Walkthroughs,
    /// 会話と投稿の訳文。描きながら頼むので、読むだけの所からも変えられるようにする。
    pub translations: crate::shared::Shared<crate::translate::Translations>,
    /// 読めなかったプラグインと、CLI への依頼。
    pub plugins: plugins::Plugins,
    /// 投稿の本文と、付いたファイルのパスが実在するかの覚え。描きながら頼むので、読むだけの所からも変えられるようにする。
    pub post_files: crate::shared::Shared<crate::post_files::Store>,
    /// 保存先のファイルの、画面に出す中身（名前ごと。初めて出すときに調べる）。
    pub attached_shown: crate::shared::Shared<HashMap<String, crate::post_file::Shown>>,
    /// 停止を押して、終わるのを待っているバックグラウンドのコマンドの ID。
    pub task_stopping: HashSet<String>,
    /// スマホの待ち受け（API サーバー）とのやり取り。
    pub remote_app: crate::remote_app::AppSide,
    /// スマホに公開するために作っておいた内容と、公開の状態。
    pub phone: phone::Phone,
    /// 既存の会話の取り込み。
    pub imports: imports::Imports,
    /// エージェントごとの、次の依頼に添えるレビューのコメント。Mac のエディタとスマホの両方で付けます。
    pub review_comments: Kept<HashMap<String, Vec<crate::review::ReviewComment>>>,
    /// 言語サーバー（エージェントが分け合う。ふだんは `lsp::LspManager::shared`。テストで差し替える）。
    pub lsp: Arc<crate::lsp::LspManager>,
    /// 設定ファイルを探す場所（テストのビルドでは、どこも指さない）。
    pub claude_settings_roots: crate::claude_settings::Roots,
    /// 「フォルダの外」の一覧に載せない一時フォルダ（`outside_reads::temp_dirs`。テストは一時フォルダの中のファイルで
    /// 確かめるので、空に差し替える）。
    pub outside_temp_dirs: Vec<PathBuf>,
    /// 削除を待っている（まだ元に戻せる）自作のスタンプの名前。「元に戻す」と期限は、画面のトーストが伝える。
    pub removing_stamps: Vec<String>,
    /// 終了の途中の様子。
    pub quit: quit::Quit,
    /// 終わってから新しいバージョンに入れ替える（引数は、入れ替えた後に起動し直すか）。テストでは差し替える。
    pub upgrader: fn(&crate::app_update::Updater, bool) -> bool,
    /// 終わってから同じアプリを開き直す（入れ替えずに起動し直すとき）。テストでは本物を起動しないよう差し替える。
    pub relauncher: fn() -> bool,
    /// どのエージェントの物でもない出来事（モデルの一覧、CLI の状態など）の送り口と受け口。
    pub tx: crate::runtime::UiSender,
    pub rx: Receiver<crate::runtime::UiEvent>,
    pub cli_status: Kept<HashMap<String, crate::provider::CliStatus>>,
    /// Claude Code CLI のバージョンの覚えと確かめ直し（バージョンの印の正本。接続を読み直している間も以前のバージョンを残す）。
    pub claude_version: crate::claude_version::Watch,
    /// 接続ごと（接続の ID）のモデルの一覧と、読めなかった訳。
    pub models_by_connection: Kept<HashMap<String, Result<Vec<String>, String>>>,
    /// 一覧を読みに行っている接続（同じ接続を重ねて読みに行かない）。
    pub models_pending: Kept<HashSet<String>>,
    /// 起動コマンドのある接続のうち、サーバーが止まっていてモデルの一覧をまだ読んでいない物（失敗とは違う色で出す）。
    pub servers_asleep: Kept<HashSet<String>>,
    /// 接続ごとの、最後に読めたモデルの一覧（起動コマンドのある接続のサーバーが止まっている間に使う。別のサーバーに変えたら
    /// 捨てる）。
    pub models_known: HashMap<String, Vec<String>>,
    /// Homebrew での更新（ふつうに起動したときだけ。テストでは None）。
    pub updater: Option<Arc<crate::app_update::Updater>>,
    /// 「再起動して更新」を押した（閉じたら入れ替えて起動し直す）。
    pub update_relaunch: bool,
    /// いちばん新しく始めた待ち合わせの種類（待ち終わって閉じるまでの間も、入力欄の文や印を選ぶのに使う）。
    pub wait_after: crate::update_wait::AfterWait,
    /// スマホの接続中か、エージェントの作業中（スマホや claude.ai からの依頼も含む）。App Nap で遅らせない。
    pub awake: bool,
    /// 画面と同じスレッドで動かすときの、受け渡しの途中の物。
    local: local::Local,
    /// 画面がまだ受け取っていない依頼。
    effects: Vec<Effect>,
    /// 次に進める時刻までの、いちばん短い待ち時間。画面が取り出して描き直しを頼む（`wake_after`）。
    wait: Option<Duration>,
}

/// コアと、画面との間で受け渡す物を別のスレッドへ渡せることを、コンパイル時に確かめます。
const _: fn() = || {
    fn sendable<T: Send>() {}
    fn shareable<T: Send + Sync>() {}
    sendable::<Core>();
    shareable::<public::Public>();
    sendable::<(Command, Shown, Screen, Effect)>();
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
            rt,
            l,
            agents,
            archived_agents,
            terminals,
            browsers,
            background,
        } = stored;
        let (tx, rx) = crate::wake::core_channel();
        let remote_app = crate::remote_app::AppSide::new(terminals.clone(), browsers.clone());
        if let Some(dir) = data_dir.as_deref() {
            remote_app.stall().save_to(crate::stall::path_in(dir));
        }
        let dir = data_dir.as_deref();
        let window = Worker::new(dir.filter(|_| db.is_some()).map(db::path_in));
        let saved_posts = channels
            .iter()
            .map(|channel| (channel.id.clone(), channel.posts.rev()))
            .collect();
        // 起動時は全部を持ち、最初のフレームから全部で数えた数を出す。範囲は、別のスレッドで要約を作ってから縮める
        // （`request_builds`）。保存しないときは縮めない（投稿を読む接続が無い）。
        let shrink_wanted = channels
            .iter()
            .filter(|_| db.is_some() && data_dir.is_some())
            .map(|channel| channel.id.clone())
            .collect();
        Self {
            rt,
            avatars_dir: dir.map(crate::image_dirs::avatars),
            stamps_dir: dir.map(crate::image_dirs::stamps),
            post_images_dir: dir.map(crate::post_image::dir_in),
            db,
            data_dir,
            model: settings.model.clone().unwrap_or_default(),
            settings: Kept::new(settings),
            templates: Kept::new(templates),
            memo,
            workflows,
            presence: Presence::default(),
            last_status: UserStatus::Active,
            scheduled,
            schedule_checked: 0,
            schedule_refused: HashSet::new(),
            schedule_cache: (u64::MAX, Arc::default()),
            schedule_post_cache: (u64::MAX, Vec::new()),
            wakeup_origins: HashMap::new(),
            late_cards: Vec::new(),
            late_withdrawn: false,
            wakeup_revision: u64::MAX,
            usage_resume_bases: HashMap::new(),
            usage_resume_seq: 0,
            channels: channels.into(),
            saved: Kept::new(saved),
            thread_names: Kept::new(thread_names),
            post_archive,
            saved_posts,
            unflushed: HashSet::new(),
            unflushed_retry: HashMap::new(),
            deleted_channels: HashSet::new(),
            seen_unsaved: Vec::new(),
            seen_retry: false,
            ask_refusals: Kept::default(),
            edit_seq: 0,
            deleted_far: Kept::default(),
            window,
            prefix_edits: Vec::new(),
            window_wants: Vec::new(),
            window_generation: 0,
            head_retry_at: None,
            head_settled: None,
            shrink_wanted,
            widened: HashSet::new(),
            trim_wanted: HashSet::new(),
            trim_due: None,
            trim_retry: HashMap::new(),
            #[cfg(test)]
            trim_wait: None,
            inbox_read_failed: false,
            closed_channels: Default::default(),
            archive_list: Kept::default(),
            file_marks: Kept::default(),
            archive_prune_at: None,
            pruning: HashMap::new(),
            prune_round: Default::default(),
            last_prune_report: None,
            prune_preview: PreviewCache::default(),
            prune_gate: Arc::default(),
            delete_jobs: None,
            deleting: HashSet::new(),
            archive_deletes: mpsc::channel(),
            viewing: Viewing::default(),
            l,
            next_agent_id: agents.len() as u64 + 1,
            agents: agents.into(),
            archived_agents: Kept::new(archived_agents),
            works: Default::default(),
            conversations_needed: HashMap::new(),
            shown_talks: Vec::new(),
            failed_reads: HashMap::new(),
            stalled_inboxes: HashMap::new(),
            queue_ends: VecDeque::new(),
            resume_inbox: true,
            mcp_connected: Vec::new(),
            draft_images: HashSet::new(),
            draft_order: SaveOrder::default(),
            returned_images: Vec::new(),
            plan_mode_notes: HashSet::new(),
            notices: Kept::default(),
            attention: false,
            push_sender: None,
            #[cfg(test)]
            push_notices: Vec::new(),
            preparing_worktrees: Kept::default(),
            preparing_notes: Kept::default(),
            prepare_queue: HashMap::new(),
            worktree_prepares: mpsc::channel(),
            checked_interrupted_prepares: false,
            cleaning_worktrees: Kept::default(),
            worktree_cleanups: mpsc::channel(),
            worktree_turn: Arc::default(),
            cleanup_failures: HashMap::new(),
            auto_cleanups: HashMap::new(),
            auto_kept: Vec::new(),
            update_wait: None,
            update_resumes: Vec::new(),
            reaping: crate::leftover::reaping,
            terminals,
            browsers,
            background,
            walkthroughs: Default::default(),
            plugins: Default::default(),
            // 使うかは画面の言葉で決まる（`load_translations`）。
            translations: crate::shared::Shared::new(crate::translate::Translations::new(false)),
            post_files: Default::default(),
            attached_shown: Default::default(),
            task_stopping: HashSet::new(),
            remote_app,
            phone: Default::default(),
            imports: Default::default(),
            review_comments: Kept::default(),
            lsp: crate::lsp::LspManager::shared(),
            claude_settings_roots: crate::claude_settings::Roots::system(),
            outside_temp_dirs: crate::outside_reads::temp_dirs(),
            tx,
            rx,
            cli_status: Kept::default(),
            claude_version: Default::default(),
            models_by_connection: Kept::default(),
            models_pending: Kept::default(),
            servers_asleep: Kept::default(),
            models_known: HashMap::new(),
            updater: None,
            update_relaunch: false,
            wait_after: crate::update_wait::AfterWait::Relaunch,
            awake: false,
            local: Default::default(),
            effects: Vec::new(),
            wait: None,
            removing_stamps: Vec::new(),
            quit: Default::default(),
            // テストの中では、本物の入れ替えも起動し直しもしない。
            upgrader: if cfg!(test) {
                |_, _| false
            } else {
                crate::app_update::Updater::upgrade_after_exit
            },
            relauncher: if cfg!(test) {
                || false
            } else {
                crate::app_update::relaunch_after_exit
            },
        }
    }

    /// `wait` 後にもう一度進めるよう頼みます。
    fn wake_after(&mut self, wait: Duration) {
        self.wait = Some(self.wait.map_or(wait, |sooner| sooner.min(wait)));
    }

    /// 次に進めるまでの待ち時間を取り出します。
    pub(crate) fn take_wait(&mut self) -> Option<Duration> {
        self.wait.take()
    }

    /// たまっている依頼を、頼んだ順に取り出します。
    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// テストで、コアの処理が画面に頼んだことにします。
    #[cfg(test)]
    pub(crate) fn ask_screen(&mut self, effect: Effect) {
        self.effects.push(effect);
    }

    /// 行えない理由を、画面に頼んで知らせます。
    fn refuse(&mut self, text: String) {
        self.effects.push(Effect::Error(text));
    }

    /// 知っておいてほしいことを、画面に頼んで知らせます。
    fn warn(&mut self, text: String) {
        self.effects.push(Effect::Warning(text));
    }

    /// うまくいったことを、画面に頼んで知らせます。
    fn succeed(&mut self, text: String) {
        self.effects.push(Effect::Success(text));
    }

    fn inform(&mut self, text: String) {
        self.effects.push(Effect::Info(text));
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
