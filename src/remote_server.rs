//! 遠隔操作の待ち受け（tanacode の `remote-server-core.ts` の HTTP の部分）。
//!
//! 127.0.0.1 だけで待ち受け、前に置いた転送（tailscale serve など）から届く頼みを受けます。決めたこと（tanacode と同じ）:
//! - Host（と、状態を変える頼みの Origin）が公開する URL と完全に一致しなければ断る（DNS rebinding・同じ tailnet の別のマシンのページからの CSRF）
//! - 転送が Funnel（公開のインターネット）から届けた頼み（`Tailscale-Funnel-Request`）は、本人確認の前に断る
//! - 転送のヘッダー（X-Forwarded-For・Tailscale-User-*）は本人確認に使わない（Mac の中のプロセスが直接つなげば偽れる）
//! - 本人確認は `remote_auth`。Cookie の秘密はハッシュで持ち、断るときは理由を出さない（どこで断ったかを相手に教えない）
//! - スマホの画面（/app/）は WebSocket（/ws）でつなぐ。Cookie のセッションに加えて、束縛の鍵の署名で取った 1 回限りの券を最初の伝文で示させる。
//!   伝文の大きさ・数・つなぐスマホの数に上限を置き、セッションが切れたら（使わない時間・期限・切断）接続も切る
//! - スマホが頼んだ中身（ファイルの木・読む・書く）は `remote_contents` が作る。ファイルを読み書きするので、裏の糸で作って返す

use crate::icons::{Icon, IconSize};
use crate::remote_app::{Command, Link, Snapshot};
use crate::remote_auth::{LoginProof, PairFinish, Purpose, Refusal, RelyingParty, RemoteAuth};
use axum::{
    Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Request, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// セッションの Cookie の名前（`__Host-` で、Secure・Path=/・ドメインなしを強いる）。
pub(crate) const SESSION_COOKIE: &str = "__Host-tanacode-ex-remote";
/// 本人確認の口が受ける本文の大きさの上限。
const MAX_AUTH_BODY: usize = 64 * 1024;

/// 認証の前の画面の CSP（スクリプト・スタイル・アイコンは同じ origin のファイルだけ。外へはつながない）。
const LOGIN_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; manifest-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
/// ほかの応答の CSP。
const BASE_CSP: &str =
    "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// スマホの画面の伝文の大きさの上限。ファイルの書き込み（文字は 2 MB まで）が、JSON の書き換え
/// （制御文字は 1 字が 6 字になる）のあとでも入る大きさにする（tanacode と同じ 16 MB）。
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// 1 つの接続で同時に動かす頼み（ファイルや git）の数。超えたものは `busy` で断る。
const MAX_RUNNING_CALLS: usize = 8;
/// 1 つの接続で、まだターミナルに渡していない打つ頼みを並べておける数（受けた順に渡すための列。渡すのは積むだけで
/// すぐ済むので、ふつうはほぼ空）。超えたものは `busy` で断る（切らない）。メモリを守るのはこの列ではなく、
/// ターミナルごとの書き込みの列のバイトの上限（`terminal::MAX_PENDING_INPUT`）。
const MAX_QUEUED_TYPING: usize = 1_024;
/// 同時につなげるスマホの画面の数。
const MAX_CLIENTS: usize = 8;
/// 10 秒に受ける伝文の数の上限（超えたら切る）。
const MAX_MESSAGES_PER_10S: u32 = 60;
/// 伝文が大きすぎて切るときの、閉じる印（RFC 6455 の 1009）。
const CLOSE_TOO_BIG: u16 = 1009;
/// つないでから券を示すまでの時間。
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// スマホが開いたチャンネルやスレッドが Mac の写しに入るのを待つ時間の上限。ふつうは次のフレームで入る。
/// Mac の画面が止まっていても、伝文を扱えないままにしないための上限（決めた値）。
const PLACE_WAIT: Duration = Duration::from_secs(3);

/// `PLACE_WAIT` の間に受け取って、あとで扱うために取っておく伝文の数の上限（決めた値。超えたら、扱えるようになるまで受け取らない）。
const MAX_HELD: usize = 64;

/// セッションが生きているかを確かめる間隔。
const ALIVE_CHECK: Duration = Duration::from_secs(10);

const LOGIN_JS: &str = concat!(
    include_str!("../assets/remote/place.js"),
    include_str!("../assets/remote/kept.js"),
    include_str!("../assets/remote/login.js"),
);
/// 前半は日本語の書体の読み込みの決まり（`scripts/phone_fonts.py` が作る）。
const LOGIN_CSS: &str = concat!(
    include_str!("../assets/remote/noto.css"),
    include_str!("../assets/remote/login.css"),
);
/// スマホの画面のスクリプト。頭に、画面に触らない部分（依頼を送る順・順番待ちから取り消す順の決まりと、上のバーの割り当て、長押しの
/// 決まり、画像の拡大の計算、投稿の見せ方の決まり。テストで動かして確かめる）をつなぐ。
const APP_JS: &str = concat!(
    include_str!("../assets/remote/place.js"),
    include_str!("../assets/remote/kept.js"),
    include_str!("../assets/remote/answer.js"),
    include_str!("../assets/remote/edits.js"),
    include_str!("../assets/remote/link.js"),
    include_str!("../assets/remote/outbox.js"),
    include_str!("../assets/remote/queue.js"),
    include_str!("../assets/remote/bar.js"),
    include_str!("../assets/remote/press.js"),
    include_str!("../assets/remote/zoom.js"),
    include_str!("../assets/remote/chat.js"),
    include_str!("../assets/remote/app.js")
);
const APP_CSS: &str = include_str!("../assets/remote/app.css");
/// スマホの画面の Service Worker（通知を出す・押されたら会話を開く）。
const APP_SERVICE_WORKER: &str = include_str!("../assets/remote/sw.js");

/// スマホの画面の文言の鍵（ロケールの `remote_app_` の後ろ）。画面のスクリプトでも同じ名前で引く。
const APP_MESSAGE_KEYS: [&str; 287] = [
    "loading",
    "logout_offline",
    "working_now",
    "terminal_new",
    "file_more",
    "logout_confirm",
    "video_play",
    "video_failed",
    "permission_long",
    "permission_loading",
    "permission_missed",
    "permission_reload",
    "permission_too_long",
    "permission_unread",
    "error_timeout",
    "file_restored",
    "file_saved_typing",
    "terminal_end",
    "terminal_end_confirm",
    "scm_running",
    "scm_done",
    "scm_push_confirm",
    "scm_push_new_confirm",
    "scm_checkout_confirm",
    "scm_default_confirm",
    "row_menu",
    "row_copy",
    "row_copied",
    "row_copy_failed",
    "row_select",
    "row_select_note",
    "row_select_done",
    "quote_picked",
    "quote_part_whole",
    "quote_checking",
    "quote_missing",
    "quote_outside",
    "quote_lost",
    "stop",
    "placeholder_busy",
    "queue_returning",
    "queue_started",
    "queue_gone",
    "queue_failed",
    "more",
    "send_checking",
    "send_let_go",
    "send_let_go_confirm",
    "send_let_go_done",
    "attach",
    "attach_remove",
    "attach_sending",
    "attach_too_large",
    "attach_waiting",
    "send_waiting",
    "send_uploading",
    "send_replying",
    "send_cancel",
    "send_stale",
    "send_attach_failed",
    "file_download",
    "file_downloading",
    "lang",
    // エージェント定義の一覧と編集
    "defs",
    "defs_lead",
    "def_add",
    "def_new",
    "def_edit",
    "def_edit_note",
    "def_new_note",
    "def_icon_auto",
    "def_no_connection",
    "def_models_failed",
    "def_models_asleep",
    "def_models_reload",
    "def_conflict",
    "def_overwrite",
    "def_reopen",
    "def_gone",
    // チャンネルにエージェントを追加する画面
    "member_add_lead",
    "member_added",
    "member_adding",
    "member_files",
    "member_add_unsure",
    "member_no_definitions",
    "member_no_folder",
    // チャンネルの作成・編集と、作業フォルダの選択
    "room_settings",
    "room_archive_note",
    "room_archive_confirm",
    "room_unsure",
    "room_folder",
    "room_folder_note",
    "room_pick_folder",
    "room_members",
    "room_folder_up",
    "room_folder_more",
    "room_folder_empty",
    "room_use_folder",
    // エージェントの画面
    "agent_edit_note",
    "agent_archive_confirm",
    "agent_archive_note",
    "agent_master_confirm",
    "agent_master_done",
    "agent_overwrite_confirm",
    "agent_definition_saved",
    "agent_restored",
    "search",
    "search_hint",
    "search_found",
    "quick_new",
    "quick_none",
    "quick_count",
    "find",
    "find_none",
    "channels_empty",
    "channel_empty",
    "you",
    "workspace",
    "today",
    "yesterday",
    "image_open",
    "stamp_add",
    "post_more",
    "thread_reply",
    "post_edit",
    "post_delete",
    "post_delete_confirm",
    "editing",
    "post_gone",
    "mention_pick",
    "to_latest",
    "thread_placeholder",
    "channel_placeholder",
    "empty",
    "back",
    "send",
    "placeholder",
    "busy",
    "waiting",
    "background",
    "unread",
    "connecting",
    "disconnected",
    "logout",
    "omitted",
    "tool_open",
    "tool_diff",
    "tool_detail",
    "tool_input",
    "tool_output",
    "tool_error_output",
    "tool_prompt",
    "allow",
    "allow_session",
    "deny",
    "question",
    "question_send",
    "question_cancel",
    "question_other",
    // 人を待っている頼み（スマホから開く・Mac で行う）
    "ask_open_browser",
    "ask_gone",
    "ask_page",
    "ask_login",
    "ask_secret",
    "other_channel",
    "not_found",
    "load_failed",
    "files",
    "files_empty",
    "file_edit",
    "file_save",
    "file_cancel",
    "file_saving",
    "file_saved",
    "file_unsaved",
    "file_conflict",
    "file_overwrite",
    "file_revert",
    "file_binary",
    "file_too_large",
    "file_image_too_large",
    "file_save_before_rename",
    "file_save_failed",
    "error_bad_request",
    "error_no_workspace",
    "error_outside",
    "error_not_found",
    "error_wrong_kind",
    "error_too_large",
    "error_conflict",
    "error_failed",
    "error_offline",
    "changes",
    "error_git",
    "error_busy",
    "terminal",
    "terminal_closed",
    "terminal_send",
    "terminal_enter",
    "terminal_placeholder",
    "terminal_ctrl",
    "terminal_direct",
    "browser",
    "browser_empty",
    "browser_url",
    "browser_open",
    "browser_saver",
    "browser_stopped",
    "browser_restart",
    "browser_back",
    "browser_forward",
    "browser_reload",
    "file_new_file",
    "file_new_folder",
    "file_rename",
    "file_trash",
    "file_trash_confirm",
    "file_trash_unsaved",
    "file_changed",
    "error_bad_name",
    "error_exists",
    "push_off",
    "push_on",
    "push_denied",
    "push_denied_tip",
    "push_unsupported",
    "push_unsupported_tip",
    "drafts_lead",
    "drafts_confirm",
    "saved_menu",
    "when_label",
    "schedule_menu",
    "schedule_gone",
    "schedule_unsure",
    "talk_title",
    "talk_compact",
    "talk_compact_confirm",
    "talk_online",
    "talk_online_note",
    "talk_export_note",
    "talk_folder_add",
    "talk_folder_confirm",
    "export_outputs",
    "export_changes",
    "export_html",
    "me_title",
    "me_status",
    "me_profile",
    "me_saved",
    "me_picture_failed",
    "me_stamp_add",
    "me_stamp_confirm",
    "usage_title",
    "usage_lead",
    "usage_used",
    "usage_empty",
    "memo_section",
    "memo_context_more",
    "memo_remove_list_confirm",
    "memo_overview_note",
    "memo_agent_note",
    "find_names",
    "find_text",
    "code_comment",
    "code_comment_pick",
    "code_comment_hint",
    "code_comment_added",
    "walk_title",
    "walk_steps",
    "search_author",
    "pdf_previous",
    "pdf_next",
    "pdf_partial",
    "diagram_loading",
    "browser_open_tab",
    "browser_url_invalid",
    "browser_width_other",
    "settings_lead",
    "settings_on_mac",
    "settings_saved",
    "plugins_checking",
    "tools_title",
    "tools_note",
    "tools_on_mac",
    "tools_list",
    "import_find",
    "import_more",
];

/// スマホの画面で使うアイコン（画面のスクリプトの中の名前と、Mac と同じ線画）。
const APP_ICONS: [(&str, Icon); 65] = [
    ("settings", Icon::Settings),
    ("clock", Icon::Schedule),
    ("archive", Icon::Archive),
    ("unarchive", Icon::Unarchive),
    ("mcp", Icon::Mcp),
    ("key", Icon::Key),
    ("user", Icon::User),
    ("user_add", Icon::UserAdd),
    ("search", Icon::Search),
    ("hash", Icon::Hash),
    ("thread", Icon::Thread),
    ("chat", Icon::Chat),
    ("at", Icon::At),
    ("bookmark", Icon::Bookmark),
    ("image", Icon::Image),
    ("warning", Icon::Warning),
    ("add_stamp", Icon::AddStamp),
    ("crown", Icon::Crown),
    ("down", Icon::ArrowDown),
    ("quote", Icon::Quote),
    ("select", Icon::Pointer),
    ("code", Icon::Code),
    ("more", Icon::More),
    ("logout", Icon::Logout),
    ("clip", Icon::Paperclip),
    ("download", Icon::Download),
    ("copy", Icon::Copy),
    ("folder", Icon::Folder),
    ("file", Icon::File),
    ("edit", Icon::Edit),
    ("check", Icon::Check),
    ("check_circle", Icon::CheckCircle),
    ("error_circle", Icon::ErrorCircle),
    ("lock", Icon::Lock),
    ("question", Icon::Question),
    ("close", Icon::Close),
    ("back", Icon::ArrowLeft),
    ("chevron", Icon::ChevronRight),
    ("reload", Icon::Reload),
    ("rename", Icon::Rename),
    ("trash", Icon::Trash),
    ("branch", Icon::Branch),
    ("default_branch", Icon::DefaultBranch),
    ("fetch", Icon::Fetch),
    ("pull", Icon::Pull),
    ("push", Icon::Push),
    ("commit", Icon::Commit),
    ("add", Icon::Add),
    ("minus", Icon::Minus),
    ("undo", Icon::Undo),
    ("terminal", Icon::Terminal),
    ("send", Icon::Send),
    ("bell", Icon::Bell),
    ("globe", Icon::Globe),
    ("forward", Icon::ArrowRight),
    ("stop", Icon::Stop),
    ("play", Icon::Play),
    ("overview", Icon::ListView),
    ("memo", Icon::Checklist),
    ("context", Icon::Context),
    ("info", Icon::InfoCircle),
    ("pin", Icon::Pin),
    ("flow", Icon::Flow),
    ("tasks", Icon::Tasks),
    ("result", Icon::ArrowDownCircle),
];
/// スマホの画面のアイコンの線の太さを借りる段（線 1.9。スマホでの大きさは `assets/remote/app.css` が決める）。
const APP_ICON_SIZE: IconSize = IconSize::Medium;

/// スマホの画面で、Mac の画面と同じ文をそのまま使う文言の鍵（ロケールの鍵のまま。画面のスクリプトでも同じ名前で引く）。
const APP_SHARED_KEYS: [&str; 305] = [
    "image_viewer_title",
    "image_previous",
    "image_next",
    // エージェント定義の欄（Mac のダイアログと同じ文）
    "profile_icon",
    "avatar_template",
    "agent_profile_name",
    "picker_connection",
    "picker_model",
    "loading_models",
    "template_pick_model",
    "effort",
    "agent_context_size",
    "context_size_auto",
    "template_instructions",
    "save",
    // チャンネル・スレッド・一覧（Mac の一覧と投稿と同じ文）
    "threads",
    "channels",
    "agents",
    "inbox",
    "members_others",
    "member_master",
    "invite",
    "add_agents_add",
    "members_count",
    "saved_kind",
    "saved_add",
    "saved_remove",
    "saved_empty",
    "post_edited",
    "post_deleted",
    "unread_line",
    "replies",
    "replies_one",
    "inbox_kind_await",
    "inbox_kind_mention",
    "inbox_kind_stamp",
    "inbox_empty",
    "threads_empty",
    "copy_text",
    "post_image_missing",
    "tab_thread",
    // 答えを待つカードの様子と、ツールのまとまりの見出し（Mac と同じ文）
    // エージェントの画面とアーカイブ（Mac と同じ文）
    "agent_edit",
    "agent_workspace",
    "master_swap",
    "save_as_template",
    "archive",
    "archived_agents",
    "archived_none",
    "archived_channels",
    "archive_busy",
    // チャンネルの作成と編集（Mac のダイアログと同じ文）
    "new_channel",
    "channel_edit",
    "channel_create_title",
    "channel_create_name",
    "channel_create_master",
    "channel_create_submit",
    "channel_create_add",
    "channel_create_remove",
    "channel_master_pick",
    "channel_folder_note",
    "channel_folders_add",
    "agent_workspace_none",
    "master_hears_all_toggle",
    "master_hears_all_hint",
    "restore",
    "card_waiting",
    "deny_reason",
    "elicitation_title",
    "elicitation_choose",
    "elicitation_send",
    "elicitation_decline",
    "elicitation_cancel",
    "elicitation_unsupported",
    "field_required",
    "browser_ask_title",
    "browser_ask_done",
    "browser_ask_decline",
    "browser_ask_reason",
    "mcp_login_card_title",
    "mcp_secret_card_title",
    "operations",
    // 引用の札とメニュー（Mac と同じ文）
    "quote_part",
    "quote_remove",
    "quote_reply_entry",
    "quote_strip",
    // 順番待ちと「続ける」の帯（Mac の入力欄の上と同じ文）
    "queue_title",
    "queue_start",
    "queue_leaving",
    "queue_unsure",
    "queue_send_again",
    "update_queue_cancel",
    "cancel_then_next",
    "attach_restore_lost",
    "interrupted_offer",
    "interrupted_offer_dismiss",
    "interrupted_offer_resume",
    // パスのコピー（Mac のエクスプローラーのメニューと同じ文。tanacode のスマホのエクスプローラーと同じ 2 つ）
    "explorer_copy_path",
    "explorer_copy_relative_path",
    "more_lines",
    "chars_omitted",
    "scm_loading",
    "scm_not_repo",
    "scm_clean",
    "scm_detached",
    "scm_new_branch",
    "scm_create",
    "scm_push",
    "scm_pull",
    "scm_fetch",
    "scm_latest_default",
    "scm_message_placeholder",
    "scm_amend",
    "scm_commit",
    "scm_staged",
    "scm_changes",
    "scm_stage",
    "scm_stage_all",
    "scm_unstage",
    "scm_unstage_all",
    "scm_discard",
    "scm_discard_all",
    "scm_discard_confirm",
    "scm_discard_all_confirm",
    "scm_no_text_diff",
    "scm_branch_changes",
    "scm_unpushed_changes",
    "scm_binary",
    "scm_switch_branch",
    "scm_local_branches",
    "scm_remote_branches",
    "close",
    "terminal_new",
    "terminal_empty",
    "terminal_exited",
    "drafts",
    "drafts_discard",
    "drafts_empty",
    "saved_remind",
    "saved_remind_note",
    "saved_remind_custom_set",
    "saved_remind_cancel",
    "saved_done",
    "saved_undo",
    "saved_done_note",
    "thread_name_set",
    "thread_name_change",
    "thread_name_hint",
    "inbox_unread",
    "inbox_all",
    "inbox_empty_unread",
    "schedule_send",
    "schedule_in_30_minutes",
    "schedule_in_1_hour",
    "schedule_tomorrow_morning",
    "schedule_next_monday_morning",
    "schedule_past",
    "schedule_set",
    "schedule_added",
    "schedule_post_added",
    "schedule_posts_title",
    "schedule_list_title",
    "schedule_missed_short",
    "schedule_post_images",
    "schedule_send_now",
    "schedule_move",
    "schedule_cancel",
    "thinking_done",
    "translate_label",
    "translate_loading",
    "translate_retry",
    "task_tray_title",
    "task_stopping",
    "background_stop",
    "export_title",
    "export_home",
    "export_warning",
    "suggest_files",
    "added_folders",
    "added_folders_help",
    "added_folder_remove",
    "status_until",
    "status_busy",
    "status_for_30m",
    "status_for_1h",
    "status_for_today",
    "status_no_end",
    "profile_name",
    "profile_name_note_user",
    "avatar_reset",
    "stamps_title",
    "stamps_note",
    "stamp_image",
    "stamp_name",
    "stamp_meaning",
    "stamp_add_button",
    "stamp_delete",
    "stamp_added",
    "tab_memo",
    "tab_overview",
    "tab_context",
    "overview_purpose",
    "overview_remember",
    "overview_progress",
    "overview_remaining",
    "overview_for_user",
    "overview_progress_empty",
    "overview_assignee",
    "overview_open_thread",
    "overview_edit",
    "overview_title_hint",
    "overview_body_hint",
    "overview_add_hint",
    "overview_add",
    "memo_show_closed",
    "memo_empty",
    "memo_no_cards",
    "memo_restore",
    "memo_remove_card",
    "memo_remove_list",
    "context_sort_size",
    "context_sort_order",
    "context_empty",
    "context_kind_request",
    "context_kind_reply",
    "context_kind_call",
    "context_kind_result",
    "tab_search",
    "search_placeholder",
    "search_case_sensitive",
    "search_regex",
    "search_searching",
    "search_summary",
    "search_summary_truncated",
    "search_invalid_regex",
    "quick_open_placeholder",
    "quick_open_empty",
    "editor_preview",
    "review_title",
    "review_add_button",
    "review_list_title",
    "review_list_hint",
    "review_delete",
    "walkthrough_ask_here",
    "walkthrough_count",
    "walkthrough_aside",
    "walkthrough_previous",
    "walkthrough_next",
    "walkthrough_finish",
    "walkthrough_back_to",
    "walkthrough_ask",
    "walkthrough_no_diff",
    "scm_view_list",
    "scm_view_tree",
    "scm_in_folder",
    "scm_discard_folder_confirm",
    "post_search_all_channels",
    "post_search_anyone",
    "post_search_include_archived",
    "editor_pdf_loading",
    "editor_pdf_failed",
    "editor_pdf_not_ready",
    "browser_width",
    "browser_width_full",
    "browser_width_phone",
    "browser_width_tablet",
    "settings",
    "plugins_reload",
    "browser_hosts_add",
    "browser_hosts_remove",
    "browser_hosts_default",
    "browser_hosts_placeholder",
    "agent_import",
    "agent_import_pick",
    "agent_builtins",
    "agent_builtins_help",
    "mcp_servers",
    "mcp_help",
    "mcp_tool_offered",
    "mcp_always_allow",
    "mcp_retry",
    "mcp_stop",
    "mcp_reload",
    "lsp_recommend_title",
    "lsp_recommend_install",
    "lsp_recommend_not_now",
    "lsp_recommend_never",
    "lsp_recommend_disable_all",
    "plugin_working",
    "plugin_command_title",
    "plugin_command_run",
    "plugin_command_cancel",
    "template_delete",
    "template_delete_confirm",
    "template_delete_note",
    "worktree_cleanup",
    "worktree_cleanup_tip",
    "worktree_cleaning",
    "import_title",
    "import_connection",
    "import_channel",
    "import_searching",
    "import_none",
    "import_no_connection",
    "import_confirm",
    "import_reading",
];

/// 画面の文言の鍵（ロケールの `remote_login_` の後ろ）と、画面のスクリプトの中の名前。
const MESSAGE_KEYS: [(&str, &str); 29] = [
    ("install_code", "installCode"),
    ("title", "title"),
    ("install_title", "installTitle"),
    ("install_lead", "installLead"),
    ("install_step_1", "installStep1"),
    ("install_step_2", "installStep2"),
    ("install_step_3", "installStep3"),
    ("pair_title", "pairTitle"),
    ("pair_lead", "pairLead"),
    ("code", "code"),
    ("name", "name"),
    ("name_placeholder", "namePlaceholder"),
    ("pair", "pair"),
    ("pairing", "pairing"),
    ("number_title", "numberTitle"),
    ("number_lead", "numberLead"),
    ("waiting", "waiting"),
    ("approved", "approved"),
    ("rejected", "rejected"),
    ("login_title", "loginTitle"),
    ("login_lead", "loginLead"),
    ("login", "login"),
    ("logging_in", "loggingIn"),
    ("logged_in", "loggedIn"),
    ("logged_in_lead", "loggedInLead"),
    ("repair", "repair"),
    ("back_to_login", "backToLogin"),
    ("no_key", "noKey"),
    ("failed", "failed"),
];

/// 待ち受けの様子（Mac の画面に出す）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ServerStatus {
    Starting,
    Listening(u16),
    Failed(String),
}

/// 動いている待ち受け。手放すと止まります。
pub(crate) struct RemoteServer {
    pub(crate) status: Arc<Mutex<ServerStatus>>,
    task: tokio::task::JoinHandle<()>,
    media: Arc<crate::remote_media::Media>,
}

impl Drop for RemoteServer {
    fn drop(&mut self) {
        self.task.abort();
        // 受け付けをやめても、つながっている接続は残る。送っている動画を止める
        self.media.end();
    }
}

impl RemoteServer {
    pub(crate) fn status(&self) -> ServerStatus {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or(ServerStatus::Starting)
    }
}

struct Shared {
    auth: RemoteAuth,
    rp: RelyingParty,
    /// 届くはずの Host（公開する URL の `ホスト[:ポート]`）。
    host: String,
    html: String,
    app_html: String,
    app_csp: HeaderValue,
    icon: Vec<u8>,
    /// ホーム画面のアイコン。
    home_icon: Vec<u8>,
    /// 「チャンネル」画面の見出しのロゴ。
    logo: Vec<u8>,
    link: Link,
    /// 承認を待つ頼みが届いたときなどに、Mac の画面を描き直す。
    repaint: Option<crate::wake::Repaint>,
    /// スマホからの git の操作を断るときの文（Mac のソース管理と同じロケールの文）。
    git_texts: crate::remote_git::Texts,
    /// 作業フォルダごとに、書く git の操作を 1 つずつ動かすための鍵。
    git_locks: crate::remote_git::GitLocks,
    /// どの接続がどのブラウザのタブを映しているか。
    mirrors: Arc<crate::remote_browser::Registry>,
    /// 変更の一覧の見張りを付ける所と、付け直しの間（テストで差し替える）。
    watchers: Watchers,
    /// 開いている動画。
    media: Arc<crate::remote_media::Media>,
}

/// 待ち受けを始めます。`messages` は画面の言語で引いた文言（`remote_login_<鍵>`）。
pub(crate) fn start(
    runtime: &tokio::runtime::Handle,
    auth: RemoteAuth,
    rp: RelyingParty,
    port: u16,
    link: Link,
    messages: impl Fn(&str) -> String,
    repaint: Option<crate::wake::Repaint>,
) -> RemoteServer {
    let status = Arc::new(Mutex::new(ServerStatus::Starting));
    let watchers = Watchers::default();
    let media = watchers.media.clone();
    let router = router_with(auth, rp, link, &messages, repaint.clone(), watchers);
    let shared_status = status.clone();
    let task = runtime.spawn(async move {
        let set = |value: ServerStatus| {
            if let Ok(mut status) = shared_status.lock() {
                *status = value;
            }
            if let Some(repaint) = &repaint {
                repaint.request_repaint();
            }
        };
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            Err(error) => {
                set(ServerStatus::Failed(
                    if error.kind() == std::io::ErrorKind::AddrInUse {
                        format!("ポート {port} は使われています。")
                    } else {
                        error.to_string()
                    },
                ));
                return;
            }
        };
        let port = listener.local_addr().map_or(port, |addr| addr.port());
        set(ServerStatus::Listening(port));
        if let Err(error) = listen(listener, router, Clock::default()).await {
            set(ServerStatus::Failed(error.to_string()));
        }
    });
    RemoteServer {
        status,
        task,
        media,
    }
}

/// 応答の無い接続の扱い。スマホが電波の届かない所へ入ると、切れた知らせが届かないまま接続だけが残ります。
#[derive(Clone)]
struct Pulse {
    /// ping と `beat` を送る間隔。ping にはブラウザが自動で応答し、`beat` はスマホの画面が接続を確かめるのに使います。
    every: Duration,
    /// この時間なにも届かなければ、その端末は会話を見ていないとみなします（プッシュ通知を送る）。
    silent: Duration,
    /// この時間なにも届かなければ、接続を切ります。
    lost: Duration,
    /// 何も起きなくても応答の無い時間を見直す間隔の上限（時計を差し替えるテストだけが短くする）。
    look: Duration,
    /// 応答の無い時間を測る時計。
    clock: Clock,
}

impl Default for Pulse {
    fn default() -> Self {
        Self {
            every: Duration::from_secs(20),
            silent: Duration::from_secs(45),
            lost: Duration::from_secs(180),
            look: Duration::from_secs(180),
            clock: Clock::default(),
        }
    }
}

impl Pulse {
    /// 応答の無い時間が `quiet` のとき、次に見直すまでの時間。
    fn next_look(&self, quiet: Duration) -> Duration {
        let limit = if quiet < self.silent {
            self.silent
        } else {
            self.lost
        };
        limit
            .saturating_sub(quiet)
            .clamp(Duration::from_millis(10), self.look)
    }
}

/// 応答の無い時間を測る時計。テストでは、手で進める時計に差し替えます（混んだ Mac で結果が変わらないように）。
#[derive(Clone, Default)]
struct Clock {
    #[cfg(test)]
    manual: Option<Arc<Mutex<ManualClock>>>,
}

#[cfg(test)]
struct ManualClock {
    now: std::time::Instant,
    /// 応答があったと数えた回数と、最後に数えた時刻。
    marks: usize,
    marked: std::time::Instant,
}

impl Clock {
    fn now(&self) -> std::time::Instant {
        #[cfg(test)]
        if let Some(manual) = &self.manual {
            return manual.lock().unwrap().now;
        }
        std::time::Instant::now()
    }

    /// 応答があったと数える時刻。
    fn mark(&self) -> std::time::Instant {
        #[cfg(test)]
        if let Some(manual) = &self.manual {
            let mut manual = manual.lock().unwrap();
            manual.marks += 1;
            manual.marked = manual.now;
            return manual.now;
        }
        self.now()
    }
}

/// 変更の一覧の見張りを付ける所と、付けられなかったときの付け直しのはじめの間（テストで差し替える）。
#[derive(Clone)]
struct Watchers {
    /// 作業フォルダに変更の一覧の見張りを付ける（止まって待つ。付けられなければ `None`）。
    scm: Arc<
        dyn Fn(
                std::path::PathBuf,
                Arc<tokio::sync::Notify>,
            ) -> Option<crate::remote_watch::FileWatch>
            + Send
            + Sync,
    >,
    /// 付け直すまでのはじめの間（`ATTACH_FIRST_WAIT`）。
    first_wait: Duration,
    /// 接続が生きているかの確かめ方。
    pulse: Pulse,
    /// 開いている動画。
    media: Arc<crate::remote_media::Media>,
    /// 接続のループが決めた、いまの付け直しの予定（テストで、閉じたあとに予定が空なことを直に見る）。
    #[cfg(test)]
    retry: Arc<Mutex<AttachRetry>>,
}

impl Default for Watchers {
    fn default() -> Self {
        Self {
            scm: Arc::new(|root, changed| crate::remote_watch::start_tree(&root, changed)),
            first_wait: ATTACH_FIRST_WAIT,
            pulse: Pulse::default(),
            media: Arc::default(),
            #[cfg(test)]
            retry: Arc::new(Mutex::new(AttachRetry::new())),
        }
    }
}

/// 付けられなかった見張りの付け直しの決め: 次に試す時刻と、試した回数。間を `first` から倍にしながら `ATTACH_RETRIES` 回まで
/// 試し、それでも付かなければ、ずれの備えの見直しに任せる（見回りにしない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachRetry {
    next: Option<tokio::time::Instant>,
    tries: u32,
}

impl AttachRetry {
    const fn new() -> Self {
        Self {
            next: None,
            tries: 0,
        }
    }

    /// 見張りが要るのに付いていない（`missing`）なら、次に試す時刻を決める。付いている・要らないなら戻す。
    fn plan(&mut self, missing: bool, now: tokio::time::Instant, first: Duration) {
        if !missing {
            *self = Self::new();
        } else if self.next.is_none() && self.tries < ATTACH_RETRIES {
            self.next = Some(now + first * 2u32.pow(self.tries));
        }
    }

    /// 試す時刻が来た（1 回試す）。
    fn fire(&mut self) {
        self.next = None;
        self.tries += 1;
    }
}

fn router_with(
    auth: RemoteAuth,
    rp: RelyingParty,
    link: Link,
    messages: &dyn Fn(&str) -> String,
    repaint: Option<crate::wake::Repaint>,
    watchers: Watchers,
) -> Router {
    let host = rp
        .origin
        .strip_prefix("https://")
        .unwrap_or(&rp.origin)
        .to_owned();
    // 画像のファイルは data URL で見せる（tanacode と同じ）ので、img-src に data: を足す
    let app_csp = HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; media-src https://{host}/media/; font-src 'self'; manifest-src 'self'; connect-src 'self' wss://{host}; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(BASE_CSP));
    let shared = Arc::new(Shared {
        auth,
        rp,
        host,
        html: login_html(messages),
        app_html: app_html(messages),
        app_csp,
        icon: icon_png(),
        home_icon: home_icon_png(),
        logo: logo_png(),
        mirrors: Arc::new(crate::remote_browser::Registry::new(link.mirrored.clone())),
        link,
        repaint,
        git_texts: crate::remote_git::Texts {
            message_required: messages("scm_message_required"),
            bad_branch: messages("scm_bad_branch"),
            no_default_branch: messages("scm_no_default_branch"),
            diverged: messages("scm_diverged"),
        },
        git_locks: crate::remote_git::GitLocks::default(),
        media: watchers.media.clone(),
        watchers,
    });
    let fonts = JAPANESE_FONTS
        .iter()
        .fold(Router::new(), |router, (path, bytes)| {
            router.route(path, get(move || async move { font(bytes, "font/woff2") }))
        });
    fonts
        .route("/", get(page_index))
        .route("/login.js", get(page_js))
        .route("/login.css", get(page_css))
        .route("/manifest.webmanifest", get(page_manifest))
        .route("/icon.png", get(page_icon))
        .route(HOME_ICON_PATH, get(page_home_icon))
        .route(LOGO_PATH, get(page_logo))
        .route(FONT_PATH, get(page_font))
        .route(BOLD_FONT_PATH, get(page_bold_font))
        .route("/app", get(app_page))
        .route("/app/", get(app_page))
        .route("/app.js", get(app_js))
        .route("/app.css", get(app_css))
        .route("/app/sw.js", get(app_service_worker))
        .route("/media/{id}", get(media))
        .route("/ws", get(ws_upgrade))
        .route("/api/pair/begin", post(pair_begin))
        .route("/api/pair/finish", post(pair_finish))
        .route("/api/pair/status", post(pair_status))
        .route("/api/login/begin", post(login_begin))
        .route("/api/login/finish", post(login_finish))
        .route("/api/logout", post(logout))
        .route("/api/ticket/begin", post(ticket_begin))
        .route("/api/ticket", post(ticket))
        .fallback(|| async { reply(StatusCode::NOT_FOUND, json!({ "error": "not found" })) })
        .layer(DefaultBodyLimit::max(MAX_AUTH_BODY))
        .layer(middleware::from_fn_with_state(shared.clone(), guard))
        .with_state(shared)
}

/// Host と Origin が公開する URL と同じか、Funnel から来ていないか。違えば何も返さずに断る。
async fn guard(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let reading = matches!(request.method().as_str(), "GET" | "HEAD");
    let host_ok = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| host.eq_ignore_ascii_case(&shared.host));
    let origin_ok = reading
        || headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| origin == shared.rp.origin);
    if !host_ok || !origin_ok || headers.contains_key("tailscale-funnel-request") {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    next.run(request).await
}

/// どの応答にも付けるヘッダー。
fn with_base(mut response: Response, csp: &'static str) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    response
}

fn reply(status: StatusCode, body: Value) -> Response {
    with_base(
        (
            status,
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response(),
        BASE_CSP,
    )
}

/// 登録が解除されている端末への返事。スマホの画面は、端末に残した書きかけを消します（`kept.js`）。
const UNREGISTERED: &str = "unregistered";

fn refused(refusal: &Refusal) -> Response {
    match refusal {
        Refusal::UnknownDevice => reply(StatusCode::BAD_REQUEST, json!({ "error": UNREGISTERED })),
        Refusal::Wait(_) => reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "too many requests" }),
        ),
        _ => bad_request(),
    }
}

fn bad_request() -> Response {
    reply(StatusCode::BAD_REQUEST, json!({ "error": "bad request" }))
}

fn file(body: impl Into<Body>, content_type: &'static str) -> Response {
    with_base(
        ([(header::CONTENT_TYPE, content_type)], body.into()).into_response(),
        LOGIN_CSP,
    )
}

async fn page_index(State(shared): State<Arc<Shared>>) -> Response {
    file(shared.html.clone(), "text/html; charset=utf-8")
}

async fn page_js() -> Response {
    file(LOGIN_JS, "text/javascript; charset=utf-8")
}

async fn page_css() -> Response {
    file(LOGIN_CSS, "text/css; charset=utf-8")
}

async fn page_manifest() -> Response {
    let manifest = json!({
        "name": "tanacode-ex",
        "short_name": "tanacode-ex",
        // ホーム画面から開いたら、まずログインしたあとの画面へ（セッションが切れていれば、ここへ戻す）
        "start_url": "/app/",
        "scope": "/",
        "display": "standalone",
        "background_color": "#111111",
        "theme_color": "#111111",
        "icons": [{ "src": HOME_ICON_PATH, "sizes": "180x180", "type": "image/png" }],
    });
    file(manifest.to_string(), "application/manifest+json")
}

async fn page_icon(State(shared): State<Arc<Shared>>) -> Response {
    file(shared.icon.clone(), "image/png")
}

/// 画面の英数字の書体（Mac の画面と同じ Lato）。中身を替えるときは名前の番号も変える（スマホに長く覚えさせるため）。
const FONT_PATH: &str = "/lato-regular-1.ttf";
const BOLD_FONT_PATH: &str = "/lato-bold-1.ttf";

/// 画面の日本語の書体。Noto Sans JP を字で分けて圧縮した物で、スマホは出す字の入ったファイルだけを取りに来る
/// （分け方と名前の番号は `scripts/phone_fonts.py`）。
macro_rules! phone_fonts {
    ($($number:literal)*) => {
        &[$((
            concat!("/noto-sans-jp-1-", $number, ".woff2"),
            include_bytes!(concat!("../assets/fonts/phone/noto-sans-jp-1-", $number, ".woff2")),
        )),*]
    };
}
const JAPANESE_FONTS: &[(&str, &[u8])] = phone_fonts!(0 1 2 3 4 5 6 7 8);

async fn page_font() -> Response {
    font(crate::fonts::LATO, "font/ttf")
}

async fn page_bold_font() -> Response {
    font(crate::fonts::LATO_BOLD, "font/ttf")
}

fn font(bytes: &'static [u8], content_type: &'static str) -> Response {
    keep_long(file(bytes, content_type))
}

/// スマホに長く覚えさせる（中身を替えるときは、パスの番号も変える）。
fn keep_long(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    response
}

async fn page_home_icon(State(shared): State<Arc<Shared>>) -> Response {
    file(shared.home_icon.clone(), "image/png")
}

/// 開くたびに取り直すと見出しが遅れて出るので、書体と同じく長く覚えさせる。
async fn page_logo(State(shared): State<Arc<Shared>>) -> Response {
    keep_long(file(shared.logo.clone(), "image/png"))
}

/// ログインしたあとの画面。セッションが無ければ、ログインの画面へ戻す。
async fn app_page(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if session_of(&shared, &headers, false).is_none() {
        return with_base(
            (StatusCode::FOUND, [(header::LOCATION, "/")]).into_response(),
            BASE_CSP,
        );
    }
    let mut response = with_base(
        (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            shared.app_html.clone(),
        )
            .into_response(),
        BASE_CSP,
    );
    response
        .headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, shared.app_csp.clone());
    response
}

async fn app_js() -> Response {
    file(APP_JS, "text/javascript; charset=utf-8")
}

async fn app_css() -> Response {
    file(APP_CSS, "text/css; charset=utf-8")
}

/// スマホの画面の Service Worker（`/app/` の下を受け持つ）。tanacode と同じく、ログインしている間だけ配り、キャッシュさせない
/// （`with_base` が no-store を付ける）。Service Worker は何も取りに行かないので、CSP は何も許さない。
async fn app_service_worker(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if session_of(&shared, &headers, false).is_none() {
        return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    }
    with_base(
        (
            [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
            APP_SERVICE_WORKER,
        )
            .into_response(),
        BASE_CSP,
    )
}

/// 動画の中身（`remote_media`）。Cookie のセッションと、そのセッションの WebSocket で発行した ID の両方がそろったときだけ、頼まれた範囲を
/// 少しずつ送る。どこで断ったかは相手に教えない。
async fn media(
    State(shared): State<Arc<Shared>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
) -> Response {
    let missing = || reply(StatusCode::NOT_FOUND, json!({ "error": "not found" }));
    let text = |name: header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    // 動画の部品からの読み込みだけに応える（知らせないブラウザもある）
    let elsewhere = headers
        .get("sec-fetch-dest")
        .is_some_and(|dest| dest != "video");
    let Some(session) = session_of(&shared, &headers, false).filter(|_| !elsewhere) else {
        return missing();
    };
    let Some(opened) = shared.media.get(&session, &id) else {
        return missing();
    };
    let size = opened.size;
    let tag = format!("\"{}\"", &opened.id[..16]);
    let same = text(header::IF_RANGE).is_none_or(|known| known == tag);
    let span = crate::remote_media::Span::of(text(header::RANGE).filter(|_| same), size);
    let (status, from, length) = match span {
        crate::remote_media::Span::Whole => (StatusCode::OK, 0, size),
        crate::remote_media::Span::Part(from, to) => {
            (StatusCode::PARTIAL_CONTENT, from, to - from + 1)
        }
        crate::remote_media::Span::Outside => (StatusCode::RANGE_NOT_SATISFIABLE, 0, 0),
    };
    let mime = opened.format.mime();
    let body = if length == 0 || method == axum::http::Method::HEAD {
        Body::empty()
    } else {
        let Some(sending) = shared.media.send(&session) else {
            return reply(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "busy" }));
        };
        let auth = shared.auth.clone();
        let alive = move |one: &str| auth.lock().session_alive(one);
        let range = (from, length);
        Body::from_stream(shared.media.stream(opened, sending, range, alive))
    };
    let mut response = with_base((status, body).into_response(), BASE_CSP);
    let mut put = |name: header::HeaderName, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    };
    put(header::CONTENT_TYPE, mime.to_owned());
    put(header::CONTENT_LENGTH, length.to_string());
    put(header::CONTENT_DISPOSITION, "inline".to_owned());
    put(header::ACCEPT_RANGES, "bytes".to_owned());
    put(header::ETAG, tag);
    match status {
        StatusCode::PARTIAL_CONTENT => put(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{size}", from + length - 1),
        ),
        StatusCode::RANGE_NOT_SATISFIABLE => {
            put(header::CONTENT_RANGE, format!("bytes */{size}"));
        }
        _ => {}
    }
    response
}

/// スマホの画面の WebSocket。GET なので `guard` は Origin を見ない。ここで Origin・Cookie・つないでいる数を確かめる。
async fn ws_upgrade(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    axum::extract::ConnectInfo(heard): axum::extract::ConnectInfo<Heard>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let origin_ok = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin == shared.rp.origin);
    if !origin_ok {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let Some(token) = cookie(&headers, SESSION_COOKIE) else {
        return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    };
    if shared.auth.lock().session(&token, false).is_none() {
        return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    }
    let clients = shared.link.clients.clone();
    if !take_slot(&clients) {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "too many clients" }),
        );
    }
    let guard = ClientGuard(shared.clone());
    // つながった数が増えたので、画面を起こして一覧と会話を作らせる（画面は見回りで待たない）。
    repaint(&shared);
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| async move {
            let _guard = guard;
            serve_client(shared, socket, token, heard).await;
        })
}

/// つないでいる数が上限より少なければ 1 つ増やし、増やせたかを返す。
/// （`fetch_update` は新しい Rust で非推奨になり、代わりの `try_update` は古い Rust に無いので、自分で回す。）
fn take_slot(clients: &AtomicUsize) -> bool {
    let mut count = clients.load(Ordering::SeqCst);
    while count < MAX_CLIENTS {
        match clients.compare_exchange_weak(count, count + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(now) => count = now,
        }
    }
    false
}

/// 接続ごとの番号（見ている会話を控えるときの鍵）。
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

/// 接続が見ている会話の控え。接続が終わったら消す。
struct ViewingGuard {
    viewing: crate::remote_app::Viewing,
    commands: crate::remote_app::Commands,
    connection: u64,
    heard: Heard,
}

impl ViewingGuard {
    fn start(link: &Link, device: String, heard: Heard) -> Self {
        let connection = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
        link.viewing.update(connection, |seen| {
            seen.device = device;
            seen.visible = true;
        });
        Self {
            viewing: link.viewing.clone(),
            commands: link.commands.clone(),
            connection,
            heard,
        }
    }

    fn update(&self, change: impl FnOnce(&mut crate::remote_app::Seen)) {
        self.viewing.update(self.connection, change);
    }

    /// 応答が無くなった。会話を見ていないとみなす。
    fn silent(&self) {
        let missed = self.viewing.update(self.connection, |seen| {
            seen.silent = true;
            seen.missed
                .take()
                .map(|missed| (seen.device.clone(), missed))
        });
        self.tell_missed(missed);
    }

    /// 伝文か ping の応答が届いた。
    fn answered(&self) {
        self.update(|seen| seen.silent = false);
    }

    /// 見ているとみなして送らなかった回答待ちの知らせのあとに、スマホから何も届いていなければ、画面にも届いていない。
    /// Mac の画面に渡し、まだ待っていればプッシュ通知を送らせる。
    fn tell_missed(&self, missed: Option<(String, (crate::remote_push::Notice, u64))>) {
        if let Some((device, (notice, order))) = missed
            && order > self.heard.last().1
        {
            let _ = self
                .commands
                .send(Command::Missed(crate::remote_push::Notice {
                    only: Some(device),
                    ..notice
                }));
            crate::wake::wake();
        }
    }
}

impl Drop for ViewingGuard {
    fn drop(&mut self) {
        let missed = self
            .viewing
            .remove(self.connection)
            .and_then(|seen| seen.missed.map(|missed| (seen.device, missed)));
        self.tell_missed(missed);
    }
}

/// スマホから最後に何かが届いた時刻。伝文ではなく TCP で届いたバイトで数えるので、大きな添付を受け取っている途中も進みます。
#[derive(Clone)]
struct Heard {
    clock: Clock,
    /// 時刻と、順番（`remote_app::next_order`）。
    last: Arc<Mutex<(std::time::Instant, u64)>>,
}

impl Heard {
    fn new(clock: Clock) -> Self {
        let last = Arc::new(Mutex::new((clock.now(), crate::remote_app::next_order())));
        Self { clock, last }
    }

    fn last(&self) -> (std::time::Instant, u64) {
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn mark(&self) {
        *self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            (self.clock.mark(), crate::remote_app::next_order());
    }
}

/// 届いたバイトの時刻を控える待ち受け。
struct HeardListener {
    listener: tokio::net::TcpListener,
    clock: Clock,
}

struct HeardStream {
    stream: tokio::net::TcpStream,
    heard: Heard,
}

impl axum::serve::Listener for HeardListener {
    type Io = HeardStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, address) = axum::serve::Listener::accept(&mut self.listener).await;
        let heard = Heard::new(self.clock.clone());
        (HeardStream { stream, heard }, address)
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, HeardListener>>
    for Heard
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, HeardListener>) -> Self {
        stream.io().heard.clone()
    }
}

impl tokio::io::AsyncRead for HeardStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let polled = std::pin::Pin::new(&mut self.stream).poll_read(cx, buffer);
        if buffer.filled().len() > before {
            self.heard.mark();
        }
        polled
    }
}

impl tokio::io::AsyncWrite for HeardStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn poll_write_vectored(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write_vectored(cx, data)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

async fn listen(
    listener: tokio::net::TcpListener,
    router: Router,
    clock: Clock,
) -> std::io::Result<()> {
    axum::serve(
        HeardListener { listener, clock },
        router.into_make_service_with_connect_info::<Heard>(),
    )
    .await
}

/// 1 つの伝文で送る大きさの上限（バイト）。これより長い物は分けて送ります。分けた物が届くたびに、スマホの画面は接続が
/// 生きているとわかり、Mac には 1 つごとの ping への応答が届くので、遅い回線でも時間の見積もりをせずに済みます。
/// この大きさが `Pulse::silent` の間に届かない回線（毎秒 1.5 KB 未満）は、切れているとみなします。
const PART_BYTES: usize = 64 * 1024;
/// 分けた伝文の頭の文字（続きがある・最後）。分けない伝文は JSON なので `{` で始まります（`link.js` の `join`）。
const PART_MORE: char = '+';
const PART_LAST: char = '=';

/// 1 つのスマホへの接続の、送る側と生存確認。
struct Wire {
    socket: WebSocket,
    viewing: ViewingGuard,
    pulse: Pulse,
    /// 分けた伝文を読める画面か（画面が `hello` で示す）。
    parts: bool,
    /// 詰まっていた書き込みが最後に進んだ時刻。長い伝文を送っている間は受け取りをしないので、応答の代わりに見ます。
    moved: std::time::Instant,
}

impl Wire {
    fn quiet(&self) -> Duration {
        quiet(&self.viewing, &self.pulse, self.moved)
    }

    /// 応答の無い時間を見る。長ければ会話を見ていないとみなし、切るべきなら偽。
    fn alive(&self) -> bool {
        let quiet = self.quiet();
        if quiet >= self.pulse.silent {
            self.viewing.silent();
        }
        quiet < self.pulse.lost
    }

    /// 次に `alive` を見るまでの時間。
    fn next_check(&self) -> Duration {
        self.pulse.next_look(self.quiet())
    }

    async fn send(&mut self, text: String) -> bool {
        if !self.parts || text.len() <= PART_BYTES {
            return self.push(Message::Text(text.into())).await;
        }
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (part, next) = rest.split_at(rest.floor_char_boundary(PART_BYTES));
            let mark = if next.is_empty() {
                PART_LAST
            } else {
                PART_MORE
            };
            if !self
                .push(Message::Text(format!("{mark}{part}").into()))
                .await
                || !self.push(Message::Ping(Vec::new().into())).await
            {
                return false;
            }
            rest = next;
        }
        true
    }

    /// 送れたか。応答の無いスマホへの書き込みは止まったままになるので、待つ間も生存を確かめる。
    async fn push(&mut self, message: Message) -> bool {
        let (viewing, pulse, moved) = (&self.viewing, &self.pulse, self.moved);
        let mut sending = std::pin::pin!(self.socket.send(message));
        // すぐ書けたのは手元のバッファに入っただけなので、進んだとは数えない
        tokio::select! {
            biased;
            sent = &mut sending => return sent.is_ok(),
            () = std::future::ready(()) => {}
        }
        loop {
            let quiet = quiet(viewing, pulse, moved);
            if quiet >= pulse.silent {
                viewing.silent();
            }
            if quiet >= pulse.lost {
                return false;
            }
            tokio::select! {
                sent = &mut sending => {
                    self.moved = pulse.clock.mark();
                    return sent.is_ok();
                }
                () = tokio::time::sleep(pulse.next_look(quiet)) => {}
            }
        }
    }
}

/// スマホから何も届かず、詰まっていた書き込みも進んでいない時間。
fn quiet(viewing: &ViewingGuard, pulse: &Pulse, moved: std::time::Instant) -> Duration {
    let last = viewing.heard.last().0.max(moved);
    pulse.clock.now().saturating_duration_since(last)
}

/// つないでいる数を、接続が終わったら戻す。
struct ClientGuard(Arc<Shared>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        let link = &self.0.link;
        if link.clients.fetch_sub(1, Ordering::SeqCst) == 1 {
            link.stall.disconnected();
            // 先に作っておいた一覧を捨てさせる。
            repaint(&self.0);
        }
    }
}

async fn close(socket: &mut WebSocket, code: u16) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}

/// 次に扱う伝文。
enum Incoming {
    /// 開いた場所が写しに入るのを待つ間に受け取っておいた物と、届いた時刻。
    Held(Value, std::time::Instant),
    /// 今届いた物。
    Received(Option<Result<Message, axum::Error>>),
}

/// 取っておいた伝文 `held` があれば先に返し、無ければ届くのを待つ。`place_missing` の間は `held` を扱わない。
async fn next_message(
    socket: &mut WebSocket,
    held: &mut std::collections::VecDeque<(Value, std::time::Instant)>,
    place_missing: bool,
) -> Incoming {
    if !place_missing && let Some((message, at)) = held.pop_front() {
        return Incoming::Held(message, at);
    }
    Incoming::Received(socket.recv().await)
}

/// 1 つのスマホの画面とのやりとり。最初の伝文で券を示させ、あとは一覧と開いている会話を出し、頼みを Mac の画面へ渡す。
async fn serve_client(shared: Arc<Shared>, mut socket: WebSocket, token: String, heard: Heard) {
    let hello = tokio::time::timeout(HELLO_TIMEOUT, socket.recv()).await;
    let hello = match hello {
        Ok(Some(Ok(Message::Text(text)))) => {
            body(text.as_str()).filter(|hello| hello["type"] == "hello")
        }
        _ => None,
    };
    let ticket = hello
        .as_ref()
        .and_then(|hello| hello["ticket"].as_str().map(str::to_owned));
    // 会話の差分（`conversation_patch`）を当てられる画面か（画面が `hello` で示す）。前の版の画面（Mac をアップデートした
    // あとも、開いたままのスマホの画面）は差分を読めないので、今までどおり変わるたびに全部を送る
    let patches = hello.as_ref().is_some_and(|hello| hello["patch"] == true);
    let session_id = ticket.and_then(|ticket| shared.auth.lock().take_ticket(&ticket, &token));
    repaint(&shared);
    let Some(session_id) = session_id else {
        return close(&mut socket, 4401).await;
    };
    // この画面がどの会話を前に出して見ているかを控える（その会話の知らせは、この端末へプッシュ通知を送らない）。
    // つないだ直後は前に出ている
    let device = shared
        .auth
        .lock()
        .session_device(&session_id)
        .unwrap_or_default();
    let viewing = ViewingGuard::start(&shared.link, device, heard);
    let pulse = shared.watchers.pulse.clone();
    let mut beat = tokio::time::interval(pulse.every);
    beat.reset();
    let mut wire = Wire {
        socket,
        viewing,
        pulse,
        parts: hello.as_ref().is_some_and(|hello| hello["parts"] == true),
        moved: shared.watchers.pulse.clock.now(),
    };
    let mut snapshot = shared.link.snapshot.clone();
    let mut opened: Option<String> = None;
    // スマホが頼んだ件数と、開いてから中身を送り始めるまでの計測（種類と、開いた伝文が届いた時刻）
    let mut opened_depth = 0;
    let mut opening: Option<(crate::stall::Wait, std::time::Instant)> = None;
    let mut sent_list: Option<Arc<str>> = None;
    // 送った自分のアイコン（画像なので、前に出たときにも送り直さず、変わったときだけ送る。画面は接続の間、持ち続ける）
    let mut sent_icon: Arc<str> = Arc::default();
    // 送った顔とスタンプの絵（自分のアイコンと同じく、変わったときだけ送る）
    let mut sent_faces: Arc<str> = Arc::default();
    // 前に送った会話（エージェントの鍵と中身。無い会話は中身が `None`）。`None` なら次は全部を送る
    let mut sent_conversation: Option<(String, Option<Arc<crate::remote_app::Conversation>>)> =
        None;
    // 会話を送った通し番号（この接続の中で、全部・差分のどちらも 1 つ進める）。差分には、当てる元の番号（`base`）を
    // 付け、スマホは手元の番号と合わなければ全部を取り直す（`resync`）
    let mut conversation_seq = 0u64;
    // 前に見たずれの備えの番号（`Snapshot::resync`。進んだら全部を送り直す）
    let mut resync = shared.link.snapshot.borrow().resync;
    // 画面が前に出ているか（つないだ直後は前に出ている。`ViewingGuard::start` と同じ）
    let mut visible = true;
    let mut alive = tokio::time::interval(ALIVE_CHECK);
    // 見張っている物（読み書きする場所・スマホが送った形のパス・最後に見た様子）
    let mut watching: Option<(
        std::path::PathBuf,
        String,
        Option<crate::remote_contents::Stamp>,
    )> = None;
    // その場所の OS の見張り（前に出ている間だけ付ける。持っている間だけ見張り、捨てると tokio の糸を止めずに外れる）と、
    // 変わったときに起こす印（`remote_watch`）
    // 付け替え・外しは代入で捨てて行う
    let mut file_watch: Option<crate::remote_watch::FileWatch> = None;
    // 見張る場所が無い間に、代わりに近い親フォルダを見てよい範囲（見張りを頼まれたときの作業フォルダと追加したフォルダ）
    let mut watch_bounds: Vec<std::path::PathBuf> = Vec::new();
    let file_changed = Arc::new(tokio::sync::Notify::new());
    // 前に見たずれの備えの番号（進んだら、見張っている場所の様子を見直す。知らせを取りこぼしたときの備え）
    let mut file_resync = shared.link.snapshot.borrow().resync;
    // 変更の一覧（ソース管理）を開いている会話（エージェントの鍵）と、その作業フォルダと git の置き場の OS の見張り（前に出て
    // いる間だけ）。作業フォルダは、付けるとき・ずれの備えの見直しのときに、その時の写しから引き直す（開いた時に作業フォルダが
    // 決まっていなくても、決まったあとの見直しで付く）。git の様子が変わりうる知らせが来たら、`SCM_GAP` に 1 回までにまとめて
    // `scm_changed` を送り、スマホが読み直す（前の 5 秒ごとの読み直しの代わり。Mac の画面のソース管理と同じく、変わったとき
    // だけ読み直す）。見張りを付けられなかったときは、ずれの備えの見直しで付け直す
    let mut scm_agent: Option<String> = None;
    // 見ているのが 2 つ目以降の作業フォルダなら、その絶対パス（無ければ null）
    let mut scm_root = Value::Null;
    let mut scm_watch: Option<crate::remote_watch::FileWatch> = None;
    let scm_changed = Arc::new(tokio::sync::Notify::new());
    let mut scm_due: Option<tokio::time::Instant> = None;
    let mut scm_sent = tokio::time::Instant::now() - SCM_GAP;
    // 決まり・設定のファイルの見比べを、知らせの多い間は見張りの側が飛ばすので、まとめの終わり（`RECHECK_GAP` のあと）に
    // 1 回見比べる時刻（最後の変化を取りこぼさない。変わっていたら読み直させる）
    let mut scm_recheck: Option<tokio::time::Instant> = None;
    // 見張り（開いているファイル・変更の一覧）を付けられなかったときの付け直し（`AttachRetry`）
    let mut attach = AttachRetry::new();
    let watchers = shared.watchers.clone();
    // 別のタスクで済んだ頼みの返事の伝文（Mac への知らせはタスクの中で送る）
    let (answered_tx, mut answered_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    // この接続で同時に動かす頼みの数
    let running = Arc::new(tokio::sync::Semaphore::new(MAX_RUNNING_CALLS));
    // ターミナルに打つ頼みは、受けた順に 1 つずつ渡す（続けて押したキーの順を変えない・同時の数の上限で捨てない）。
    // 渡すのはターミナルごとの書き込みの糸に積むだけなので待たされないが、返事はループの外の 1 本の列で順に作る
    let (typing, mut typed) =
        tokio::sync::mpsc::channel::<(u64, Value, Arc<Snapshot>)>(MAX_QUEUED_TYPING);
    {
        let (shared, answered) = (shared.clone(), answered_tx.clone());
        tokio::spawn(async move {
            while let Some((id, message, current)) = typed.recv().await {
                let kind = crate::remote_terminal::TermKind::Write;
                let reply = answer_terminal(&shared, &current, id, kind, &message);
                let _ = answered.send(reply);
            }
        });
    }
    // プッシュ通知の頼みは、受けた順に 1 つずつ応える（置くと外すが入れ替わらないように）。接続が終わると止まる
    // 順番待ちに上限は置かない。受ける伝文は 10 秒に `MAX_MESSAGES_PER_10S` 通までで、超えたら接続を閉じるので、
    // 溜まる数もそれで抑えられる（1 つの頼みはキーチェーンかデータベースを 1 回読み書きするだけ）
    let (push_calls, mut push_queue) =
        tokio::sync::mpsc::unbounded_channel::<(u64, crate::remote_push::PushCall, Value)>();
    {
        let (shared, answered, session) = (shared.clone(), answered_tx.clone(), session_id.clone());
        tokio::spawn(async move {
            while let Some((id, kind, message)) = push_queue.recv().await {
                let reply = answer_push(&shared, &session, id, kind, &message).await;
                let _ = answered.send(reply);
            }
        });
    }
    // 見ているターミナル（持ち主・ID・最後に送った中身）。見ている間だけ、変わった所を送る。中身が変わった知らせ
    // （`Terminals::changes`）を受けたら送り、続けて変わる間は `TICK` に 1 回までにまとめる（時計で見回らない）
    let mut terminal: Option<(String, String, Option<crate::remote_terminal::Screen>)> = None;
    let mut terminal_changes = shared.link.terminals.changes();
    // 次に送る時刻（知らせを受けてから、前に送ってから `TICK` たつまで待つ）と、前に送った時刻
    let mut terminal_due: Option<tokio::time::Instant> = None;
    let mut terminal_sent = tokio::time::Instant::now() - crate::remote_terminal::TICK;
    // 映しているブラウザのタブ（接続が終わると、手放して映すのをやめる。持ち主の見分けは映し始めた頼みの番号）
    let mut mirroring = crate::remote_browser::Mirroring::new();
    // 映し始める頼みの通し番号。始めるのはブラウザの返事を待つので別のタスクで動かし、済んだら `started` で受ける。
    // 待つ間に止められた・次を頼まれたら、番号が変わっているので捨てる
    let mut mirror_turn = 0u64;
    let (started_tx, mut started) =
        tokio::sync::mpsc::unbounded_channel::<(u64, Option<crate::remote_browser::Mirror>)>();
    // 映しているタブへの操作は、受けた順に 1 つずつ送る（別のタスクで。ブラウザの返事を待つ間もループは止めない）。
    // 並べておける数を超えたら捨てて、スマホに知らせる（1 つは多くても 1 万字なので、溜まる量はこの数で決まる）
    let (mirror_inputs, mut mirror_queue) = tokio::sync::mpsc::channel::<(
        crate::cdp::Cdp,
        String,
        Option<(f64, f64)>,
        crate::remote_browser::Input,
    )>(crate::remote_browser::MAX_QUEUED_INPUT);
    tokio::spawn(async move {
        while let Some((cdp, session, page, input)) = mirror_queue.recv().await {
            crate::remote_browser::dispatch(&cdp, &session, page, &input).await;
        }
    });
    let mut window = tokio::time::Instant::now();
    let mut received = 0u32;
    // 開いたチャンネルやスレッドが Mac の写し（`Snapshot`）に入るまで、続きの伝文を扱わずに待つ期限
    let mut place_deadline = tokio::time::Instant::now();
    // その間に届いた伝文（数え終えて、まだ扱っていない物。届いた順）
    let mut held = std::collections::VecDeque::new();
    loop {
        // 見張りが要るのに付いていなければ、付け直しを決める（付いていれば試した回数を戻す）
        let missing = visible
            && ((watching.is_some() && file_watch.is_none())
                || (scm_agent.is_some() && scm_watch.is_none()));
        attach.plan(missing, tokio::time::Instant::now(), watchers.first_wait);
        #[cfg(test)]
        {
            *watchers
                .retry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = attach;
        }
        // 出すもの（一覧と開いている会話）が変わっていれば出す。画面が裏に回っている間は送らない（前に出たら、送った物の
        // 控えを捨ててあるので、そのときの物を全部送る）
        let current: Arc<Snapshot> = snapshot.borrow_and_update().clone();
        // 今の変更の一覧の見張りの、見比べの口（付け替えたら新しい物を待つ）
        let scm_rules = scm_watch
            .as_ref()
            .and_then(crate::remote_watch::FileWatch::rules);
        let scm_wanted = scm_rules.as_ref().map(crate::remote_watch::Rules::wanted);
        if visible && sent_icon != current.user_icon {
            let message = json!({ "type": "user_icon", "data": &*current.user_icon }).to_string();
            if !wire.send(message).await {
                return;
            }
            sent_icon = current.user_icon.clone();
        }
        if visible && sent_faces != current.faces {
            let message = format!("{{\"type\":\"faces\",\"data\":{}}}", current.faces);
            if !wire.send(message).await {
                return;
            }
            sent_faces = current.faces.clone();
        }
        if visible && sent_list.as_ref() != Some(&current.list) && !current.list.is_empty() {
            let message = format!("{{\"type\":\"list\",\"data\":{}}}", current.list);
            if !wire.send(message).await {
                return;
            }
            sent_list = Some(current.list.clone());
        }
        // ずれの備え: 番号が進んだら（Mac の画面の見直しに合わせて数分に 1 回）、見張っている場所の様子を見直す
        // （OS の知らせを取りこぼしていても残さない）
        if current.resync != file_resync {
            file_resync = current.resync;
            if visible
                && let Some(message) = restamp(&mut watching, false).await
                && !wire.send(message).await
            {
                return;
            }
            // 開いているファイルの見張りを付けられていなければ、付け直す（並んで多くの見張りを作ったときなどに、OS が断ること
            // がある）
            // 付いていれば、リンクの付け替えを解き直す（親フォルダを見張らないので、リンクの付け替えはここでも気づく）
            if visible && let Some((path, _, _)) = &watching {
                file_watch = crate::remote_watch::FileWatch::refresh_blocking(
                    file_watch.take(),
                    path.clone(),
                    watch_bounds.clone(),
                    file_changed.clone(),
                )
                .await;
            }
            // 変更の一覧も読み直させ、見張りが無ければ（付けられなかった・作業フォルダがあとで決まった）付け直す。作業フォルダの
            // 外の無視の決まり・設定のファイルが、できた・消えたとき（見張れないので見比べる）も付け直す
            if visible && scm_agent.is_some() {
                if scm_watch
                    .as_ref()
                    .is_some_and(|watch| watch.outside_moved() || watch.stale())
                {
                    drop(scm_watch.take());
                }
                if scm_watch.is_none() {
                    scm_watch = start_scm_watch(
                        &watchers,
                        &current,
                        (scm_agent.as_deref(), &scm_root),
                        &scm_changed,
                    )
                    .await;
                }
                scm_due.get_or_insert_with(tokio::time::Instant::now);
            }
        }
        // Mac がまだ作っていない会話（読んでいない・前に出たばかりで作られていない）は、作られるまで待つ（null を出すと、
        // スマホが無い会話として閉じるため）
        if let Some(key) = opened.as_ref().filter(|key| {
            visible && !current.waits_for(key) && !current.is_short(key, opened_depth)
        }) {
            // ずれの備えの番号が進んだら、差分でなく全部を送り直す
            if current.resync != resync {
                resync = current.resync;
                sent_conversation = None;
            }
            // 無い会話（アーカイブした・消えた）は null を出す
            let conversation = current.conversations.get(key).cloned();
            if let Some(message) = conversation_message(
                key,
                sent_conversation.as_ref(),
                conversation.as_ref(),
                patches,
                &mut conversation_seq,
            ) {
                if let Some((wait, since)) = opening.take() {
                    shared.link.stall.record(wait, since.elapsed());
                }
                if !wire.send(message).await {
                    return;
                }
                sent_conversation = Some((key.clone(), conversation));
            }
        }
        // チャンネルとスレッドの作業フォルダやターミナルは、スマホが開いている間だけ写しに入る。つなぎ直した直後は
        // まだ入っていないので、入る前に続きの伝文（ターミナルを見る・ファイルを読むなど）を扱うと、場所が無い物として
        // 捨ててしまう。届いた順のまま `held` に取っておき、接続の確認（`check`）にだけすぐ答える
        let place_missing = opened
            .as_deref()
            .is_some_and(|key| current.lacks_posts(key))
            && tokio::time::Instant::now() < place_deadline;
        tokio::select! {
            changed = snapshot.changed() => {
                if changed.is_err() {
                    return close(&mut wire.socket, 1001).await;
                }
            }
            // 期限が来たら、写しに無いまま続きを扱う（上で判定し直す）
            _ = tokio::time::sleep_until(place_deadline), if place_missing => {}
            Some(reply) = answered_rx.recv() => {
                if !wire.send(reply).await {
                    return;
                }
            }
            Some((turn, mirror)) = started.recv() => {
                match mirror {
                    // 待つ間に止められた・次を頼まれた。手放すとタブの列に「止める」を積む（あとから同じタブを
                    // 映し始めた頼みがあれば、そちらが持ち主なので止まらない）
                    Some(mirror) if turn != mirror_turn => drop(mirror),
                    Some(mirror) => mirroring.install(mirror),
                    None if turn == mirror_turn => {
                        let message = json!({ "type": "mirror_stopped" }).to_string();
                        if !wire.send(message).await {
                            return;
                        }
                    }
                    None => {}
                }
            }
            wake = mirroring.next() => {
                use crate::remote_browser::Wake;
                let mut stopped = false;
                let mut reason = None;
                let mut frame = None;
                match wake {
                    Wake::Event(event) => {
                        // 同じタブを別の接続が映し始めた・タブが閉じたら止める
                        if !mirroring.owned()
                            || mirroring.get_mut().is_some_and(|mirror| mirror.detached(&event))
                        {
                            stopped = true;
                        } else if let Some(mirror) = mirroring.get_mut() {
                            frame = mirror.frame(&event, tokio::time::Instant::now());
                        }
                    }
                    // 知らせを取りこぼした。止めずに、すぐ ack して映し続ける（取りこぼした絵は捨てる。tanacode と同じ）。
                    // 閉じた知らせを落としていても、タブが無ければ ack が通らず `Trouble::Gone` で止まる。
                    // タブはあるのに断られ続けたとき（`Trouble::Refused`）も、止めて知らせる（スマホは映し直せる）
                    Wake::Lagged => {
                        if let Some(mirror) = mirroring.get_mut() {
                            mirror.recover();
                        }
                    }
                    Wake::Closed => stopped = true,
                    Wake::Trouble(trouble) => {
                        stopped = true;
                        reason = Some(trouble.id());
                    }
                    Wake::AckDue => {
                        if let Some(mirror) = mirroring.get_mut() {
                            mirror.ack();
                        }
                    }
                }
                if stopped {
                    mirroring.clear();
                    // 止まったわけ（ack が通らなかったときだけ。タブが無い・断られ続けた）
                    let mut message = json!({ "type": "mirror_stopped" });
                    if let Some(reason) = reason {
                        message["reason"] = json!(reason);
                    }
                    frame = Some(message.to_string());
                }
                if let Some(message) = frame
                    && !wire.send(message).await
                {
                    return;
                }
            }
            // ターミナルの中身が変わった知らせ。前に送ってから `TICK` たっていればすぐ、まだなら残りの時間のあとに送る
            // （待つ間に来た知らせは、その 1 回にまとまる）。知らせの口が閉じることは無い（`Terminals` を持っている）
            Ok(()) = terminal_changes.changed(), if terminal.is_some() && terminal_due.is_none() => {
                terminal_due = Some((terminal_sent + crate::remote_terminal::TICK).max(tokio::time::Instant::now()));
            }
            _ = tokio::time::sleep_until(terminal_due.unwrap_or_else(tokio::time::Instant::now)), if terminal_due.is_some() => {
                terminal_due = None;
                terminal_sent = tokio::time::Instant::now();
                // ここまでに来た知らせは、この 1 回で送る中身に入っている
                terminal_changes.borrow_and_update();
                if let Some((owner, id, sent)) = &mut terminal {
                    let message = match crate::remote_terminal::screen(&shared.link.terminals, owner, id) {
                        Some(now) => {
                            let message = crate::remote_terminal::screen_message(id, sent.as_ref(), &now);
                            *sent = Some(now);
                            message
                        }
                        // 閉じた（Mac やエージェントが閉じた）ら知らせて、見るのをやめる
                        None => {
                            let message = json!({ "type": "term_closed", "terminal": id }).to_string();
                            terminal = None;
                            Some(message)
                        }
                    };
                    if let Some(message) = message
                        && !wire.send(message).await
                    {
                        return;
                    }
                }
            }
            // 変更の一覧の作業フォルダの下で、git の様子が変わりうる知らせ。前に送ってから `SCM_GAP` たっていればすぐ、
            // まだなら残りの時間のあとに送る（待つ間に来た知らせは、その 1 回にまとまる）
            () = scm_changed.notified(), if scm_due.is_none() => {
                if visible && scm_agent.is_some() {
                    scm_due = Some((scm_sent + SCM_GAP).max(tokio::time::Instant::now()));
                    // git の置き場が変わった（git でなかった作業フォルダに `.git` ができたなど）なら、求め直して付け直す
                    if scm_watch.as_ref().is_some_and(crate::remote_watch::FileWatch::stale) {
                        // 前の見張りを先に外してから付ける
                        drop(scm_watch.take());
                        let current: Arc<Snapshot> = snapshot.borrow().clone();
                        scm_watch = start_scm_watch(&watchers, &current, (scm_agent.as_deref(), &scm_root), &scm_changed).await;
                    }
                }
            }
            // 見張りの側が、知らせの多い間に決まり・設定のファイルを見比べなかった。まとめの終わりに見比べる
            () = async { if let Some(wanted) = &scm_wanted { wanted.notified().await } else { std::future::pending().await } }, if scm_recheck.is_none() && scm_wanted.is_some() => {
                scm_recheck = Some(tokio::time::Instant::now() + crate::remote_watch::RECHECK_GAP);
            }
            _ = tokio::time::sleep_until(scm_recheck.unwrap_or_else(tokio::time::Instant::now)), if scm_recheck.is_some() => {
                scm_recheck = None;
                // stat と、見張りの糸の見分けを待つことがあるので、止まってよい糸で行う
                let changed = match scm_rules.clone() {
                    Some(rules) => tokio::task::spawn_blocking(move || rules.recheck()).await.unwrap_or(false),
                    None => false,
                };
                if changed && visible && scm_agent.is_some() {
                    // 設定が変わった・外のファイルができた・消えたなら付け直す（前の見張りを先に外す）
                    if scm_watch.as_ref().is_some_and(crate::remote_watch::FileWatch::stale) {
                        drop(scm_watch.take());
                        let current: Arc<Snapshot> = snapshot.borrow().clone();
                        scm_watch = start_scm_watch(&watchers, &current, (scm_agent.as_deref(), &scm_root), &scm_changed).await;
                    }
                    scm_due.get_or_insert_with(|| (scm_sent + SCM_GAP).max(tokio::time::Instant::now()));
                }
            }
            // 付けられなかった見張りの付け直し（回数で区切る。区切りまで付かなければ、ずれの備えの見直しに任せる）
            _ = tokio::time::sleep_until(attach.next.unwrap_or_else(tokio::time::Instant::now)), if attach.next.is_some() => {
                attach.fire();
                if visible {
                    if file_watch.is_none() && let Some((path, _, _)) = &watching {
                        file_watch = crate::remote_watch::FileWatch::start_blocking(path.clone(), watch_bounds.clone(), file_changed.clone()).await;
                    }
                    if scm_watch.is_none() && scm_agent.is_some() {
                        let current: Arc<Snapshot> = snapshot.borrow().clone();
                        scm_watch = start_scm_watch(&watchers, &current, (scm_agent.as_deref(), &scm_root), &scm_changed).await;
                        // 付いたら、付くまでの間の変化を読み直させる
                        if scm_watch.is_some() {
                            scm_due.get_or_insert_with(tokio::time::Instant::now);
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(scm_due.unwrap_or_else(tokio::time::Instant::now)), if scm_due.is_some() => {
                scm_due = None;
                scm_sent = tokio::time::Instant::now();
                if visible && scm_agent.is_some() {
                    let message = json!({ "type": "scm_changed" }).to_string();
                    if !wire.send(message).await {
                        return;
                    }
                }
            }
            () = file_changed.notified() => {
                // OS が、見張っている場所（無い間は代わりに見ている親フォルダ）で何か変わったと知らせた（重なった知らせは印の 1 つにまとまる）。
                // 様子が変わっていたときだけスマホに知らせる（前の場所の見張りの知らせが遅れて来ても、今の場所を見るだけ）
                if !visible {
                    continue;
                }
                // 代わりに見ていた親フォルダの下に場所ができた・リンクの行き先が変わっていたら、今の実体に付け直す
                if let Some((path, _, _)) = &watching {
                    file_watch = crate::remote_watch::FileWatch::refresh_blocking(
                        file_watch.take(),
                        path.clone(),
                        watch_bounds.clone(),
                        file_changed.clone(),
                    )
                    .await;
                }
                if let Some(message) = restamp(&mut watching, false).await
                    && !wire.send(message).await
                {
                    return;
                }
            }
            _ = alive.tick() => {
                if !shared.auth.lock().session_alive(&session_id) {
                    return close(&mut wire.socket, 4401).await;
                }
            }
            () = tokio::time::sleep(wire.next_check()) => {
                if !wire.alive() {
                    return;
                }
            }
            _ = beat.tick() => {
                let message = json!({ "type": "beat" }).to_string();
                if !wire.push(Message::Ping(Vec::new().into())).await || !wire.send(message).await {
                    return;
                }
            }
            incoming = next_message(&mut wire.socket, &mut held, place_missing), if !place_missing || held.len() < MAX_HELD => {
                if !shared.auth.lock().session_alive(&session_id) {
                    return close(&mut wire.socket, 4401).await;
                }
                let (message, heard_at) = match incoming {
                    Incoming::Held(message, at) => (message, at),
                    Incoming::Received(message) => {
                        let heard_at = std::time::Instant::now();
                        wire.viewing.answered();
                        let message = match message {
                            Some(Ok(message)) => message,
                            // 伝文が上限より大きければ、閉じる印（1009）を送ってから切る。ほかの読めなさ（切れた）は、そのまま終える
                            Some(Err(error)) if too_big(&error) => {
                                return close(&mut wire.socket, CLOSE_TOO_BIG).await;
                            }
                            _ => return,
                        };
                        let text = match message {
                            Message::Text(text) => text,
                            Message::Close(_) => return,
                            _ => continue,
                        };
                        let parsed = body(text.as_str());
                        // ターミナルに打つ頼みは、伝文の数の上限に数えない（直に打つと 1 字で 1 通になるため）。
                        // 打つ頼みは、ターミナルごとの書き込みの列のバイトの上限（`terminal::MAX_PENDING_INPUT`）で守る
                        // 映しているタブへの操作と描き終えた知らせも数えない（描き終えた知らせは絵ごとに 1 通、操作はなぞると続く。
                        // 操作は並べておける数、知らせは送った絵の数で溜まる量が決まる）
                        // ファイルの添付と保存の頼みも数えない（小さなファイルをたくさん添える・大きなファイルを分けて頼むと続く。
                        // 前の返事を待って次を頼み、同時に動く数は `MAX_RUNNING_CALLS` で決まる）
                        let is_typing = parsed.as_ref().is_some_and(|message| {
                            (message["type"] == "call"
                                && (is_term_write(message)
                                    || message["kind"]
                                        .as_str()
                                        .and_then(crate::remote_files::FileCall::from_id)
                                        .is_some()))
                                || message["type"] == "mirror_input"
                                || message["type"] == "mirror_done"
                        });
                        if !is_typing {
                            let now = tokio::time::Instant::now();
                            if now.duration_since(window) > Duration::from_secs(10) {
                                window = now;
                                received = 0;
                            }
                            received += 1;
                            if received > MAX_MESSAGES_PER_10S {
                                return close(&mut wire.socket, 1008).await;
                            }
                        }
                        let Some(message) = parsed else { continue };
                        // 接続が生きているかの確認（`link.js`）。Mac の画面を待たずに、ここだけで答える
                        if message["type"] == "check" {
                            if !wire.send(json!({ "type": "alive" }).to_string()).await {
                                return;
                            }
                            continue;
                        }
                        if place_missing {
                            held.push_back((message, heard_at));
                            continue;
                        }
                        (message, heard_at)
                    }
                };
                if message["type"] == "call" {
                    // 人の操作なので、使わない時間を数え直す（人が触っていない間に、画面がひとりでに送る頼みは数えない）
                    if message["idle"] != true {
                        shared.auth.lock().touch(&session_id);
                    }
                    let Some(id) = crate::remote_contents::call_id(&message) else { continue };
                    let kind = message["kind"].as_str().unwrap_or_default();
                    if let Some(kind) = crate::remote_push::PushCall::from_id(kind) {
                        let _ = push_calls.send((id, kind, message));
                        continue;
                    }
                    let current: Arc<Snapshot> = snapshot.borrow().clone();
                    if is_term_write(&message) {
                        // 並べる列があふれたら、切らずに断る（打った字は落ちるので、スマホに知らせる）
                        if typing.try_send((id, message, current)).is_err() {
                            let reply = crate::remote_contents::reply_error(id, crate::remote_contents::Failure::Busy, None);
                            if !wire.send(reply).await {
                                return;
                            }
                        }
                        continue;
                    }
                    // 同時に動かす数を超えたら、待たせずに断る（スマホは操作中のボタンを押せないので、ふつうは超えない）
                    let Ok(permit) = running.clone().try_acquire_owned() else {
                        let reply = crate::remote_contents::reply_error(id, crate::remote_contents::Failure::Busy, None);
                        if !wire.send(reply).await {
                            return;
                        }
                        continue;
                    };
                    // 長くかかる頼み（プッシュ・プルなど）の間も、会話・一覧・確認を送り、期限を見続けるよう、
                    // 別のタスクで応え、済んだら `answered` から返事を送る。Mac への知らせはタスクの中で送る
                    // （頼みの途中で接続が切れても、Mac のエディタとエクスプローラーに読み直させる）
                    let (shared, answered) = (shared.clone(), answered_tx.clone());
                    let session = session_id.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let (reply, change) = answer(&shared, &session, &current, id, &message).await;
                        if let Some((agent, change)) = change
                            && shared.link.commands.send(Command::FilesChanged { agent, change }).is_ok()
                        {
                            repaint(&shared);
                        }
                        let _ = answered.send(reply);
                    });
                    continue;
                }
                if message["type"] == "mirror_start" {
                    // ブラウザのタブを映し始める（その会話のエージェントのチャンネルのタブだけ）。前に映していたものはやめる
                    mirror_turn += 1;
                    mirroring.clear();
                    let current: Arc<Snapshot> = snapshot.borrow().clone();
                    let owners = message["agent"]
                        .as_str()
                        .and_then(|agent| current.browsers.get(agent))
                        .map(Vec::as_slice);
                    let owner = message["owner"]
                        .as_str()
                        .and_then(|owner| crate::remote_browser::owner_of(owners, owner))
                        .map(|owner| owner.key.clone());
                    let target = message["target"].as_str().map(str::to_owned);
                    let options = crate::remote_browser::options(&message);
                    // 番号を取って「始める」をタブの列に積むのは、ここ（ループの中）で待たずにする。続けて来た頼みは
                    // 来た順に積まれ、後の頼みが持ち主になる。済むのを待つのだけ別のタスクで
                    match (owner, target, options) {
                        (Some(owner), Some(target), Some(options)) => {
                            let (browsers, wanted) = (shared.link.browsers.clone(), target.clone());
                            let find = Box::pin(async move { browsers.mirror_tab(&owner, &wanted).await });
                            let starting = shared.mirrors.start(target, options, find);
                            let (started, turn) = (started_tx.clone(), mirror_turn);
                            tokio::spawn(async move {
                                let _ = started.send((turn, starting.finish().await));
                            });
                        }
                        _ => {
                            let _ = started_tx.send((mirror_turn, None));
                        }
                    }
                    continue;
                }
                if message["type"] == "mirror_stop" {
                    mirror_turn += 1;
                    mirroring.clear();
                    continue;
                }
                if message["type"] == "mirror_done" {
                    if let Some(mirror) = mirroring.get_mut() {
                        mirror.done(tokio::time::Instant::now());
                    }
                    continue;
                }
                if message["type"] == "mirror_input" {
                    // 並べておける数を超えた操作は捨てて、スマホに知らせる（ターミナルに打つ頼みと同じ。切らない）
                    if let (Some(input), Some(mirror)) =
                        (crate::remote_browser::input(&message["input"]), mirroring.get_mut())
                    {
                        let (cdp, session, page) = mirror.input_target();
                        if mirror_inputs.try_send((cdp, session, page, input)).is_err() {
                            let message = json!({ "type": "mirror_busy" }).to_string();
                            if !wire.send(message).await {
                                return;
                            }
                        }
                    }
                    continue;
                }
                if message["type"] == "term_watch" {
                    // ターミナルを見る（`id` が null ならやめる）。すぐ、画面と上へ流れた行を全部送る
                    // （つなぎ直したときも、スマホが頼み直すので全部送り直す）
                    let current: Arc<Snapshot> = snapshot.borrow().clone();
                    let owner = message["agent"]
                        .as_str()
                        .and_then(|agent| current.terminals.get(agent))
                        .map(|places| places.owner.clone());
                    terminal = match (owner, message["terminal"].as_str()) {
                        (Some(owner), Some(id)) if id.len() <= crate::remote_terminal::MAX_TERMINAL_ID => {
                            Some((owner, id.to_owned(), None))
                        }
                        _ => None,
                    };
                    // 見始めたら、すぐ全部を送る（見るのをやめたら、送る予定も捨てる）
                    terminal_due = terminal.as_ref().map(|_| tokio::time::Instant::now());
                    continue;
                }
                if message["type"] == "watch" {
                    // 開いているファイルやフォルダを見張る（`path` が null ならやめる）。見張れない物は黙って見張らない
                    let workspaces = snapshot.borrow().workspaces.clone();
                    let workspace = message["agent"].as_str().and_then(|agent| workspaces.get(agent));
                    watch_bounds = workspace
                        .map(|workspace| std::iter::once(&workspace.root).chain(&workspace.added).cloned().collect())
                        .unwrap_or_default();
                    let target = message["path"].as_str().and_then(|shown| {
                        let path = crate::remote_contents::watch_target(workspace, shown).ok()?;
                        Some((path, shown.to_owned()))
                    });
                    watching = match target {
                        Some((path, shown)) => {
                            let stamp = tokio::fs::metadata(&path)
                                .await
                                .ok()
                                .map(|meta| crate::remote_contents::Stamp::of(&meta));
                            Some((path, shown, stamp))
                        }
                        None => None,
                    };
                    // OS の見張りを付け替える（前に出ている間だけ。裏の間に頼まれたら、前に出たときに付ける）。前の見張りは
                    // 捨てると止まってよい糸で外れ、新しい見張りは付け終わるまで待つ（続けて届いた頼みより前に付く）
                    file_watch = None;
                    attach = AttachRetry::new();
                    if visible && let Some((path, _, _)) = &watching {
                        file_watch = crate::remote_watch::FileWatch::start_blocking(path.clone(), watch_bounds.clone(), file_changed.clone()).await;
                    }
                    continue;
                }
                if message["type"] == "scm_watch" {
                    // 変更の一覧を開いた（`agent` の作業フォルダの下を見張る）・閉じた（null）。見張りは前に出ている間だけ付け、
                    // 付け終わるまで待つ（続けて届いた頼みより前に付く）。前の見張りは捨てると止まってよい糸で外れる
                    scm_agent = message["agent"]
                        .as_str()
                        .filter(|key| key.len() <= crate::remote_app::MAX_AGENT_KEY)
                        .map(str::to_owned);
                    scm_root = message["root"].clone();
                    scm_due = None;
                    scm_watch = None;
                    attach = AttachRetry::new();
                    if visible {
                        let current: Arc<Snapshot> = snapshot.borrow().clone();
                        scm_watch = start_scm_watch(&watchers, &current, (scm_agent.as_deref(), &scm_root), &scm_changed).await;
                    }
                    continue;
                }
                if message["type"] == "resync" {
                    // スマホが差分を当てられなかった（番号が合わない・手元に無い件がある）。開いている会話を全部送り直す
                    sent_conversation = None;
                    continue;
                }
                if message["type"] == "open" {
                    let before = opened.take();
                    opened = message["agent"].as_str().filter(|key| key.len() <= crate::remote_app::MAX_AGENT_KEY).map(str::to_owned);
                    // 同じ場所で出す投稿の数だけを増やしたとき（`depth`）は、前に送った物との差分のまま続ける
                    if opened != before {
                        sent_conversation = None;
                        place_deadline = tokio::time::Instant::now() + PLACE_WAIT;
                        opening = opened
                            .as_deref()
                            .filter(|_| visible)
                            .and_then(crate::remote_app::open_wait)
                            .map(|wait| (wait, heard_at));
                    }
                    let agent = opened.clone();
                    let depth = message["depth"].as_u64().unwrap_or_default().min(crate::remote_app::MAX_POSTS as u64) as usize;
                    // 以前のバージョンの画面は `panel` を送らない（会話を見ているとみなす）
                    let panel = message["panel"] == true;
                    opened_depth = depth;
                    wire.viewing.update(|seen| {
                        seen.agent = agent;
                        seen.depth = depth;
                        seen.panel = panel;
                    });
                    // Mac がまだ読んでいない会話なら、Mac の画面を起こして読ませる（定期の描き直しを待たない）
                    repaint(&shared);
                    continue;
                }
                if message["type"] == "visible" {
                    // 画面が裏に回った・前に出た（裏に回っても接続が残ることがあるので、画面が知らせる）。
                    // 真のときだけ前に出ているとみなす（真偽でない値・欄が無いときは見ていない。tanacode と同じ）
                    let shown = message["visible"].as_bool() == Some(true);
                    attach = AttachRetry::new();
                    wire.viewing.update(|seen| seen.visible = shown);
                    // 裏に回ったら、映すのもやめる（tanacode と同じ。前に出たらスマホが映し直す）
                    if !shown {
                        // 前に出るまで送らないので、待ち時間に数えない
                        opening = None;
                        mirror_turn += 1;
                        mirroring.clear();
                    }
                    // 前に出たら、送った物の控えを捨てて、そのときの一覧と会話を全部送る（裏にいた間の物を取りこぼさない）。
                    // Mac はスマホが開いた会話を作る（裏に回った画面が開いた会話も作る）ので、ふつうはすぐ送れる。Mac の画面も
                    // 起こして今の物を作らせる（まだ作られていない会話は、作られるまで待つ。`pending`）
                    if shown && !visible {
                        sent_list = None;
                        sent_conversation = None;
                    }
                    // 見張っている場所の OS の見張りは、裏に回ったら外し、前に出たら付け直して読み直させる（裏の間に
                    // 変わった物を取りこぼさない。画面は `changed` で読み直し、同じ中身なら描き直さない）
                    if !shown {
                        file_watch = None;
                    } else if !visible && let Some((path, _, _)) = &watching {
                        file_watch = crate::remote_watch::FileWatch::start_blocking(path.clone(), watch_bounds.clone(), file_changed.clone()).await;
                        if let Some(message) = restamp(&mut watching, true).await
                            && !wire.send(message).await
                        {
                            return;
                        }
                    }
                    // 変更の一覧の見張りも、裏に回ったら外し、前に出たら付け直す（前に出たときの読み直しは、画面が自分で行う）
                    if !shown {
                        scm_watch = None;
                        scm_due = None;
                    } else if !visible {
                        let current: Arc<Snapshot> = snapshot.borrow().clone();
                        scm_watch = start_scm_watch(&watchers, &current, (scm_agent.as_deref(), &scm_root), &scm_changed).await;
                    }
                    visible = shown;
                    repaint(&shared);
                    continue;
                }
                if let Some(command) = crate::remote_app::parse_command(&message) {
                    // 人の操作なので、使わない時間を数え直す
                    shared.auth.lock().touch(&session_id);
                    if shared.link.commands.send(command).is_err() {
                        return close(&mut wire.socket, 1001).await;
                    }
                    repaint(&shared);
                }
            }
        }
    }
}

/// 変更の一覧の見張りを、会話 `agent` のその時の作業フォルダに付ける（会話が無い・作業フォルダがまだ無い・付けられなければ
/// `None`。そのときは、ずれの備えの見直しで付け直す）。
async fn start_scm_watch(
    watchers: &Watchers,
    current: &Snapshot,
    (agent, root): (Option<&str>, &Value),
    changed: &Arc<tokio::sync::Notify>,
) -> Option<crate::remote_watch::FileWatch> {
    let workspace = current.workspaces.get(agent?)?.clone();
    let root = crate::remote_contents::rooted(Some(workspace), root)
        .ok()??
        .root;
    // 付けるのは止まって待つ仕事なので、止まってよい糸で行い、付け終わるまで待つ
    let (attach, changed) = (watchers.scm.clone(), changed.clone());
    tokio::task::spawn_blocking(move || attach(root, changed))
        .await
        .ok()
        .flatten()
}

/// 見張っている場所の様子を見直し、変わっていれば（`always` なら変わっていなくても）スマホに読み直させる伝文
/// （`changed`）を返す。見張っていなければ `None`。
async fn restamp(
    watching: &mut Option<(
        std::path::PathBuf,
        String,
        Option<crate::remote_contents::Stamp>,
    )>,
    always: bool,
) -> Option<String> {
    let (path, shown, stamp) = watching.as_mut()?;
    let now = tokio::fs::metadata(&path)
        .await
        .ok()
        .map(|meta| crate::remote_contents::Stamp::of(&meta));
    if now == *stamp && !always {
        return None;
    }
    *stamp = now;
    Some(json!({ "type": "changed", "path": shown }).to_string())
}

/// 開いている会話 `key` を送る伝文（前に送った物 `sent` と同じなら `None`）。前に同じ会話を送っていれば、変わった件だけの
/// 差分（`conversation_patch`。当てる元の番号 `base` と、この伝文の番号 `seq`）にし、前が無い・別の会話・無い会話・
/// 差分の方が重いとき・差分を読めない画面（`patches` が偽）には全部（`conversation`。無い会話は `data` が null）を送る。
/// どちらも `seq` を 1 つ進める。
fn conversation_message(
    key: &str,
    sent: Option<&(String, Option<Arc<crate::remote_app::Conversation>>)>,
    current: Option<&Arc<crate::remote_app::Conversation>>,
    patches: bool,
    seq: &mut u64,
) -> Option<String> {
    let agent = Value::String(key.to_owned());
    let patch = match sent {
        Some((sent_key, sent)) if sent_key == key => match (sent, current) {
            (None, None) => return None,
            (Some(sent), Some(current)) if Arc::ptr_eq(sent, current) => return None,
            // 変わらなければ送らない
            (Some(sent), Some(current)) => current.patch(sent)?.filter(|_| patches),
            _ => None,
        },
        _ => None,
    };
    let base = *seq;
    *seq += 1;
    Some(match patch {
        Some(mut patch) => {
            patch["type"] = json!("conversation_patch");
            patch["agent"] = agent;
            patch["seq"] = json!(*seq);
            patch["base"] = json!(base);
            patch.to_string()
        }
        None => {
            let data = current.map_or_else(|| "null".to_owned(), |current| current.full());
            format!(
                "{{\"type\":\"conversation\",\"agent\":{agent},\"seq\":{},\"data\":{data}}}",
                *seq
            )
        }
    })
}

/// 頼みが、ターミナルに打つ頼みか（種類の見分けは `TermKind::from_id` の 1 か所）。
fn is_term_write(message: &Value) -> bool {
    message["kind"]
        .as_str()
        .and_then(crate::remote_terminal::TermKind::from_id)
        == Some(crate::remote_terminal::TermKind::Write)
}

/// ターミナルの頼みに応え、返事の伝文を返します（打つときは、シェルが読むまで待たされることがあるので、待ち受けの
/// ループの外で呼ぶ）。
fn answer_terminal(
    shared: &Shared,
    current: &Snapshot,
    id: u64,
    kind: crate::remote_terminal::TermKind,
    message: &Value,
) -> String {
    use crate::remote_contents as contents;
    let places = message["agent"]
        .as_str()
        .and_then(|agent| current.terminals.get(agent));
    let reply = match crate::remote_terminal::run(&shared.link.terminals, places, kind, message) {
        Ok(value) => contents::reply_ok(id, &value),
        Err(failure) => contents::reply_error(id, failure, None),
    };
    // 開いた・閉じたターミナルを、Mac のタブの帯にすぐ出す
    repaint(shared);
    reply
}

/// PDF の 1 ページの絵の依頼。
const PDF_PAGE_CALL: &str = "pdf_page";

/// PDF の 1 ページを絵にして返します（`{pages, page, data: PNG の base64, warning}`。準備ができていなければ `state: not_ready`）。
async fn answer_pdf_page(
    workspace: Option<&crate::remote_contents::Workspace>,
    message: &Value,
    renderer: Option<Arc<dyn crate::read_media::PdfPageRenderer>>,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::read_media::PageImageError;
    use crate::remote_contents::Failure;
    use base64::Engine as _;
    let path = message["path"].as_str().ok_or(Failure::BadRequest)?;
    let path = crate::remote_contents::watch_target(workspace, path)?;
    let page = message["page"]
        .as_u64()
        .and_then(|page| usize::try_from(page).ok())
        .ok_or(Failure::BadRequest)?;
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|_| Failure::NotFound)?
        .len();
    if size > crate::pdf_view::MAX_PDF_BYTES {
        return Err(Failure::TooLarge);
    }
    match crate::read_media::pdf_page(&path, page, renderer).await {
        Ok((pages, drawn)) => Ok(json!({
            "state": "ready",
            "pages": pages,
            "page": page,
            "data": base64::engine::general_purpose::STANDARD.encode(&drawn.png),
            "warning": drawn.warning.is_some(),
        })),
        Err(PageImageError::NotReady) => Ok(json!({ "state": "not_ready" })),
        Err(PageImageError::Failed(_)) => Err(Failure::Failed),
    }
}

/// スマホの中身の頼み（`call`）に応え、返事の伝文と、Mac に伝える変化（エージェントの鍵と変化）を返します。
/// ターミナルの頼み（`remote_terminal`）・git の頼み（`remote_git`）・ファイルの頼み（`remote_contents`）を種類で分け、
/// git とファイルは裏の糸で動かします（ターミナルは鍵を短く持つだけ）。
async fn answer(
    shared: &Arc<Shared>,
    session: &str,
    current: &Snapshot,
    id: u64,
    message: &Value,
) -> (String, Option<(String, crate::remote_contents::Change)>) {
    use crate::remote_contents::{self as contents, Failure};
    use crate::remote_git as git;
    let kind = message["kind"].as_str().unwrap_or_default();
    if let Some(kind) = crate::remote_terminal::TermKind::from_id(kind) {
        return (answer_terminal(shared, current, id, kind, message), None);
    }
    // ツールの行の中身（入力・差分・出力）は、Mac が出した会話の控えから返す（ファイルは読まない）
    if kind == crate::remote_app::TOOL_DETAIL_CALL {
        let reply = match crate::remote_app::tool_detail(current, message) {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // 依頼を送る。始めたか・断ったかの返事が来るまで待つ（スマホは、それまで文と添付を入力欄に持つ）
    if kind == crate::remote_app::SEND_CALL {
        let reply = match answer_send(shared, current, message).await {
            Ok(outcome) => contents::reply_ok(id, &outcome.value()),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // 順番待ちまわりの操作（取り消し・始める・続ける・中断）と、会話の行の引用・全文のコピー。Mac の画面が返事をするまで待つ
    if crate::remote_app::is_queue_call(kind) {
        let reply = match answer_queue(shared, message).await {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // 投稿への操作（スタンプ・編集・削除・既読・カードの答え）。Mac の画面が返事をするまで待つ
    if crate::remote_app::is_post_call(kind) {
        let reply = match answer_post(shared, message).await {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // エージェント定義の一覧・編集。Mac の画面が確かめて保存し、返事をするまで待つ
    if crate::remote_app::is_definition_call(kind) {
        let reply = match answer_definition(shared, message).await {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // メンバー・エージェントの操作と、人を待っている頼みへの答え。Mac の画面が確かめて、返事をするまで待つ
    if crate::remote_app::is_screen_call(kind) {
        let reply = match answer_screen(shared, current, message).await {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // チャンネルの作業フォルダを選ぶための、フォルダの一覧と作成
    if matches!(
        kind,
        crate::remote_folders::LIST_CALL | crate::remote_folders::MAKE_CALL
    ) {
        let message = message.clone();
        let done = tokio::task::spawn_blocking(move || crate::remote_folders::run(&message))
            .await
            .unwrap_or(Err(Failure::Failed));
        let reply = match done {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // ファイルの添付（置き場への写し）と、受け取ったファイルの保存
    if let Some(kind) = crate::remote_files::FileCall::from_id(kind) {
        let workspace = message["agent"]
            .as_str()
            .and_then(|agent| current.workspaces.get(agent))
            .cloned();
        let (store, message) = (current.attached_files.clone(), message.clone());
        let done = tokio::task::spawn_blocking(move || {
            crate::remote_files::run(kind, store.as_deref(), workspace.as_ref(), &message)
        })
        .await
        .unwrap_or(Err(Failure::Failed));
        let reply = match done {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // 動画を開く・閉じる・操作した（中身は `/media/` で送る）
    if let Some(kind) = crate::remote_media::MediaCall::from_id(kind) {
        use crate::remote_media::MediaCall;
        let done = match kind {
            MediaCall::Open => {
                let workspace = message["agent"]
                    .as_str()
                    .and_then(|agent| current.workspaces.get(agent))
                    .cloned();
                let (media, owner) = (shared.media.clone(), session.to_owned());
                let message = message.clone();
                let made = tokio::task::spawn_blocking(move || {
                    media.open(&owner, workspace.as_ref(), &message)
                })
                .await
                .unwrap_or(Err(Failure::Failed));
                if let Ok(made) = &made {
                    let id = made["id"].as_str().unwrap_or_default().to_owned();
                    let (media, auth) = (shared.media.clone(), shared.auth.clone());
                    let dropped = auth.lock().dropped();
                    tokio::spawn(media.watch(session.to_owned(), id, dropped, move |one| {
                        auth.lock().session_alive(one)
                    }));
                }
                made
            }
            MediaCall::Close => {
                let id = message["media"].as_str().unwrap_or_default();
                shared.media.close(session, id);
                Ok(json!({}))
            }
            MediaCall::Touch => Ok(json!({})),
        };
        let reply = match done {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // PDF の 1 ページの絵（描くのは Mac の内蔵ブラウザ）
    if kind == PDF_PAGE_CALL {
        let workspace = message["agent"]
            .as_str()
            .and_then(|agent| current.workspaces.get(agent));
        let reply = match answer_pdf_page(workspace, message, crate::read_media::renderer()).await {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    // 作業フォルダの検索（ファイル名と、ファイルの中身）
    if let Some(kind) = crate::remote_search::SearchCall::from_id(kind) {
        let workspace = message["agent"]
            .as_str()
            .and_then(|agent| current.workspaces.get(agent))
            .cloned();
        let message = message.clone();
        let done = tokio::task::spawn_blocking(move || {
            let workspace = contents::rooted(workspace, &message["root"])?;
            crate::remote_search::run(kind, workspace.as_ref(), &message)
        })
        .await
        .unwrap_or(Err(Failure::Failed));
        let reply = match done {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    if let Some(kind) = crate::remote_browser::BrowserKind::from_id(kind) {
        let owners = message["agent"]
            .as_str()
            .and_then(|agent| current.browsers.get(agent))
            .map(Vec::as_slice);
        let reply =
            match crate::remote_browser::answer(&shared.link.browsers, owners, kind, message).await
            {
                Ok(value) => contents::reply_ok(id, &value),
                Err(failure) => contents::reply_error(id, failure, None),
            };
        return (reply, None);
    }
    if let Some(kind) = git::GitKind::from_id(kind) {
        let call = match git::parse(kind, message) {
            Ok(call) => call,
            Err(failure) => return (contents::reply_error(id, failure, None), None),
        };
        let workspace = current.workspaces.get(&call.agent).cloned();
        let workspace = match contents::rooted(workspace, &message["root"]) {
            Ok(workspace) => workspace,
            Err(failure) => return (contents::reply_error(id, failure, None), None),
        };
        let texts = shared.git_texts.clone();
        let agent = call.agent.clone();
        // 書く操作は、同じ作業フォルダのものを 1 つずつ動かす（ほかの接続のものも。後から来たものは前が終わるまで待つ）。
        // 読むだけの頼み（一覧・差分）は待たせない。時間の上限は置かない（Mac のソース管理と同じ）
        let root = workspace.as_ref().map(|workspace| workspace.root.clone());
        let work = async move {
            tokio::task::spawn_blocking(move || git::run(workspace.as_ref(), &call, &texts))
                .await
                .unwrap_or_else(|_| Err(Failure::Failed.into()))
        };
        let done = match (kind, root) {
            (git::GitKind::Run, Some(root)) => shared.git_locks.run(&root, work).await,
            _ => work.await,
        };
        return match done {
            Ok(done) => (
                contents::reply_ok(id, &done.value),
                done.change.map(|change| (agent, change)),
            ),
            Err(refused) => (
                contents::reply_error(id, refused.failure, refused.detail.as_deref()),
                refused.change.map(|change| (agent, change)),
            ),
        };
    }
    if kind == contents::FIND_CALL {
        let workspace = message["agent"]
            .as_str()
            .and_then(|agent| current.workspaces.get(agent))
            .cloned();
        let message = message.clone();
        let found = tokio::task::spawn_blocking(move || {
            contents::find_files(&workspace.ok_or(Failure::NoWorkspace)?, &message)
        })
        .await
        .unwrap_or(Err(Failure::Failed));
        let reply = match found {
            Ok(value) => contents::reply_ok(id, &value),
            Err(failure) => contents::reply_error(id, failure, None),
        };
        return (reply, None);
    }
    let call = match contents::parse_call(message) {
        Ok(call) => call,
        Err(failure) => return (contents::reply_error(id, failure, None), None),
    };
    let workspace = current.workspaces.get(&call.agent).cloned();
    let agent = call.agent.clone();
    let done = tokio::task::spawn_blocking(move || contents::run(workspace.as_ref(), &call))
        .await
        .unwrap_or(Err(Failure::Failed));
    let change = match &done {
        Ok(contents::Done {
            change: Some(change),
            ..
        }) => Some((agent, change.clone())),
        _ => None,
    };
    (contents::reply(id, &done), change)
}

/// スマホからの依頼を Mac の画面に渡し、どうなったか（始めた・受け箱に積んだ・断った）を待って返します。待つ間に
/// つながりが切れても、画面には渡っている（スマホはつなぎ直して同じ印で聞き、画面が前の結果を返す）。
async fn answer_send(
    shared: &Shared,
    current: &Snapshot,
    message: &Value,
) -> Result<crate::remote_app::SendOutcome, crate::remote_contents::Failure> {
    use crate::remote_contents::Failure;
    let request = crate::remote_app::parse_request(message).ok_or(Failure::BadRequest)?;
    let (sender, outcome) = tokio::sync::oneshot::channel();
    // 添えたファイルは、画面を待たせないよう、裏の糸で開いて見分けてから渡す
    let store = current.attached_files.clone();
    let request = tokio::task::spawn_blocking(move || request.open_files(store.as_deref()))
        .await
        .map_err(|_| Failure::Failed)?
        .answered_to(sender);
    shared
        .link
        .commands
        .send(Command::Send(request))
        .map_err(|_| Failure::Failed)?;
    repaint(shared);
    outcome.await.map_err(|_| Failure::Failed)
}

/// 順番待ちまわりの操作を Mac の画面に渡し、返事を待ちます。
async fn answer_queue(
    shared: &Shared,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_app::{Answer, parse_queue_request};
    use crate::remote_contents::Failure;
    let mut request = parse_queue_request(message).ok_or(Failure::BadRequest)?;
    let (sender, value) = tokio::sync::oneshot::channel();
    request.answer = Answer::to(sender);
    shared
        .link
        .commands
        .send(Command::Queue(request))
        .map_err(|_| Failure::Failed)?;
    repaint(shared);
    value.await.map_err(|_| Failure::Failed)
}

/// 投稿への操作を Mac の画面に渡し、返事を待ちます。
async fn answer_post(
    shared: &Shared,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_app::{Answer, parse_post_request};
    use crate::remote_contents::Failure;
    let mut request = parse_post_request(message).ok_or(Failure::BadRequest)?;
    let (sender, value) = tokio::sync::oneshot::channel();
    request.answer = Answer::to(sender);
    shared
        .link
        .commands
        .send(Command::Post(request))
        .map_err(|_| Failure::Failed)?;
    repaint(shared);
    value.await.map_err(|_| Failure::Failed)
}

/// エージェント定義の頼みを Mac の画面に渡し、返事を待ちます。
async fn answer_definition(
    shared: &Shared,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_app::{Answer, parse_definition_request};
    use crate::remote_contents::Failure;
    let mut request = parse_definition_request(message).ok_or(Failure::BadRequest)?;
    let (sender, value) = tokio::sync::oneshot::channel();
    request.answer = Answer::to(sender);
    shared
        .link
        .commands
        .send(Command::Definition(request))
        .map_err(|_| Failure::Failed)?;
    repaint(shared);
    value.await.map_err(|_| Failure::Failed)
}

/// Mac の画面が返事をする頼みを渡し、返事を待ちます。
async fn answer_screen(
    shared: &Shared,
    current: &Snapshot,
    message: &Value,
) -> Result<Value, crate::remote_contents::Failure> {
    use crate::remote_app::{Answer, parse_screen_command};
    use crate::remote_contents::Failure;
    let (sender, value) = tokio::sync::oneshot::channel();
    let mut command =
        parse_screen_command(message, Answer::to(sender)).ok_or(Failure::BadRequest)?;
    // 予約に添えたファイルは、画面を待たせないよう、ここで開いて見分けてから渡す
    if let crate::remote_app::Command::Schedule(request) = command {
        let store = current.attached_files.clone();
        command = tokio::task::spawn_blocking(move || {
            crate::remote_app::Command::Schedule(request.open_files(store.as_deref()))
        })
        .await
        .map_err(|_| Failure::Failed)?;
    }
    shared
        .link
        .commands
        .send(command)
        .map_err(|_| Failure::Failed)?;
    repaint(shared);
    value.await.map_err(|_| Failure::Failed)
}

/// スマホのプッシュ通知の頼み（tanacode の `RemotePushKey`・`RemotePushSubscribe`・`RemotePushUnsubscribe`）に応え、
/// 返事の伝文を返します。購読は、つないだセッションの端末にだけ置く・外す（Mac の画面からは何もしない）。
async fn answer_push(
    shared: &Shared,
    session_id: &str,
    id: u64,
    kind: crate::remote_push::PushCall,
    message: &Value,
) -> String {
    use crate::remote_contents::reply_ok;
    use crate::remote_push::{PushCall, Subscription, vapid_key};
    match kind {
        // 送り主の公開鍵。キーチェーンが使えなければ null（スマホはベルを「切」のまま出す。tanacode と同じ）。鍵を作り直したら、
        // 前の鍵で作った全部の端末の購読を外す（スマホが開き直したら、新しい鍵で登録し直す）
        PushCall::Key => {
            let auth = shared.auth.clone();
            let key = tokio::task::spawn_blocking(move || {
                let forget = || auth.lock().forget_all_push();
                vapid_key(forget).ok().map(|key| key.public_key())
            })
            .await
            .ok()
            .flatten();
            reply_ok(id, &json!(key))
        }
        // 置けたか。形の違う購読・Apple の下でない送り先は置かない（tanacode と同じく、断りではなく false で返す）
        PushCall::Subscribe => {
            let kept = Subscription::parse(&message["subscription"])
                .is_some_and(|subscription| shared.auth.lock().set_push(session_id, &subscription));
            reply_ok(id, &json!(kept))
        }
        // 外した購読があったか
        PushCall::Unsubscribe => reply_ok(id, &json!(shared.auth.lock().remove_push(session_id))),
    }
}

/// WebSocket が読めなかった理由が、伝文の大きさの上限か。
fn too_big(error: &axum::Error) -> bool {
    std::error::Error::source(error)
        .and_then(|inner| inner.downcast_ref::<tungstenite::Error>())
        .is_some_and(|error| matches!(error, tungstenite::Error::Capacity(_)))
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|part| {
            let (key, value) = part.split_once('=')?;
            (key.trim() == name).then(|| value.trim().to_owned())
        })
        .filter(|token| !token.is_empty() && token.len() <= 256)
}

fn session_of(shared: &Shared, headers: &HeaderMap, active: bool) -> Option<String> {
    let token = cookie(headers, SESSION_COOKIE)?;
    shared.auth.lock().session(&token, active)
}

fn body(raw: &str) -> Option<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
}

fn text<'a>(body: &'a Value, key: &str) -> &'a str {
    body[key].as_str().unwrap_or_default()
}

fn repaint(shared: &Shared) {
    if let Some(repaint) = &shared.repaint {
        shared.link.stall.asked();
        repaint.request_repaint();
    }
}

async fn pair_begin(State(shared): State<Arc<Shared>>, raw: String) -> Response {
    let Some(body) = body(&raw) else {
        return bad_request();
    };
    let begun = shared.auth.lock().pair_begin(text(&body, "code"));
    repaint(&shared);
    match begun {
        Ok(begun) => reply(
            StatusCode::OK,
            json!({
                "pairingId": begun.pairing_id,
                "userId": begun.user_id,
                "challenge": begun.challenge,
                "rpId": shared.rp.id,
            }),
        ),
        Err(refusal) => refused(&refusal),
    }
}

async fn pair_finish(State(shared): State<Arc<Shared>>, raw: String) -> Response {
    let Some(body) = body(&raw) else {
        return bad_request();
    };
    let finished = shared.auth.lock().pair_finish(
        &shared.rp,
        &PairFinish {
            pairing_id: text(&body, "pairingId"),
            client_data: text(&body, "clientDataJSON"),
            attestation: text(&body, "attestationObject"),
            binding_x: text(&body, "bindingX"),
            binding_y: text(&body, "bindingY"),
            binding_signature: text(&body, "bindingSignature"),
            name: text(&body, "name"),
        },
    );
    repaint(&shared);
    match finished {
        Ok((request_id, number)) => reply(
            StatusCode::OK,
            json!({ "requestId": request_id, "number": number }),
        ),
        Err(refusal) => refused(&refusal),
    }
}

async fn pair_status(State(shared): State<Arc<Shared>>, raw: String) -> Response {
    let Some(body) = body(&raw) else {
        return bad_request();
    };
    match shared.auth.lock().pair_status(text(&body, "requestId")) {
        Ok(state) => reply(StatusCode::OK, json!({ "state": state.as_str() })),
        Err(refusal) => refused(&refusal),
    }
}

async fn login_begin(State(shared): State<Arc<Shared>>) -> Response {
    let challenge = shared.auth.lock().challenge(Purpose::Login);
    reply(
        StatusCode::OK,
        json!({ "challenge": challenge, "rpId": shared.rp.id }),
    )
}

async fn login_finish(State(shared): State<Arc<Shared>>, raw: String) -> Response {
    let Some(body) = body(&raw) else {
        return bad_request();
    };
    let logged = shared.auth.lock().login(
        &shared.rp,
        &LoginProof {
            challenge: text(&body, "challenge"),
            credential_id: text(&body, "credentialId"),
            client_data: text(&body, "clientDataJSON"),
            authenticator_data: text(&body, "authenticatorData"),
            signature: text(&body, "signature"),
            binding_signature: text(&body, "bindingSignature"),
        },
    );
    repaint(&shared);
    match logged {
        Ok(logged) => {
            let mut response = reply(StatusCode::OK, json!({ "ok": true }));
            if let Ok(value) = HeaderValue::from_str(&format!(
                "{SESSION_COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={}",
                logged.token, logged.max_age_seconds
            )) {
                response.headers_mut().insert(header::SET_COOKIE, value);
            }
            response
        }
        Err(refusal) => refused(&refusal),
    }
}

/// ログアウト。そのセッションを消し、Cookie を消す（スマホの束縛の鍵は消さない。消すと登録し直しになる）。
async fn logout(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie(&headers, SESSION_COOKIE) {
        shared.auth.lock().logout(&token);
    }
    let mut response = reply(StatusCode::OK, json!({ "ok": true }));
    let headers = response.headers_mut();
    headers.insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "__Host-tanacode-ex-remote=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0",
        ),
    );
    headers.insert(
        "clear-site-data",
        HeaderValue::from_static("\"cache\", \"cookies\""),
    );
    response
}

/// 券の口の始め: セッションの Cookie があれば、券用の乱数を返す。
async fn ticket_begin(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if session_of(&shared, &headers, false).is_none() {
        // 登録を解除した端末には、端末に残した書きかけを消させる
        if cookie(&headers, SESSION_COOKIE)
            .is_some_and(|token| shared.auth.lock().was_removed(&token))
        {
            return reply(StatusCode::UNAUTHORIZED, json!({ "error": UNREGISTERED }));
        }
        return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    }
    let challenge = shared.auth.lock().challenge(Purpose::Ticket);
    reply(StatusCode::OK, json!({ "challenge": challenge }))
}

/// 券: 乱数への束縛の鍵の署名を確かめて、WebSocket の券を出す。
async fn ticket(State(shared): State<Arc<Shared>>, headers: HeaderMap, raw: String) -> Response {
    let Some(token) = cookie(&headers, SESSION_COOKIE) else {
        return reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }));
    };
    let Some(body) = body(&raw) else {
        return bad_request();
    };
    let issued = shared.auth.lock().ticket(
        &token,
        text(&body, "challenge"),
        text(&body, "bindingSignature"),
    );
    repaint(&shared);
    match issued {
        Ok(ticket) => reply(StatusCode::OK, json!({ "ticket": ticket })),
        Err(Refusal::UnknownSession) => {
            reply(StatusCode::UNAUTHORIZED, json!({ "error": "unauthorized" }))
        }
        Err(refusal) => refused(&refusal),
    }
}

/// 認証の前の画面。文言はデータの要素に入れて渡す（`<` は逃がす）。
fn login_html(messages: &dyn Fn(&str) -> String) -> String {
    let map: serde_json::Map<String, Value> = MESSAGE_KEYS
        .iter()
        .map(|(key, name)| {
            (
                (*name).to_owned(),
                Value::String(messages(&format!("remote_login_{key}"))),
            )
        })
        .collect();
    let data = Value::Object(map).to_string().replace('<', "\\u003c");
    format!(
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, viewport-fit=cover">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-status-bar-style" content="default">
<meta name="theme-color" content="#111111">
<meta name="referrer" content="no-referrer">
<link rel="manifest" href="/manifest.webmanifest">
<link rel="apple-touch-icon" href="/home-icon.png">
<link rel="stylesheet" href="/login.css">
<title>tanacode-ex</title>
</head>
<body>
<main>
  <header class="brand">
    <img src="/icon.png" alt="" width="44" height="44">
    <div><div class="brand-name">tanacode-ex</div><div class="brand-sub" id="title"></div></div>
  </header>
  <section class="card" data-step="install" hidden>
    <h2 id="install-title"></h2>
    <p class="lead" id="install-lead"></p>
    <ol class="steps"><li id="install-1"></li><li id="install-2"></li><li id="install-3"></li></ol>
    <p class="install-code" id="install-code"></p>
  </section>
  <section class="card" data-step="login" hidden>
    <h2 id="login-title"></h2>
    <p class="lead" id="login-lead"></p>
    <button class="primary" id="login"></button>
  </section>
  <section class="card" data-step="pair" hidden>
    <h2 id="pair-title"></h2>
    <p class="lead" id="pair-lead"></p>
    <label><span id="code-label"></span><input id="code" class="code-input" inputmode="numeric" autocomplete="one-time-code" maxlength="8"></label>
    <label><span id="name-label"></span><input id="name" maxlength="40"></label>
    <button class="primary" id="pair"></button>
  </section>
  <section class="card" data-step="number" hidden>
    <h2 id="number-title"></h2>
    <div class="number" id="number"></div>
    <p class="lead" id="number-lead"></p>
    <p class="waiting"><span class="dot"></span><span id="waiting"></span></p>
  </section>
  <section class="card" data-step="done" hidden>
    <h2 class="done-title" id="logged-in"></h2>
    <p class="lead" id="logged-in-lead"></p>
  </section>
  <p class="notice" id="notice" hidden></p>
  <p class="error" id="error" role="alert" hidden></p>
  <p class="status" id="status" role="status"></p>
  <div class="links"><button class="link" id="to-pair" hidden></button><button class="link" id="to-login" hidden></button></div>
</main>
<script type="application/json" id="messages">{data}</script>
<script src="/login.js"></script>
</body>
</html>"##
    )
}

/// ログインしたあとの画面（スマホの画面）。文言はデータの要素に入れて渡す。
fn app_html(messages: &dyn Fn(&str) -> String) -> String {
    let map: serde_json::Map<String, Value> = APP_MESSAGE_KEYS
        .iter()
        .map(|key| {
            (
                (*key).to_owned(),
                Value::String(messages(&format!("remote_app_{key}"))),
            )
        })
        .chain(
            APP_SHARED_KEYS
                .iter()
                .map(|key| ((*key).to_owned(), Value::String(messages(key)))),
        )
        .collect();
    let data = Value::Object(map).to_string().replace('<', "\\u003c");
    let icons = app_icons().to_string().replace('<', "\\u003c");
    let config = app_config().to_string().replace('<', "\\u003c");
    format!(
        r##"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, viewport-fit=cover">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="theme-color" content="#111111">
<meta name="referrer" content="no-referrer">
<link rel="manifest" href="/manifest.webmanifest">
<link rel="apple-touch-icon" href="/home-icon.png">
<link rel="stylesheet" href="/login.css">
<link rel="stylesheet" href="/app.css">
<title>tanacode-ex</title>
</head>
<body class="app">
<div class="top" id="top">
<header class="bar">
  <button class="bar-button" id="back" hidden></button>
  <span class="bar-where" id="bar-where" aria-hidden="true" hidden></span>
  <div class="bar-title" id="bar-title"><img class="title-logo" id="title-logo" src="{LOGO_PATH}" alt="tanacode-ex" width="{LOGO_WIDTH}" height="{LOGO_HEIGHT}"></div>
  <div class="bar-tools">
  <button class="bar-button icon-button" id="terminal" hidden></button>
  <button class="bar-button icon-button" id="files" hidden></button>
  <button class="bar-button icon-button" id="changes" hidden></button>
  <button class="bar-button icon-button" id="web" hidden></button>
  <button class="bar-button icon-button" id="push" hidden></button>
  <button class="bar-button" id="me"></button>
  <button class="bar-button" id="usage"></button>
  <button class="bar-button" id="logout"></button>
  <button class="bar-button" id="more" aria-haspopup="menu" aria-expanded="false" aria-controls="bar-menu" hidden></button>
  </div>
  <div class="bar-cover" id="bar-cover" aria-hidden="true" hidden></div>
  <div class="bar-menu" id="bar-menu" role="menu" hidden></div>
</header>
<p class="connection" id="connection" role="status"></p>
<button class="awaiting" id="awaiting" hidden></button>
</div>
<main id="view"></main>
<nav class="tabs" id="tabs" hidden>
  <button class="tab" id="tab-channels"></button>
  <button class="tab" id="tab-agents"></button>
  <button class="tab" id="tab-inbox"></button>
  <button class="tab" id="tab-search"></button>
</nav>
<div class="row-cover" id="row-cover" aria-hidden="true" hidden></div>
<div class="bar-menu row-menu" id="row-menu" role="menu" hidden></div>
<script type="application/json" id="messages">{data}</script>
<script type="application/json" id="icons">{icons}</script>
<script type="application/json" id="config">{config}</script>
<script src="/app.js"></script>
</body>
</html>"##
    )
}

/// スマホの画面で変更の一覧を出している間に、作業フォルダの下が続けて変わるとき（ビルド・git の操作）に、読み直しの
/// 知らせ（`scm_changed`）をまとめる間（多くても 1 秒に 2 回。変わらなければ送らない）。
const SCM_GAP: Duration = Duration::from_millis(500);

/// 見張り（開いているファイル・変更の一覧）を付けられなかったときに、付け直すまでのはじめの間（試すたびに倍にする）と、
/// 試す回数（1・2・4・8 秒のあと。それでも付かなければ、ずれの備えの見直しで付け直す）。
const ATTACH_FIRST_WAIT: Duration = Duration::from_secs(1);
const ATTACH_RETRIES: u32 = 4;

/// スマホの画面の決まった数（待ち受けの定数を 1 か所から渡す）。
fn app_config() -> Value {
    json!({
        // ターミナルの薄い字とカーソルの濃さ（Mac のターミナルの画面と同じ値）
        "termDimAlpha": crate::terminal::DIM_ALPHA,
        "termCursorAlpha": crate::terminal::CURSOR_ALPHA,
        // 添付の 1 つの大きさの上限
        "attachMaxBytes": crate::remote_files::MAX_ATTACHMENT_BYTES,
    })
}

/// スマホの画面のアイコン（名前ごとの `<svg>` の中身と、線の太さ）。
fn app_icons() -> Value {
    let paths: serde_json::Map<String, Value> = APP_ICONS
        .iter()
        .map(|(name, icon)| ((*name).to_owned(), Value::String(icon.body().to_owned())))
        .collect();
    json!({ "stroke": APP_ICON_SIZE.stroke(), "paths": paths })
}

/// ログインの画面に出すロゴ（180px に縮めたもの。背景は透明）。
fn icon_png() -> Vec<u8> {
    static ICON: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let Ok(image) = image::load_from_memory(include_bytes!("../assets/icon.png")) else {
            return Vec::new();
        };
        let small = image.resize_exact(180, 180, image::imageops::FilterType::Lanczos3);
        let mut out = std::io::Cursor::new(Vec::new());
        let _ = small.write_to(&mut out, image::ImageFormat::Png);
        out.into_inner()
    })
    .clone()
}

/// 「チャンネル」画面の見出しのロゴのパス。絵を変えるときは番号も変える（スマホに長く覚えさせるため）。
const LOGO_PATH: &str = "/logo-1.png";
/// 見出しのロゴを表示する大きさ（CSS の px）。
const LOGO_WIDTH: u32 = LOGO_HEIGHT + LOGO_GAP + LOGO_TEXT_WIDTH;
const LOGO_HEIGHT: u32 = 30;
/// アイコン（高さと同じ幅）と文字のロゴの間。
const LOGO_GAP: u32 = 8;
/// 文字のロゴの大きさ（`assets/logo-text.png` と同じ縦横の比）。
const LOGO_TEXT_WIDTH: u32 = 146;
const LOGO_TEXT_HEIGHT: u32 = 24;
/// 画像の密度（iPhone の画面に合わせる）。
const LOGO_DENSITY: u32 = 3;

/// 「チャンネル」画面の見出しのロゴ。Mac の上の帯と同じく、アイコンの右に文字のロゴを並べる。
/// 1 枚にまとめるのは、アイコンと文字が別々に表示されるのを防ぐため。
fn logo_png() -> Vec<u8> {
    static LOGO: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        let (Ok(icon), Ok(text)) = (
            image::load_from_memory(include_bytes!("../assets/icon.png")),
            image::load_from_memory(include_bytes!("../assets/logo-text.png")),
        ) else {
            return Vec::new();
        };
        let side = LOGO_HEIGHT * LOGO_DENSITY;
        let left = side + LOGO_GAP * LOGO_DENSITY;
        let filter = image::imageops::FilterType::Lanczos3;
        let icon = icon.resize_exact(side, side, filter).into_rgba8();
        let text = text
            .resize_exact(
                LOGO_TEXT_WIDTH * LOGO_DENSITY,
                LOGO_TEXT_HEIGHT * LOGO_DENSITY,
                filter,
            )
            .into_rgba8();
        let mut logo = image::RgbaImage::new(LOGO_WIDTH * LOGO_DENSITY, side);
        let top = (side - text.height()) / 2;
        image::imageops::replace(&mut logo, &icon, 0, 0);
        image::imageops::replace(&mut logo, &text, i64::from(left), i64::from(top));
        let mut out = std::io::Cursor::new(Vec::new());
        let _ = logo.write_to(&mut out, image::ImageFormat::Png);
        out.into_inner()
    })
    .clone()
}

/// ホーム画面のアイコンの場所。画面の `<link rel="apple-touch-icon">` と manifest が指す。
const HOME_ICON_PATH: &str = "/home-icon.png";

/// ホーム画面のアイコン。ロゴを、Mac のアプリのアイコンと同じ暗い地（`scripts/app-icon.swift` の板の色）に載せる。
/// 透明なままだと、スマホが白い地を敷くことがある。角はスマホが丸めるので、四隅まで塗る。
fn home_icon_png() -> Vec<u8> {
    const SIZE: u32 = 180;
    const TOP: [f32; 3] = [34.0, 42.0, 66.0];
    const BOTTOM: [f32; 3] = [10.0, 14.0, 28.0];
    static ICON: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let Ok(logo) = image::load_from_memory(include_bytes!("../assets/icon.png")) else {
            return Vec::new();
        };
        let logo = logo
            .resize_exact(SIZE, SIZE, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        let icon = image::RgbImage::from_fn(SIZE, SIZE, |x, y| {
            let [r, g, b, alpha] = logo.get_pixel(x, y).0;
            let alpha = f32::from(alpha) / 255.0;
            // ロゴの背景に薄く残る濁りを消す（`app-icon.swift` と同じ）
            let keep = ((alpha - 0.012) / (0.07 - 0.012)).clamp(0.0, 1.0);
            let alpha = alpha * keep * keep * (3.0 - 2.0 * keep);
            let down = y as f32 / (SIZE - 1) as f32;
            let logo = [r, g, b];
            image::Rgb(std::array::from_fn(|c| {
                let ground = TOP[c] * (1.0 - down) + BOTTOM[c] * down;
                (f32::from(logo[c]) * alpha + ground * (1.0 - alpha)).round() as u8
            }))
        });
        let mut out = std::io::Cursor::new(Vec::new());
        let _ = icon.write_to(&mut out, image::ImageFormat::Png);
        out.into_inner()
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_auth::tests::{Phone, rp};

    async fn serve(auth: RemoteAuth) -> String {
        serve_with(auth, crate::remote_app::AppSide::default().link()).await
    }

    async fn serve_with(auth: RemoteAuth, link: Link) -> String {
        serve_repainting(auth, link, None).await
    }

    /// `repaint` は、待ち受けが Mac の画面を起こすときに頼む画面。
    async fn serve_repainting(
        auth: RemoteAuth,
        link: Link,
        repaint: Option<crate::wake::Repaint>,
    ) -> String {
        serve_watching(auth, link, repaint, Watchers::default()).await
    }

    /// 変更の一覧の見張りを付ける所を `watchers` に差し替えた待ち受け。
    async fn serve_watching(
        auth: RemoteAuth,
        link: Link,
        repaint: Option<crate::wake::Repaint>,
        watchers: Watchers,
    ) -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        serve_on(listener, auth, link, repaint, watchers)
    }

    fn serve_on(
        listener: tokio::net::TcpListener,
        auth: RemoteAuth,
        link: Link,
        repaint: Option<crate::wake::Repaint>,
        watchers: Watchers,
    ) -> String {
        let clock = watchers.pulse.clock.clone();
        let router = router_with(auth, rp(), link, &|key| key.to_owned(), repaint, watchers);
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = listen(listener, router, clock).await;
        });
        format!("http://127.0.0.1:{port}")
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    fn post(client: &reqwest::Client, base: &str, path: &str) -> reqwest::RequestBuilder {
        client
            .post(format!("{base}{path}"))
            .header(header::HOST, "mac.example.ts.net")
            .header(header::ORIGIN, "https://mac.example.ts.net")
    }

    #[tokio::test]
    async fn host_と_origin_が違えば断る() {
        let base = serve(RemoteAuth::memory()).await;
        let client = client();
        let page = client
            .get(format!("{base}/"))
            .header(header::HOST, "mac.example.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), StatusCode::OK);
        assert!(
            page.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("script-src 'self'")
        );
        let html = page.text().await.unwrap();
        assert!(html.contains("remote_login_title"));
        // 別の Host（DNS rebinding）
        let other = client
            .get(format!("{base}/"))
            .header(header::HOST, "evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(other.status(), StatusCode::MISDIRECTED_REQUEST);
        // 状態を変える頼みは Origin も要る
        let no_origin = client
            .post(format!("{base}/api/login/begin"))
            .header(header::HOST, "mac.example.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(no_origin.status(), StatusCode::MISDIRECTED_REQUEST);
        // Funnel から届いたもの
        let funnel = post(&client, &base, "/api/login/begin")
            .header("tailscale-funnel-request", "?1")
            .send()
            .await
            .unwrap();
        assert_eq!(funnel.status(), StatusCode::MISDIRECTED_REQUEST);
        // ログインしていなければ、/app/ はログインの画面へ戻す
        let app = client
            .get(format!("{base}/app/"))
            .header(header::HOST, "mac.example.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(app.status(), StatusCode::FOUND);
    }

    #[tokio::test]
    async fn ホーム画面のアイコンと書体は_mac_と同じで_アイコンに透ける所が無い() {
        let base = serve(RemoteAuth::memory()).await;
        let client = client();
        let get = |path: &str| {
            client
                .get(format!("{base}{path}"))
                .header(header::HOST, "mac.example.ts.net")
                .send()
        };
        // ログインの画面も manifest も、同じ絵を指す
        let link = format!(r#"<link rel="apple-touch-icon" href="{HOME_ICON_PATH}">"#);
        assert!(
            get("/")
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
                .contains(&link)
        );
        assert!(app_html(&|key| key.to_owned()).contains(&link));
        let manifest: Value = get("/manifest.webmanifest")
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(manifest["icons"][0]["src"], HOME_ICON_PATH);

        let icon = get(HOME_ICON_PATH).await.unwrap();
        assert_eq!(icon.status(), StatusCode::OK);
        assert_eq!(icon.headers()[header::CONTENT_TYPE], "image/png");
        let icon = image::load_from_memory(&icon.bytes().await.unwrap()).unwrap();
        // 透明を持たない絵で、四隅まで板の色
        assert_eq!(icon.color(), image::ColorType::Rgb8);
        let icon = icon.into_rgb8();
        assert_eq!(icon.dimensions(), (180, 180));
        for x in [0, 179] {
            assert_eq!(icon.get_pixel(x, 0).0, [34, 42, 66]);
            assert_eq!(icon.get_pixel(x, 179).0, [10, 14, 28]);
        }
        // 画面の書体は元のファイルのまま配り、スマホに長く覚えさせる。自分の待ち受けの物だけを読ませる
        let latin: [(&str, &[u8], &str); 2] = [
            (FONT_PATH, crate::fonts::LATO, "font/ttf"),
            (BOLD_FONT_PATH, crate::fonts::LATO_BOLD, "font/ttf"),
        ];
        let japanese = JAPANESE_FONTS
            .iter()
            .map(|(path, bytes)| (*path, *bytes, "font/woff2"));
        for (path, bytes, kind) in latin.into_iter().chain(japanese) {
            assert!(LOGIN_CSS.contains(&format!("url('{path}')")), "{path}");
            let font = get(path).await.unwrap();
            assert_eq!(font.headers()[header::CONTENT_TYPE], kind);
            let cache = font.headers()[header::CACHE_CONTROL].to_str().unwrap();
            assert!(cache.contains("immutable"));
            assert!(font.bytes().await.unwrap() == bytes);
        }
        // CSS が読ませる日本語のファイルは、どれも配っている（普通と太字で 2 回ずつ書く）
        assert_eq!(
            LOGIN_CSS.matches("url('/noto-sans-jp-").count(),
            JAPANESE_FONTS.len() * 2
        );
        assert!(LOGIN_CSP.contains("font-src 'self'"));
        // ロゴも載っている
        assert!(
            icon.pixels()
                .any(|pixel| pixel.0.iter().any(|value| *value > 200))
        );
    }

    #[tokio::test]
    async fn 登録してログインし_cookie_で券を取れる() {
        let auth = RemoteAuth::memory();
        let base = serve(auth.clone()).await;
        let client = client();
        let rp = rp();
        let mut phone = Phone::new();
        let code = auth.lock().start_pairing().code;
        let begun: Value = post(&client, &base, "/api/pair/begin")
            .body(json!({ "code": code }).to_string())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(begun["rpId"], "mac.example.ts.net");
        let challenge = begun["challenge"].as_str().unwrap();
        let (client_data, attestation, x, y) = phone.create(&rp, challenge);
        let finished: Value = post(&client, &base, "/api/pair/finish")
            .body(
                json!({
                    "pairingId": begun["pairingId"],
                    "clientDataJSON": client_data,
                    "attestationObject": attestation,
                    "bindingX": x,
                    "bindingY": y,
                    "bindingSignature": phone.binding_sign(challenge),
                    "name": "iPhone",
                })
                .to_string(),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let request_id = finished["requestId"].as_str().unwrap();
        let number = finished["number"].as_str().unwrap();
        assert!(auth.lock().approve(request_id, number));
        let state: Value = post(&client, &base, "/api/pair/status")
            .body(json!({ "requestId": request_id }).to_string())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(state["state"], "approved");
        // ログイン
        let begun: Value = post(&client, &base, "/api/login/begin")
            .body("{}")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let challenge = begun["challenge"].as_str().unwrap();
        let (client_data, authenticator_data, signature) = phone.get(&rp, challenge);
        let login = post(&client, &base, "/api/login/finish")
            .body(
                json!({
                    "challenge": challenge,
                    "credentialId": phone.credential_id(),
                    "clientDataJSON": client_data,
                    "authenticatorData": authenticator_data,
                    "signature": signature,
                    "bindingSignature": phone.binding_sign(challenge),
                })
                .to_string(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let set_cookie = login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.starts_with("__Host-tanacode-ex-remote="));
        assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
        let cookie = set_cookie.split(';').next().unwrap().to_owned();
        // 券
        let begun: Value = post(&client, &base, "/api/ticket/begin")
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let challenge = begun["challenge"].as_str().unwrap();
        let ticket: Value = post(&client, &base, "/api/ticket")
            .header(header::COOKIE, &cookie)
            .body(
                json!({ "challenge": challenge, "bindingSignature": phone.binding_sign(challenge) })
                    .to_string(),
            )
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ticket["ticket"].as_str().is_some_and(|t| !t.is_empty()));
        let app = client
            .get(format!("{base}/app/"))
            .header(header::HOST, "mac.example.ts.net")
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(app.status(), StatusCode::OK);
        // Service Worker は、ログインしている間だけ配り、キャッシュさせず、何も取りに行かせない
        let worker = |cookie: Option<&str>| {
            let request = client
                .get(format!("{base}/app/sw.js"))
                .header(header::HOST, "mac.example.ts.net");
            match cookie {
                Some(cookie) => request.header(header::COOKIE, cookie),
                None => request,
            }
        };
        let sw = worker(Some(&cookie)).send().await.unwrap();
        assert_eq!(sw.status(), StatusCode::OK);
        assert_eq!(
            sw.headers()[header::CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(sw.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(sw.headers()[header::CONTENT_SECURITY_POLICY], BASE_CSP);
        assert_eq!(sw.text().await.unwrap(), APP_SERVICE_WORKER);
        let anonymous = worker(None).send().await.unwrap();
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        // ログアウトすると、Cookie はもう効かない
        post(&client, &base, "/api/logout")
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        let after = post(&client, &base, "/api/ticket/begin")
            .header(header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    }

    async fn ws_connect(
        base: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Error,
    > {
        tokio_tungstenite::connect_async(ws_request(base, cookie, origin))
            .await
            .map(|(stream, _)| stream)
    }

    fn ws_request(
        base: &str,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("{}/ws", base.replace("http://", "ws://"))
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert(header::HOST, HeaderValue::from_static("mac.example.ts.net"));
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        if let Some(cookie) = cookie {
            headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        }
        request
    }

    /// ターミナルの中身の 1 行の字（字だけの行か、見た目のひと続きの並び）。
    fn term_line_text(line: &Value) -> String {
        match line {
            Value::String(text) => text.clone(),
            Value::Array(runs) => runs
                .iter()
                .map(|run| run.as_str().or_else(|| run["t"].as_str()).unwrap())
                .collect(),
            other => panic!("ターミナルの行の形が違う: {other}"),
        }
    }

    /// 次の伝文を待つ上限（待ち始めてから。これだけ来なければ `None` で、来ないとして落とす）。テストを並べて流す重い
    /// ときは、OS の見張りを付ける（返事より前に付け終える）のに 5 秒を超え、ターミナルのシェルが打った物を返すのも
    /// 5 秒を超えることがあった（数えた）ので、それより十分長くする。来ないことを確かめるのには使わない（返事の順で
    /// 確かめる）。
    const MESSAGE_WAIT: Duration = Duration::from_secs(30);

    async fn next_text(
        stream: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Option<Value> {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let deadline = tokio::time::Instant::now() + MESSAGE_WAIT;
        loop {
            let message = tokio::time::timeout_at(deadline, stream.next())
                .await
                .ok()??
                .ok()?;
            match message {
                Ws::Text(text) => return serde_json::from_str(text.as_str()).ok(),
                Ws::Close(frame) => {
                    return Some(json!({ "closed": frame.map(|frame| u16::from(frame.code)) }));
                }
                _ => {}
            }
        }
    }

    /// 画面は見回りで待たないので、スマホがつないだら画面を起こして、一覧と会話を作らせる。
    #[tokio::test]
    async fn スマホがつなぐと画面を起こす() {
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let ctx = eframe::egui::Context::default();
        // 始めのフレームで egui が自分で頼む分を消しておく。
        for _ in 0..3 {
            ctx.run_ui(eframe::egui::RawInput::default(), |_| {})
                .textures_delta
                .clear();
        }
        assert!(!ctx.has_requested_repaint());
        let base =
            serve_repainting(auth.clone(), app.link(), Some(crate::app::repaint_of(&ctx))).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let _stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        assert!(app.watched());
        assert!(ctx.has_requested_repaint());
    }

    #[tokio::test]
    async fn 自分のアイコンは_つないだときと変わったときだけ送る() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let publish = |list: &str, icon: &str| {
            app.publish(Snapshot {
                list: Arc::from(list),
                user_icon: Arc::from(icon),
                ..Default::default()
            });
        };
        publish(r#"{"n":1}"#, "data:a");
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        let icon = |data: &str| Some(json!({ "type": "user_icon", "data": data }));
        let list = |n: u64| Some(json!({ "type": "list", "data": { "n": n } }));
        assert_eq!(next_text(&mut stream).await, icon("data:a"));
        assert_eq!(next_text(&mut stream).await, list(1));
        // 一覧だけが変わったら、画像は送らない（次に届くのが一覧）。
        publish(r#"{"n":2}"#, "data:a");
        assert_eq!(next_text(&mut stream).await, list(2));
        publish(r#"{"n":2}"#, "data:b");
        assert_eq!(next_text(&mut stream).await, icon("data:b"));
        publish(r#"{"n":3}"#, "data:b");
        assert_eq!(next_text(&mut stream).await, list(3));
    }

    #[tokio::test]
    async fn チャンネルを開くと作られるまで待って届き_投稿への操作を_mac_へ渡す() {
        use crate::remote_app::{Command, Conversation, PostDeed};
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let publish = |faces: &str, place: Option<Option<&str>>| {
            let mut snapshot = Snapshot {
                list: Arc::from(r#"{"n":1}"#),
                faces: Arc::from(faces),
                ..Default::default()
            };
            if let Some(shown) = place {
                snapshot.places.insert("channel:c1".to_owned());
                if let Some(shown) = shown {
                    snapshot.conversations.insert(
                        "channel:c1".to_owned(),
                        Arc::new(Conversation::parse(shown)),
                    );
                }
            }
            app.publish(snapshot);
        };
        publish(r#"{"f":1}"#, None);
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        for message in [
            json!({ "type": "hello", "ticket": ticket }),
            json!({ "type": "open", "agent": "channel:c1", "depth": 120 }),
        ] {
            stream.send(Ws::text(message.to_string())).await.unwrap();
        }
        let faces = |n: u64| Some(json!({ "type": "faces", "data": { "f": n } }));
        assert_eq!(next_text(&mut stream).await, faces(1));
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        // まだ見ていない場所は、無いと出さずに待つ（次に届くのは、変わった顔）
        publish(r#"{"f":2}"#, None);
        assert_eq!(next_text(&mut stream).await, faces(2));
        assert_eq!(app.depth("channel:c1"), 120);
        publish(r#"{"f":2}"#, Some(Some(r#"{"key":"channel:c1"}"#)));
        let shown = next_text(&mut stream).await.unwrap();
        assert_eq!(shown["type"], "conversation");
        assert_eq!(shown["data"]["key"], "channel:c1");
        // 投稿への操作は Mac へ渡り、返事が返る
        let call = json!({
            "type": "call", "id": 7, "kind": "post_delete", "agent": "channel:c1", "post": "p1",
        });
        stream.send(Ws::text(call.to_string())).await.unwrap();
        let request = loop {
            if let Some(Command::Post(request)) = app.take_commands().pop() {
                break request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(request.deed, PostDeed::Delete);
        assert_eq!(
            (request.channel.as_str(), request.post.as_str()),
            ("c1", "p1")
        );
        request.answer.send(json!({ "state": "done" }));
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["value"]["state"], "done");
        // エージェント定義の頼みも Mac へ渡り、返事が返る。形の違う頼みは渡さない
        for call in [
            json!({ "type": "call", "id": 8, "kind": "def_delete", "agent": null }),
            json!({ "type": "call", "id": 9, "kind": "def_list", "agent": null }),
        ] {
            stream.send(Ws::text(call.to_string())).await.unwrap();
        }
        let request = loop {
            if let Some(Command::Definition(request)) = app.take_commands().pop() {
                break request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(request.deed, crate::remote_app::DefinitionDeed::List);
        let refused = next_text(&mut stream).await.unwrap();
        assert_eq!((&refused["id"], &refused["ok"]), (&json!(8), &json!(false)));
        request.answer.send(json!({ "definitions": [] }));
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(reply["id"], 9);
        assert_eq!(reply["value"]["definitions"], json!([]));
        // チャンネルにエージェントを追加する頼みも、同じ道で渡る
        let call = json!({
            "type": "call", "id": 10, "kind": "member_add", "agent": "channel:c1", "definition": "d-1",
        });
        stream.send(Ws::text(call.to_string())).await.unwrap();
        let request = loop {
            if let Some(Command::Member(request)) = app.take_commands().pop() {
                break request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(request.channel, "c1");
        request.answer.send(json!({ "state": "added" }));
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(
            (&reply["id"], &reply["value"]["state"]),
            (&json!(10), &json!("added"))
        );
        // 無くなった場所は、無いと出す
        publish(r#"{"f":2}"#, Some(None));
        let gone = next_text(&mut stream).await.unwrap();
        assert_eq!(gone["type"], "conversation");
        assert_eq!(gone["data"], Value::Null);
    }

    #[tokio::test]
    async fn 券でつなぐと一覧と会話を受け_頼みを_mac_へ渡す() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        // 待ち受けが起こす Mac の画面
        let ctx = eframe::egui::Context::default();
        let base =
            serve_repainting(auth.clone(), app.link(), Some(crate::app::repaint_of(&ctx))).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        // 会話（全部の JSON から）と、全部を送る伝文（`seq` はこの接続の通し番号。件と省いた数も入る）
        let conv = |data: &str| Arc::new(crate::remote_app::Conversation::parse(data));
        let full = |agent: &str, seq: u64, mut data: Value| {
            data["omitted"] = json!(0);
            data["items"] = json!([]);
            Some(json!({ "type": "conversation", "agent": agent, "seq": seq, "data": data }))
        };
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            conversations: [("a1".to_owned(), conv(r#"{"key":"a1"}"#))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        // Origin が無い・Cookie が無いものは、つながせない
        assert!(ws_connect(&base, Some(&cookie), None).await.is_err());
        assert!(
            ws_connect(&base, None, Some("https://mac.example.ts.net"))
                .await
                .is_err()
        );
        // 券が違えば、すぐ切る
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": "nope" }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "closed": 4401 }))
        );
        // 券を示せば、一覧が届く
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        assert!(app.watched());
        // 差分を当てられる画面（今の版の画面）
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket, "patch": true }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "list", "data": { "channels": [] } }))
        );
        stream
            .send(Ws::text(
                json!({ "type": "open", "agent": "a1" }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            full("a1", 1, json!({ "key": "a1" }))
        );
        stream
            .send(Ws::text(
                json!({ "type": "send", "agent": "a1", "text": "直して" }).to_string(),
            ))
            .await
            .unwrap();
        let mut commands = Vec::new();
        for _ in crate::test_wait::tries() {
            commands = app.take_commands();
            if !commands.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            commands,
            vec![Command::Send(crate::remote_app::PhoneRequest {
                agent: "a1".into(),
                text: "直して".into(),
                ..Default::default()
            })]
        );
        // 会話が変われば、変わった所だけを出す（前の番号 `base` に当てる差分。件の外が変われば `head`）
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            conversations: [("a1".to_owned(), conv(r#"{"key":"a1","busy":true}"#))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({
                "type": "conversation_patch", "agent": "a1", "seq": 2, "base": 1,
                "omitted": 0, "count": 0, "items": [], "head": { "key": "a1", "busy": true },
            }))
        );
        // スマホが当てられなかったと言えば、全部を送り直す
        stream
            .send(Ws::text(json!({ "type": "resync" }).to_string()))
            .await
            .unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            full("a1", 3, json!({ "key": "a1", "busy": true }))
        );
        // ずれの備えの番号が進んでも、全部を送り直す
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            conversations: [("a1".to_owned(), conv(r#"{"key":"a1","busy":true}"#))]
                .into_iter()
                .collect(),
            resync: 1,
            ..Default::default()
        });
        assert_eq!(
            next_text(&mut stream).await,
            full("a1", 4, json!({ "key": "a1", "busy": true }))
        );
        // Mac がまだ作っていない会話を開いたら、null（無い会話）を出さずに、作るまで待つ
        let pending = |conversations: Vec<(&str, &str)>, pending: Vec<&str>| Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            conversations: conversations
                .into_iter()
                .map(|(key, data)| (key.to_owned(), conv(data)))
                .collect(),
            pending: pending.into_iter().map(str::to_owned).collect(),
            resync: 1,
            ..Default::default()
        };
        app.publish(pending(
            vec![("a1", r#"{"key":"a1","busy":true}"#)],
            vec!["a2"],
        ));
        // 会話を開いたら、Mac の画面を起こす（Mac は起きたフレームで読む。定期の描き直しに頼らない）。前の頼みは
        // フレームを回して済ませておく
        for _ in 0..5 {
            if !ctx.has_requested_repaint() {
                break;
            }
            ctx.run_ui(Default::default(), |_| {})
                .textures_delta
                .clear();
        }
        assert!(!ctx.has_requested_repaint());
        stream
            .send(Ws::text(
                json!({ "type": "open", "agent": "a2" }).to_string(),
            ))
            .await
            .unwrap();
        for _ in crate::test_wait::tries() {
            if ctx.has_requested_repaint() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ctx.has_requested_repaint());
        assert!(app.opened_agents().contains("a2"));
        app.publish(pending(
            vec![
                ("a1", r#"{"key":"a1","busy":true}"#),
                ("a2", r#"{"key":"a2"}"#),
            ],
            Vec::new(),
        ));
        // 別の会話を開いたら、差分でなく全部を送る
        assert_eq!(
            next_text(&mut stream).await,
            full("a2", 5, json!({ "key": "a2" }))
        );
        // 裏に回った画面には、一覧も会話も送らない。前に出たら Mac の画面を起こし、そのときの物を全部送り直す
        let visible =
            |shown: bool| Ws::text(json!({ "type": "visible", "visible": shown }).to_string());
        // 裏に回る。待ち受けは伝文を届いた順に 1 つずつ扱うので、続けて送った頼みの返事が届いたら、裏に回ったことも
        // 扱い終えている（時間で待たない）。裏の間は、その返事のほかに何も届かない
        let mut asked = 900u64;
        let mut hide = async |stream: &mut tokio_tungstenite::WebSocketStream<_>| {
            asked += 1;
            stream.send(visible(false)).await.unwrap();
            let call = json!({ "type": "call", "id": asked, "kind": crate::remote_app::TOOL_DETAIL_CALL, "agent": "a2" });
            stream.send(Ws::text(call.to_string())).await.unwrap();
            let reply = next_text(stream).await.unwrap();
            assert_eq!(
                (reply["type"].as_str(), reply["id"].as_u64()),
                (Some("reply"), Some(asked))
            );
        };
        hide(&mut stream).await;
        assert!(app.link().viewing.devices_on("a2").is_empty());
        // 開いたままなので、Mac は会話を作り続け、メモリにも残す（前に出たらすぐ送れる）
        assert!(app.opened_agents().contains("a2"));
        // 裏にいる間に変わった一覧と会話は送らない
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[{"id":"c"}]}"#),
            ..pending(vec![("a2", r#"{"key":"a2","busy":true}"#)], Vec::new())
        });
        for _ in 0..5 {
            if !ctx.has_requested_repaint() {
                break;
            }
            ctx.run_ui(Default::default(), |_| {})
                .textures_delta
                .clear();
        }
        stream.send(visible(true)).await.unwrap();
        // 前に出たら、裏にいた間の物を取りこぼさずに送る（最初に届くのが今の一覧で、裏の間に何も送っていない）
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "list", "data": { "channels": [{ "id": "c" }] } }))
        );
        // 送り直す前に Mac の画面を起こしている（今の物を作らせる）
        assert!(ctx.has_requested_repaint());
        assert!(!app.link().viewing.devices_on("a2").is_empty());
        // 前に出たときは、差分でなく全部を送る
        assert_eq!(
            next_text(&mut stream).await,
            full("a2", 6, json!({ "key": "a2", "busy": true }))
        );
        // 変わっていなくても、前に出るたびに全部を送り直す（ずれを残さない）
        hide(&mut stream).await;
        stream.send(visible(true)).await.unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "list", "data": { "channels": [{ "id": "c" }] } }))
        );
        assert_eq!(
            next_text(&mut stream).await,
            full("a2", 7, json!({ "key": "a2", "busy": true }))
        );
        // Mac が作っていない会話（どの画面も開いていない・読んでいない）は、前に出ても null を出さずに待つ
        hide(&mut stream).await;
        app.publish(pending(Vec::new(), vec!["a2"]));
        stream.send(visible(true)).await.unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "list", "data": { "channels": [] } }))
        );
        app.publish(pending(vec![("a2", r#"{"key":"a2"}"#)], Vec::new()));
        assert_eq!(
            next_text(&mut stream).await,
            full("a2", 8, json!({ "key": "a2" }))
        );
        // ログアウトしたあとは、次の伝文で切る（ほかに 10 秒ごとにも確かめる）
        auth.lock().logout(&token);
        stream
            .send(Ws::text(
                json!({ "type": "open", "agent": null }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "closed": 4401 }))
        );
    }

    #[test]
    fn 会話は同じ会話なら差分で送り_前の版の画面と別の会話と無い会話には全部を送る() {
        use crate::remote_app::Conversation;
        let parse = |text: &str| Arc::new(Conversation::parse(text));
        let first = parse(r#"{"key":"a1","items":[{"kind":"user","text":"x"}]}"#);
        let grown = parse(r#"{"key":"a1","items":[{"kind":"user","text":"xy"}]}"#);
        let message = |sent: Option<(&str, Option<&Arc<Conversation>>)>,
                       current: Option<&Arc<Conversation>>,
                       patches: bool,
                       seq: &mut u64| {
            let sent = sent.map(|(key, sent)| (key.to_owned(), sent.cloned()));
            conversation_message("a1", sent.as_ref(), current, patches, seq)
                .map(|text| serde_json::from_str::<Value>(&text).unwrap())
        };
        let mut seq = 0;
        // 初めては全部（番号 1）
        let sent = message(None, Some(&first), true, &mut seq).unwrap();
        assert_eq!(sent["type"], "conversation");
        assert_eq!(sent["seq"], 1);
        // 同じなら送らない（番号も進めない）
        assert_eq!(
            message(Some(("a1", Some(&first))), Some(&first), true, &mut seq),
            None
        );
        assert_eq!(seq, 1);
        // 変われば、前の番号に当てる差分
        let patch = message(Some(("a1", Some(&first))), Some(&grown), true, &mut seq).unwrap();
        assert_eq!(patch["type"], "conversation_patch");
        assert_eq!(
            (patch["base"].as_u64(), patch["seq"].as_u64()),
            (Some(1), Some(2))
        );
        assert_eq!(patch["items"], json!([{ "at": 0, "append": "y" }]));
        // 差分を読めない前の版の画面には、全部を送る
        let full = message(Some(("a1", Some(&first))), Some(&grown), false, &mut seq).unwrap();
        assert_eq!(full["type"], "conversation");
        assert_eq!(full["data"]["items"][0]["text"], "xy");
        // 別の会話を送っていたら全部。無くなった会話は null の全部
        let other = message(Some(("a2", Some(&first))), Some(&grown), true, &mut seq).unwrap();
        assert_eq!(other["type"], "conversation");
        let gone = message(Some(("a1", Some(&grown))), None, true, &mut seq).unwrap();
        assert_eq!(
            (gone["type"].as_str(), &gone["data"]),
            (Some("conversation"), &Value::Null)
        );
        assert_eq!(message(Some(("a1", None)), None, true, &mut seq), None);
        assert_eq!(seq, 5);
    }

    #[tokio::test]
    async fn スマホはどんなファイルも_mac_に送って添え_受け取ったファイルを保存できる() {
        use base64::Engine as _;
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let data = tempfile::tempdir().unwrap();
        let store = crate::post_image::dir_in(data.path());
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [(
                "a1".to_owned(),
                crate::remote_contents::Workspace::at(data.path()),
            )]
            .into_iter()
            .collect(),
            attached_files: Some(store.clone()),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let mut ask = async |message: Value| {
            stream.send(Ws::text(message.to_string())).await.unwrap();
            next_text(&mut stream).await.unwrap()
        };
        // 上限ちょうどの大きさでも、伝文の上限に収まって届く
        let body = vec![7u8; crate::remote_files::MAX_ATTACHMENT_BYTES];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&body);
        let added = ask(json!({
            "type": "call", "id": 1, "kind": "attach_file", "agent": "a1", "name": "a.zip", "size": body.len(), "data": encoded,
        }))
        .await;
        assert_eq!(added["ok"], true, "{added}");
        let stored = store.join(added["value"]["file"].as_str().unwrap());
        assert!(std::fs::read(&stored).unwrap() == body);
        // 添付と保存の頼みは、伝文の数の上限に数えない（小さなファイルをたくさん添えても、分けた頼みが続いても切れない）
        let first = ask(json!({
            "type": "call", "id": 1, "kind": "download_file", "agent": "a1",
            "path": stored.to_str().unwrap(), "offset": 0,
        }))
        .await;
        for id in 0..u64::from(MAX_MESSAGES_PER_10S) + 5 {
            let got = ask(json!({
                "type": "call", "id": id, "kind": "download_file", "agent": "a1",
                "path": stored.to_str().unwrap(), "offset": body.len() - 1, "stamp": first["value"]["stamp"],
            }))
            .await;
            assert_eq!(got["value"]["name"], "a.zip");
            assert_eq!(got["value"]["done"], true);
            let added = ask(json!({
                "type": "call", "id": id, "kind": "attach_file", "agent": "a1", "name": "b.txt", "size": 0, "data": "",
            }))
            .await;
            assert_eq!(added["ok"], true, "{added}");
        }
        // 添えた写しは、読むだけの物として返す
        std::fs::write(store.join("chat-1~memo.txt"), "メモ").unwrap();
        let read = ask(json!({
            "type": "call", "id": 3, "kind": "read_file", "agent": "a1",
            "path": store.join("chat-1~memo.txt").to_str().unwrap(),
        }))
        .await;
        assert_eq!(read["value"]["text"], "メモ");
        assert_eq!(read["value"]["readonly"], true);
        assert_eq!(read["value"]["name"], "memo.txt");
        // 形の違う依頼は、黙って捨てずに断る
        let bad = ask(json!({
            "type": "call", "id": 4, "kind": "send", "agent": "a1", "text": "", "files": [],
        }))
        .await;
        assert_eq!(bad["error"], "bad_request");
        // 依頼に添えると、画面へは、もう開いて見分けた物を渡し（消えた物は、無いと分かる形で渡す）、画面の返事をスマホに返す
        let name = stored.file_name().unwrap().to_str().unwrap().to_owned();
        stream
            .send(Ws::text(
                json!({
                    "type": "call", "id": 5, "kind": "send", "agent": "a1", "text": "見て", "token": "t1",
                    "files": [name, "draft-1~gone"],
                })
                .to_string(),
            ))
            .await
            .unwrap();
        let waited = tokio::time::Instant::now();
        let request = loop {
            if let Some(Command::Send(request)) = app.take_commands().pop() {
                break request;
            }
            assert!(
                waited.elapsed() < Duration::from_secs(120),
                "依頼が画面に届きません"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let info = request.files[0].opened.as_ref().unwrap().info().unwrap();
        assert_eq!(info.size, body.len() as u64);
        assert_eq!(request.files[1].opened, None);
        assert!(request.answer.send(crate::remote_app::SendOutcome::Queued {
            id: "q1".to_owned(),
            seq: 3,
        }));
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(
            (&reply["id"], &reply["value"]["state"]),
            (&json!(5), &json!("queued"))
        );
    }

    #[tokio::test]
    async fn スマホはファイルの木を読み_ファイルを読み書きでき_書いたら_mac_に知らせる() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace.path().join("src")).unwrap();
        std::fs::write(workspace.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        let patch = Arc::new(crate::diff::unified("a\n", "b\n"));
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [(
                "a1".to_owned(),
                crate::remote_contents::Workspace::at(workspace.path()),
            )]
            .into_iter()
            .collect(),
            tools: [(
                "a1".to_owned(),
                [(
                    crate::remote_app::row_key(3, 0),
                    crate::remote_app::ToolShown {
                        name: "edit_workspace_file".to_owned(),
                        arguments: None,
                        output: Some(Arc::from("失敗の理由")),
                        failed: true,
                        patch: Some(patch.clone()),
                    },
                )]
                .into_iter()
                .collect(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let mut ask = async |message: Value| {
            stream.send(Ws::text(message.to_string())).await.unwrap();
            next_text(&mut stream).await.unwrap()
        };
        let call = |id: u64, kind: &str, path: &str| json!({ "type": "call", "id": id, "kind": kind, "agent": "a1", "path": path });
        assert_eq!(
            ask(call(1, "list_dir", "")).await,
            json!({ "type": "reply", "id": 1, "ok": true, "value": {
                "entries": [{ "name": "src", "dir": true }],
                "paths": { "abs": workspace.path().to_string_lossy(), "rel": null },
            } })
        );
        let read = ask(call(2, "read_file", "src/main.rs")).await;
        assert_eq!(read["value"]["text"], "fn main() {}\n");
        let version = read["value"]["version"].as_str().unwrap().to_owned();
        // 外へ出るパス・作業フォルダの無い会話・番号の無い頼みは、理由を返すか読み捨てる
        assert_eq!(
            ask(call(3, "read_file", "../x")).await,
            json!({ "type": "reply", "id": 3, "ok": false, "error": "outside" })
        );
        let mut other = call(4, "list_dir", "");
        other["agent"] = json!("a2");
        assert_eq!(ask(other).await["error"], "no_workspace");
        // 会話のツールの行の中身は、Mac が出した控えから返す。出していない行は not_found
        let tool = |id: u64, agent: &str, row: &str| json!({ "type": "call", "id": id, "kind": "tool_detail", "agent": agent, "row": row });
        assert_eq!(
            ask(tool(41, "a1", "3/0")).await,
            json!({ "type": "reply", "id": 41, "ok": true, "value": {
                "input": null, "input_omitted": 0, "prompt": false,
                "output": "失敗の理由", "output_omitted": 0, "failed": true, "diff": patch.remote_value(),
            } })
        );
        assert_eq!(ask(tool(42, "a1", "3/1")).await["error"], "not_found");
        assert_eq!(ask(tool(43, "a2", "3/0")).await["error"], "not_found");
        let mut no_tool = tool(44, "a1", "3/0");
        no_tool["row"] = json!(null);
        assert_eq!(ask(no_tool).await["error"], "bad_request");
        // 64 KB を超える書き込みも受ける（文字は 2 MB まで）
        let text = format!("fn main() {{}}\n// {}\n", "あ".repeat(100_000));
        let mut write = call(5, "write_file", "src/main.rs");
        write["text"] = json!(text);
        write["base"] = json!(version);
        let wrote = ask(write.clone()).await;
        assert_eq!(wrote["ok"], true, "{wrote}");
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("src/main.rs")).unwrap(),
            text
        );
        let mut commands = Vec::new();
        for _ in crate::test_wait::tries() {
            commands = app.take_commands();
            if !commands.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            commands,
            vec![crate::remote_app::Command::FilesChanged {
                agent: "a1".into(),
                change: crate::remote_contents::Change::Wrote(workspace.path().join("src/main.rs")),
            }]
        );
        // 同じ古い版のままもう一度書くと、衝突を返して書かない
        write["id"] = json!(6);
        write["text"] = json!("古い画面から");
        assert_eq!(
            ask(write).await,
            json!({ "type": "reply", "id": 6, "ok": false, "error": "conflict" })
        );
        assert!(app.take_commands().is_empty());
        // 上限ちょうどまでは受け（読めない伝文として捨てる）、1 バイトでも超えたら切る
        let filler = |len: usize| {
            let head = r#"{"type":"call","id":7,"pad":""#;
            let tail = r#""}"#;
            format!("{head}{}{tail}", "a".repeat(len - head.len() - tail.len()))
        };
        let at_limit = filler(MAX_MESSAGE);
        assert_eq!(at_limit.len(), MAX_MESSAGE);
        stream.send(Ws::text(at_limit)).await.unwrap();
        // 上限ちょうどの伝文は頼みの形が違うので理由を返し、つながったまま
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "reply", "id": 7, "ok": false, "error": "bad_request" }))
        );
        let over = filler(MAX_MESSAGE + 1);
        let _ = stream.send(Ws::text(over)).await;
        // 閉じる印（1009: 伝文が大きすぎる）が届く（何も来ないまま時間切れになったのではない）
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "closed": 1009 }))
        );
    }

    #[tokio::test]
    async fn 開いているファイルとフォルダが変われば知らせ_作ったものは_mac_に伝える() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("a.txt"), "1").unwrap();
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [(
                "a1".to_owned(),
                crate::remote_contents::Workspace::at(workspace.path()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        // 見張りを付け終えたかは、続けて送った頼みの返事で確かめる（待ち受けは届いた順に扱い、見張りは付け終わるまで待って
        // から次を扱う。時間で待たない）
        let ask = |id: u64| {
            Ws::text(
                json!({ "type": "call", "id": id, "kind": "list_dir", "agent": "a1", "path": "" })
                    .to_string(),
            )
        };
        // ファイルを見張り、Mac やエージェントが書いたら知らせる
        stream
            .send(Ws::text(
                json!({ "type": "watch", "agent": "a1", "path": "a.txt" }).to_string(),
            ))
            .await
            .unwrap();
        stream.send(ask(100)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 100);
        std::fs::write(workspace.path().join("a.txt"), "22").unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "changed", "path": "a.txt" }))
        );
        // フォルダを見張り、スマホが中に作ったら、知らせと Mac への伝えの両方がある
        stream
            .send(Ws::text(
                json!({ "type": "watch", "agent": "a1", "path": "" }).to_string(),
            ))
            .await
            .unwrap();
        stream.send(ask(101)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 101);
        stream
            .send(Ws::text(
                json!({ "type": "call", "id": 1, "kind": "create_entry", "agent": "a1", "path": "", "name": "b.txt", "dir": false })
                    .to_string(),
            ))
            .await
            .unwrap();
        let mut messages = vec![next_text(&mut stream).await, next_text(&mut stream).await];
        messages.sort_by_key(|message| message.as_ref().map(|message| message["type"].to_string()));
        assert_eq!(
            messages,
            vec![
                Some(json!({ "type": "changed", "path": "" })),
                Some(json!({ "type": "reply", "id": 1, "ok": true, "value": { "path": "b.txt" } })),
            ]
        );
        assert_eq!(
            app.take_commands(),
            vec![crate::remote_app::Command::FilesChanged {
                agent: "a1".into(),
                change: crate::remote_contents::Change::Created(workspace.path().join("b.txt")),
            }]
        );
        // 見張るのをやめたら、変わっても知らせない。来ないことは時間で待たず、テストの側にも同じ場所の見張りを付け、OS が
        // c.txt を知らせ終えたのを見てから頼みを送り、次に届くのが返事であることで確かめる（待ち受けが見張り続けていれば、
        // 同じ時に OS の知らせを受けて `changed` を先に送る）
        let seen = Arc::new(Mutex::new(Vec::<std::path::PathBuf>::new()));
        let woke = Arc::new(tokio::sync::Notify::new());
        let probe = {
            let (seen, woke, root) = (seen.clone(), woke.clone(), workspace.path().to_path_buf());
            tokio::task::spawn_blocking(move || {
                crate::remote_watch::FileWatch::start_with(&root, move |event| {
                    seen.lock().unwrap().extend(event.paths.iter().cloned());
                    woke.notify_one();
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        stream
            .send(Ws::text(
                json!({ "type": "watch", "path": null }).to_string(),
            ))
            .await
            .unwrap();
        stream.send(ask(2)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 2);
        std::fs::write(workspace.path().join("c.txt"), "").unwrap();
        loop {
            let told = seen
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.file_name().is_some_and(|name| name == "c.txt"));
            if told {
                break;
            }
            tokio::time::timeout(Duration::from_secs(10), woke.notified())
                .await
                .expect("OS が c.txt を知らせない");
        }
        drop(probe);
        for id in [20, 21] {
            stream.send(ask(id)).await.unwrap();
            let next = next_text(&mut stream).await.unwrap();
            assert_eq!(
                (next["type"].as_str(), next["id"].as_u64()),
                (Some("reply"), Some(id)),
                "{next}"
            );
        }
        // 見張り直すときは、そのときの様子を控える（見張っていなかった間の c.txt で知らせない）
        stream
            .send(Ws::text(
                json!({ "type": "watch", "agent": "a1", "path": "" }).to_string(),
            ))
            .await
            .unwrap();
        stream.send(ask(3)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 3);
        // アプリの外で変わった物（エージェントでもスマホでもない書き込み）にも、OS の知らせで気づく
        std::fs::write(workspace.path().join("d.txt"), "").unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "changed", "path": "" }))
        );
        // 裏に回ったら見張りを外し、裏の間に書いても知らせない。前に出たら付け直して読み直させる（裏の間に変わった物を
        // 取りこぼさない）。知らせの数は、前に出てから送った頼みの返事までに届いた伝文で数える
        let visible =
            |shown: bool| Ws::text(json!({ "type": "visible", "visible": shown }).to_string());
        stream.send(visible(false)).await.unwrap();
        stream.send(ask(4)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 4);
        std::fs::write(workspace.path().join("e.txt"), "").unwrap();
        stream.send(visible(true)).await.unwrap();
        stream.send(ask(5)).await.unwrap();
        let mut until_reply = Vec::new();
        loop {
            let message = next_text(&mut stream).await.unwrap();
            if message["id"] == 5 {
                break;
            }
            // 前に出たときは一覧も送り直す。数えるのはファイルの知らせだけ
            if message["type"] == "changed" {
                until_reply.push(message);
            }
        }
        // 裏の間の e.txt の知らせは無く、前に出たときの読み直しの 1 通だけ
        assert_eq!(until_reply, [json!({ "type": "changed", "path": "" })]);
        // 付け直した見張りが、前に出たあとの書き込みに気づく（付け直さなければ、ここで何も届かない）
        std::fs::write(workspace.path().join("f.txt"), "").unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "changed", "path": "" }))
        );
    }

    /// `Watching::start` でつないだスマホと、見ている作業フォルダ。
    struct Watching {
        stream: tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        root: std::path::PathBuf,
        /// 待ち受けに渡した写しと一時フォルダ（テストの間、残しておく）。
        _app: crate::remote_app::AppSide,
        _temp: tempfile::TempDir,
    }

    impl Watching {
        /// 作業フォルダ（`src/a.txt`・`real/t.txt`・それを指すリンク `l.txt` がある）を開いたスマホをつなぐ。
        async fn start() -> Self {
            use futures_util::SinkExt;
            use tokio_tungstenite::tungstenite::Message as Ws;
            let auth = RemoteAuth::memory();
            let app = crate::remote_app::AppSide::default();
            let base = serve_with(auth.clone(), app.link()).await;
            let rp = rp();
            let mut phone = Phone::new();
            phone.pair(&auth, &rp);
            let token = phone.login(&auth, &rp).unwrap().token;
            let cookie = format!("{SESSION_COOKIE}={token}");
            // 作業フォルダのパスの途中にリンクがある（テストの中で作る: 置き場 store を指すリンク via の下を作業フォルダにする）
            let temp = tempfile::tempdir().unwrap();
            let base_dir = std::fs::canonicalize(temp.path()).unwrap();
            std::fs::create_dir_all(base_dir.join("store/ws")).unwrap();
            std::os::unix::fs::symlink(base_dir.join("store"), base_dir.join("via")).unwrap();
            let workspace = base_dir.join("via/ws");
            let root = workspace.as_path();
            assert_eq!(
                std::fs::canonicalize(root).unwrap(),
                base_dir.join("store/ws")
            );
            std::fs::create_dir(root.join("src")).unwrap();
            std::fs::write(root.join("src/a.txt"), "1").unwrap();
            std::fs::create_dir(root.join("real")).unwrap();
            std::fs::write(root.join("real/t.txt"), "1").unwrap();
            std::os::unix::fs::symlink(root.join("real/t.txt"), root.join("l.txt")).unwrap();
            app.publish(Snapshot {
                list: Arc::from(r#"{"channels":[]}"#),
                workspaces: [("a1".to_owned(), crate::remote_contents::Workspace::at(root))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            });
            let challenge = auth.lock().challenge(Purpose::Ticket);
            let ticket = auth
                .lock()
                .ticket(&token, &challenge, &phone.binding_sign(&challenge))
                .unwrap();
            let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
                .await
                .unwrap();
            stream
                .send(Ws::text(
                    json!({ "type": "hello", "ticket": ticket }).to_string(),
                ))
                .await
                .unwrap();
            assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
            Self {
                stream,
                root: workspace,
                _app: app,
                _temp: temp,
            }
        }

        /// 見張りを付け終えたかは、続けて送った頼みの返事で確かめる。
        async fn watch(&mut self, path: &str, id: u64) {
            use futures_util::SinkExt;
            use tokio_tungstenite::tungstenite::Message as Ws;
            let message = json!({ "type": "watch", "agent": "a1", "path": path });
            self.stream
                .send(Ws::text(message.to_string()))
                .await
                .unwrap();
            let ask =
                json!({ "type": "call", "id": id, "kind": "list_dir", "agent": "a1", "path": "" });
            self.stream.send(Ws::text(ask.to_string())).await.unwrap();
            assert_eq!(next_text(&mut self.stream).await.unwrap()["id"], id);
        }

        /// 見ている `path` が変わった知らせが来る。
        async fn changed(&mut self, path: &str) {
            assert_eq!(
                next_text(&mut self.stream).await,
                Some(json!({ "type": "changed", "path": path }))
            );
        }

        /// 中身は、用意した物を名前の付け替えで置く（書く途中の様子で 2 回知らせない）。用意する仮のファイルは、置く場所と
        /// 同じフォルダに書く（ほかのフォルダの知らせで見張りが起きないように）。
        fn put(&self, at: &str, text: &str) {
            let at = self.root.join(at);
            let ready = at.parent().unwrap().join(".ready");
            std::fs::write(&ready, text).unwrap();
            std::fs::rename(&ready, at).unwrap();
        }
    }

    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "macOS の見張り（FSEvents）はパスを見るが、Linux の見張り（inotify）はファイルの実体を見るので、消えて作り直された物には気づかない"
    )]
    #[tokio::test]
    async fn 見張っている場所が消えて作り直されても_見張りを残して気づく() {
        let mut phone = Watching::start().await;
        let root = phone.root.clone();
        phone.watch("src/a.txt", 1).await;
        // 親フォルダごと消える（ブランチの切り替え）: 消えたことを知らせ、見張る場所が解けない間も見張りを残す。
        // 名前の付け替えで一度に外す（消している途中の、まだ親がある様子で知らせを受けないように）
        std::fs::rename(root.join("src"), root.join("src.old")).unwrap();
        std::fs::remove_dir_all(root.join("src.old")).unwrap();
        phone.changed("src/a.txt").await;
        // 作り直される: 残した見張りで気づき、そのあとの書き換えにも気づく
        std::fs::create_dir(root.join("src")).unwrap();
        phone.put("src/a.txt", "2");
        phone.changed("src/a.txt").await;
        phone.put("src/a.txt", "33");
        phone.changed("src/a.txt").await;
        // リンクの行き先が消されてから作り直される（消して書く保存・git）: 見張りを残して、作り直されたあとも気づく
        phone.watch("l.txt", 2).await;
        std::fs::remove_file(root.join("real/t.txt")).unwrap();
        phone.changed("l.txt").await;
        phone.put("real/t.txt", "2");
        phone.changed("l.txt").await;
        phone.put("real/t.txt", "33");
        phone.changed("l.txt").await;
    }

    #[tokio::test]
    async fn まだ無いファイルを開いても_親ごと作られたらすぐ気づき_そのあとの書き換えにも気づく() {
        let mut phone = Watching::start().await;
        let root = phone.root.clone();
        // まだ無いファイルを、親ごと無いまま開く（ブランチの切り替え中に開いた・ツールの行から消えたファイル）: 作業フォルダの
        // 中なので、いちばん近くにある親フォルダを代わりに見て、親とファイルが作られたらすぐ気づき、そのあとの書き換えにも
        // 気づく（付け直しの間を待たない）
        phone.watch("new/deep/b.txt", 1).await;
        std::fs::create_dir_all(root.join("new/deep")).unwrap();
        phone.put("new/deep/b.txt", "1");
        phone.changed("new/deep/b.txt").await;
        phone.put("new/deep/b.txt", "22");
        phone.changed("new/deep/b.txt").await;
    }

    #[test]
    fn 付けられなかった見張りは_間を倍にしながら回数で区切って付け直し_要らなくなったら止める() {
        let first = Duration::from_secs(1);
        let now = tokio::time::Instant::now();
        let mut retry = AttachRetry::new();
        // 要るのに付いていない: 1・2・4・8 秒のあとに試す
        for (tries, wait) in [1u64, 2, 4, 8].into_iter().enumerate() {
            retry.plan(true, now, first);
            assert_eq!(
                retry.next,
                Some(now + Duration::from_secs(wait)),
                "{tries} 回目"
            );
            // 時刻が来るまでは、決め直しても同じ
            retry.plan(true, now, first);
            assert_eq!(retry.next, Some(now + Duration::from_secs(wait)));
            retry.fire();
        }
        // 4 回試したら、ずれの備えの見直しに任せる（もう決めない）
        retry.plan(true, now, first);
        assert_eq!(retry.next, None);
        assert_eq!(retry.tries, ATTACH_RETRIES);
        // 付いた・要らなくなった（会話を閉じた・裏に回った）ら戻す
        retry.plan(false, now, first);
        assert_eq!(retry, AttachRetry::new());
        retry.plan(true, now, first);
        assert_eq!(retry.next, Some(now + first));
    }

    #[tokio::test]
    async fn 変更の一覧の見張りを付けられなければ回数どおり付け直し_付いたら止め_閉じたら止める() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        // 見張りを付ける所を差し替える: `succeed_at` 回目の呼び出しで付き、それまでは断る。呼ばれるたびに知らせる
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let succeed_at = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let called = Arc::new(tokio::sync::Notify::new());
        let watchers = {
            let (calls, succeed_at, called) = (calls.clone(), succeed_at.clone(), called.clone());
            Watchers {
                scm: Arc::new(move |root, _| {
                    let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    called.notify_one();
                    (n >= succeed_at.load(std::sync::atomic::Ordering::SeqCst))
                        .then(|| crate::remote_watch::FileWatch::fake(&root))
                }),
                first_wait: Duration::from_millis(1),
                media: Arc::default(),
                pulse: Pulse::default(),
                retry: Arc::new(Mutex::new(AttachRetry::new())),
            }
        };
        let retry = watchers.retry.clone();
        let count = || calls.load(std::sync::atomic::Ordering::SeqCst);
        let wait_for = async |n: usize| {
            while count() < n {
                tokio::time::timeout(Duration::from_secs(10), called.notified())
                    .await
                    .unwrap_or_else(|_| panic!("{n} 回目を付けに来ない（{} 回）", count()));
            }
        };
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_watching(auth.clone(), app.link(), None, watchers).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let workspace = tempfile::tempdir().unwrap();
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [(
                "a1".to_owned(),
                crate::remote_contents::Workspace::at(workspace.path()),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let scm =
            |agent: Value| Ws::text(json!({ "type": "scm_watch", "agent": agent }).to_string());
        let ask = |id: u64| {
            Ws::text(
                json!({ "type": "call", "id": id, "kind": "list_dir", "agent": "a1", "path": "" })
                    .to_string(),
            )
        };
        let fence = async |stream: &mut tokio_tungstenite::WebSocketStream<_>, id: u64| {
            stream.send(ask(id)).await.unwrap();
            loop {
                let next = next_text(stream).await.unwrap();
                if next["id"] == id {
                    return;
                }
            }
        };
        // 断られ続けると、はじめの 1 回と付け直しの 4 回で止める（それより多く付けに来ない）
        stream.send(scm(json!("a1"))).await.unwrap();
        wait_for(1 + ATTACH_RETRIES as usize).await;
        fence(&mut stream, 1).await;
        fence(&mut stream, 2).await;
        assert_eq!(
            count(),
            1 + ATTACH_RETRIES as usize,
            "付け直しの回数で止める"
        );
        // 開き直すと数え直し、3 回目で付いたら、それより先は付けに来ない
        succeed_at.store(count() + 3, std::sync::atomic::Ordering::SeqCst);
        let before = count();
        stream.send(scm(json!("a1"))).await.unwrap();
        wait_for(before + 3).await;
        fence(&mut stream, 3).await;
        fence(&mut stream, 4).await;
        assert_eq!(count(), before + 3, "付いたら付け直しをやめる");
        // 断られている間に閉じたら、付け直しをやめる
        succeed_at.store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
        stream.send(scm(Value::Null)).await.unwrap();
        fence(&mut stream, 5).await;
        stream.send(scm(json!("a1"))).await.unwrap();
        let reopened = count() + 1;
        wait_for(reopened).await;
        stream.send(scm(Value::Null)).await.unwrap();
        fence(&mut stream, 6).await;
        let closed = count();
        fence(&mut stream, 7).await;
        fence(&mut stream, 8).await;
        assert_eq!(count(), closed, "閉じたあとは付けに来ない");
        // 往復だけでなく、閉じたあとの付け直しの予定が空なことを直に見る（閉じたことを扱い終えた返事のあとのループの決め）
        assert_eq!(
            *retry.lock().unwrap(),
            AttachRetry::new(),
            "閉じたら付け直しの予定を消す"
        );
    }

    #[tokio::test]
    async fn 変更の一覧を開いている間だけ_作業フォルダの下が変わったら読み直させる() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        // 見張りの git は、利用者の設定の場所を一時フォルダに向ける（本物のホームの無視の決まりを読まない）
        let home = tempfile::tempdir().unwrap();
        let env = crate::remote_watch::GitEnv(vec![
            (
                "HOME".to_owned(),
                home.path().to_string_lossy().into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_owned(),
                home.path().join("xdg").to_string_lossy().into_owned(),
            ),
            ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
        ]);
        let watchers = Watchers {
            scm: Arc::new(move |root, changed| {
                crate::remote_watch::start_tree_in(&root, &env, move |_| changed.notify_one())
            }),
            ..Watchers::default()
        };
        let base = serve_watching(auth.clone(), app.link(), None, watchers).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        std::fs::create_dir(root.join("src")).unwrap();
        // git の作業ツリーにする（git でない作業フォルダでは、`.git` ができたこと以外で読み直させない）
        let init = |dir: &std::path::Path| {
            let out = std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .expect("git を動かせない");
            assert!(out.status.success(), "{out:?}");
        };
        init(root);
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [("a1".to_owned(), crate::remote_contents::Workspace::at(root))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        // 頼みの返事で、前の伝文を扱い終えたことを確かめる（時間で待たない）
        let ask = |id: u64| {
            Ws::text(
                json!({ "type": "call", "id": id, "kind": "list_dir", "agent": "a1", "path": "" })
                    .to_string(),
            )
        };
        let scm =
            |agent: Value| Ws::text(json!({ "type": "scm_watch", "agent": agent }).to_string());
        let scm_changed = Some(json!({ "type": "scm_changed" }));
        // 開くと、作業フォルダの下の書き込み（アプリの外の物も）で読み直させる
        stream.send(scm(json!("a1"))).await.unwrap();
        stream.send(ask(1)).await.unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["id"], 1);
        std::fs::write(root.join("src/a.rs"), "x").unwrap();
        assert_eq!(next_text(&mut stream).await, scm_changed);
        // 閉じたら知らせない。テストの側の見張りで OS が知らせ終えたのを見てから頼みを送り、先に返事が届くことで確かめる
        let seen = Arc::new(Mutex::new(Vec::<std::path::PathBuf>::new()));
        let woke = Arc::new(tokio::sync::Notify::new());
        let probe = {
            let (seen, woke, dir) = (seen.clone(), woke.clone(), root.join("src"));
            tokio::task::spawn_blocking(move || {
                crate::remote_watch::FileWatch::start_with(&dir, move |event| {
                    seen.lock().unwrap().extend(event.paths.iter().cloned());
                    woke.notify_one();
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        stream.send(scm(Value::Null)).await.unwrap();
        stream.send(ask(2)).await.unwrap();
        // a.rs の書き込みを OS が 2 度に分けて知らせると、閉じる前に 2 通目の scm_changed が来ていることがある。閉じたことを
        // 扱い終えた返事までの物は読み飛ばし、落ち着いてから次へ（閉じたあとは送らないので、返事のあとには来ない）
        loop {
            let next = next_text(&mut stream).await.unwrap();
            if next["id"] == 2 {
                break;
            }
            assert_eq!(next["type"], "scm_changed", "{next}");
        }
        std::fs::write(root.join("src/b.rs"), "x").unwrap();
        loop {
            let told = seen
                .lock()
                .unwrap()
                .iter()
                .any(|path| path.file_name().is_some_and(|name| name == "b.rs"));
            if told {
                break;
            }
            tokio::time::timeout(Duration::from_secs(10), woke.notified())
                .await
                .expect("OS が b.rs を知らせない");
        }
        drop(probe);
        for id in [3, 4] {
            stream.send(ask(id)).await.unwrap();
            let next = next_text(&mut stream).await.unwrap();
            assert_eq!(next["id"], id, "{next}");
        }
        // 開き直して裏に回ると外し、前に出ると付け直す（前に出たあとの書き込みで読み直させる）
        stream.send(scm(json!("a1"))).await.unwrap();
        let visible =
            |shown: bool| Ws::text(json!({ "type": "visible", "visible": shown }).to_string());
        stream.send(visible(false)).await.unwrap();
        stream.send(visible(true)).await.unwrap();
        stream.send(ask(5)).await.unwrap();
        loop {
            let next = next_text(&mut stream).await.unwrap();
            if next["id"] == 5 {
                break;
            }
            // 前に出たときに送り直す一覧は読み飛ばす
            assert_eq!(next["type"], "list", "{next}");
        }
        std::fs::write(root.join("src/c.rs"), "x").unwrap();
        assert_eq!(next_text(&mut stream).await, scm_changed);
        // 開いた時に作業フォルダがまだ決まっていない会話も、決まったあとのずれの備えの見直しで見張りを付け、読み直させる
        stream.send(scm(json!("a2"))).await.unwrap();
        stream.send(ask(6)).await.unwrap();
        loop {
            let next = next_text(&mut stream).await.unwrap();
            if next["id"] == 6 {
                break;
            }
            assert_eq!(next["type"], "scm_changed", "{next}");
        }
        let later = tempfile::tempdir().unwrap();
        init(later.path());
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [
                ("a1".to_owned(), crate::remote_contents::Workspace::at(root)),
                (
                    "a2".to_owned(),
                    crate::remote_contents::Workspace::at(later.path()),
                ),
            ]
            .into_iter()
            .collect(),
            resync: 1,
            ..Default::default()
        });
        // 見直しで読み直させ（見張りを付け終えてから送る）、そのあとの書き込みにも気づく
        assert_eq!(next_text(&mut stream).await, scm_changed);
        std::fs::write(later.path().join("d.rs"), "x").unwrap();
        assert_eq!(next_text(&mut stream).await, scm_changed);
    }

    #[tokio::test]
    async fn スマホは変更の一覧を読み_git_の失敗は文を添えて返し_破棄したら_mac_に伝える() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "t"]);
        git(root, &["config", "user.email", "t@example.com"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        // 確かめられる側は利用者の設定のまま git を動かすので、利用者のフックが走らないよう固める
        git(root, &["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(root.join("a.txt"), "一\n").unwrap();
        git(root, &["add", "a.txt"]);
        git(root, &["commit", "-q", "-m", "最初"]);
        std::fs::write(root.join("a.txt"), "変えた\n").unwrap();
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            workspaces: [("a1".to_owned(), crate::remote_contents::Workspace::at(root))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let mut ask = async |message: Value| {
            stream.send(Ws::text(message.to_string())).await.unwrap();
            next_text(&mut stream).await.unwrap()
        };
        let state =
            ask(json!({ "type": "call", "id": 1, "kind": "git_state", "agent": "a1" })).await;
        assert_eq!(
            state["value"]["changed"],
            json!([{ "path": "a.txt", "code": "M", "tone": "warn" }])
        );
        // コミットメッセージが無ければ、Mac と同じ文（ロケールの文）を添えて断る
        let refused = ask(json!({
            "type": "call", "id": 2, "kind": "git_run", "agent": "a1", "action": "commit", "message": "", "amend": false,
        }))
        .await;
        assert_eq!(
            refused,
            json!({ "type": "reply", "id": 2, "ok": false, "error": "git", "detail": "scm_message_required" })
        );
        let discarded = ask(json!({
            "type": "call", "id": 3, "kind": "git_run", "agent": "a1", "action": "discard", "paths": ["a.txt"],
        }))
        .await;
        assert_eq!(discarded["ok"], true, "{discarded}");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "一\n");
        let mut commands = Vec::new();
        for _ in crate::test_wait::tries() {
            commands = app.take_commands();
            if !commands.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            commands,
            vec![crate::remote_app::Command::FilesChanged {
                agent: "a1".into(),
                change: crate::remote_contents::Change::Git,
            }]
        );
        // 長くかかる git の頼み（ここでは 1 秒止まる転送でのプッシュ）の間も、会話は届く
        git(root, &["config", "protocol.ext.allow", "always"]);
        git(root, &["remote", "add", "origin", "ext::sh -c sleep% 1"]);
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            conversations: [(
                "a1".to_owned(),
                Arc::new(crate::remote_app::Conversation::parse(r#"{"key":"a1"}"#)),
            )]
            .into_iter()
            .collect(),
            workspaces: [("a1".to_owned(), crate::remote_contents::Workspace::at(root))]
                .into_iter()
                .collect(),
            ..Default::default()
        });
        let slow =
            json!({ "type": "call", "id": 4, "kind": "git_run", "agent": "a1", "action": "push" });
        let open = json!({ "type": "open", "agent": "a1" });
        stream.send(Ws::text(slow.to_string())).await.unwrap();
        stream.send(Ws::text(open.to_string())).await.unwrap();
        // 順番だけを見る: 返事より先に会話が届く
        let first = next_text(&mut stream).await.unwrap();
        assert_eq!(first["type"], "conversation", "{first}");
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(reply["id"], 4, "{reply}");
        assert_eq!(reply["error"], "git");
        // 同時に動かす数を超えた頼みは、待たせずに断る（同じ作業フォルダの git は 1 つずつなので、遅いプッシュが
        // 前の終わりを待つ間、上限まで埋まる）
        for id in 10..10 + MAX_RUNNING_CALLS as u64 {
            let slow = json!({ "type": "call", "id": id, "kind": "git_run", "agent": "a1", "action": "push" });
            stream.send(Ws::text(slow.to_string())).await.unwrap();
        }
        let over = json!({ "type": "call", "id": 99, "kind": "git_state", "agent": "a1" });
        stream.send(Ws::text(over.to_string())).await.unwrap();
        assert_eq!(
            next_text(&mut stream).await,
            Some(json!({ "type": "reply", "id": 99, "ok": false, "error": "busy" }))
        );
        // 途中で接続が切れても、作業ツリーを変えうる頼みの知らせは Mac に届く（遅いプルは失敗するが、知らせは出す）
        drop(stream);
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let pull = json!({ "type": "call", "id": 100, "kind": "git_run", "agent": "a1", "action": "pull" });
        stream.send(Ws::text(pull.to_string())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(stream);
        // 前の接続の遅いプッシュ（作業ツリーを変えないので知らせは無い）が順に終わってから、プルが動く
        let mut commands = Vec::new();
        for _ in crate::test_wait::tries() {
            commands = app.take_commands();
            if !commands.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            commands,
            vec![crate::remote_app::Command::FilesChanged {
                agent: "a1".into(),
                change: crate::remote_contents::Change::Git,
            }]
        );
    }

    #[tokio::test]
    async fn ターミナルを開いて見ている間は中身が届き_打てて_閉じたら知らせる() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let folder = tempfile::tempdir().unwrap();
        let places = crate::remote_terminal::TerminalPlaces {
            owner: "ch".into(),
            places: vec![crate::terminal_view::Place {
                tag: None,
                label: "ch".into(),
                cwd: folder.path().to_path_buf(),
            }],
        };
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            terminals: [("a1".to_owned(), places)].into_iter().collect(),
            ..Default::default()
        });
        let connect = async || {
            let challenge = auth.lock().challenge(Purpose::Ticket);
            let ticket = auth
                .lock()
                .ticket(&token, &challenge, &phone.binding_sign(&challenge))
                .unwrap();
            let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
                .await
                .unwrap();
            stream
                .send(Ws::text(
                    json!({ "type": "hello", "ticket": ticket }).to_string(),
                ))
                .await
                .unwrap();
            assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
            stream
        };
        let mut stream = connect().await;
        let say = |message: Value| Ws::text(message.to_string());
        stream
            .send(say(
                json!({ "type": "call", "id": 1, "kind": "term_open", "agent": "a1", "place": 0, "cwd": folder.path().to_str().unwrap() }),
            ))
            .await
            .unwrap();
        let opened = next_text(&mut stream).await.unwrap();
        let id = opened["value"]["id"].as_str().unwrap().to_owned();
        // 見始めると、中身を全部送る（前に送った物が無いので、捨てる行も残す行も無い）
        stream
            .send(say(
                json!({ "type": "term_watch", "agent": "a1", "terminal": id }),
            ))
            .await
            .unwrap();
        let first = next_text(&mut stream).await.unwrap();
        assert_eq!(first["type"], "term_screen", "{first}");
        assert_eq!(
            (first["drop"].as_u64(), first["keep"].as_u64()),
            (Some(0), Some(0))
        );
        assert_eq!(first["cols"], crate::terminal::NEW_COLS);
        // シェルが入力を待つ印（プロンプト）を出してから打つ。先に打つと、印が出力の行の頭に付いて、待っている行と違う物になる
        let mut prompt = first.clone();
        while prompt["type"] != "term_screen"
            || prompt["lines"]
                .as_array()
                .unwrap()
                .iter()
                .all(|line| term_line_text(line).trim().is_empty())
        {
            prompt = next_text(&mut stream).await.expect("プロンプトが出ない");
        }
        // 打つと、出力が続きとして届く（頼みの番号は `id`、打つターミナルは `terminal`）
        stream
            .send(say(json!({
                "type": "call", "id": 2, "kind": "term_write", "agent": "a1",
                "terminal": id, "data": "echo remote-$((40+2))", "enter": true,
            })))
            .await
            .unwrap();
        let mut seen = false;
        // 落ちたときに元を見分けられるよう、届いた伝文（種類と画面の行。シェルの入力待ちの印 `sh-3.2$` が出たか）を残す
        let begun = std::time::Instant::now();
        let note = |message: &Value| {
            format!(
                "{:?} {} {}",
                begun.elapsed(),
                message["type"],
                message["lines"]
                    .as_array()
                    .map(|lines| lines
                        .iter()
                        .map(term_line_text)
                        .collect::<Vec<_>>()
                        .join("|"))
                    .unwrap_or_default()
            )
        };
        let mut log = vec![note(&first)];
        for _ in 0..200 {
            let Some(message) = next_text(&mut stream).await else {
                panic!("打った出力の前に伝文が来なくなった。届いた伝文: {log:?}");
            };
            log.push(note(&message));
            if message["type"] == "reply" {
                assert_eq!(message["ok"], true, "{message}");
                continue;
            }
            if message["type"] == "term_screen"
                && message["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|line| term_line_text(line).trim() == "remote-42")
            {
                seen = true;
                break;
            }
        }
        assert!(seen, "打った出力が届かない。届いた伝文: {log:?}");
        // 1 字ずつ続けて打っても、受けた順のまま届き、同時の数の上限（busy）でも捨てず、伝文の数の上限（10 秒に 60 通）を
        // 超えても切らない（直に打つと 1 字で 1 通になるため。打つ頼みは数えない）
        let digits: String = (0..MAX_MESSAGES_PER_10S as usize + 20)
            .map(|index| char::from(b'a' + (index % 26) as u8))
            .collect();
        let mut next = 10u64;
        for data in
            std::iter::once("echo order-".to_owned()).chain(digits.chars().map(String::from))
        {
            stream
                .send(say(json!({ "type": "call", "id": next, "kind": "term_write", "agent": "a1", "terminal": id, "data": data })))
                .await
                .unwrap();
            next += 1;
        }
        stream
            .send(say(json!({ "type": "call", "id": next, "kind": "term_write", "agent": "a1", "terminal": id, "data": "", "enter": true })))
            .await
            .unwrap();
        let expected = format!("order-{digits}");
        let mut in_order = false;
        for _ in 0..400 {
            let message = next_text(&mut stream).await.unwrap();
            if message["type"] == "reply" {
                assert_eq!(message["ok"], true, "{message}");
                continue;
            }
            if message["type"] == "term_screen"
                && message["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|line| term_line_text(line).trim() == expected)
            {
                in_order = true;
                break;
            }
        }
        assert!(in_order, "打った順が入れ替わった");
        // つなぎ直して見直すと、また全部送る
        drop(stream);
        let mut stream = connect().await;
        stream
            .send(say(
                json!({ "type": "term_watch", "agent": "a1", "terminal": id }),
            ))
            .await
            .unwrap();
        let again = next_text(&mut stream).await.unwrap();
        assert_eq!(again["type"], "term_screen");
        assert_eq!(again["keep"], 0);
        assert!(!again["lines"].as_array().unwrap().is_empty());
        // Mac で閉じたら、見ている画面に知らせる
        app.link().terminals.close(&id);
        let mut closed = false;
        for _ in 0..20 {
            let message = next_text(&mut stream).await.unwrap();
            if message == json!({ "type": "term_closed", "terminal": id }) {
                closed = true;
                break;
            }
        }
        assert!(closed);
    }

    #[tokio::test]
    async fn 接続の確認には_開いた場所を待つ間もすぐ答え_ほかの伝文は届いた順に扱う() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let (app, mut stream) = opened_with(Pulse::default()).await;
        // Mac の画面は `channel:c1` を作らない（待つ上限まで、続きの頼みは扱われない）
        for message in [
            json!({ "type": "open", "agent": "channel:c1" }),
            json!({ "type": "call", "id": 1, "kind": "list_dir", "agent": "channel:c1", "path": "" }),
            json!({ "type": "open", "agent": "a2" }),
            json!({ "type": "check" }),
        ] {
            stream.send(Ws::text(message.to_string())).await.unwrap();
        }
        let mut seen = Vec::new();
        while !seen.contains(&"a2".to_owned()) {
            let message = next_text(&mut stream).await.unwrap();
            match message["type"].as_str().unwrap() {
                "conversation" => seen.push(message["agent"].as_str().unwrap().to_owned()),
                "beat" => {}
                other => seen.push(other.to_owned()),
            }
        }
        // 返事は別のタスクが作るので、次の会話との順は決まらない
        seen.retain(|kind| kind != "reply" && kind != "a1");
        assert_eq!(seen, ["alive", "a2"]);
        assert_eq!(app.link().viewing.devices_on("a2").len(), 1);
    }

    #[tokio::test]
    async fn 先に作った一覧は_画面が動かなくても届き_作り直すと新しくなる() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let (app, mut stream) = opened_with(Pulse::default()).await;
        let keys = crate::remote_app::LISTS.map(|place| place.key());
        let snapshot = |made: &str, depth: usize| Snapshot {
            places: keys.iter().cloned().collect(),
            list_depths: keys.iter().map(|key| (key.clone(), depth)).collect(),
            conversations: keys
                .iter()
                .map(|key| {
                    let text = json!({ "key": key, "made": made, "items": [] }).to_string();
                    let list = crate::remote_app::Conversation::parse(&text);
                    (key.clone(), Arc::new(list))
                })
                .collect(),
            ..Default::default()
        };
        async fn list(stream: &mut WsStream) -> Value {
            loop {
                let message = next_text(stream).await.unwrap();
                let kind = message["type"].as_str().unwrap_or_default();
                if kind.starts_with("conversation") && message["agent"] != "a1" {
                    return message;
                }
            }
        }
        let open = |key: &str, depth: usize| {
            Ws::text(json!({ "type": "open", "agent": key, "depth": depth }).to_string())
        };
        app.publish(snapshot("before", crate::remote_app::FIRST_POSTS));
        for key in &keys {
            stream.send(open(key, 0)).await.unwrap();
            let message = list(&mut stream).await;
            assert_eq!(
                (&message["agent"], &message["data"]["made"]),
                (&json!(key), &json!("before"))
            );
        }
        app.publish(snapshot("after", crate::remote_app::FIRST_POSTS));
        let message = list(&mut stream).await;
        assert!(message.to_string().contains("after"), "{message}");
        // 先に作った件数より多く頼まれたら、足りる物ができるまで待つ。
        stream.send(open(&keys[0], 200)).await.unwrap();
        let early = tokio::time::timeout(Duration::from_millis(300), list(&mut stream)).await;
        assert!(early.is_err(), "足りない件数で届いた: {early:?}");
        app.publish(snapshot("deep", 200));
        assert_eq!(list(&mut stream).await["data"]["made"], "deep");
    }

    #[tokio::test]
    async fn 一覧を開くと待ち時間を_1_件数え_切断すると画面を起こして記録を書く() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let ctx = eframe::egui::Context::default();
        let (app, mut stream) =
            opened_through(Pulse::default(), None, Some(crate::app::repaint_of(&ctx))).await;
        let data = tempfile::tempdir().unwrap();
        let path = crate::stall::path_in(data.path());
        app.stall().save_to(path.clone());
        let key = "view:threads";
        app.publish(Snapshot {
            places: [key.to_owned()].into_iter().collect(),
            conversations: [(key.to_owned(), Arc::default())].into_iter().collect(),
            ..Default::default()
        });
        // 同じ一覧の件数だけを増やしても、開いた数には数えない。
        for depth in [0, 100] {
            let open = json!({ "type": "open", "agent": key, "depth": depth });
            stream.send(Ws::text(open.to_string())).await.unwrap();
        }
        while next_text(&mut stream).await.unwrap()["agent"] != key {}
        until(|| app.depth(key) == 100).await;
        stream.send(Ws::text(r#"{"type":"check"}"#)).await.unwrap();
        while next_text(&mut stream).await.unwrap()["type"] != "alive" {}
        // 接続から時間がたつと、画面が動かないこのテストでは停止の行も書かれるので、件数の行だけを見る。
        let summaries = || -> Vec<Value> {
            std::fs::read_to_string(&path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|line: &Value| line["kind"] == "summary")
                .collect()
        };
        assert!(summaries().is_empty());
        // ここまでに起こした分を消す。
        for _ in 0..3 {
            ctx.run_ui(eframe::egui::RawInput::default(), |_| {})
                .textures_delta
                .clear();
        }
        assert!(!ctx.has_requested_repaint());
        drop(stream);
        until(|| ctx.has_requested_repaint()).await;
        assert!(!app.watched());
        until(|| !summaries().is_empty()).await;
        let written = summaries();
        assert_eq!(written.len(), 1);
        let opened = written[0]["counts"]["open_list"].as_array().unwrap();
        assert_eq!(opened.iter().filter_map(Value::as_u64).sum::<u64>(), 1);
    }

    #[tokio::test]
    async fn チャンネルからつなぎ直した直後の依頼は_場所が写しに入るまで待ってから扱う() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("a.txt"), "a").unwrap();
        let key = "channel:c1";
        let id = app
            .link()
            .terminals
            .open("c1", folder.path(), 24, 80)
            .unwrap();
        // つなぎ直すと、Mac は「どの場所も開いていない」写しを先に作る（まだ `open` が届いていないため）
        let without = || Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            ..Default::default()
        };
        let with = || Snapshot {
            places: [key.to_owned()].into_iter().collect(),
            conversations: [(
                key.to_owned(),
                Arc::new(crate::remote_app::Conversation::parse(
                    r#"{"key":"channel:c1"}"#,
                )),
            )]
            .into_iter()
            .collect(),
            workspaces: [(
                key.to_owned(),
                crate::remote_contents::Workspace {
                    root: folder.path().to_path_buf(),
                    added: Vec::new(),
                },
            )]
            .into_iter()
            .collect(),
            terminals: [(
                key.to_owned(),
                crate::remote_terminal::TerminalPlaces {
                    owner: "c1".into(),
                    places: Vec::new(),
                },
            )]
            .into_iter()
            .collect(),
            browsers: [(key.to_owned(), Vec::new())].into_iter().collect(),
            ..without()
        };
        app.publish(without());
        let connect = async || {
            let challenge = auth.lock().challenge(Purpose::Ticket);
            let ticket = auth
                .lock()
                .ticket(&token, &challenge, &phone.binding_sign(&challenge))
                .unwrap();
            let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
                .await
                .unwrap();
            // スマホの画面は、つながったら返事を待たずに続けて送る（`app.js` の `onopen`）
            for message in [
                json!({ "type": "hello", "ticket": ticket, "patch": true }),
                json!({ "type": "visible", "visible": true }),
                json!({ "type": "open", "agent": key, "depth": 0 }),
                json!({ "type": "term_watch", "agent": key, "terminal": id }),
                json!({ "type": "call", "id": 1, "kind": "term_list", "agent": key }),
                json!({ "type": "call", "id": 2, "kind": "list_dir", "agent": key, "path": "" }),
                json!({ "type": "call", "id": 3, "kind": "browser_tabs", "agent": key }),
            ] {
                stream.send(Ws::text(message.to_string())).await.unwrap();
            }
            assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
            stream
        };
        let mut stream = connect().await;
        // `open` が届いて Mac の画面が場所を作るまで、失敗の返事も出さない
        for _ in crate::test_wait::tries() {
            if !app.opened_places().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(app.opened_places().len(), 1);
        let early = tokio::time::timeout(Duration::from_millis(300), next_text(&mut stream)).await;
        assert!(early.is_err(), "場所が入る前に届いた: {early:?}");
        app.publish(with());
        let (mut screen, mut replies) = (false, Vec::new());
        while !screen || replies.len() < 3 {
            let message = next_text(&mut stream)
                .await
                .expect("ターミナルの内容か返事が届かない");
            match message["type"].as_str() {
                Some("term_screen") => {
                    assert_eq!(message["terminal"], id);
                    screen = true;
                }
                Some("reply") => {
                    assert_eq!(message["ok"], true, "{message}");
                    replies.push(message["id"].as_u64().unwrap());
                }
                Some("conversation") => {}
                _ => panic!("{message}"),
            }
        }
        drop(stream);
        // Mac の画面が場所を作らないままでも、上限の時間がたてば受け取りを再開して返事を出す
        app.publish(without());
        let mut stream = connect().await;
        let begun = std::time::Instant::now();
        let reply = next_text(&mut stream).await.unwrap();
        assert_eq!(
            (&reply["type"], &reply["ok"]),
            (&json!("reply"), &json!(false))
        );
        assert!(begun.elapsed() >= PLACE_WAIT / 2, "{:?}", begun.elapsed());
        app.link().terminals.close(&id);
    }

    #[test]
    fn スマホの画面の開けるファイルの名前は_mac_の画面のパスと同じ色() {
        let [r, g, b, _] = crate::theme::IDE.to_array();
        assert!(LOGIN_CSS.contains(&format!("--ide: #{r:02x}{g:02x}{b:02x};")));
        assert!(APP_CSS.contains(".tool.opens .tool-summary { color: var(--ide);"));
    }

    #[test]
    fn スマホの画面の_css_は組み名だけの決まりを_1_つの組み名に_1_度だけ置く() {
        // 同じ組み名だけの決まりが 2 度あると、別の役の物が混ざる（変更の種類の字の `.code` の幅 1.2em が、
        // ファイルの中身の欄の `.code` にも当たり、欄が 1 字の幅になっていた）。同じ役の足しは 1 つの決まりにまとめる。
        // `@supports` などの中（字下げした行）は、同じ役の決まりを読めるブラウザでだけ替えるものなので数えない
        let mut seen = std::collections::HashSet::new();
        for line in APP_CSS.lines() {
            if line.starts_with(char::is_whitespace) {
                continue;
            }
            let Some((selector, _)) = line.split_once('{') else {
                continue;
            };
            let selector = selector.trim();
            let bare = selector.strip_prefix('.').is_some_and(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
            if bare {
                assert!(seen.insert(selector), "{selector} の決まりが 2 度ある");
            }
        }
        // ファイルの中身の欄と変更の種類の字は、別の組み名で描き、それぞれに決まりがある
        assert!(APP_JS.contains("el('div', 'code')"));
        assert!(APP_JS.contains("`scm-code tone-"));
        assert!(!APP_JS.contains("`code tone-"));
        assert!(seen.contains(".code") && seen.contains(".scm-code"));
    }

    /// 画面に触らないスクリプト `source` を動かし、最後の式の字を JSON として読みます。ワークフローと同じく、アプリに入って
    /// いる部品で動かす（外のコマンドは要らない）。
    fn run_js(source: String) -> Value {
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        let result: String = context.with(|ctx| {
            ctx.eval(source).unwrap_or_else(|_| {
                panic!("{:?}", ctx.catch().as_exception().map(ToString::to_string))
            })
        });
        serde_json::from_str(&result).unwrap()
    }

    /// `chat.js` の式を動かす。
    fn run_chat(expression: &str) -> Value {
        run_js(format!(
            "{}\nJSON.stringify({expression})",
            include_str!("../assets/remote/chat.js")
        ))
    }

    #[test]
    fn スマホの投稿の_markdown_は部品にして出し_http_でない_url_はリンクにしない() {
        let inline = |text: &str| {
            run_chat(&format!(
                "Chat.inline({}, {{ names: ['確認', 'you'], me: 'you' }})",
                json!(text)
            ))
        };
        assert_eq!(
            inline("**太字** と `a*b*`"),
            json!([
                { "t": "bold", "in": [{ "t": "text", "text": "太字" }] },
                { "t": "text", "text": " と " },
                { "t": "code", "text": "a*b*" },
            ])
        );
        // 動く物・ページの中の飛び先になる URL は、字のまま出す
        for text in [
            "[押す](javascript:alert(1))",
            "[押す](data:text/html,x)",
            "[押す](//evil.example)",
        ] {
            let shown = inline(text).to_string();
            assert!(!shown.contains("\"link\""), "{shown}");
        }
        let link = inline("詳しくは https://example.com/a_(b)。");
        assert_eq!(link[1]["t"], "link");
        assert_eq!(link[1]["href"], "https://example.com/a_(b)");
        // HTML は字のまま
        assert_eq!(
            inline("<img src=x onerror=y>"),
            json!([{ "t": "text", "text": "<img src=x onerror=y>" }])
        );
        // メンションは、いる人の名前だけ。自分宛ては印を付ける
        let at = inline("@you と @確認 と @いない人");
        let named: Vec<&Value> = at
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["t"] == "at")
            .collect();
        assert_eq!(named.len(), 2);
        assert_eq!(named[0]["me"], true);
        assert_ne!(named[1]["me"], true);
        let blocks = run_chat(&format!(
            "Chat.blocks({}, {{}}).map((block) => block.t)",
            json!(
                "# 題\n本文\n\n- 一\n- 二\n\n```rust\n**x**\n```\n> 引用\n\n|a|b|\n|--|--|\n|1|2|"
            )
        ));
        assert_eq!(
            blocks,
            json!(["head", "p", "item", "item", "pre", "quote", "table"])
        );
    }

    #[test]
    fn スマホの投稿の並びは_日と未読の線を挟み_同じ人の続きをまとめる() {
        let arrange = |items: Value, more: &str| {
            run_chat(&format!(
                "Chat.arrange({items}, {{ day: (at) => Math.floor(at / 86400), {more} }})\
                 .map((entry) => entry.joined ? `${{entry.row}}+` : entry.row)"
            ))
        };
        let post = |row: &str, from: &str, time: u64| json!({ "kind": "post", "row": row, "from": { "key": from }, "time": time });
        let items = json!([
            post("a", "x", 1000),
            post("b", "x", 1200),
            post("c", "x", 1600),
            post("d", "y", 1610),
            post("e", "y", 86_500),
        ]);
        assert_eq!(
            arrange(items.clone(), "fresh: null"),
            json!(["day:0", "a", "b+", "c", "d", "day:1", "e"])
        );
        assert_eq!(
            arrange(items.clone(), "fresh: 'b'"),
            json!(["day:0", "a", "fresh", "b", "c", "d", "day:1", "e"])
        );
        // スレッドは日の線を引かず、根と返信の間に線を引く
        assert_eq!(
            arrange(items, "thread: { count: 4, skipped: 0 }"),
            json!(["a", "split", "b", "c", "d", "e"])
        );
        // エージェントとの会話では、ほかの場所から届いた依頼のあとの返事に、名前を出す
        assert_eq!(
            run_chat(
                "Chat.arrangeDirect(['mention', 'assistant', 'assistant', 'user'].map((kind) => ({ kind })))\
                 .map((entry) => Boolean(entry.joined))"
            ),
            json!([false, false, true, false])
        );
        // 見出しは、ツールの行のあとに来た最初の返事に付く
        assert_eq!(
            run_chat(
                "Chat.arrangeDirect(['user', 'tools', 'assistant', 'tools', 'assistant', 'user', 'assistant'].map((kind) => ({ kind })))\
                 .map((entry) => Boolean(entry.joined))"
            ),
            json!([false, false, false, false, true, false, false])
        );
    }

    #[test]
    fn スマホで下からふわっと出すのは_終わりに新しく足された投稿だけにする() {
        let rises = |before: &str, after: &str| {
            run_chat(&format!(
                "Chat.arrived({before}, {after}.map(([at, row, kind = 'post']) => ({{ at, row, kind }})))"
            ))
        };
        let shown = "[{ at: 3, row: 'a' }, { at: 4, row: 'b' }]";
        // 送った文と、届いた返信
        assert_eq!(rises(shown, "[[3, 'a'], [4, 'b'], [5, 'c']]"), json!([2]));
        assert_eq!(rises("[]", "[[0, 'a']]"), json!([0]));
        // 開いたときは、まとめて動かさない
        assert_eq!(rises("null", "[[3, 'a'], [4, 'b']]"), json!([]));
        // 前の投稿を読み足したとき・途中の投稿が消えたとき
        assert_eq!(
            rises(shown, "[[1, 'x'], [2, 'y'], [3, 'a'], [4, 'b']]"),
            json!([])
        );
        assert_eq!(rises(shown, "[[3, 'b']]"), json!([]));
        // 途中が消えて番号がずれたあとの、新しい投稿
        assert_eq!(
            rises("[{ at: 3, row: 'b' }]", "[[3, 'b'], [4, 'c']]"),
            json!([1])
        );
        // つなぎ直しなどで一度にたくさん届いたときと、作業の記録
        assert_eq!(
            rises(shown, "[[4, 'b'], [5, 'c'], [6, 'd'], [7, 'e'], [8, 'f']]"),
            json!([])
        );
        assert_eq!(rises(shown, "[[4, 'b'], [5, null, 'tools']]"), json!([]));
    }

    #[test]
    fn スマホの画面の色と字と角丸と動きは_デザインシステムと同じ値にする() {
        let tokens = include_str!("../docs/design/system/tokens.css");
        // `--名前: 値;` を読む（行の後ろの説明は除く）
        let read = |css: &str| -> std::collections::HashMap<String, String> {
            let mut values = std::collections::HashMap::new();
            for (name, value) in css
                .split(['{', '}', ';', '\n'])
                .filter_map(|part| part.trim().strip_prefix("--")?.split_once(": "))
            {
                // 色と字の段に同じ名前がある（TEXT_HEADING と text-heading）。色が先に並ぶので、先の値を使う
                let name = name.to_ascii_lowercase().replace('_', "-");
                values
                    .entry(name)
                    .or_insert_with(|| value.trim().to_owned());
            }
            values
        };
        let guide = read(tokens);
        let phone = read(LOGIN_CSS);
        let mut same = 0;
        for (name, value) in &phone {
            // 書体はスマホの書体で補う
            if name.starts_with("font-") {
                continue;
            }
            let expected = guide
                .get(name)
                .unwrap_or_else(|| panic!("--{name} がデザインシステムに無い"));
            assert_eq!(value, expected, "--{name}");
            same += 1;
        }
        assert!(same > 40, "{same}");

        // 字は 22・18・15・13・12 だけ。16 は、iPhone が拡大しないようにする入力欄だけ
        for css in [LOGIN_CSS, APP_CSS] {
            for part in css.split("font-size: ").skip(1) {
                let size = part.split([';', ' ', '}']).next().unwrap();
                assert!(
                    ["22px", "18px", "15px", "13px", "12px", "inherit"].contains(&size)
                        || size.starts_with("var("),
                    "font-size: {size}"
                );
            }
            for part in css.split("border-radius: ").skip(1) {
                let radius = part.split([';', '}']).next().unwrap().trim();
                assert!(
                    radius == "0" || radius == "50%" || radius.starts_with("var(--r-"),
                    "border-radius: {radius}"
                );
            }
        }
    }

    #[test]
    fn スマホの画面の移動は_開くと戻るだけを動かし_動きを減らす設定で止まる() {
        // 下のタブの切り替えは動かさない
        assert!(APP_JS.contains("return go(to, [], false, '');"));
        // ブラウザの戻る（iPhone の端からのスワイプ）は、go を通らず、動かさずに描く
        let popstate = APP_JS.split("addEventListener('popstate'").nth(1).unwrap();
        let popstate = popstate.split("\n  });").next().unwrap();
        assert!(!popstate.contains(" go(") && !popstate.contains("slide("));
        assert!(APP_JS.contains("if (!way || still.matches"));
        assert!(APP_CSS.contains("@media (prefers-reduced-motion: reduce)"));
        // 動きの時間は、デザインシステムの名前だけで書く（回る・流れる・脈打つ物は別）
        let moves = APP_CSS.split("/* ---- 動き ----").nth(1).unwrap();
        for line in moves.lines().filter(|line| !line.starts_with("   ")) {
            for word in line.split([' ', ',', ';', '(', ')']) {
                let literal = word
                    .strip_suffix("ms")
                    .or_else(|| word.strip_suffix('s'))
                    .is_some_and(|n| n.parse::<f64>().is_ok());
                assert!(!literal, "{line}");
            }
        }
    }

    #[test]
    fn スマホのメンションの候補は_書きかけの名前に合う順に出し_選ぶと書き足す() {
        let members = "[{ name: 'Checker' }, { name: 'check' }, { name: '確認' }]";
        let names = |typed: &str| {
            run_chat(&format!(
                "Chat.matches({members}, '{typed}').map((member) => member.name)"
            ))
        };
        assert_eq!(names("check"), json!(["check", "Checker"]));
        assert_eq!(names("ck"), json!(["Checker", "check"]));
        assert_eq!(names("確"), json!(["確認"]));
        assert_eq!(
            run_chat("Chat.partial('見て @確', 5)"),
            json!({ "from": 3, "partial": "確" })
        );
        // メールの字の途中などでは出さない
        assert_eq!(run_chat("Chat.partial('a@b', 3)"), Value::Null);
        assert_eq!(
            run_chat("Chat.mention('見て @確', 5, 3, '確認')")["text"],
            "見て @確認 "
        );
    }

    #[test]
    fn スマホの上のバーは_幅に入る分だけをアイコンで出し_題の場所をいつも残す() {
        let split = |viewport: u32, back: bool, ids: &str| {
            // 左右の余白（4px ずつ）を引いた幅
            run_js(format!(
                "{}\nJSON.stringify(Bar.split({} - 8, {back}, {ids}))",
                include_str!("../assets/remote/bar.js"),
                viewport
            ))
        };
        let all = "['files', 'changes', 'terminal', 'web', 'push']";
        for (viewport, count) in [(320, 2), (375, 3), (393, 3), (430, 4), (760, 5)] {
            let done = split(viewport, true, all);
            let [bar, menu] = ["bar", "menu"].map(|key| done[key].as_array().unwrap().clone());
            assert_eq!(bar.len(), count, "{viewport}");
            // よく使う順に並び、どれもバーかメニューのどちらかに 1 回だけある
            let joined: Vec<Value> = bar.iter().chain(&menu).cloned().collect();
            assert_eq!(
                json!(joined),
                json!(["files", "changes", "terminal", "web", "push"])
            );
        }
        // とても狭くても、題を残して全部をメニューへ。出す物が無くても困らない
        assert_eq!(split(200, true, all)["bar"], json!([]));
        assert_eq!(
            split(393, false, "['push']"),
            json!({ "bar": ["push"], "menu": [] })
        );
        assert_eq!(split(393, true, "[]"), json!({ "bar": [], "menu": [] }));
        // 狭いとみなす幅と、押せる大きさ（CSS と同じ）
        let sizes = run_js(format!(
            "{}\nJSON.stringify([Bar.narrow(430), Bar.narrow(760), Bar.narrow(761), Bar.narrow(852), Bar.TAP])",
            include_str!("../assets/remote/bar.js")
        ));
        assert_eq!(sizes, json!([true, true, false, false, 44]));
        assert!(APP_CSS.contains(".bar.narrow { --tap: 44px;"));
    }

    /// 本物のページとスクリプトをブラウザなしで動かし、`testdata/phone_scenes.js` の場面 `name` が返した物を JSON で返します。
    /// 要素・時計・通信の相手は `testdata/phone_page.js` が用意します（配置と見た目は確かめられない）。
    fn run_scene(name: &str) -> Value {
        let texts: Value = serde_json::from_str(include_str!("../assets/locales/ja.json")).unwrap();
        let text = |key: &str| texts[key].as_str().unwrap().to_owned();
        let app = app_html(&text);
        let messages = app
            .split_once(r#"id="messages">"#)
            .and_then(|(_, rest)| rest.split_once("</script>"))
            .unwrap()
            .0;
        let source = format!(
            "const M = {messages}; const APP_HTML = {}; const LOGIN_HTML = {}; const APP = {}; const LOGIN = {};
             {}\n{}\n{}
             Scenes.{name}().then((value) => JSON.stringify(value));",
            json!(app),
            json!(login_html(&text)),
            json!(APP_JS),
            json!(LOGIN_JS),
            include_str!("../assets/remote/edits.js"),
            include_str!("../testdata/phone_page.js"),
            include_str!("../testdata/phone_scenes.js"),
        );
        let runtime = rquickjs::Runtime::new().unwrap();
        runtime.set_max_stack_size(4 * 1024 * 1024);
        let context = rquickjs::Context::full(&runtime).unwrap();
        let shown: String = context.with(|ctx| {
            ctx.eval::<rquickjs::Promise<'_>, _>(source)
                .and_then(|scene| scene.finish())
                .unwrap_or_else(|_| {
                    let caught = ctx.catch();
                    let error = caught.as_exception();
                    panic!(
                        "{name}: {:?} {:?}",
                        error.map(ToString::to_string),
                        error.and_then(|error| error.stack())
                    )
                })
        });
        serde_json::from_str(&shown).unwrap()
    }

    #[test]
    fn スマホのページは_出し直したカードの直後の押しを送らず_通知で会話へ移る() {
        // 一覧から戻った・別の会話の同じ中身・消えてまた出た、のどれも、出た直後は送らない。読んでから押せば送る
        assert_eq!(
            run_scene("fresh_cards"),
            json!({ "first": [], "returned": [], "other": [], "again": [], "note": "", "read": ["a2"] })
        );
        assert_eq!(run_scene("notice_from_panel"), json!(["#a=a1&t=", "#a=a1"]));
    }

    #[test]
    fn スマホのページは_切って届いた確認を_全文を出すまで許可させない() {
        let blocked = json!(["許可", "今後は聞かない"]);
        assert_eq!(
            run_scene("long_permission"),
            json!({
                "loading": [blocked, []],
                "missed": [blocked, true],
                "asked": [["a1", "long"], ["a1", "long"]],
                "whole": [[], "頭から終わりまで", "説明の全文"],
                "sent": [["allow", true]],
                "huge": [blocked, 2],
            })
        );
        assert_eq!(
            run_scene("long_permission_in_channel"),
            json!([0, ["p1", "p"], "頭から終わりまで", [["allow", true]]])
        );
    }

    #[test]
    fn スマホのページは_選んだ選択肢にチェックを付け_切断中に押した回答を残す() {
        assert_eq!(
            run_scene("question"),
            json!({
                "multi": [false, false, true],
                "chosen": ["乙", "丙"],
                "offline": [["乙", "丙"], true],
                "joined": [["乙", "丙"], false],
                "answered": [],
            })
        );
    }

    #[test]
    fn スマホのページは_応答が無ければ依頼を手放せるようにし_つなぎ直す() {
        assert_eq!(
            run_scene("silence"),
            json!({ "sent": 1, "release": [false, true], "alive": 1, "reconnected": true })
        );
        // 大きな伝文が少しずつ届いている間は切らない。途中で届かなくなったら、大きさによらず 50 秒でつなぎ直す
        assert_eq!(
            run_scene("slow_download"),
            json!({ "during": 1, "whole": ["a1", "a2"], "stalled": [1, 2] })
        );
        // 端末が眠っていた直後も、すぐには切らない
        let lost = |script: &str| {
            run_js(format!(
                "{}\nJSON.stringify((() => {{ const link = Link.create(0); const tick = (until) => {{ let lost = false; for (let at = link.tickAt + Link.TICK_MS; at <= until; at += Link.TICK_MS) lost = Link.lost(link, at); return lost; }}; {script} }})())",
                include_str!("../assets/remote/link.js")
            ))
        };
        assert_eq!(
            lost("return [tick(45000), tick(50000)];"),
            json!([false, true])
        );
        assert_eq!(
            lost("return [Link.lost(link, 3600000), tick(3620000), tick(3625000)];"),
            json!([false, false, true])
        );
    }

    #[test]
    fn スマホのページは_待っている間だけ読み込み中を出し_切れている間と届いた後は出さない() {
        let loading = "読み込んでいます…";
        assert_eq!(
            run_scene("loading"),
            json!({
                "early": "", "shown": [loading, 3, "status"], "redrawn": loading, "arrived": [0, true],
                "quick": 0, "agent": [loading, false], "gone": [0, true],
                "offline": ["", true], "rejoined": ["", loading],
                "files": loading, "failed": [0, true], "terminal": [loading, 0],
            })
        );
    }

    #[test]
    fn スマホのページは_バックグラウンドのコマンドを待つエージェントを_作業中の後に出す() {
        assert_eq!(
            run_scene("background_agents"),
            json!({
                "faces": ["awaits:w", ":b", "background:x"],
                "more": "+1",
                "said": "確認を待っています: w 作業中: b バックグラウンド実行中: x, y",
                "badges": ["バックグラウンド実行中", "作業中", "バックグラウンド実行中"],
                "ended": [["awaits:w", ":b"], null],
            })
        );
    }

    #[test]
    fn スマホのページは_応答の無い接続を数秒で見つけてつなぎ直し_開いた一覧が届く() {
        assert_eq!(
            run_scene("dead_link"),
            json!({
                "checks": 1, "answered": 1, "before": 1, "after": true,
                "reopened": ["view:threads"], "shown": true, "resumed": [1, true], "old_mac": [1, 1],
            })
        );
    }

    #[test]
    fn スマホの接続の確認は_何か届けば切らず_切るたびに長く待ち_答えない_mac_では使わない() {
        let link = |script: &str| {
            run_js(format!(
                "{}\nJSON.stringify((() => {{ const link = Link.create(0); Link.answered(link, 0); {script} }})())",
                include_str!("../assets/remote/link.js")
            ))
        };
        // 数秒なにも届かなければ切れている。続けて画面を開いても、送り直さず期限も延びない
        assert_eq!(
            link(
                "return [Link.check(link, 1000, false), Link.check(link, 4000, false), Link.lost(link, 4999), Link.lost(link, 5000)];"
            ),
            json!([4000, 0, false, true])
        );
        // 確認の返事でなくても、何か届けば切らない。そのまま途絶えたら 25 秒で切る
        assert_eq!(
            link(
                "Link.check(link, 0, false); Link.heard(link, 3000); return [5000, 15000, 27000, 28000].map((at) => Link.lost(link, at));"
            ),
            json!([false, false, false, true])
        );
        // 切るたびに待つ長さが倍になり（上限 25 秒）、すぐ返事が来たら戻る。遅い返事では戻らない
        assert_eq!(
            link(
                "let now = 0; let at = link; const waits = [];
                 const cut = () => { waits.push(Link.check(at, now, true)); now += 30000; at.tickAt = now; Link.lost(at, now); at = Link.create(now, at); at.answers = true; };
                 cut(); cut(); cut(); cut();
                 waits.push(Link.check(at, now, true)); Link.answered(at, now + 6000);
                 waits.push(Link.check(at, now, true)); Link.answered(at, now + 100);
                 waits.push(Link.check(at, now, true)); return waits;"
            ),
            json!([4000, 8000, 16000, 25000, 25000, 25000, 4000])
        );
        // 答えたことの無い Mac には確認を使わず、前に出たときは今までどおり 25 秒待つ
        assert_eq!(
            link(
                "const old = Link.create(0); return [Link.check(old, 0, false), Link.check(old, 0, true), Link.lost(old, 15000), Link.lost(old, 24999), Link.lost(old, 25000)];"
            ),
            json!([0, 0, false, false, true])
        );
    }

    #[test]
    fn スマホのページは_保存を待つ間の入力を残す() {
        assert_eq!(
            run_scene("typed_while_saving"),
            json!({
                "typed": ["一二", [{ "text": "一二", "version": "v2" }]],
                "next": [["一二", "v2"]],
                "saved": [false, []],
            })
        );
    }

    #[test]
    fn スマホのページは_ログアウトの前に書きかけを消すことを確認し_触っていない間の頼みを見分ける()
    {
        assert_eq!(
            run_scene("logout"),
            json!({
                "refused": [1, true, [], 1],
                "agreed": [2, false, ["/"], 0],
                "offline": [1, true, ["/", "/"], 0],
            })
        );
        assert_eq!(run_scene("idle_calls"), json!([false, true, false]));
    }

    #[tokio::test]
    async fn スマホの見出しのロゴは_3_倍の密度の透明な絵で_長く覚えさせる() {
        let base = serve(RemoteAuth::memory()).await;
        let logo = client()
            .get(format!("{base}{LOGO_PATH}"))
            .header(header::HOST, "mac.example.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(logo.status(), StatusCode::OK);
        assert_eq!(logo.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            logo.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        let bytes = logo.bytes().await.unwrap();
        assert!(bytes.len() < 100_000, "{}", bytes.len());
        let logo = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(logo.dimensions(), (LOGO_WIDTH * 3, LOGO_HEIGHT * 3));
        // アイコンと文字の両方が入り、間は透明
        let drawn = |from: u32, to: u32| {
            logo.enumerate_pixels()
                .any(|(x, _, pixel)| (from..to).contains(&x) && pixel.0[3] == 255)
        };
        assert!(drawn(0, 90) && !drawn(90, 114) && drawn(114, 552));
        // 文字のロゴの縦横の比を変えない
        let text = image::load_from_memory(include_bytes!("../assets/logo-text.png")).unwrap();
        let ratio = f64::from(text.width()) / f64::from(text.height());
        assert!((f64::from(LOGO_TEXT_WIDTH) / f64::from(LOGO_TEXT_HEIGHT) - ratio).abs() < 0.01);
    }

    #[test]
    fn スマホの見出しは_チャンネルの画面だけロゴにし_読み込めなければ文字にする() {
        let logo = json!(["", "tanacode-ex", true]);
        assert_eq!(
            run_scene("title_logo"),
            json!({
                "first": logo, "home": logo,
                "agents": ["エージェント", null, false], "back": logo,
                "agents_again": ["エージェント", null, false],
                "channel": ["# app3 人", null, false], "again": logo,
                "failed": ["tanacode-ex", null, false],
                "away": ["エージェント", null, false], "failed_again": ["tanacode-ex", null, false],
            })
        );
        // 別の画面を出している間に失敗しても、その見出しは変えない
        assert_eq!(
            run_scene("title_logo_failed_away"),
            json!([["エージェント", null, false], ["tanacode-ex", null, false]])
        );
        // ページのスクリプトが動く前に失敗していた
        assert_eq!(
            run_scene("title_logo_failed_early"),
            json!([["tanacode-ex", null, false], ["tanacode-ex", null, false]])
        );
    }

    #[test]
    fn スマホの残高の画面は_メニューから開いて使った割合を出し_接続が無ければ空の案内を出す() {
        assert_eq!(
            run_scene("usage"),
            json!({
                "menu": ["push", "me", "usage", "logout"],
                "wide": [false, false, false],
                "opened": ["#v=usage", "残高"],
                "lead": ["使用した割合"],
                "hue": ["#111111", "#222222", "#333333", "#444444"],
                "shown": ["Claude Code", "12:00 時点"],
                "cells": [
                    ["usage-cell normal", "62%", ["62", null], "5h", 0, "13:00", "5 時間枠 · 62% 使用 · あと 1 時間 でリセット"],
                    ["usage-cell near", "80%", [null, "80 100"], "週", 1, "12/29 9:00", "週間の枠 · 80% 使用 · 12/29 9:00 にリセット"],
                    ["usage-cell full", "100%", [null, "100 100"], "30日", 1, "", "30 日の枠 · 100% 使用"],
                ],
                "failed": ["Mac の応答がありません。もう一度お試しください。", 0],
                "refreshed": ["70%"],
                "rejoined": ["71%"],
                "empty": ["利用枠を確認できる接続はありません。", 0],
                "back": "",
            })
        );
    }

    #[test]
    fn スマホのファイルの画面は_使う操作だけを並べ_編集中に端末への保存を出さない() {
        let shown = run_scene("file_tools");
        assert_eq!(shown["reading"], json!(["編集", "行にコメント", ""]));
        assert_eq!(
            shown["more"],
            json!([
                "端末に保存",
                "名前を変更",
                "ゴミ箱に入れる",
                "パスをコピー",
                "相対パスをコピー"
            ])
        );
        assert_eq!(shown["editing"], json!(["保存", "キャンセル", ""]));
        // 表示できないファイルでは、端末への保存を外に出す
        assert_eq!(
            shown["binary"],
            json!([["端末に保存", ""], ["名前を変更", "ゴミ箱に入れる"]])
        );
    }

    #[test]
    fn 登録を解除した端末では_残した書きかけを全部消す() {
        assert_eq!(
            run_scene("unregistered"),
            json!([["tanacode-ex-edits", "tanacode-ex-backs"], [], ["/"], 0])
        );
        assert_eq!(run_scene("unregistered_at_login"), json!([true, false]));
    }

    impl Clock {
        fn manual() -> Self {
            let now = std::time::Instant::now();
            let clock = ManualClock {
                now,
                marks: 0,
                marked: now,
            };
            Self {
                manual: Some(Arc::new(Mutex::new(clock))),
            }
        }

        fn advance(&self, by: Duration) {
            self.manual.as_ref().unwrap().lock().unwrap().now += by;
        }

        fn marks(&self) -> usize {
            self.manual.as_ref().unwrap().lock().unwrap().marks
        }

        /// 応答が `before` 回より多く数えられるまで待つ。
        async fn marked(&self, before: usize) {
            until(|| self.marks() > before).await;
        }

        /// 何も届かなくなった接続の時計を、本番と同じ「見ていないとみなす時間」だけ進め、見ていないとみなされるのを待つ。
        /// 読むのをやめる前に送られた物の応答が、進めたあとに届くことがあるので、そのときは数え直す。それでも、最後の
        /// 応答からこの時間より長くかかるなら、いつまでも終わらない。
        async fn silence(&self, viewing: &crate::remote_app::Viewing) {
            loop {
                let marks = self.marks();
                self.advance(Pulse::default().silent);
                until(|| viewing.devices_on("a1").is_empty() || self.marks() > marks).await;
                if viewing.devices_on("a1").is_empty() {
                    return;
                }
            }
        }

        /// 時計を、最後の応答から本番と同じ「切る時間」が過ぎた所まで進め、切れるのを待つ。`silence` と同じく、読むのを
        /// やめる前の分の応答が遅れて数えられたら、そこから測り直す。
        async fn cut(&self, viewing: &crate::remote_app::Viewing) {
            assert!(viewing.opened().contains("a1"), "まだつながっている");
            loop {
                let marks = {
                    let mut manual = self.manual.as_ref().unwrap().lock().unwrap();
                    manual.now = manual.marked + Pulse::default().lost;
                    manual.marks
                };
                until(|| !viewing.opened().contains("a1") || self.marks() > marks).await;
                if !viewing.opened().contains("a1") {
                    return;
                }
            }
        }
    }

    /// 時間の決まりは本番と同じで、時計だけを手で進める。
    fn by_hand() -> (Pulse, Clock) {
        let clock = Clock::manual();
        let pulse = Pulse {
            every: Duration::from_millis(50),
            look: Duration::from_millis(10),
            clock: clock.clone(),
            ..Pulse::default()
        };
        (pulse, clock)
    }

    /// `pulse` で生存を確かめる待ち受けにつなぎ、会話 a1 を開いた接続。
    async fn opened_with(pulse: Pulse) -> (crate::remote_app::AppSide, WsStream) {
        opened_through(pulse, None, None).await
    }

    /// `opened_with` の、OS の送受信のバッファを `buffer` バイトにし、`repaint` の画面を起こす接続。
    async fn opened_through(
        pulse: Pulse,
        buffer: Option<u32>,
        repaint: Option<crate::wake::Repaint>,
    ) -> (crate::remote_app::AppSide, WsStream) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let watchers = Watchers {
            pulse,
            ..Watchers::default()
        };
        let listening = tokio::net::TcpSocket::new_v4().unwrap();
        if let Some(buffer) = buffer {
            listening.set_send_buffer_size(buffer).unwrap();
        }
        listening.bind(([127, 0, 0, 1], 0).into()).unwrap();
        let listener = listening.listen(1024).unwrap();
        let address = listener.local_addr().unwrap();
        let base = serve_on(listener, auth.clone(), app.link(), repaint, watchers);
        let mut phone = Phone::new();
        phone.pair(&auth, &rp());
        let token = phone.login(&auth, &rp()).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let connecting = tokio::net::TcpSocket::new_v4().unwrap();
        if let Some(buffer) = buffer {
            connecting.set_recv_buffer_size(buffer).unwrap();
        }
        let socket = connecting.connect(address).await.unwrap();
        let (mut stream, _) = tokio_tungstenite::client_async(
            ws_request(&base, Some(&cookie), Some("https://mac.example.ts.net")),
            tokio_tungstenite::MaybeTlsStream::Plain(socket),
        )
        .await
        .unwrap();
        for message in [
            json!({ "type": "hello", "ticket": ticket, "patch": true, "parts": true }),
            json!({ "type": "open", "agent": "a1" }),
        ] {
            stream.send(Ws::text(message.to_string())).await.unwrap();
        }
        let viewing = app.link().viewing;
        until(|| !viewing.devices_on("a1").is_empty()).await;
        (app, stream)
    }

    type WsStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn until(done: impl Fn() -> bool) {
        for _ in crate::test_wait::tries() {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("変わらない");
    }

    #[tokio::test]
    async fn 遅い回線で大きな伝文を受け取っている途中は_切らない() {
        use tokio::io::AsyncWriteExt;
        let (pulse, clock) = by_hand();
        let (app, mut stream) = opened_with(pulse).await;
        let viewing = app.link().viewing;
        // 1 つの伝文を、切る時間より長くかけて少しずつ送る（ブラウザと同じく、途中に ping の応答は挟まらない）
        let body = json!({ "type": "open", "agent": "a1", "depth": 7, "pad": "x".repeat(200_000) });
        let body = body.to_string();
        let mut frame = vec![0x81, 0x80 | 127];
        frame.extend((body.len() as u64).to_be_bytes());
        frame.extend([0; 4]);
        frame.extend(body.as_bytes());
        for part in frame.chunks(frame.len() / 14 + 1) {
            let marks = clock.marks();
            stream.get_mut().write_all(part).await.unwrap();
            clock.marked(marks).await;
            clock.advance(Duration::from_secs(20));
            assert_eq!(viewing.devices_on("a1").len(), 1);
        }
        // 止まれば、これまでどおり切る
        clock.silence(&viewing).await;
        clock.cut(&viewing).await;
    }

    /// 分けた伝文を 1 つ受け取る（分けていない伝文は頭の文字が `{`）。
    async fn next_part(stream: &mut WsStream) -> String {
        use futures_util::StreamExt;
        loop {
            let message = tokio::time::timeout(MESSAGE_WAIT, stream.next()).await;
            if let tokio_tungstenite::tungstenite::Message::Text(text) =
                message.unwrap().unwrap().unwrap()
            {
                return text.to_string();
            }
        }
    }

    fn publish_list(app: &crate::remote_app::AppSide, list: &str) {
        app.publish(Snapshot {
            list: list.into(),
            ..Snapshot::default()
        });
    }

    #[tokio::test]
    async fn 大きな伝文は分けて送り_つなぐと元に戻る() {
        let (app, mut stream) = opened_with(Pulse::default()).await;
        let list = json!({ "pad": "あ".repeat(PART_BYTES) }).to_string();
        publish_list(&app, &list);
        let mut joined = String::new();
        loop {
            let part = next_part(&mut stream).await;
            if part.starts_with('{') {
                continue;
            }
            assert!(part.len() <= PART_BYTES + 1);
            joined.push_str(&part[1..]);
            if part.starts_with(PART_LAST) {
                break;
            }
        }
        assert_eq!(joined, format!("{{\"type\":\"list\",\"data\":{list}}}"));
    }

    #[tokio::test]
    async fn 圏外になったら_大きな伝文の後や途中でも_決めた時間で見ていないとみなす() {
        // 大きな伝文を全部受け取ってから・途中まで受け取ってから、読むのをやめる
        let list = json!({ "pad": "x".repeat(12 * 1024 * 1024) }).to_string();
        // 分けた伝文 1 つ（64 KB）が収まらないバッファにする。どの書き込みも詰まり、受け取るまで進まないので、待ち受けの
        // 速さによらず、読んだ分だけ応答が数えられる。余裕があると、待ち受けが遅いときに詰まらず、数えられないことがある
        const BUFFER: u32 = 8 * 1024;
        for whole in [true, false] {
            let (pulse, clock) = by_hand();
            let (app, mut stream) = opened_through(pulse, Some(BUFFER), None).await;
            let viewing = app.link().viewing;
            publish_list(&app, &list);
            let mut parts = 0;
            let mut marks = clock.marks();
            loop {
                let part = next_part(&mut stream).await;
                if part.starts_with('{') {
                    continue;
                }
                parts += 1;
                if part.starts_with(PART_LAST) || (!whole && parts == 20) {
                    break;
                }
                // 遅い回線。全部で切る時間より長くかかっても、読んでいる間は見ているまま
                if parts % 10 == 0 {
                    assert!(clock.marks() > marks, "読んでいるのに数えられていない");
                    clock.advance(Duration::from_secs(20));
                    marks = clock.marks();
                    assert_eq!(viewing.devices_on("a1").len(), 1);
                }
            }
            clock.silence(&viewing).await;
            clock.cut(&viewing).await;
            drop(stream);
        }
    }

    #[tokio::test]
    async fn 見ているはずのスマホに届いていない回答待ちは_応答が無くなったときに_1_回だけ知らせる()
    {
        let notice = crate::remote_push::Notice {
            agent: "a1".to_owned(),
            title: "@a1".to_owned(),
            body: "確認".to_owned(),
            waits: Some(crate::remote_push::Waiting::Card("p1".to_owned())),
            only: None,
        };
        let missed = |app: &crate::remote_app::AppSide| {
            app.take_commands()
                .into_iter()
                .filter_map(|command| match command {
                    Command::Missed(notice) => Some(notice),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // 読むのをやめた端末（ping にも応答しない）
        let (pulse, clock) = by_hand();
        let (app, stream) = opened_with(pulse).await;
        let viewing = app.link().viewing;
        assert_eq!(viewing.watching(&notice).len(), 1);
        clock.silence(&viewing).await;
        let told = missed(&app);
        assert_eq!(told.len(), 1);
        assert!(told[0].only.is_some());
        assert_eq!(told[0].body, notice.body);
        // 切るときに、もう一度は知らせない
        clock.cut(&viewing).await;
        assert_eq!(missed(&app), []);
        drop(stream);
        // 知らせのあとに応答した端末には届いているので、そのあと切れても知らせない
        let (pulse, clock) = by_hand();
        let (app, mut stream) = opened_with(pulse).await;
        let viewing = app.link().viewing;
        viewing.watching(&notice);
        let marks = clock.marks();
        while clock.marks() == marks {
            next_text(&mut stream).await;
        }
        drop(stream);
        until(|| !viewing.opened().contains("a1")).await;
        assert_eq!(missed(&app), []);
    }

    #[tokio::test]
    async fn 登録を解除した端末にだけ_解除されたと返す() {
        let auth = RemoteAuth::memory();
        let base = serve(auth.clone()).await;
        let client = client();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp());
        let token = phone.login(&auth, &rp()).unwrap().token;
        let begin = async |token: &str| -> (u16, Value) {
            let response = post(&client, &base, "/api/ticket/begin")
                .header("cookie", format!("{SESSION_COOKIE}={token}"))
                .body("{}")
                .send()
                .await
                .unwrap();
            (response.status().as_u16(), response.json().await.unwrap())
        };
        assert_eq!(begin(&token).await.0, 200);
        assert_eq!(
            begin("unknown").await,
            (401, json!({ "error": "unauthorized" }))
        );
        // 切断は登録を残すので、解除とは違う
        auth.lock().disconnect_all();
        assert_eq!(
            begin(&token).await,
            (401, json!({ "error": "unauthorized" }))
        );
        let token = phone.login(&auth, &rp()).unwrap().token;
        let id = auth.lock().devices()[0].id.clone();
        auth.lock().remove_device(&id);
        assert_eq!(begin(&token).await, (401, json!({ "error": UNREGISTERED })));
        // ログインで伝えるのは、登録が無いと確かめられたときだけ
        let told = async |refusal: Refusal| {
            let body = axum::body::to_bytes(refused(&refusal).into_body(), 1024).await;
            serde_json::from_slice::<Value>(&body.unwrap()).unwrap()["error"].clone()
        };
        assert_eq!(told(Refusal::UnknownDevice).await, UNREGISTERED);
        assert_eq!(told(Refusal::Unreadable).await, "bad request");
    }

    #[test]
    fn スマホのページは_保存していない編集を端末に残し_開き直したら戻す() {
        let edited = json!([{ "text": "元と追記", "version": "v1" }]);
        assert_eq!(
            run_scene("unsaved_edit"),
            json!({
                "kept": edited,
                "signed_out": [["/#a=a1&f=a.txt"], 0, "元と追記 2"],
                "discarded": [1, null],
            })
        );
        // 編集を始めたときのバージョンで保存するので、Mac で変わっていれば上書きするかを確認する
        assert_eq!(
            run_scene("restored_edit"),
            json!({ "draft": "続き", "base": [["続き", "v1"]], "left": 1 })
        );
        // 端末に書けないときは、書けなかったと返す。読めない控えは捨てる
        let edits = |script: &str| {
            run_js(format!(
                "{}\nJSON.stringify((() => {{ {script} }})())",
                include_str!("../assets/remote/edits.js")
            ))
        };
        assert_eq!(
            edits(
                "const full = Edits.open({ getItem: () => '{', setItem() { throw new Error(); }, removeItem() {} }, 'e'); full.put('a', { text: 'x' }); return [full.write(), full.get('a').text];"
            ),
            json!([false, "x"])
        );
        // 中身が同じ・読むだけのファイル・文字でないファイルには戻さない
        assert_eq!(
            edits(
                "const edit = { text: 'a\\nb', version: 'v' }; return [{ kind: 'text', text: 'a\\r\\nb' }, { kind: 'text', text: 'c', readonly: true }, { kind: 'image' }].map((data) => Edits.restore(data, edit));"
            ),
            json!([null, null, null])
        );
    }

    #[test]
    fn スマホのページは_外へ送る操作とプロセスを止める操作を確認し_終わったら知らせる() {
        let shown = run_scene("git");
        assert_eq!(shown["refused"][0], json!([]));
        let asked = shown["refused"][1][0].as_str().unwrap();
        assert!(
            asked.contains("2 件") && asked.contains("origin/fix"),
            "{asked}"
        );
        assert_eq!(shown["refused"][1].as_array().unwrap().len(), 2);
        assert_eq!(shown["running"], "「プッシュ」を実行しています…");
        assert_eq!(
            shown["done"],
            json!([["push"], "「プッシュ」が完了しました。"])
        );
        let shown = run_scene("terminal");
        assert_eq!(shown["refused"][0], 0);
        assert!(shown["refused"][1][0].as_str().unwrap().contains("「zsh」"));
        // もう終わっているターミナルは聞かない
        assert_eq!(shown["exited"], json!(["終わった"]));
    }

    #[test]
    fn 登録のページは_承認を待つ間に通信が切れても数字を出し続け_登録したパスキーだけでログインする()
     {
        assert_eq!(
            run_scene("pairing"),
            json!({
                "statuses": 4,
                "passkey": "tanacode-ex (iPhone)",
                "allowed": [1],
                "offline": [["number"], "482913", 3],
                "kept": true,
                "forgotten": true,
                "approved": [["login"], false, true],
                "left": ["/app/"],
            })
        );
        assert_eq!(
            run_scene("pairing_reopened"),
            json!([["number"], "482913", ["login"], true])
        );
    }

    /// 回答を待つカードの決まり（`answer.js`）を動かし、`script`（関数の中身）が返した物を JSON で返します。
    fn run_answer(script: &str) -> Value {
        run_js(format!(
            "{}\nJSON.stringify((() => {{
                const cards = Answer.cards();
                const state = cards.of('a1', 'p');
                const seen = () => [state.busy, state.done, state.reason];
                {script}
            }})())",
            include_str!("../assets/remote/answer.js")
        ))
    }

    #[test]
    fn スマホの回答は_mac_が受け取るまで残し_届かなければ理由を出してまた押せるようにする() {
        // 返事を待つ間は 2 回送らない。受け取られたら、カードが消えるまで押せないまま
        assert_eq!(
            run_answer(
                "const steps = [Answer.begin(state), Answer.begin(state), seen()];
                 steps.push(Answer.settled(state, { state: 'done' }, '終了'), seen(), Answer.begin(state));
                 return steps;"
            ),
            json!([true, false, [true, false, ""], true, [true, true, ""], false])
        );
        // 切れていたら理由を出して押せる形に戻し、接続できたら理由を消す。ほかの失敗の理由は消さない
        assert_eq!(
            run_answer(
                "Answer.begin(state); Answer.failed(state, '接続なし', true); const steps = [seen()];
                 cards.joined(); steps.push(seen(), Answer.begin(state));
                 Answer.failed(state, '失敗', false); cards.joined(); steps.push(seen());
                 return steps;"
            ),
            json!([[false, false, "接続なし"], [false, false, ""], true, [false, false, "失敗"]])
        );
        // 受け取られなかった理由と、項目ごとの誤り
        assert_eq!(
            run_answer(
                "const steps = [];
                 for (const value of [{ state: 'gone' }, { state: 'refused', reason: '形式' }, { state: 'invalid', problems: ['数字'] }]) {
                     Answer.begin(state); steps.push(Answer.settled(state, value, '終了'), seen(), state.problems);
                 }
                 return steps;"
            ),
            json!([
                false, [false, false, "終了"], [],
                false, [false, false, "形式"], [],
                false, [false, false, ""], ["数字"]
            ])
        );
        // 受け取られたのに同じカードが残っていれば（同じ中身の確認が続けて届いた）、また押せる。送っている途中は変えない
        assert_eq!(
            run_answer(
                "Answer.begin(state); const steps = [cards.again(state), seen()];
                 Answer.settled(state, { state: 'done' }, ''); steps.push(cards.again(state), seen(), Answer.begin(state));
                 return steps;"
            ),
            json!([false, [true, false, ""], true, [false, false, ""], true])
        );
        // 会話の確認と質問も返事を待って送る（返事を待たない伝文では送らない）
        assert!(APP_JS.contains("asking('permission', c.permission)"));
        assert!(APP_JS.contains("asking('question', c.question)"));
        assert!(!APP_JS.contains("type: 'permission'") && !APP_JS.contains("type: 'question'"));
    }

    #[test]
    fn スマホの回答を待つカードは_画面に出直すたびに_出た直後の押しを受けない() {
        assert_eq!(
            run_answer(
                "cards.opened(); cards.show(state, 100);
                 return [0, 450, 799, 800, 5000].map((after) => cards.ready(state, 100 + after));"
            ),
            json!([false, false, false, true, true])
        );
        // 選び直して部品を作り直しただけなら、時刻は変えない
        assert_eq!(
            run_answer(
                "cards.show(state, 100); cards.show(state, 850); return cards.ready(state, 950);"
            ),
            json!(true)
        );
        // 同じ中身の確認を別の会話で開いたときと、一覧から同じ会話へ戻ったときは、出た時刻から数え直す
        for key in ["a2", "a1"] {
            assert_eq!(
                run_answer(&format!(
                    "cards.opened(); cards.show(state, 100); cards.follow('a1', ['p'], []);
                     cards.opened(); const next = cards.of('{key}', 'p'); cards.show(next, 9000);
                     return [cards.ready(next, 9100), cards.ready(next, 9800)];"
                )),
                json!([false, true]),
                "{key}"
            );
        }
        // 画面を開いたまま、消えて同じ中身でまた出たカードと、受け取られたあとも残っていて押せる形に戻したカードも同じ
        for again in [
            "cards.follow('a1', [], []);",
            "Answer.begin(state); Answer.settled(state, { state: 'done' }, ''); cards.again(state);",
        ] {
            assert_eq!(
                run_answer(&format!(
                    "cards.show(state, 100); {again} const next = cards.of('a1', 'p'); cards.show(next, 9000);
                     return [cards.ready(next, 9100), cards.ready(next, 9800)];"
                )),
                json!([false, true]),
                "{again}"
            );
        }
    }

    #[test]
    fn スマホの回答の書きかけは_会話ごとに持ち_受け取られるか消えたら捨てる() {
        let fill = "state.answers = ['沖縄']; state.values = ['値']; state.note = '理由';
                    const typed = (card) => [card.answers, card.values, card.note];";
        let kept = json!([["沖縄"], ["値"], "理由"]);
        let blank = json!([null, null, ""]);
        for (steps, card, expected) in [
            // 同じ中身の質問でも、別の会話には出ない
            ("", "cards.of('a2', 'p')", &blank),
            ("", "cards.of('a1', 'p')", &kept),
            // 届かなかった・受け取られなかったなら残す
            (
                "Answer.begin(state); Answer.failed(state, '接続なし', true);",
                "state",
                &kept,
            ),
            (
                "Answer.begin(state); Answer.settled(state, { state: 'refused' }, '');",
                "state",
                &kept,
            ),
            // 受け取られたら捨てる（同じ中身の質問が、間を空けずに続いても残らない）
            (
                "Answer.begin(state); Answer.settled(state, { state: 'done' }, '');",
                "cards.of('a1', 'p')",
                &blank,
            ),
            // Mac で答えるなどして消えたら捨てる。ほかの会話の知らせでは捨てない
            (
                "cards.follow('a1', ['q'], []);",
                "cards.of('a1', 'p')",
                &blank,
            ),
            ("cards.follow('a2', [], []);", "cards.of('a1', 'p')", &kept),
        ] {
            assert_eq!(
                run_answer(&format!("{fill} {steps} return typed({card});")),
                *expected,
                "{steps} {card}"
            );
        }
        // 投稿のカードは、画面に出ていない間も残し、受け取られて消えたら捨てる
        assert_eq!(
            run_answer(
                "const post = cards.of('c1', 'x', true); post.note = '理由';
                 cards.follow('c1', [], []); const steps = [cards.of('c1', 'x', true) === post];
                 Answer.begin(post); Answer.settled(post, { state: 'done' }, '');
                 cards.follow('c1', [], ['x']); steps.push(cards.of('c1', 'x', true).busy);
                 cards.follow('c1', [], []); steps.push(cards.of('c1', 'x', true).busy);
                 return steps;"
            ),
            json!([true, true, false])
        );
        // ボタンのあるカードは、どれも同じ決まりを通る askSection で作る（ほかは、Mac だけで入力するカード）
        assert_eq!(APP_JS.matches("'card ask'").count(), 2);
    }

    #[test]
    fn スマホで通知を押すと_同じ会話のターミナルなどの画面からも会話へ移る() {
        let leads = |key: Value, panel: bool| {
            run_js(format!(
                "{}\nJSON.stringify(Place.leads({{ key: {key}, panel: {panel} }}, 'a1'))",
                include_str!("../assets/remote/place.js")
            ))
        };
        assert_eq!(leads(json!("a1"), true), json!(true));
        assert_eq!(
            leads(json!("a1"), false),
            json!(false),
            "既に会話を見ている"
        );
        assert_eq!(leads(json!("a2"), false), json!(true));
        assert_eq!(leads(Value::Null, false), json!(true));
    }

    #[test]
    fn スマホの画面は_会話の外の画面を開いている間も回答待ちが分かる() {
        assert_eq!(
            run_answer(
                "const card = (state) => ({ items: [{ kind: 'post' }, { card: { state } }] });
                 return [
                     Answer.awaited({ waiting: true }, null), Answer.awaited({ waiting: false }, { asks: [{}] }),
                     Answer.awaited(null, null), Answer.awaited(null, card('permission')), Answer.awaited(null, card('question')),
                     Answer.awaited(null, card('answered')), Answer.awaited(null, { asks: [{}], items: [] }),
                 ];"
            ),
            json!([true, false, false, true, true, false, true])
        );
        // 会話とほかの画面を行き来したら、どちらを出しているかを知らせ直す
        assert!(APP_JS.contains("else if (covered() !== sentPanel) sendOpen();"));
        assert!(APP_JS.contains("panel: sentPanel });"));
    }

    #[test]
    fn セッションが切れても_ログインのあとに開いていた場所へ戻り_登録のコードは引き継がない() {
        let place = |expression: &str| {
            run_js(format!(
                "{}\nJSON.stringify({expression})",
                include_str!("../assets/remote/place.js")
            ))
        };
        for hash in ["#a=a-qa", "#a=channel%3Ac1&m=p1", "#v=me"] {
            assert_eq!(
                place(&format!("[Place.login('{hash}'), Place.app('{hash}')]")),
                json!([format!("/{hash}"), format!("/app/{hash}")])
            );
        }
        for hash in ["", "#", "#pair=12345678", "#a=a1&pair=12345678"] {
            assert_eq!(
                place(&format!("[Place.login('{hash}'), Place.app('{hash}')]")),
                json!(["/", "/app/"]),
                "{hash}"
            );
        }
        assert!(LOGIN_JS.contains("location.replace(Place.app(location.hash))"));
        assert!(APP_JS.contains("location.replace(Place.login(hash))"));
        // ログアウトでは引き継がない
        assert!(APP_JS.contains("signedOut('');"));
    }

    /// 順番待ちから取り消す順の決まり（`queue.js`）を動かし、`script`（関数の中身）が返した物を JSON で返します。
    fn run_queue(script: &str) -> Value {
        run_js(format!(
            "{}\nJSON.stringify((() => {{
                const back = Queue.create('q1', 't1');
                const given = {{ state: 'returning', text: '文', files: [{{ file: 'draft-1~a', name: 'a' }}], lost: [] }};
                const next = (connected = true) => Queue.step(back, connected);
                {script}
            }})())",
            include_str!("../assets/remote/queue.js")
        ))
    }

    #[test]
    fn スマホの取り消しは_受け取ったと返して外れてから欄に戻し_どこで切れても同じ段から頼み直す() {
        // 返事を待つ間は、二度押しでも頼まない。切れたら待ち、つながったら同じ段から
        assert_eq!(
            run_queue(
                "const seen = [next()]; Queue.sent(back); seen.push(next()); Queue.cut(back); seen.push(next(false), next());
                 Queue.sent(back); seen.push(Queue.answered(back, given), next(), back.text);
                 Queue.sent(back); Queue.cut(back); seen.push(next(false), next());
                 Queue.sent(back); seen.push(Queue.answered(back, { state: 'returned' }), back.files.length);
                 return seen;"
            ),
            json!([
                "ask", "wait", "wait", "ask", null, "confirm", "文", "wait", "confirm",
                { "restore": true, "note": null }, 1
            ])
        );
        // もう始まっていた・ほかの画面が取り消した・失敗したなら、欄には戻さない（依頼は Mac の側にある）
        for (answer, note) in [
            ("{ state: 'started' }", "started"),
            ("{ state: 'gone' }", "gone"),
            ("null", "failed"),
        ] {
            assert_eq!(
                run_queue(&format!("return Queue.answered(back, {answer});")),
                json!({ "restore": false, "note": note })
            );
        }
        // 受け取ったあとは、ほかの画面が先に取り消したときだけ捨て、わけの分からない失敗では文を残す
        for (answer, restore) in [("{ state: 'gone' }", false), ("null", true)] {
            let done = run_queue(&format!(
                "Queue.answered(back, given); return Queue.answered(back, {answer}).restore;"
            ));
            assert_eq!(done, json!(restore));
        }
    }

    #[test]
    fn スマホの書きかけは消さずに足し_積んだばかりの行は_mac_の一覧に届くまで出す() {
        assert_eq!(
            run_queue(
                "return [Queue.merge('', '戻す'), Queue.merge(' \\n', '戻す'), Queue.merge('書きかけ', '戻す')];"
            ),
            json!(["戻す", "戻す", "書きかけ\n戻す"])
        );
        assert_eq!(
            run_queue(
                "const rows = [{ id: 'a', seq: 3 }, { id: 'b', seq: 4 }];
                 return [2, 3, 4].map((seq) => Queue.unseen(rows, seq).map((row) => row.id));"
            ),
            json!([["a", "b"], ["b"], []])
        );
        // 受けないのは、同じ場所を続けて押した 2 回目だけ。ほかの場所と、間が空いた物は受ける
        assert_eq!(
            run_queue(
                "const first = { x: 100, y: 200, at: 1000 };
                 return [[100, 200, 1100], [110, 210, 1790], [100, 200, 1800], [100, 244, 1100], [60, 200, 1100]]
                     .map(([x, y, at]) => Queue.repeated(first, { x, y, at })).concat(Queue.repeated(null, first));"
            ),
            json!([true, true, false, false, false, false])
        );
    }

    #[test]
    fn スマホの止めるは_止めたあとに出たばかりの次の作業には効かず_少し待てば効く() {
        // 次の作業は、止めてから 3 秒後（1 つ目が終わるまで長い）に出る。数えるのは出てから
        assert_eq!(
            run_queue(
                "const stop = Queue.stopping('r1');
                 const ask = (run, at) => Queue.justBegan(stop, run, at);
                 const seen = [ask('r1', 1100)];
                 for (const [run, at] of [['r1', 1200], [null, 3900], ['r2', 4000], ['r2', 4700]]) Queue.follow(stop, run, at);
                 seen.push(ask('r2', 3990), ask('r2', 4100), ask('r2', 4500), ask('r2', 4799), ask('r2', 4800));
                 Queue.follow(stop, 'r3', 5000);
                 return seen.concat(ask('r3', 5100), Queue.justBegan(undefined, 'r2', 4100));"
            ),
            json!([false, true, true, true, true, false, false, false])
        );
    }

    #[test]
    fn スマホの取り消しは引用も受け取り_開き直しても失わない() {
        assert_eq!(
            run_queue(
                "const part = { start: 1, len: 2, print: 'a' };
                 Queue.answered(back, { ...given, quote: { id: 'e1', text: '引用: 秘密の元', head: '秘密の元', part } }); back.key = 'a1';
                 const plain = Queue.create('q2', 't2'); Queue.answered(plain, given); plain.key = 'a1';
                 const stored = Queue.keep([back, plain]);
                 return [stored.includes('秘密'), back.quote.head, Queue.kept(stored).map((again) => again.quote)];"
            ),
            // 引用した字は控えに書かない（前の版の控えに残っていた字も、読むときに捨てる）。
            json!([
                false,
                "秘密の元",
                [{ "id": "e1", "part": { "start": 1, "len": 2, "print": "a" } }, null]
            ])
        );
        assert_eq!(
            run_queue(
                "Queue.answered(back, given); back.key = 'a1';
                 const old = JSON.stringify([{ ...back, quote: { id: 'e1', text: '引用: 元', head: '元' } }, { ...back, quote: 'x' }]);
                 return Queue.kept(old).map((again) => again.quote);"
            ),
            json!([{ "id": "e1", "part": null }, null])
        );
    }

    #[test]
    fn スマホに戻した文は_どこを打っていないかを持ったまま送り直す() {
        assert_eq!(
            run_queue(
                "Queue.answered(back, { ...given, inserted: ['題'] }); back.key = 'a1';
                 const kept = Queue.kept(Queue.keep([back]))[0].inserted;
                 const old = Queue.kept(JSON.stringify([{ ...back, inserted: undefined }]))[0].inserted;
                 return [kept, old, Queue.carry('', null, ['題']), Queue.carry('前', ['x'], ['題']), Queue.carry('前', [], null), Queue.carry('前', null, ['題'])];"
            ),
            // 分けられない文（null）が混ざれば、全体も分けられない。空の欄に戻すなら、前の文の分は見ない。
            json!([["題"], null, ["題"], ["x", "題"], null, null])
        );
        // 送るときと予約するときに Mac へ返し、書きかけが空になったら捨てる。
        assert_eq!(APP_JS.matches("inserted: carriedOf(key)").count(), 2);
        assert!(APP_JS.contains("carried.delete(key);"));
        // 書きかけの控えに部分が無い（以前のバージョン）か読めなければ、「無し」ではなく分けられない文とする。
        assert_eq!(
            run_queue(
                "return [['a1', '文', []], ['a1', '文', ['題']], ['a1', '文'], ['a1', '文', 'x'], ['a1', 3], null].map(Queue.drafted).map((draft) => draft && [draft.inserted]);"
            ),
            json!([[[]], [["題"]], [null], [null], null, null])
        );
        assert!(APP_JS.contains("carried.set(draft.key, draft.inserted);"));
    }

    #[test]
    fn スマホの取り消しの控えは_読んだらすぐ_引用した字の無い形で書き直す() {
        assert_eq!(
            run_queue(
                "const held = {}; const store = { getItem: (name) => held[name] ?? null, setItem: (name, value) => { held[name] = value; }, removeItem: (name) => { delete held[name]; } };
                 Queue.answered(back, given); back.key = 'a1';
                 held.k = JSON.stringify([{ ...back, quote: { id: 'e1', text: '引用: 秘密', head: '秘密', part: { len: 2 } } }]);
                 const first = Queue.read(store, 'k');
                 const again = Queue.read(store, 'k');
                 held.bad = '{壊れた 秘密';
                 return [first[0].text, first[0].quote, again.length, held.k.includes('秘密'), Queue.read(store, 'bad').length, 'bad' in held];"
            ),
            json!(["文", { "id": "e1", "part": { "len": 2 } }, 1, false, 0, false])
        );
    }

    #[test]
    fn スマホで戻した引用は_開き直したあとなら札の中身を_mac_からもらい直す() {
        // 控えから戻した物（札の中身が無い）は、Mac に確かめてもらうまで送らない。その所（part）も一緒に頼む。
        assert_eq!(
            run_queue(
                "const kept = Queue.restored({ id: 'e1', part: { len: 2 } });
                 const fresh = Queue.restored({ id: 'e1', part: { len: 2 }, text: '引用: 元', head: '元' });
                 const picked = { id: 'e2', at: { from: 1, to: 2, sum: 3 }, part: null };
                 return [kept.pinned, kept.flying, fresh.pinned, fresh.head, Queue.asking(kept), Queue.asking(picked), Queue.asking({ id: 'e3' })];"
            ),
            json!([
                false,
                false,
                true,
                "元",
                { "row": "e1", "picked": null, "part": { "len": 2 } },
                { "row": "e2", "picked": { "from": 1, "to": 2, "sum": 3 }, "part": null },
                { "row": "e3", "picked": null, "part": null }
            ])
        );
        // 画面の側も、この 2 つを通す。
        assert!(APP_JS.contains("quoted.set(key, Queue.restored(back.quote))"));
        assert!(APP_JS.contains("...Queue.asking(quote)"));
    }

    #[test]
    fn 選んだ所を引用のボタンは_押し込んだときの選択を使い_離すまでに消えても空にならない() {
        // 出来事の並びを流し、最後に「押した」ときに使う所を返す。sel: 今の選択（A・B・無し）、時刻は 1 つごとに 10 ミリ秒進む。
        let run = "const spot = (name) => ({ row: 'e1', all: false, at: { from: name === 'A' ? 1 : 5, to: 9, sum: 3 }, name });
            const run = (steps) => {
                const aim = Press.aiming(); let sel = null; let last = null; let now = 0;
                const choose = (next) => { sel = next; if (next) last = next; aim.changed(sel); };
                const act = {
                    A: () => choose(spot('A')), B: () => choose(spot('B')), none: () => choose(null),
                    down: () => { aim.drop(); aim.down(sel, 1); }, up: () => aim.up(1, true, now), out: () => aim.up(1, false, now),
                    touch: () => aim.drop(), late: () => { now += 1000; }, finger: () => aim.up(2, false, now),
                };
                for (const step of steps) { now += 10; act[step](); }
                const pick = aim.take(sel, now + 10);
                return { pick: pick && pick.name, last: last && last.name, again: aim.take(null, now + 20) };
            };";
        let picked = |steps: &str| {
            run_press(&format!(
                "(() => {{ {run} return run('{steps}'.split(' ')).pick; }})()"
            ))
        };
        // 押している間・離したあとに OS が選択を消しても、押し込んだときの所。ほかの指が離れても同じ。
        for steps in [
            "A down up",
            "A down none up",
            "A down up none",
            "A down none finger up",
        ] {
            assert_eq!(picked(steps), json!("A"), "{steps}");
        }
        // 引用しないまま離したあとは、前の押しの物を使わない。
        for (steps, expected) in [
            ("A down out touch B down up", json!("B")),
            ("A down up touch none", json!(null)),
            ("A down up B", json!("B")),
            ("A down out none", json!(null)),
            ("A down up none late", json!(null)),
            ("A down touch B", json!("B")),
        ] {
            assert_eq!(picked(steps), expected, "{steps}");
        }
        // どの順でも、使うのは最後に選んだ所か、無しだけ。1 回使ったら残らない。
        let wrong = run_press(&format!(
            "(() => {{ {run}
                const names = ['A', 'B', 'none', 'down', 'up', 'out', 'touch', 'late'];
                const wrong = [];
                const walk = (steps, left) => {{
                    const {{ pick, last, again }} = run(steps);
                    if ((pick && pick !== last) || again) wrong.push(steps.join(' '));
                    if (left) for (const name of names) walk([...steps, name], left - 1);
                }};
                walk([], 5);
                return wrong.slice(0, 5);
            }})()"
        ));
        assert_eq!(wrong, json!([]));
        // 画面の側も、これを通す。時計で片付けない。
        for wired in [
            "aim.down(choice, event.pointerId)",
            "aim.take(choice, performance.now())",
            "aim.changed(choice);",
            "Press.on(aimRect, { x: event.clientX, y: event.clientY })",
            "for (const name of ['pointerdown', 'pointercancel', 'keydown']) window.addEventListener(name, forgetAim, true);",
        ] {
            assert!(APP_JS.contains(wired), "{wired}");
        }
        assert_eq!(
            run_press(
                "(() => { const rect = { left: 100, right: 200, top: 50, bottom: 94 };
                    return [[150, 70], [92, 70], [88, 70], [150, 110]].map(([x, y]) => Press.on(rect, { x, y })); })()"
            ),
            json!([true, true, false, false])
        );
    }

    #[test]
    fn 字を選び始めたとき_低い横向きだけ入力欄を畳み_長押しした所が見える分だけ動かす() {
        // 会話の見えている範囲は 60 から 260 まで。
        let shift = |folded: bool, y: i32| {
            run_press(&format!(
                "Press.reveal({folded}, {y}, {{ top: 60, height: 200 }})"
            ))
        };
        for (y, expected) in [
            (150, 0),
            (96, 0),
            (224, 0),
            (70, -26),
            (-20, -116),
            (240, 16),
            (400, 176),
        ] {
            assert_eq!(shift(true, y), json!(expected), "{y}");
            assert_eq!(shift(false, y), json!(0), "畳まない画面では動かさない: {y}");
        }
        // 範囲がとても低いときは、真ん中へ。
        assert_eq!(
            run_press("Press.reveal(true, 100, { top: 60, height: 40 })"),
            json!(20)
        );
        assert!(APP_JS.contains("shell.form.classList.toggle('choosing', picking);"));
        assert!(APP_JS.contains("Press.reveal(folded, "));
        let low = "@media (orientation: landscape) and (max-height: 480px) {";
        let rules = APP_CSS
            .split_once(low)
            .unwrap()
            .1
            .split_once("\n}")
            .unwrap();
        assert!(
            rules
                .0
                .contains(".composer.choosing > :not(.picking) { display: none; }")
        );
        // ほかの画面では畳まない。
        assert_eq!(APP_CSS.matches(".choosing").count(), 2);
        assert_eq!(rules.0.matches(".choosing").count(), 2);
    }

    #[test]
    fn 選んだ所だけにできず全体の引用になったら伝え_全部を選んだときは伝えない() {
        let told = |script: &str| run_press(&format!("(() => {{ {script} }})()"));
        // 押したとき: またがった・選んでから文が直された。伸びただけなら、そのまま。
        assert_eq!(
            told(
                "const text = '丸めは **税率ごと** に行う';
                 const pick = (from, to, across) => Press.chosen(text, from, to, across);
                 const part = pick(4, 10, false);
                 const now = (changed) => Press.settled(part, changed);
                 return [part, pick(4, 10, true), pick(0, text.length, false), null, now(`${text}。続き`), now(`前。${text}`), now('短い')].map(Press.widened);"
            ),
            json!([false, true, false, false, false, true, true])
        );
        // 引用するときは、いつも行の今の文に合わせてから渡す。
        assert!(
            APP_JS.contains(
                "return quoteRow(key, found.entry, Press.settled(pick, found.entry.text));"
            )
        );
        // Mac の返事を受けたとき。`fit` を知らない前の版の Mac は、選んだ所を見ずに全体を返す。
        assert_eq!(
            told(
                "const at = { from: 1, to: 2, sum: 3 };
                 const answer = (part, fit) => ({ quote: { part }, fit });
                 return [
                   Press.unmatched(at, answer(null, 'unmatched')), Press.unmatched(at, answer(undefined, undefined)),
                   Press.unmatched(at, answer(null, 'all')), Press.unmatched(at, answer({ len: 2 }, 'part')), Press.unmatched(null, answer(null, 'all')),
                 ];"
            ),
            json!([true, true, false, false, false])
        );
        for told in ["Press.widened(pick)", "Press.unmatched(quote.at, value)"] {
            assert!(APP_JS.contains(&format!(
                "if ({told}) notices.set(key, M.quote_part_whole);"
            )));
        }
    }

    #[test]
    fn スマホで選んだ所は_字を渡さずに場所と印で渡し_全部と空白とまたいだ選択は渡さない() {
        let text = "丸めは **税率ごと** 👍 に行う\n";
        let chosen = |from: usize, to: usize, across: bool| {
            run_press(&format!(
                "Press.chosen({}, {from}, {to}, {across})",
                json!(text)
            ))
        };
        let units = |part: &str| text[..text.find(part).unwrap()].encode_utf16().count();
        let (from, to) = (units("税率"), units(" に"));
        let picked = chosen(from, to, false);
        assert_eq!(picked["all"], false);
        assert_eq!(picked["at"]["from"], json!(from));
        // Mac が同じ印を作り、画面に出る字の中の場所に直せる。
        let spot = crate::part::Spot::from_value(&picked["at"]).unwrap();
        let part = spot.part(text, text, false);
        assert!(part.is_some());
        assert_eq!(
            crate::part::cited(text, false, part),
            crate::part::Cited::Part("税率ごと 👍".into())
        );
        let end = text.encode_utf16().count();
        for whole in [end, end - 1] {
            assert_eq!(chosen(0, whole, false), json!({ "at": null, "all": true }));
        }
        assert_eq!(
            chosen(from, to, true),
            json!({ "at": null, "all": false }),
            "ほかの行にまたがった"
        );
        for (from, to) in [(3, 3), (3, 4), (end - 1, end)] {
            assert_eq!(chosen(from, to, false), json!(null), "{from} {to}");
        }
    }

    #[test]
    fn スマホの取り消しの控えは_開き直したら受け取ったと返す段から続き_読めない物は捨てる() {
        assert_eq!(
            run_queue(
                "Queue.answered(back, given); back.key = 'a1'; Queue.sent(back);
                 const [again] = Queue.kept(Queue.keep([back]));
                 return [Queue.step(again, true), again.key, again.token, again.text, again.files.length, Queue.answered(again, { state: 'returned' }).restore];"
            ),
            json!(["confirm", "a1", "t1", "文", 1, true])
        );
        assert_eq!(
            run_queue(
                "return [null, '', '{', '{}', '[{\"id\":1}]', '[null]'].map((stored) => Queue.kept(stored).length);"
            ),
            json!([0, 0, 0, 0, 0, 0])
        );
    }

    #[test]
    fn 順番待ちの頼みは_形の違う物を受けない() {
        use crate::remote_app::{QueueAction, is_queue_call, parse_queue_request};
        let parse = |message: Value| parse_queue_request(&message).map(|request| request.action);
        assert_eq!(
            parse(json!({ "kind": "queue_take", "agent": "a1", "queued": "q1", "token": "t1" })),
            Some(QueueAction::Take {
                id: "q1".to_owned(),
                token: "t1".to_owned()
            })
        );
        assert_eq!(
            parse(json!({ "kind": "queue_resend", "agent": "a1", "queued": "q1" })),
            Some(QueueAction::Resend {
                id: "q1".to_owned()
            })
        );
        assert_eq!(
            parse(json!({ "kind": "stop_run", "agent": "a1", "run": "r1" })),
            Some(QueueAction::Stop {
                run: "r1".to_owned()
            })
        );
        // 引用する所は、形が違っても（前の版の画面からは無くても）断らず、全体の引用にする。
        use crate::remote_app::Pick;
        let pick = |picked: Value, part: Value| {
            let action = parse(json!({
                "kind": "quote_row", "agent": "a1", "row": "e1", "picked": picked, "part": part,
            }));
            match action {
                Some(QueueAction::QuoteRow { row, pick }) if row == "e1" => pick,
                other => panic!("{other:?}"),
            }
        };
        let at = json!({ "from": 1, "to": 3, "sum": 5 });
        let part = json!({ "start": 1, "len": 2, "print": "a" });
        assert!(matches!(pick(at, json!(null)), Pick::Spot(_)));
        assert!(matches!(pick(json!(null), part), Pick::Kept(_)));
        for picked in [
            json!(null),
            json!("x"),
            json!({ "from": 3, "to": 1, "sum": 5 }),
        ] {
            assert_eq!(pick(picked, json!({ "len": 0 })), Pick::Whole);
        }
        assert_eq!(
            parse(json!({ "kind": "quote_row", "agent": "a1", "row": "e1" })),
            Some(QueueAction::QuoteRow {
                row: "e1".to_owned(),
                pick: Pick::Whole
            })
        );
        for bad in [
            json!({ "kind": "queue_take", "agent": "a1", "queued": "q1" }),
            json!({ "kind": "queue_start", "agent": "a1", "queued": "" }),
            json!({ "kind": "queue_start", "queued": "q1" }),
            json!({ "kind": "resume_offer", "agent": "a1", "resume": "yes" }),
            json!({ "kind": "stop_run", "agent": "a1", "run": "x".repeat(65) }),
            json!({ "kind": "quote_row", "agent": "a1" }),
            json!({ "kind": "row_text", "agent": "a1", "row": 3 }),
        ] {
            assert!(is_queue_call(bad["kind"].as_str().unwrap()));
            assert_eq!(parse(bad), None);
        }
    }

    /// スマホの画面を本物のブラウザで確かめるために、待ち受けが出すのと同じページを `TANACODE_EX_PAGE_DIR` に書き出します
    /// （`cargo test スマホのページを書き出す -- --ignored`。通信は、ブラウザの側で偽の Mac に替える）。
    #[test]
    #[ignore]
    fn スマホのページを書き出す() {
        let dir = std::path::PathBuf::from(std::env::var("TANACODE_EX_PAGE_DIR").unwrap());
        let page = |texts: &str| {
            let texts: Value = serde_json::from_str(texts).unwrap();
            app_html(&|key| texts[key].as_str().unwrap().to_owned())
        };
        let html = page(include_str!("../assets/locales/ja.json"));
        let english = page(include_str!("../assets/locales/en.json"));
        let texts: Value = serde_json::from_str(include_str!("../assets/locales/ja.json")).unwrap();
        let login = login_html(&|key| texts[key].as_str().unwrap().to_owned());
        for (name, text) in [
            ("app.html", html.as_str()),
            ("app.en.html", english.as_str()),
            ("app.js", APP_JS),
            ("app.css", APP_CSS),
            ("login.css", LOGIN_CSS),
            ("login.html", login.as_str()),
            ("login.js", LOGIN_JS),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
    }

    #[test]
    fn 字を選び終えたら_始める前の場所へ戻り_一番下を見ていたときだけ一番下へ動く() {
        // 画面のまね。畳むと 121 だけ短くなる会話を、一番下から up だけ上で始めて steps を流し、終えたあとの
        // [場所, 一番下, 終える直前の場所, 始める前の場所] を返す。数は指で動かす量（正なら下へ）、flow は返事が 160 伸びる。
        let screen = "const run = (up, steps, width = 700) => {
                let end = 5000; let y = end - up; const start = y; let last;
                const held = Press.holding();
                const low = () => end - 121;
                held.fold({ y, max: end, width: 700 }, low());
                y = last = Math.min(y, low());
                for (const step of steps) {
                    if (step === 'flow') { held.flowed(Press.nearEnd({ y, max: low() })); end += 160; continue; }
                    if (step === 'follow') { held.follow(); continue; }
                    // 端より先へ引っ張って戻る（iOS）。
                    const to = step === 'bounce' ? [low() + 50, low() + 20, low()] : [Math.min(y + step, low())];
                    for (const next of to) { const was = y; y = next; if (y !== was) held.moved({ y: was, max: low() }, { y, max: low() }); }
                }
                last = y;
                const back = held.unfold(width);
                if (back !== null) y = back;
                if (held.latest()) y = end;
                return [y, end, last, start];
            };";
        let ups = [0, 20, 60, 100, 160, 300, 2000];
        let fingers: [&[i64]; 9] = [
            &[],
            &[-5],
            &[-10],
            &[-25],
            &[-60],
            &[10],
            &[9000],
            &[-200, 30],
            &[-200, 9000],
        ];
        let mut cases = Vec::new();
        for up in ups {
            for finger in fingers {
                for (before, after) in [(false, false), (true, false), (false, true), (true, true)]
                {
                    cases.push((up, finger, before, after));
                }
            }
        }
        let steps = |finger: &[i64], before: bool, after: bool| {
            let flow = |on: bool| on.then(|| json!("flow"));
            let moves = finger.iter().map(|by| json!(by));
            Value::from_iter(flow(before).into_iter().chain(moves).chain(flow(after)))
        };
        let inputs = Value::from_iter(
            cases
                .iter()
                .map(|(up, finger, before, after)| json!([up, steps(finger, *before, *after)])),
        );
        let results = run_press(&format!(
            "(() => {{ {screen} return {inputs}.map(([up, steps]) => run(up, steps)); }})()"
        ));
        for ((up, finger, before, after), result) in cases.iter().zip(results.as_array().unwrap()) {
            let [end, bottom, last, start] = [0, 1, 2, 3].map(|at| result[at].as_i64().unwrap());
            let name = format!("{up} 上・指 {finger:?}・流れる {before} {after}: {result}");
            let grown = if *before { 160 } else { 0 };
            // 畳んだ画面で、動かす前に見ている所から底まで。
            let room = (up - 121).max(0) + grown;
            let follows = match **finger {
                [] => *up <= 40,
                // 上へ: 畳む前の画面での残りだけで決める。
                [by] if by < 0 => up + grown - by <= 40,
                // 下へ: 底に着いたか。もう底にいて動けなければ、動かしていないのと同じ。
                [by] if room == 0 => up - by.min(0) <= 40,
                [by] => by >= room || up + grown - by <= 40,
                [_, by] => by >= room + 200,
                _ => unreachable!(),
            };
            if follows {
                assert_eq!(end, bottom, "一番下を見ている人は追う: {name}");
            } else if finger.is_empty() || (room == 0 && finger[0] > 0) {
                assert_eq!(end, start, "動かさなければ、始める前の場所: {name}");
            } else {
                assert_eq!(end, last, "上に留まる人は、動かした先のまま: {name}");
            }
        }
        let run = |up: i32, steps: Value, width: i32| {
            run_press(&format!(
                "(() => {{ {screen} return run({up}, {steps}, {width}).slice(0, 2); }})()"
            ))
        };
        // 端より先へ引っ張って戻っても、底に着いたのは変わらない。
        assert_eq!(
            run(300, json!(["bounce", "flow"]), 700),
            json!([5160, 5160])
        );
        // 送った依頼が受け付けられたら、どこを見ていても一番下へ。そのあと上へ動かしたら、追わない。
        assert_eq!(
            run(300, json!(["follow", "flow"]), 700),
            json!([5160, 5160])
        );
        assert_eq!(run(300, json!(["follow", -50]), 700), json!([4650, 5000]));
        // 回して幅が変わっていたら、前の場所は使わない。
        assert_eq!(run(60, json!(["flow"]), 390), json!([4879, 5160]));
        assert_eq!(run(0, json!(["flow"]), 390), json!([5160, 5160]));
        // 上の件が減ったり、画面の大きさが変わったりしても、残りは変わらない（戻す場所は、減った分だけずれる）。
        assert_eq!(
            run_press(
                "[0, 60].map((up) => { const held = Press.holding();
                    held.fold({ y: 5000 - up, max: 5000, width: 700 }, 4879);
                    held.slid(-1000); const back = 5000 - up - 1000; held.resized(3800);
                    held.moved({ y: 3800, max: 3800 }, { y: 3790, max: 3800 }); const latest = held.latest();
                    const still = Press.holding(); still.fold({ y: 5000 - up, max: 5000, width: 700 }, 4879); still.slid(-1000);
                    return [latest, still.unfold(700) - back]; })"
            ),
            json!([[true, 0], [false, 0]])
        );
        // 大きさの変わりを挟まず、上の件が増減してから少し上へ動かしても、増減した分を会話の伸びに数えない。
        assert_eq!(
            run_press(
                "[-1000, 1000].map((by) => [0, 60].map((up) => { const held = Press.holding();
                    held.fold({ y: 5000 - up, max: 5000, width: 700 }, 4879); held.slid(by);
                    held.moved({ y: 4879 + by, max: 4879 + by }, { y: 4869 + by, max: 4879 + by }); return held.latest(); }))"
            ),
            json!([[true, false], [true, false]])
        );
        // 底に着いた直後に返事が流れ、勢いで少し進んだだけなら追う。上へ動かしたら追わない。底に着く前なら、下へ進んでも追わない。
        for (steps, expected) in [
            (json!([9000, "flow", 30]), json!([5160, 5160])),
            (json!([9000, "flow", 30, "flow", 5]), json!([5320, 5320])),
            (json!([9000, "flow", 30, -5]), json!([4904, 5160])),
            (json!([9000, "flow", -5, 30]), json!([4904, 5160])),
            (json!([100, "flow", 30]), json!([4830, 5160])),
        ] {
            assert_eq!(run(300, steps.clone(), 700), expected, "{steps}");
        }
        // 畳まない画面（縦向き）とメニューの間は、流れたときに一番下を見ていたかで決め、場所は動かさない。
        assert_eq!(
            run_press(
                "[[], ['flowed', false], ['flowed', true], ['flowed', true, 'moved', { y: 5, max: 5 }], ['moved', { y: 5, max: 5 }], ['follow']].map((steps) => {
                    const held = Press.holding();
                    for (let at = 0; at < steps.length; at += 2) held[steps[at]](steps[at + 1], steps[at + 1]);
                    return [held.unfold(700), held.latest()]; })"
            ),
            json!([
                [null, false],
                [null, false],
                [null, true],
                [null, false],
                [null, false],
                [null, true]
            ])
        );
        // メニューを開いている間に見送った分は、畳んでも忘れない。
        assert_eq!(
            run_press(
                "(() => { const held = Press.holding(); held.flowed(true); held.fold({ y: 500, max: 900, width: 700 }, 800);
                    held.unfold(700); return held.latest(); })()"
            ),
            json!(true)
        );
        // 画面の側も、これを通す。
        for wired in [
            "if (turned) holding.turned(unfoldedLeft());",
            "keepPlace();\n      holding.fold(was, seen.max);",
            "if (!holding.folded() && composerFolded()) holding.fold(was, seen.max);\n      else holding.resized(seen.max);",
            "if (holding) holding.flowed(nearBottom());",
            "if (holding) holding.moved(was, seen);\n  }",
            "centerRow(node);\n    if (holding) holding.moved(was, seen);",
            // 終わる・選んだ所を引用のどちらも、同じ所を通って終わる。
            "markTap(event); endPicking(); })",
            "markTap(event);\n      endPicking();\n      if (found) return quoteRow(",
            "const y = holding.unfold(window.innerWidth);\n      if (y !== null) window.scrollTo(0, y);",
            "if (latest && !parked) toBottom();",
            "if (holding) holding.slid(top + window.scrollY - anchor.top - scrollY);",
        ] {
            assert!(APP_JS.contains(wired), "{wired}");
        }
    }

    #[test]
    fn 字を選ぶ間に回したら_一番下までの残りを今の場所から測り直す() {
        // 画面のまね。縦（畳まない。長さ 8000）と低い横（畳むと 121 短い。長さ 5000）を route の順に回し、指を by だけ動かし、
        // 返事を流して終える。[場所, 一番下, 終える直前の場所, 回したあとの場所, 流れる前の一番下, 始める前の場所] を返す。
        let screen = "const shape = { tall: { end: 8000, cut: 0, width: 390 }, low: { end: 5000, cut: 121, width: 700 } };
            const run = (route, up, by, grows) => {
                let now = shape[route[0]]; let grown = 0;
                const max = () => now.end + grown - now.cut;
                const held = Press.holding();
                const start = now.end - up; let y = Math.min(start, max());
                if (now.cut) held.fold({ y: start, max: now.end, width: now.width }, max());
                for (const name of route.slice(1)) {
                    const was = { y, max: max(), width: now.width };
                    y = y * shape[name].end / now.end; now = shape[name]; y = Math.min(Math.round(y), max());
                    if (!held.folded() && now.cut) held.fold(was, max());
                    else held.resized(max());
                    held.turned(max() + now.cut - y);
                }
                const turned = y; const before = now.end;
                const to = Math.min(y + (by === 'near' ? max() - 320 - y : by), max());
                if (to !== y) { held.moved({ y, max: max() }, { y: to, max: max() }); y = to; }
                if (grows) { held.flowed(Press.nearEnd({ y, max: max() })); grown = 160; }
                const last = y;
                const back = held.unfold(now.width);
                if (back !== null) y = back;
                if (held.latest()) y = now.end + grown;
                return [y, now.end + grown, last, turned, before, start];
            };";
        let mut inputs = Vec::new();
        for route in [
            &["tall", "low"][..],
            &["low", "tall"],
            &["tall", "low", "tall"],
            &["low", "tall", "low"],
        ] {
            for up in [0, 20, 100, 600, 1500] {
                for by in [json!(0), json!(-30), json!(30), json!("near"), json!(9000)] {
                    for grows in [false, true] {
                        inputs.push(json!([route, up, by, grows]));
                    }
                }
            }
        }
        let results = run_press(&format!(
            "(() => {{ {screen} return {}.map((input) => run(...input)); }})()",
            Value::from(inputs.clone())
        ));
        for (input, result) in inputs.iter().zip(results.as_array().unwrap()) {
            let [end, bottom, last, turned, before, start] =
                [0, 1, 2, 3, 4, 5].map(|at| result[at].as_i64().unwrap());
            let name = format!("{input}: {result}");
            let back = input[0].as_array().unwrap().len() == 3;
            if last == turned {
                // 動かさなければ、始める前に一番下を見ていたかで決める。戻したら、始める前の場所。
                let stays = if back { start } else { last };
                let follows = input[1].as_i64().unwrap() <= 40;
                assert_eq!(end, if follows { bottom } else { stays }, "{name}");
            } else if input[2] == json!(9000) || before - last <= 40 {
                assert_eq!(end, bottom, "底まで動かした人は追う: {name}");
            } else {
                assert_eq!(
                    end, last,
                    "一番下より上で止めた人は、動かした先のまま: {name}"
                );
            }
        }
    }

    #[test]
    fn 字を選ぶ間に底へ着いてから回したら_着いた覚えを消し_畳まない画面で測り直す() {
        // 底に着いてから回し（turn）、底まで行かずに少しだけ下へ動かす。回さなければ追い、回したら追わない。
        let latest = |turn: bool| {
            run_press(&format!(
                "(() => {{ const held = Press.holding(); held.fold({{ y: 4700, max: 5000, width: 700 }}, 4879);
                    held.moved({{ y: 4700, max: 4879 }}, {{ y: 4879, max: 4879 }});
                    held.resized(7000); if ({turn}) held.turned(1000);
                    held.moved({{ y: 6000, max: 7000 }}, {{ y: 6030, max: 7000 }}); return held.latest(); }})()"
            ))
        };
        assert_eq!(latest(false), json!(true));
        assert_eq!(latest(true), json!(false));
        // 画面の側の測り方を、画面のまね（畳むと 121 短い）で動かす。畳まずに測り、終わったら畳んだ形に戻す。
        let body = APP_JS
            .split_once("function unfoldedLeft() {")
            .unwrap()
            .1
            .split_once("\n  }")
            .unwrap()
            .0;
        let measured = run_js(format!(
            "const names = new Set(['choosing']);
            const shell = {{ form: {{ classList: {{ add: (name) => names.add(name), remove: (name) => names.delete(name) }} }} }};
            const window = {{ scrollY: 4800 }};
            const pageEnd = () => (names.has('choosing') ? 4879 : 5000);
            const unfoldedLeft = () => {{ {body} }};
            JSON.stringify([unfoldedLeft(), names.has('choosing')])"
        ));
        assert_eq!(measured, json!([200, true]));
    }

    #[test]
    fn 引用する発言が無くなっていたら_前の誤りを消してから知らせる() {
        // 誤りが出ている間は知らせが隠れるので、消さないと、引用できなかったことが伝わらない。
        assert!(
            APP_JS.contains(
                "refusals.delete(key);\n      notices.set(key, M.quote_missing);\n      return drawComposer();"
            )
        );
    }

    #[test]
    fn スマホの投稿に付いたファイルは_画像を拡大し_動画を再生し_開けない物は理由を出す() {
        assert_eq!(
            run_scene("post_files"),
            json!({
                "rows": [1, ["b.mp4", "c.md", "d.md"]],
                "picture": [true, [["channel:c1", "/x/a.png"]]],
                "video": [true, [["channel:c1", "/x/b.mp4"]]],
                "missing": ["#a=channel%3Ac1&f=%2Fx%2Fd.md", "/x/d.md"],
                "reason": true,
            })
        );
    }

    #[test]
    fn スマホの画像は_中身が変わったら覚えた物を使わず読み直す() {
        assert_eq!(
            run_scene("picture_versions"),
            json!([
                ["data:image/png;base64,AAAA", false, 1],
                ["", false, 1],
                ["data:image/png;base64,BBBB", false, 2],
                ["", true, 3],
                ["", false, 3],
            ])
        );
    }

    #[test]
    fn スマホの動画は_押すまで頼まず_途切れたら続きから開き直し_閉じたら読み込みをやめる() {
        let asked = json!(["a1", "/x/a.mp4"]);
        assert_eq!(
            run_scene("video"),
            json!({
                "quiet": [[], [], []],
                "asked": [[asked], "", "none", true, "#a=a1"],
                "playing": ["/media/m1", ["play", "play", "play", "pause", "load"]],
                "touched": [0, 0, 1, 2, [false, false]],
                "paused": ["/media/p1", 3, true],
                "offline": [true, true, 3],
                "joined": ["/media/p2", 4, true, false],
                "again": ["/media/m2", 5],
                "failed": ["この端末では再生できない動画です。", true, 5, ["m1", "p0", "p2", "m2"]],
                "late": [false, "", ["m1", "p0", "p2", "m2", "m3"]],
                "closed": ["", ["play", "pause", "load"], ["m1", "p0", "p2", "m2", "m3", "m4"]],
                "file": [false, "#a=a1&f=%2Fx%2Fb.txt"],
            })
        );
    }

    #[test]
    fn スマホの動画は_再生を拒否されても_再生できない形式なら_2_回で開き直しをやめる() {
        assert_eq!(
            run_scene("video_refused"),
            json!([2, 2, "この端末では再生できない動画です。", []])
        );
    }

    /// 動画を 1 つ開いたスマホ。`movie` は作業フォルダの `a.mp4` の中身。
    struct Watcher {
        base: String,
        auth: RemoteAuth,
        token: String,
        stream: WsStream,
        dir: tempfile::TempDir,
        media: Arc<crate::remote_media::Media>,
        _app: crate::remote_app::AppSide,
    }

    /// 中身の無い 5 GB の動画（ディスクは使わない）。
    const HUGE: u64 = 5 * 1024 * 1024 * 1024;

    impl Watcher {
        async fn start(movie: &[u8]) -> Self {
            let media = Arc::new(crate::remote_media::Media::default());
            Self::start_with(movie, RemoteAuth::memory(), media).await
        }

        /// 5 GB の動画を持つ待ち受け。受け取りが進まなければ `stall` で送るのをやめる。
        async fn huge(auth: RemoteAuth, stall: Duration) -> Self {
            let look = Duration::from_millis(20);
            let media = Arc::new(crate::remote_media::Media::timed(stall, look));
            let watcher = Self::start_with(b"", auth, media).await;
            watcher.fill();
            watcher
        }

        fn fill(&self) {
            let path = self.dir.path().join("a.mp4");
            std::fs::write(&path, b"\0\0\0\x10ftypisom\0\0\0\0").unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_len(HUGE).unwrap();
        }

        async fn start_with(
            movie: &[u8],
            auth: RemoteAuth,
            media: Arc<crate::remote_media::Media>,
        ) -> Self {
            let app = crate::remote_app::AppSide::default();
            let watchers = Watchers {
                media: media.clone(),
                ..Default::default()
            };
            let base = serve_watching(auth.clone(), app.link(), None, watchers).await;
            Self::connect(base, app, auth, media, movie).await
        }

        async fn connect(
            base: String,
            app: crate::remote_app::AppSide,
            auth: RemoteAuth,
            media: Arc<crate::remote_media::Media>,
            movie: &[u8],
        ) -> Self {
            use futures_util::SinkExt;
            use tokio_tungstenite::tungstenite::Message as Ws;
            let rp = rp();
            let mut phone = Phone::new();
            phone.pair(&auth, &rp);
            let token = phone.login(&auth, &rp).unwrap().token;
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("a.mp4"), movie).unwrap();
            app.publish(Snapshot {
                list: Arc::from(r#"{"channels":[]}"#),
                workspaces: [(
                    "a1".to_owned(),
                    crate::remote_contents::Workspace::at(dir.path()),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            });
            let challenge = auth.lock().challenge(Purpose::Ticket);
            let ticket = auth
                .lock()
                .ticket(&token, &challenge, &phone.binding_sign(&challenge))
                .unwrap();
            let cookie = format!("{SESSION_COOKIE}={token}");
            let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
                .await
                .unwrap();
            let hello = json!({ "type": "hello", "ticket": ticket }).to_string();
            stream.send(Ws::text(hello)).await.unwrap();
            assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
            Self {
                base,
                auth,
                token,
                stream,
                dir,
                media,
                _app: app,
            }
        }

        async fn call(&mut self, kind: &str, more: Value) -> Value {
            use futures_util::SinkExt;
            use tokio_tungstenite::tungstenite::Message as Ws;
            let mut message = json!({ "type": "call", "id": 1, "kind": kind, "agent": "a1" });
            for (key, value) in more.as_object().unwrap() {
                message[key] = value.clone();
            }
            let message = Ws::text(message.to_string());
            self.stream.send(message).await.unwrap();
            next_text(&mut self.stream).await.unwrap()
        }

        async fn open(&mut self) -> String {
            let reply = self.call("media_open", json!({ "path": "a.mp4" })).await;
            reply["value"]["url"].as_str().unwrap().to_owned()
        }

        fn get(&self, client: &reqwest::Client, url: &str, token: &str) -> reqwest::RequestBuilder {
            client
                .get(format!("{}{url}", self.base))
                .header(header::HOST, "mac.example.ts.net")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={token}"))
        }

        /// 動画を開いて全体を頼み、受け取らないままにする。
        async fn play(&mut self) -> (String, reqwest::Response) {
            let url = self.open().await;
            let token = self.token.clone();
            let response = self.get(&client(), &url, &token).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(self.media.counts(), (1, 1));
            (url, response)
        }

        /// 受け取らなくても、動画が閉じられ、送るのをやめるまで待つ。
        async fn all_closed(&self) {
            until(|| self.media.counts() == (0, 0)).await;
        }
    }

    /// 残りを受け取り、最後まで届いたかと、受け取った量を返す。
    async fn rest(mut response: reqwest::Response) -> (bool, u64) {
        let mut got = 0;
        loop {
            match response.chunk().await {
                Ok(Some(part)) => got += part.len() as u64,
                Ok(None) => return (true, got),
                Err(_) => return (false, got),
            }
        }
    }

    #[tokio::test]
    async fn スマホの動画は頼まれた範囲だけを送り_キャッシュさせず_中身の種類は_mac_が決める() {
        let body: Vec<u8> = (0..700_000u32).map(|n| (n % 251) as u8).collect();
        let movie = crate::remote_media::tests::movie(b"isom", &body);
        let size = movie.len();
        let mut watcher = Watcher::start(&movie).await;
        let read = watcher.call("read_file", json!({ "path": "a.mp4" })).await;
        assert_eq!(read["value"]["kind"], "video");
        assert!(read["value"]["data"].is_null());
        let url = watcher.open().await;
        let client = client();
        let whole = watcher.get(&client, &url, &watcher.token);
        let whole = whole.send().await.unwrap();
        assert_eq!(whole.status(), StatusCode::OK);
        for (name, value) in [
            ("content-type", "video/mp4"),
            ("accept-ranges", "bytes"),
            ("cache-control", "no-store"),
            ("x-content-type-options", "nosniff"),
            ("cross-origin-resource-policy", "same-origin"),
            ("content-security-policy", BASE_CSP),
        ] {
            assert_eq!(whole.headers()[name], value);
        }
        assert_eq!(whole.headers()["content-length"], size.to_string().as_str());
        let tag = whole.headers()["etag"].clone();
        assert!(whole.bytes().await.unwrap() == movie);
        // HEAD はヘッダーだけを返し、送る数に数えない
        let head = client
            .head(format!("{}{url}", watcher.base))
            .header(header::HOST, "mac.example.ts.net")
            .header(
                header::COOKIE,
                format!("{SESSION_COOKIE}={}", watcher.token),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(head.headers()["content-length"], size.to_string().as_str());
        assert_eq!(head.headers()["content-type"], "video/mp4");
        assert!(head.bytes().await.unwrap().is_empty());
        let last = size - 1;
        for (range, from, to) in [
            ("bytes=0-1".to_owned(), 0, 1),
            // 1 回に読む量をまたぐ
            ("bytes=100-600000".to_owned(), 100, 600_000),
            (format!("bytes={}-", size - 5), size - 5, last),
            ("bytes=-7".to_owned(), size - 7, last),
        ] {
            let part = watcher
                .get(&client, &url, &watcher.token)
                .header(header::RANGE, &range)
                .header(header::IF_RANGE, tag.clone())
                .header("sec-fetch-dest", "video")
                .send()
                .await
                .unwrap();
            assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT, "{range}");
            assert_eq!(
                part.headers()["content-range"],
                format!("bytes {from}-{to}/{size}").as_str()
            );
            assert!(part.bytes().await.unwrap() == movie[from..=to], "{range}");
        }
        let status = async |range: String, known: &str| {
            let part = watcher
                .get(&client, &url, &watcher.token)
                .header(header::RANGE, range)
                .header(header::IF_RANGE, known)
                .send()
                .await
                .unwrap();
            let shown = part.headers().get("content-range").cloned();
            (part.status(), shown)
        };
        let (outside, shown) = status(format!("bytes={size}-"), tag.to_str().unwrap()).await;
        assert_eq!(outside, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(shown.unwrap(), format!("bytes */{size}").as_str());
        // 前に読んだ物と違うなら、範囲でなく全体を送る
        let (other, _) = status("bytes=0-1".to_owned(), "\"other\"").await;
        assert_eq!(other, StatusCode::OK);
    }

    #[tokio::test]
    async fn スマホの動画は_開いたセッションの_cookie_と_id_の両方が無ければ読めない() {
        let movie = crate::remote_media::tests::movie(b"isom", b"body");
        let mut watcher = Watcher::start(&movie).await;
        std::fs::write(watcher.dir.path().join("page.mp4"), "<html></html>").unwrap();
        for (path, error) in [
            ("page.mp4", "wrong_kind"),
            ("../a.mp4", "outside"),
            ("none.mp4", "not_found"),
        ] {
            let refused = watcher.call("media_open", json!({ "path": path })).await;
            assert_eq!(refused["error"], error, "{path}");
        }
        let url = watcher.open().await;
        let client = client();
        let status = async |watcher: &Watcher, url: &str, token: &str| {
            let response = watcher.get(&client, url, token).send().await.unwrap();
            response.status()
        };
        let token = watcher.token.clone();
        assert_eq!(status(&watcher, &url, &token).await, StatusCode::OK);
        // 別にログインした端末・でたらめな Cookie・でたらめな ID・パスを付けた物
        let rp = rp();
        let mut other = Phone::new();
        other.pair(&watcher.auth, &rp);
        let other = other.login(&watcher.auth, &rp).unwrap().token;
        for (url, token) in [
            (url.as_str(), other.as_str()),
            (url.as_str(), "x"),
            ("/media/x", token.as_str()),
            ("/media/a.mp4", token.as_str()),
            ("/media/..%2Fa.mp4", token.as_str()),
        ] {
            assert_eq!(
                status(&watcher, url, token).await,
                StatusCode::NOT_FOUND,
                "{url}"
            );
        }
        // ページとして開かせない
        let page = watcher
            .get(&client, &url, &token)
            .header("sec-fetch-dest", "document");
        assert_eq!(page.send().await.unwrap().status(), StatusCode::NOT_FOUND);
        let app = watcher.get(&client, "/app/", &token).send().await.unwrap();
        let csp = app.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("media-src https://mac.example.ts.net/media/;"));
        assert!(csp.starts_with("default-src 'none';"));
        // 閉じた・ログアウトした
        let id = url.rsplit('/').next().unwrap().to_owned();
        watcher.call("media_close", json!({ "media": id })).await;
        assert_eq!(status(&watcher, &url, &token).await, StatusCode::NOT_FOUND);
        let url = watcher.open().await;
        assert_eq!(status(&watcher, &url, &token).await, StatusCode::OK);
        watcher.auth.lock().logout(&token);
        assert_eq!(status(&watcher, &url, &token).await, StatusCode::NOT_FOUND);
        // 読ませてよい所は、ログインしたあとの画面から、動画の URL だけ
        assert!(!LOGIN_CSP.contains("media-src") && !BASE_CSP.contains("media-src"));
    }

    #[tokio::test]
    async fn スマホの大きな動画は_受け取った分だけ読み_同時に送る数を限る() {
        let mut watcher = Watcher::huge(RemoteAuth::memory(), Duration::from_secs(600)).await;
        let url = watcher.open().await;
        let token = watcher.token.clone();
        let client = client();
        let tail = watcher.get(&client, &url, &token);
        let tail = tail.header(header::RANGE, "bytes=-9").send().await.unwrap();
        assert_eq!(tail.bytes().await.unwrap().len(), 9);
        until(|| watcher.media.counts() == (1, 0)).await;
        // 受け取らないまま上限まで並べると、次は断る
        let mut held = Vec::new();
        let busy = loop {
            let response = watcher.get(&client, &url, &token).send().await.unwrap();
            if response.status() != StatusCode::OK {
                break response.status();
            }
            held.push(response);
            assert!(held.len() < 100);
        };
        assert_eq!(busy, StatusCode::SERVICE_UNAVAILABLE);
        // スマホがやめれば止まり、数が空く
        drop(held);
        until(|| watcher.media.counts() == (1, 0)).await;
    }

    #[tokio::test]
    async fn スマホの動画は_受け取りが進まなければ送るのをやめ_続きから読み直せる() {
        let mut watcher = Watcher::huge(RemoteAuth::memory(), Duration::from_millis(300)).await;
        let (url, response) = watcher.play().await;
        // 動画は開いたまま、送る数だけが空く
        until(|| watcher.media.counts() == (1, 0)).await;
        let (whole, got) = rest(response).await;
        assert!(!whole && got < HUGE / 4, "{got}");
        let token = watcher.token.clone();
        let next = watcher
            .get(&client(), &url, &token)
            .header(header::RANGE, format!("bytes={got}-{}", got + 9));
        let next = next.send().await.unwrap();
        assert_eq!(next.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(next.bytes().await.unwrap().len(), 10);
    }

    #[tokio::test]
    async fn スマホの動画は_ログアウトと登録の解除で_受け取りが止まっていてもすぐ閉じる() {
        let ways: [fn(&Watcher); 2] = [
            |watcher| watcher.auth.lock().logout(&watcher.token),
            |watcher| {
                let mut auth = watcher.auth.lock();
                let session = auth.session(&watcher.token, false).unwrap();
                let device = auth.session_device(&session).unwrap();
                auth.remove_device(&device);
            },
        ];
        for end in ways {
            let mut watcher = Watcher::huge(RemoteAuth::memory(), Duration::from_secs(600)).await;
            let (url, response) = watcher.play().await;
            end(&watcher);
            watcher.all_closed().await;
            let (whole, got) = rest(response).await;
            assert!(!whole && got < HUGE / 4, "{got}");
            let token = watcher.token.clone();
            let again = watcher.get(&client(), &url, &token).send().await.unwrap();
            assert_eq!(again.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn スマホの動画は_使わない時間と最長の時間が過ぎたら閉じ_再生中でも延びない() {
        use crate::remote_auth::{IDLE_MS, SESSION_MS};
        use std::sync::atomic::AtomicI64;
        static NOW: AtomicI64 = AtomicI64::new(1_800_000_000_000);
        let auth = || RemoteAuth::memory_at(|| NOW.load(Ordering::SeqCst));
        let pass = |ms: i64| NOW.fetch_add(ms, Ordering::SeqCst);
        let stall = Duration::from_secs(600);

        // 読み込みを続けても、使わない時間は数え直さない
        let mut watcher = Watcher::huge(auth(), stall).await;
        let (url, response) = watcher.play().await;
        let token = watcher.token.clone();
        pass(IDLE_MS - 1000);
        let part = watcher
            .get(&client(), &url, &token)
            .header(header::RANGE, "bytes=0-1");
        let part = part.send().await.unwrap();
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        pass(1000);
        watcher.all_closed().await;
        assert!(!rest(response).await.0);
        let after = watcher.get(&client(), &url, &token).send().await.unwrap();
        assert_eq!(after.status(), StatusCode::NOT_FOUND);

        // 操作を続けても、最長の時間で閉じる
        let mut watcher = Watcher::huge(auth(), stall).await;
        let (_, _response) = watcher.play().await;
        let step = IDLE_MS - 1000;
        for _ in 0..SESSION_MS / step {
            pass(step);
            let kept = watcher.auth.lock().session(&watcher.token, true);
            assert!(kept.is_some());
        }
        assert_eq!(watcher.media.counts().0, 1);
        pass(step);
        watcher.all_closed().await;
    }

    #[tokio::test]
    async fn リモート操作をオフにしたら_送っている動画も止め_もう開かせない() {
        let (auth, app) = (RemoteAuth::memory(), crate::remote_app::AppSide::default());
        let server = start(
            &tokio::runtime::Handle::current(),
            auth.clone(),
            rp(),
            0,
            app.link(),
            |key| key.to_owned(),
            None,
        );
        until(|| matches!(server.status(), ServerStatus::Listening(_))).await;
        let ServerStatus::Listening(port) = server.status() else {
            panic!("待ち受けていない");
        };
        let base = format!("http://127.0.0.1:{port}");
        let media = server.media.clone();
        let mut watcher = Watcher::connect(base, app, auth, media, b"").await;
        watcher.fill();
        let (_, response) = watcher.play().await;
        drop(server);
        watcher.all_closed().await;
        let (whole, got) = rest(response).await;
        assert!(!whole && got < HUGE / 4, "{got}");
    }

    /// 画像の拡大の計算（`zoom.js`）を動かし、式の値を JSON で返します。画面は 400×800、画像は 1600×800（画面では 400×200）です。
    fn run_zoom(expression: &str) -> Value {
        run_js(format!(
            "{}
             const image = {{ width: 1600, height: 800 }}; const view = {{ width: 400, height: 800 }};
             const size = Zoom.fit(image, view); const limit = Zoom.most(image, size, 1);
             const at = (s, x, y) => ({{ s, x, y }});
             JSON.stringify({expression})",
            include_str!("../assets/remote/zoom.js")
        ))
    }

    #[test]
    fn スマホの画像は画面に収め_小さい画像は引き伸ばさず_細かい画像ほど大きく拡大できる() {
        assert_eq!(
            run_zoom(
                "[size, Zoom.fit({ width: 40, height: 30 }, view), limit,
                  Zoom.most({ width: 8000, height: 4000 }, size, 2), Zoom.most(image, size, 3)]"
            ),
            json!([{ "width": 400, "height": 200 }, { "width": 40, "height": 30 }, 4, 10, 4])
        );
    }

    #[test]
    fn スマホの画像の拡大は_指の下の所を動かさず_上限と画面の端に収める() {
        // 指の中心（100, 50）の下にあった所は、拡大しても指の中心（120, 40）に付いてくる
        assert_eq!(
            run_zoom(
                "Zoom.pinched(at(1, 0, 0), { x: 100, y: 50, gap: 100 }, { x: 120, y: 40, gap: 200 }, limit)"
            ),
            json!({ "s": 2, "x": -80, "y": -60 })
        );
        // 縮めすぎと拡大しすぎは重くなり、離すと収まる。上限へ戻すときも、中心にした所は動かさない
        assert_eq!(
            run_zoom(
                "[Zoom.pinched(at(1, 0, 0), { x: 0, y: 0, gap: 100 }, { x: 0, y: 0, gap: 50 }, limit).s > 0.5,
                  Zoom.pinched(at(1, 0, 0), { x: 0, y: 0, gap: 100 }, { x: 0, y: 0, gap: 800 }, limit).s < 8,
                  Zoom.settled(at(0.8, 9, 9), size, view, limit), Zoom.settled(at(8, -100, 0), size, view, limit, { x: 100, y: 0 })]"
            ),
            json!([true, true, { "s": 1, "x": 0, "y": 0 }, { "s": 4, "x": 0, "y": 0 }])
        );
        // ダブルタップは押した所を中心に拡大し、拡大中なら戻す。画面より低い画像は上下の真ん中のまま
        assert_eq!(
            run_zoom(
                "[Zoom.doubled(Zoom.WHOLE, { x: 100, y: 50 }, size, view, limit), Zoom.doubled(Zoom.WHOLE, { x: 200, y: 0 }, size, view, limit),
                  Zoom.doubled(at(1.2, 3, 0), { x: 0, y: 0 }, size, view, limit)]"
            ),
            json!([{ "s": 2.5, "x": -150, "y": 0 }, { "s": 2.5, "x": -300, "y": 0 }, { "s": 1, "x": 0, "y": 0 }])
        );
        // 動かせるのは画像がはみ出した分だけ。指で越えた分は重く、滑っても端で止まる
        assert_eq!(
            run_zoom(
                "[Zoom.inside(at(2, 500, 500), size, view), Zoom.dragged(at(2, 0, 0), { x: 300, y: 0 }, size, view).x < 300,
                  Zoom.glided(at(2, 0, 0), { x: -9, y: 0 }, size, view)]"
            ),
            json!([{ "s": 2, "x": 200, "y": 0 }, true, { "s": 2, "x": -200, "y": 0 }])
        );
    }

    #[test]
    fn スマホの画像の_1_本指の動きは_拡大中は移動_横は前後_下は閉じる() {
        assert_eq!(
            run_zoom(
                "[[2, 0, 90], [1, 50, 20], [1, 20, 50], [1, 20, -50]].map(([s, x, y]) => Zoom.meaning(at(s, 0, 0), { x, y }))"
            ),
            json!(["pan", "turn", "drop", "none"])
        );
        // 動かした長さか速さで移る。前後が無い・途中で戻す向きに払った・少しだけ動かしたときは移らない
        assert_eq!(
            run_zoom(
                "[[-120, 0], [120, 0], [-20, -1], [-60, 0], [-120, 1], [0, 0]].map(([x, speed]) => Zoom.turned(x, speed, 400, true, true))
                    .concat(Zoom.turned(120, 0, 400, false, true), Zoom.turned(-120, 0, 400, true, false))"
            ),
            json!([1, -1, 1, 0, 0, 0, 0, 0])
        );
        assert_eq!(
            run_zoom(
                "[[250, 0], [30, 1], [30, 0], [250, -1], [-250, 1]].map(([y, speed]) => Zoom.dropped(y, speed, 800))"
            ),
            json!([true, true, false, false, false])
        );
    }

    #[test]
    fn スマホで画像を開いて閉じても_書きかけと会話は動かず_開いている間の確認待ちが分かる() {
        let shut = json!([false, "#a=channel:c1", false, "書きかけ"]);
        let with = |more: Value| {
            let mut all = shut.as_array().unwrap().clone();
            all.extend(more.as_array().unwrap().clone());
            Value::Array(all)
        };
        assert_eq!(
            run_scene("picture"),
            json!({
                "opened": [true, "#a=channel:c1", true, "書きかけ", ["/x/1.png"], "1 / 2", "data:image/png;base64,AAAA"],
                "covered": [["channel:c1", true]],
                "waits": [false, true, true],
                "closed": with(json!([true, [["channel:c1", false]]])),
                "again": [true, "2 / 2"],
                "back": with(json!([true])),
                "dismissed": shut,
                "band": shut,
                "same": with(json!([0])),
                "moved": [false, "#a=a2", false, null],
                "home": [false, "#a=channel:c1", false, null],
                "asked": 0,
            })
        );
    }

    #[test]
    fn スマホで画像を開いたまま読み込み直したら_画像のための履歴を戻して会話を出す() {
        assert_eq!(
            run_scene("picture_reloaded"),
            json!([3, false, "#a=a1", false, true])
        );
    }

    #[test]
    fn スマホの_pdf_は全画面でもページを移れて_閉じたらそのページを出し_帯から会話へ戻れる() {
        assert_eq!(
            run_scene("picture_in_files"),
            json!({
                "pages": [[["a1", 1], ["a1", 2]], "2 / 3"],
                "left": [false, "#a=a1&f=a.pdf", "2 / 3", 1],
                "band": true,
                "talk": [false, "#a=a1", true],
            })
        );
    }

    #[test]
    fn スマホの画像は_横で前後へ移り_タップでバーを隠し_下へ引くと閉じる() {
        assert_eq!(
            run_scene("picture_by_finger"),
            json!([
                ["2 / 2", false],
                ["2 / 2", false],
                ["1 / 2", false],
                ["1 / 2", true],
                ["1 / 2", false],
                ["1 / 2", false],
                ["1 / 2", false],
                null
            ])
        );
    }

    /// 長押しの決まり（`press.js`）を動かし、式の値を JSON で返します。
    fn run_press(expression: &str) -> Value {
        run_js(format!(
            "{}\nJSON.stringify({expression})",
            include_str!("../assets/remote/press.js")
        ))
    }

    #[test]
    fn スマホの長押しは_指が動く_もう字を選んでいる_ボタンの上_マウスでは始まらない() {
        let begins = |change: &str| {
            run_press(&format!(
                "Press.begins({{ pointer: 'touch', primary: true, already: false, selecting: false, control: false, {change} }})"
            ))
        };
        assert_eq!(begins(""), json!(true));
        assert_eq!(begins("pointer: 'pen'"), json!(true));
        for change in [
            "pointer: 'mouse'",
            "primary: false",
            "already: true",
            "selecting: true",
            "control: true",
            "again: true",
        ] {
            assert_eq!(begins(change), json!(false), "{change}");
        }
        // 同じ所を続けて触った 2 回目（ダブルタップ）は、OS に任せる
        assert_eq!(
            run_press(
                "[[null, 0, 100], [{ x: 0, y: 0, at: 0 }, 5, 200], [{ x: 0, y: 0, at: 0 }, 5, 400], [{ x: 0, y: 0, at: 0 }, 40, 200]]
                    .map(([last, x, now]) => Press.again(last, { x, y: 0 }, now))"
            ),
            json!([false, true, false, false])
        );
        assert_eq!(
            run_press(
                "[[0, 0], [6, 8], [0, 11], [-11, 0]].map(([x, y]) => Press.moved({ x: 100, y: 100 }, { x: 100 + x, y: 100 + y }))"
            ),
            json!([false, false, true, true])
        );
        // OS が字を選び始める 500 ミリ秒より前に出す
        assert_eq!(run_press("Press.HOLD_MS < 500"), json!(true));
    }

    #[test]
    fn 指で使う端末では_字の選択をいつも止め_字を選ぶの間と読む所だけ戻す() {
        // 指を置いてから止めても iPhone の選択には間に合わないので、CSS で先に止めておく
        let touch = APP_CSS
            .split("@media (pointer: coarse) {")
            .nth(1)
            .unwrap()
            .split("\n}")
            .next()
            .unwrap();
        for rule in [
            "body.app { -webkit-user-select: none; user-select: none; -webkit-touch-callout: none; }",
            // 文を打つ欄まで止めると、iPhone では字を打てなくなることがある
            "body.app input, body.app textarea { -webkit-user-select: text; user-select: text;",
            "body.app.selecting .msg, body.app.selecting .msg .ask-body { -webkit-user-select: text;",
        ] {
            assert!(touch.contains(rule), "{rule}");
        }
        // 「字を選ぶ」の印は setPicking だけが替える（付いたままだと、長押しがまた OS の選択になる）
        assert!(APP_JS.contains("document.body.classList.toggle('selecting', on);"));
        assert_eq!(APP_JS.matches("setPicking(true)").count(), 1);
        assert_eq!(APP_JS.matches("setPicking(false)").count(), 2);
        assert_eq!(APP_JS.matches("picking = true;").count(), 0);
        // 投稿の一部に見える画像・引用・返信のまとめの上でも、長押しでメニューを出す
        assert!(APP_JS.contains("!pressed.matches('.picture, .zoomable, .quote-box, .replies')"));
        // タップのすぐ後の長押しを OS に任せるのは、選択を止めていない端末だけ
        assert!(APP_JS.contains("!byTouch.matches && Press.again("));
    }

    #[test]
    fn スマホの画面の位置は_回したときとキーボードの出入りでは人の操作とみなさず_触れている間は人の操作とみなす()
     {
        let shifted = |change: &str| {
            run_press(&format!(
                "Press.shifted({{ turned: false, resized: false, quiet: false, touching: false, since: 5000, {change} }})"
            ))
        };
        assert_eq!(shifted(""), json!(false));
        for change in [
            "turned: true",
            "turned: true, touching: true",
            "resized: true",
            "quiet: true",
        ] {
            assert_eq!(shifted(change), json!(true), "{change}");
        }
        // アドレス欄が、スクロールの最中や惰性の間に出入りした
        for change in ["resized: true, touching: true", "resized: true, since: 100"] {
            assert_eq!(shifted(change), json!(false), "{change}");
        }
    }

    #[test]
    fn スマホの長押しのメニューは_画面からはみ出さず_押した所に重ならない() {
        // 縦・横・横でキーボードを出している間（見えている範囲が下へずれている）
        for (left, top, width, height) in [(0, 0, 393, 740), (0, 0, 760, 330), (0, 120, 760, 160)] {
            for x in [4, width / 2, width - 4] {
                for y in [top + 50, top + height / 2, top + height - 10] {
                    let done = run_press(&format!(
                        "Press.placed({{ x: {x}, y: {y} }}, {{ width: 220, height: 140 }}, {{ left: {left}, top: {top}, width: {width}, height: {height} }})"
                    ));
                    let at = |key: &str| done[key].as_f64().unwrap();
                    let (l, t) = (at("left"), at("top"));
                    let place = format!("{width}x{height} ({x}, {y}): {done}");
                    assert!(l >= f64::from(left + 8), "{place}");
                    assert!(l + 220.0 <= f64::from(left + width - 8), "{place}");
                    assert!(t >= f64::from(top + 8), "{place}");
                    assert!(t + 140.0 <= f64::from(top + height - 8), "{place}");
                    let over = |low: f64, size: f64, at: i32| {
                        (low - 24.0..=low + size + 24.0).contains(&f64::from(at))
                    };
                    assert!(!(over(l, 220.0, x) && over(t, 140.0, y)), "{place}");
                }
            }
        }
    }

    #[test]
    fn スマホの行の操作のボタンは_上下のキーで端まで移る() {
        assert_eq!(
            run_press(
                "[['ArrowUp', 0], ['ArrowUp', 2], ['ArrowDown', 1], ['ArrowDown', 2], ['Home', 2], ['End', 0], ['Enter', 1]]
                    .map(([key, index]) => Press.step(key, index, 3))"
            ),
            json!([0, 1, 2, 2, 0, 2, null])
        );
    }

    /// 上のバーの決まり（`bar.js`）を動かし、式の値を JSON で返します。
    fn run_bar(expression: &str) -> Value {
        run_js(format!(
            "{}\nJSON.stringify({expression})",
            include_str!("../assets/remote/bar.js")
        ))
    }

    #[test]
    fn スマホの上のバーは_通知が使えないとき_幅が余っていてもベルをメニューに入れる() {
        let ids = "['files', 'changes', 'terminal', 'web', 'push']";
        for viewport in [320, 393, 760] {
            for state in ["denied", "unsupported"] {
                // 会話の画面（ほかのボタンもある）と、一覧やファイルの画面（ベルだけ）
                for shown in [ids, "['push']"] {
                    let done = run_bar(&format!(
                        "Bar.split({viewport} - 8, true, {shown}, '{state}')"
                    ));
                    let menu = done["menu"].as_array().unwrap();
                    assert_eq!(menu.last(), Some(&json!("push")), "{viewport} {state}");
                    assert!(!done["bar"].as_array().unwrap().contains(&json!("push")));
                }
            }
        }
        // 使えるとき・確かめている間は、入る幅ならバーに出す
        for state in ["on", "off", "busy"] {
            assert_eq!(
                run_bar(&format!("Bar.split(385, true, ['push'], '{state}')")),
                json!({ "bar": ["push"], "menu": [] })
            );
        }
        // ベルがメニューに回った分の場所は、ほかのボタンが使う
        assert_eq!(
            run_bar(&format!("Bar.split(422, true, {ids}, 'denied')")),
            json!({ "bar": ["files", "changes", "terminal", "web"], "menu": ["push"] })
        );
    }

    #[test]
    fn スマホの上のバーのメニューは_ログアウトを線で分け_消えた行のフォーカスを移さない() {
        assert_eq!(
            run_bar("[Bar.rows(['web', 'push']), Bar.rows([])]"),
            json!([
                ["web", "push", "me", "usage", "line", "logout"],
                ["me", "usage", "line", "logout"]
            ])
        );
        // 同じ行が残っていればそこに、消えたら「…」のボタンへ（ログアウトには移さない）
        assert_eq!(
            run_bar(
                "[Bar.focusAfter(Bar.rows(['web', 'push']), 'push'), Bar.focusAfter(Bar.rows(['push']), 'web'),
                  Bar.focusAfter(Bar.rows([]), 'push'), Bar.focusAfter(Bar.rows([]), 'logout')]"
            ),
            json!(["push", "more", "more", "logout"])
        );
        // 矢印は端でつながり、Home・End は端へ。ほかのキーでは動かない
        assert_eq!(
            run_bar(
                "[['ArrowDown', 0], ['ArrowDown', 2], ['ArrowUp', 0], ['ArrowUp', 2], ['Home', 2], ['End', 0], ['ArrowDown', -1], ['ArrowUp', -1], ['a', 0]]
                    .map(([key, index]) => Bar.step(key, index, 3))"
            ),
            json!([1, 0, 2, 1, 0, 2, 0, 2, null])
        );
    }

    /// 依頼を送る順の決まり（`outbox.js`）を動かし、`script`（関数の中身）が返した物を JSON で返します。
    fn run_outbox(script: &str) -> Value {
        // `ask(依頼, 経った秒, つながっているか, 添付を送り終えたか)` で、次にすることを聞く。押したのは時刻 1000 秒
        run_js(format!(
            "{}\nJSON.stringify((() => {{
                const T = 1000000;
                const ask = (r, sec, connected, uploaded = true) => Outbox.step(r, {{ now: T + sec * 1000, connected, uploaded }});
                const left = (r, sec) => Outbox.timeLeft(r, T + sec * 1000);
                const press = (connected) => Outbox.create('t1', '見て', T, connected);
                const cut = (r, sec) => Outbox.cut(r, T + sec * 1000);
                const join = (r, sec) => Outbox.joined(r, T + sec * 1000);
                {script}
            }})())",
            include_str!("../assets/remote/outbox.js")
        ))
    }

    #[test]
    fn スマホの依頼は_切れて_30_秒たったら_添付を送り終えても送らない() {
        // つながったまま押した依頼は、添付を送るのに何分かかっても送る
        assert_eq!(
            run_outbox(
                "const r = press(true); return [ask(r, 0, true, false), left(r, 0), ask(r, 300, true)];"
            ),
            json!(["wait", null, "send"])
        );
        // 切れている間に押した依頼は、30 秒までにつながれば送る（つながったあとは、添付を送るのに何分かかってもよい）
        assert_eq!(
            run_outbox(
                "const r = press(false);
                 const before = [ask(r, 0, false), left(r, 10)];
                 join(r, 29.9);
                 return [before, ask(r, 29.9, true, false), left(r, 29.9), ask(r, 300, true)];"
            ),
            json!([["wait", 20_000], "wait", null, "send"])
        );
        // 過ぎてからつながったら、添付を送り終えていても、そのあと何度切れてつながっても送らない
        assert_eq!(
            run_outbox(
                "const r = press(false); join(r, 30);
                 const late = [ask(r, 30, true, false), ask(r, 30, true), ask(r, 300, true)];
                 cut(r, 301); join(r, 302);
                 return [late, ask(r, 302, true)];"
            ),
            json!([["expire", "expire", "expire"], "expire"])
        );
        // 切れたままでも、30 秒の時点で入力欄へ戻す
        assert_eq!(
            run_outbox(
                "const r = press(false); return [left(r, 30), left(r, 99), ask(r, 30, false)];"
            ),
            json!([0, 0, "expire"])
        );
        // 大きな添付を 40 秒送ったところで 1 秒だけ切れても、続きから送って始まる（押した時刻からは数えない）
        assert_eq!(
            run_outbox(
                "const r = press(true);
                 const sending = ask(r, 40, true, false);
                 cut(r, 40); const down = [ask(r, 40.5, false, false), left(r, 40.5)];
                 join(r, 41);
                 return [sending, down, ask(r, 41, true, false), left(r, 41), ask(r, 70, true)];"
            ),
            json!(["wait", ["wait", 29_500], "wait", null, "send"])
        );
        // 切れたりつながったりをくり返しても、切れている間のどれもが 30 秒までなら送る
        assert_eq!(
            run_outbox(
                "const r = press(false); const seen = [];
                 for (let sec = 20; sec < 200; sec += 40) {
                     join(r, sec); seen.push(ask(r, sec, true, false));
                     cut(r, sec + 20); seen.push(ask(r, sec + 39, false, false));
                 }
                 join(r, 220);
                 return [seen.every((next) => next === 'wait'), seen.length, ask(r, 220, true)];"
            ),
            json!([true, 10, "send"])
        );
        // くり返しの途中で 30 秒切れたら、そこで戻す。切れた知らせが重なっても、数え始めは変わらない
        assert_eq!(
            run_outbox(
                "const r = press(true); cut(r, 10); join(r, 35); cut(r, 50); cut(r, 60);
                 return [left(r, 60), ask(r, 79, false), ask(r, 80, false)];"
            ),
            json!([20_000, "wait", "expire"])
        );
    }

    #[test]
    fn スマホが送りかけた依頼は_必ず受け取っていたかを聞いてから_新しい印で送り直す() {
        // 送りかけて切れたら、時間では終わらず、つながったら（すぐでも、何分たっていても）聞くだけにする
        assert_eq!(
            run_outbox(
                "const r = press(true); Outbox.transmitted(r, T);
                 const flying = [ask(r, 99, true), Outbox.release(r, T), Outbox.phase(r, true)];
                 cut(r, 0);
                 return [flying, ask(r, 1, false), ask(r, 99, false), left(r, 99), ask(r, 1, true), ask(r, 99, true)];"
            ),
            json!([["wait", null, "replying"], "wait", "wait", null, "ask", "ask"])
        );
        // 聞いている途中でまた切れても、もう一度聞く。受け取っていなければ、新しい印で、古さを見てから送る
        assert_eq!(
            run_outbox(
                "const r = press(true); Outbox.transmitted(r, T); cut(r, 1); join(r, 3); Outbox.transmitted(r, T); cut(r, 4); join(r, 5);
                 const again = ask(r, 5, true);
                 Outbox.transmitted(r, T); Outbox.unknown(r, 't2');
                 return [again, r.token, r.text, ask(r, 6, true), left(r, 6)];"
            ),
            json!(["ask", "t2", "見て", "send", null])
        );
        // 30 秒を過ぎてからつながったら、聞くだけは聞き、受け取っていなければ送らない
        assert_eq!(
            run_outbox(
                "const r = press(true); Outbox.transmitted(r, T); cut(r, 1); join(r, 31);
                 const first = ask(r, 31, true);
                 Outbox.transmitted(r, T); Outbox.unknown(r, 't2');
                 return [first, ask(r, 31, true)];"
            ),
            json!(["ask", "expire"])
        );
        // 人がやめられるか: まだ送っていなければそのまま、送りかけなら断ってから
        assert_eq!(
            run_outbox(
                "const r = press(false); const before = [Outbox.release(r, T), Outbox.phase(r, false), Outbox.phase(r, true)];
                 Outbox.transmitted(r, T); cut(r, 1);
                 return [before, Outbox.release(r, T), Outbox.phase(r, false)];"
            ),
            json!([["cancel", "waiting", "uploading"], "let_go", "checking"])
        );
        // 画面のスクリプトの、依頼を送る道は 1 つだけで、その前に必ず順の決まりを聞く
        let app = include_str!("../assets/remote/app.js");
        assert_eq!(app.matches("call('send'").count(), 1);
        assert_eq!(app.matches("transmitRequest(").count(), 2, "定義と、呼ぶ所");
        assert_eq!(app.matches("Outbox.step(").count(), 1);
    }

    #[test]
    fn スマホの画面の文言とアイコンは揃っていて_スクリプトが使う名前はどれもある() {
        for (lang, json) in [
            ("ja", include_str!("../assets/locales/ja.json")),
            ("en", include_str!("../assets/locales/en.json")),
        ] {
            let texts: Value = serde_json::from_str(json).unwrap();
            for key in APP_SHARED_KEYS {
                assert!(
                    texts[key].as_str().is_some_and(|text| !text.is_empty()),
                    "{lang} に {key} が無い"
                );
            }
            for key in APP_MESSAGE_KEYS {
                let key = format!("remote_app_{key}");
                assert!(
                    texts[&key].as_str().is_some_and(|text| !text.is_empty()),
                    "{lang} に {key} が無い"
                );
            }
        }
        // スクリプトが引く文言（`M.名前`）とアイコン（`icon('名前')`）は、渡している物の中にある
        let words = |prefix: &str| -> Vec<String> {
            APP_JS
                .split(prefix)
                .skip(1)
                .map(|rest| {
                    rest.chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect()
                })
                .filter(|word: &String| !word.is_empty())
                .collect()
        };
        for word in words("M.") {
            assert!(
                APP_MESSAGE_KEYS.contains(&word.as_str())
                    || APP_SHARED_KEYS.contains(&word.as_str()),
                "文言 {word} を渡していない"
            );
        }
        let icons = app_icons();
        let used =
            regex::Regex::new(r"icon\('([a-z_]+)'\)|iconButton\('[^']*', '([a-z_]+)'").unwrap();
        let names: Vec<&str> = used
            .captures_iter(APP_JS)
            .filter_map(|caps| caps.get(1).or(caps.get(2)))
            .map(|name| name.as_str())
            .collect();
        assert!(names.len() >= 6, "{names:?}");
        for name in names {
            assert!(
                icons["paths"][name].is_string(),
                "アイコン {name} を渡していない"
            );
        }
        // 頼みが失敗した理由は、どれも文言がある（`M[`error_${id}`]` で引く）
        for failure in crate::remote_contents::Failure::ALL {
            let key = format!("error_{}", failure.id());
            assert!(APP_MESSAGE_KEYS.contains(&key.as_str()), "{key} が無い");
        }
        assert!(APP_MESSAGE_KEYS.contains(&"error_offline"));
        // ページにアイコンのデータが入り、`</script>` を閉じさせない
        let html = app_html(&|key| format!("<{key}>"));
        assert!(html.contains(r#"<script type="application/json" id="icons">{"paths":"#));
        assert!(!html.contains("<path"));
    }

    #[tokio::test]
    async fn プッシュ通知の頼みは鍵を返し_購読をつないだ端末にだけ置き外す() {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as Ws;
        let auth = RemoteAuth::memory();
        let app = crate::remote_app::AppSide::default();
        let base = serve_with(auth.clone(), app.link()).await;
        let rp = rp();
        let mut phone = Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let cookie = format!("{SESSION_COOKIE}={token}");
        app.publish(Snapshot {
            list: Arc::from(r#"{"channels":[]}"#),
            ..Default::default()
        });
        let challenge = auth.lock().challenge(Purpose::Ticket);
        let ticket = auth
            .lock()
            .ticket(&token, &challenge, &phone.binding_sign(&challenge))
            .unwrap();
        let mut stream = ws_connect(&base, Some(&cookie), Some("https://mac.example.ts.net"))
            .await
            .unwrap();
        stream
            .send(Ws::text(
                json!({ "type": "hello", "ticket": ticket }).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(next_text(&mut stream).await.unwrap()["type"], "list");
        let mut ask = async |message: Value| {
            stream.send(Ws::text(message.to_string())).await.unwrap();
            next_text(&mut stream).await.unwrap()
        };
        // 送り主の公開鍵（テストではキーチェーンに触らず、メモリに置いた鍵）
        let key = ask(json!({ "type": "call", "id": 1, "kind": "push_key" })).await;
        assert_eq!(
            key["value"],
            json!(crate::remote_push::vapid_key(|| ()).unwrap().public_key())
        );
        let subscription =
            crate::remote_push::test_subscription_json("https://web.push.apple.com/abc");
        let kept = ask(json!({
            "type": "call", "id": 2, "kind": "push_subscribe", "subscription": subscription,
        }))
        .await;
        assert_eq!(kept["value"], json!(true));
        let device = auth.lock().devices()[0].id.clone();
        let stored = auth.lock().push_subscriptions();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, device);
        assert_eq!(stored[0].1.to_json(), subscription);
        // Apple の下でない送り先（Mac から任意の URL へ送らせない）は断る
        let mut bad = subscription.clone();
        bad["endpoint"] = json!("https://example.com/x");
        let refused =
            ask(json!({ "type": "call", "id": 3, "kind": "push_subscribe", "subscription": bad }))
                .await;
        assert_eq!(refused["ok"], json!(true));
        assert_eq!(refused["value"], json!(false));
        assert_eq!(auth.lock().push_subscriptions().len(), 1);
        let removed = ask(json!({ "type": "call", "id": 4, "kind": "push_unsubscribe" })).await;
        assert_eq!(removed["value"], json!(true));
        assert!(auth.lock().push_subscriptions().is_empty());
        let again = ask(json!({ "type": "call", "id": 5, "kind": "push_unsubscribe" })).await;
        assert_eq!(again["value"], json!(false));
        // 開いている会話と、画面が前に出ているかを控える（その会話の知らせは、この端末へ送らない）
        let viewing = app.link().viewing;
        let mut settle = async |message: Value, id: u64| {
            stream.send(Ws::text(message.to_string())).await.unwrap();
            // 伝文は受けた順に扱うので、あとの頼みの返事が来れば、前の伝文は済んでいる
            let call = json!({ "type": "call", "id": id, "kind": "push_key" });
            stream.send(Ws::text(call.to_string())).await.unwrap();
            while next_text(&mut stream).await.unwrap()["id"] != json!(id) {}
        };
        settle(json!({ "type": "open", "agent": "a1" }), 6).await;
        assert_eq!(viewing.devices_on("a1"), [device.clone()].into());
        assert!(viewing.devices_on("a2").is_empty());
        settle(json!({ "type": "visible", "visible": false }), 7).await;
        assert!(viewing.devices_on("a1").is_empty());
        settle(json!({ "type": "visible", "visible": true }), 8).await;
        assert_eq!(viewing.devices_on("a1"), [device.clone()].into());
        // 真偽でない値・欄が無いときは、見ていないとみなす
        settle(json!({ "type": "visible", "visible": "true" }), 9).await;
        assert!(viewing.devices_on("a1").is_empty());
        settle(json!({ "type": "visible", "visible": true }), 10).await;
        settle(json!({ "type": "visible" }), 11).await;
        assert!(viewing.devices_on("a1").is_empty());
        settle(json!({ "type": "visible", "visible": true }), 12).await;
        assert_eq!(viewing.devices_on("a1"), [device.clone()].into());
        // 会話のファイルなどの画面を出している間は、会話を開いたままでも見ていない
        let panel = |panel: bool| json!({ "type": "open", "agent": "a1", "panel": panel });
        settle(panel(true), 13).await;
        assert!(viewing.devices_on("a1").is_empty());
        assert!(viewing.opened().contains("a1"));
        settle(panel(false), 14).await;
        assert_eq!(viewing.devices_on("a1"), [device.clone()].into());
        // 切れたら控えも消す
        drop(stream);
        for _ in crate::test_wait::tries() {
            if viewing.devices_on("a1").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(viewing.devices_on("a1").is_empty());
    }

    #[tokio::test]
    async fn 応答の無い接続は_会話を見ていないとみなしてから切り_応答のある接続は残す() {
        let (pulse, clock) = by_hand();
        let (app, mut stream) = opened_with(pulse).await;
        let viewing = app.link().viewing;
        // 会話を開いた返事が先に届く
        while next_text(&mut stream).await.unwrap()["type"] != "conversation" {}
        // 読んでいる間は、ping に自動で応答する。画面のスクリプトには `beat` が届く
        for _ in 0..12 {
            let marks = clock.marks();
            while clock.marks() == marks {
                let message = next_text(&mut stream).await;
                assert_eq!(message, Some(json!({ "type": "beat" })));
            }
            clock.advance(Duration::from_secs(20));
        }
        assert_eq!(viewing.devices_on("a1").len(), 1);
        // 読むのをやめると応答も返らない。先に見ていないとみなし、そのあとで切る
        clock.silence(&viewing).await;
        clock.cut(&viewing).await;
        drop(stream);
    }

    #[test]
    fn スマホの画面と_service_worker_は同じ知らせの名前と場所を使う() {
        // 通知を押したときに会話を開かせる知らせ
        let open_agent = "'tanacode-ex:open-agent'";
        assert!(APP_JS.contains(open_agent));
        assert!(APP_SERVICE_WORKER.contains(open_agent));
        // 登録する場所と受け持つ範囲は、待ち受けが配る場所と同じ
        assert!(APP_JS.contains("const SW_PATH = '/app/sw.js';"));
        assert!(APP_JS.contains("const SW_SCOPE = '/app/';"));
        assert!(APP_SERVICE_WORKER.contains("const APP_PATH = '/app/';"));
        // 通知を押して開く URL の会話の鍵（`#a=<鍵>`）は、画面が会話を読むフラグメントの鍵と同じ
        assert!(APP_JS.contains("const opened = () => route().get('a');"));
        assert!(APP_SERVICE_WORKER.contains("new URLSearchParams({ a: agent })"));
        // 通知の中身の名前は、送る側（`remote_push::payload`）と同じ
        let payload: Value =
            serde_json::from_slice(&crate::remote_push::payload("t", "b", "a1")).unwrap();
        for key in payload.as_object().unwrap().keys() {
            assert!(APP_SERVICE_WORKER.contains(&format!("data.{key}")), "{key}");
        }
    }
}
