//! 保存の置き場（SQLite）。
//!
//! アプリのデータ領域の `tanacode.db` 1 つに、チャンネル、エージェントとその会話、
//! 投稿、自分と設定、自作のスタンプを入れます。画像はデータ領域のファイルを相対パスで指し、
//! API キーは入れません（OS のキーチェーン）。投稿の本文には全文検索（FTS5、日本語も引けるよう 3 文字ずつの trigram）を張り、
//! エージェントの `search_posts` ツールが使います。
//!
//! - エージェントはチャンネルごとに作るので、エージェントの `channel` が属するチャンネルです。チャンネルの
//!   メンバーは、そのチャンネルのアーカイブしていないエージェントで、`position` が入った順です。
//! - 会話の見た目（`agent_entries`）、モデルに渡す履歴（`agent_messages`）、まだ始めていない
//!   メンション（`agent_inbox`）は 1 件 1 行で、保存するときは変わった行だけを書きます。
//! - アーカイブは行を消さず、`is_archived` と `archived_at` を立てるだけです（戻せるように）。チャンネルと
//!   一緒にアーカイブしたエージェントには `archived_with_channel` も立て、チャンネルを戻すと一緒に戻します。
//!
//! 書き込みはどれも 1 回のトランザクションにまとめるので、途中で落ちても半端な形は残りません。
//! 複数の書き手が来ても読み手を止めないよう、WAL で開きます。

use crate::{
    avatar::Avatar,
    channel::{self, Channel, Member, Post, PostQuote},
    settings::Settings,
    stamp::{Look, Stamp},
    store::{self, StoredAgent, StoredTemplate},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// データベースの形の版（`PRAGMA user_version`）。形を変えたら上げます。`ADDITIVE_FROM` から後の版は、
/// 順に今の形へ移し、中身を引き継ぎます（`Db::migrate`）。それより古い版は、消さずに退けて新しく作ります（`Db::open`）。
const SCHEMA_VERSION: i64 = 65;

/// `channels.master_answers` の列に書く値。チャンネルマスターはいつもチャンネル内の実行許可に答える（切り替えは
/// 無い）ので、この列は読みません。列は前の版のために残し、前の版がオンとして読むよう真を書きます。
const CHANNEL_MASTER_ANSWERS: bool = true;

/// 自分が前に使った名前（`position` は古い順）。`SCHEMA_VERSION` には数えず、開くたびに無ければ作ります（`prepare`）。
const PAST_USER_NAMES: &str = "
CREATE TABLE IF NOT EXISTS past_user_names (
    name TEXT PRIMARY KEY,
    position INTEGER NOT NULL
);
";

/// エージェントが確認なしに書いてよい、`.claude/` の下のフォルダ（`output_folders::normalize` の形）。`SCHEMA_VERSION` には
/// 数えず、開くたびに無ければ作ります（`prepare`）。
const OUTPUT_FOLDERS: &str = "CREATE TABLE IF NOT EXISTS output_folders (folder TEXT PRIMARY KEY);";

/// 後で見る投稿（`crate::saved`。投稿 1 つに 1 行）。`channel` は投稿のあるチャンネルの ID（チャンネルを消すとき、
/// その中の印も消すため）。`remind_at` は知らせる時刻、`notified` はもう知らせたか、`done_at` は済みにした時刻。
/// 外部キーは張らない（投稿を消しても印は残し、画面が出さない）。
const SAVED_POSTS: &str = "
CREATE TABLE IF NOT EXISTS saved_posts (
    post TEXT PRIMARY KEY,
    channel TEXT NOT NULL,
    saved_at INTEGER NOT NULL,
    remind_at INTEGER,
    notified INTEGER NOT NULL DEFAULT 0,
    done_at INTEGER
);
";

/// チャンネルとスレッドの下書き（`app::draft`。場所 1 つに 1 行）。`kind` は場所の種類の名前（`draft::KIND_*`）、
/// `id` はチャンネルの ID かスレッドの根の ID、`channel` は属するチャンネルの ID（チャンネルを消すとき、その中の
/// スレッドの下書きも消すため）。`images` は投稿の画像の置き場のファイルの名前、`pastes` は貼り付けのチップの中身
/// （どちらも JSON の配列）。外部キーは張らない（スレッドの根は投稿の ID なので。消すときは画面が消す）。
const DRAFTS: &str = "
CREATE TABLE IF NOT EXISTS drafts (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    channel TEXT NOT NULL,
    text TEXT NOT NULL,
    images TEXT NOT NULL DEFAULT '[]',
    pastes TEXT NOT NULL DEFAULT '[]',
    updated_at INTEGER NOT NULL,
    -- 引用した投稿（channel::PostQuote の JSON。版 59 で足した列）。引用が無ければ NULL。
    quote TEXT,
    PRIMARY KEY (kind, id)
);
";

/// 保存した下書きの 1 行（`drafts`）。種類の名前は画面（`app::draft`）が場所に戻す。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StoredDraft {
    pub kind: String,
    pub id: String,
    pub channel: String,
    pub text: String,
    pub images: Vec<String>,
    pub pastes: Vec<String>,
    pub quote: Option<PostQuote>,
    /// `text` のうち、人が打っていない部分。
    pub inserted: crate::judge::InsertedText,
}

/// 下書きの文のうち、人が打っていない部分（`judge::TextPart` の JSON の配列。分けられない文なら null）。`SCHEMA_VERSION` には数えず、開くたびに無ければ
/// 作ります（`prepare`）。以前のバージョンが下書きを書き換えると行が古くなるので、同じ文（`text`）の下書きにだけ使います。
const DRAFT_QUOTES: &str = "
CREATE TABLE IF NOT EXISTS draft_quotes (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    text TEXT NOT NULL,
    quotes TEXT NOT NULL,
    PRIMARY KEY (kind, id)
);
";

/// tanacode-ex が受け取った Claude Code の会話 ID（1 つ 1 行）。既存の会話の取り込みの候補から、tanacode-ex が自分で
/// 動かした会話と、もう取り込んだ会話を外すのに使います。控えるのは取り込める種類（`ConversationSource::importable`）
/// の会話で、今は Claude Code だけです。ほかの種類を取り込めるようにしても、表の名前は保存の互換のためにこのままに
/// します（ID は種類ごとに形が違い、重ならない）。
/// エージェントやチャンネルとはつながず、古いアーカイブを消すときも消しません（消すと、その会話が取り込みの候補に
/// 戻ってきて、同じ会話をもう一度取り込めてしまうため）。1 行は ID と時刻だけで小さい。
const CLAUDE_SESSIONS: &str = "
CREATE TABLE IF NOT EXISTS claude_sessions (
    id TEXT PRIMARY KEY,
    recorded_at INTEGER NOT NULL
);
";
/// この版から後は、表や列を足しただけ（7: メモの表、8: 最適化圧縮の設定の列、9: 予約の表）。
const ADDITIVE_FROM: i64 = 6;

const CHANNELS: &str = "
CREATE TABLE channels (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    -- チャンネルマスターのエージェント。
    master TEXT NOT NULL,
    -- チャンネルの作業フォルダ。チャンネルマスターはここで、ほかのエージェントはここの worktree で働く。
    workspace TEXT,
    -- 2 つ目以降の作業フォルダ（JSON の文字列の配列）。
    folders TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    is_archived INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER,
    -- 人がチャンネル直下で最後に読んだ投稿の ID（`channel::ReadMarks`）。まだ見ていなければ NULL。
    read_top TEXT,
    -- 前の版の「チャンネル内の実行許可に答える」（1: 答える）。今の版は真を書いて読まない（マスターはいつも答える）。
    master_answers INTEGER NOT NULL DEFAULT 1,
    -- メンションの無い人の投稿もチャンネルマスターに届けるか（0: 届けない。既定）。
    master_hears_all INTEGER NOT NULL DEFAULT 0
);
";

/// 人がスレッドで最後に読んだ投稿（`channel::ReadMarks` の `threads`。1 つのスレッドに 1 行）。行の無いスレッドは
/// まだ見ていないスレッドです。投稿は ID で指し、投稿が消えても行は残します（見つからない印は、すべて読んだものとする）。
const THREAD_READS: &str = "
CREATE TABLE IF NOT EXISTS thread_reads (
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    root TEXT NOT NULL,
    post TEXT NOT NULL,
    PRIMARY KEY (channel, root)
);
";

/// 人かエージェントがスレッドに付けた名前（`crate::thread_name`。1 つのスレッドに 1 行。名前の無いスレッドは行を持たない）。
/// `root` はスレッドの根の投稿の ID。チャンネルを消すと一緒に消えます。
const THREAD_NAMES: &str = "
CREATE TABLE IF NOT EXISTS thread_names (
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    root TEXT NOT NULL,
    name TEXT NOT NULL,
    -- エージェントが付けた名前か（バージョン 65 で追加した列）。
    by_agent INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (channel, root)
);
";

/// 古いアーカイブとして消したエージェントの名前と顔の名簿（1 人 1 行）。チャンネルに残る投稿・メンション・スタンプの
/// 書き手を出すのに使います。まだあるエージェントは今の名前で出し、消えたエージェントだけここの名前で出します。
/// チャンネルを消すと一緒に消えます（そのとき、ほかが使っていなければアバターのファイルも消す）。
const DEPARTED_AGENTS: &str = "
CREATE TABLE IF NOT EXISTS departed_agents (
    id TEXT PRIMARY KEY,
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    -- 消したときのアイコン（agents と同じ形）。
    icon_template INTEGER,
    icon_path TEXT,
    departed_at INTEGER NOT NULL
);
-- 古いアーカイブを消し始めた印（消し終わるまで残す）。印のあるものは戻せず、起動したらすぐ続きを消し切る。
-- 消し始めたときに集めた、消すものが使っていた画像とアバター（JSON の配列）も持つ（途中で止まっても取り残さない）。
CREATE TABLE IF NOT EXISTS archive_deletions (
    -- channel か agent。
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    images TEXT NOT NULL,
    avatars TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    PRIMARY KEY (kind, id)
);
";

const AGENTS: &str = "
-- エージェントのテンプレ（チャンネルをまたぐひな形）。チャンネルでは、テンプレから作ったエージェントを足す。
-- 作ったエージェントは写しを持ち、テンプレをあとで変えても変わらない。
CREATE TABLE agent_templates (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    persona TEXT,
    persona_prompt TEXT NOT NULL DEFAULT '',
    icon_template INTEGER,
    icon_path TEXT,
    connection_id TEXT,
    model TEXT,
    builtins_off TEXT NOT NULL DEFAULT '[]',
    -- 手で決めたコンテキストの大きさ（トークン）。NULL ならモデルから読む。
    context_size INTEGER,
    -- エフォート。NULL なら接続のエフォート。
    effort TEXT,
    position INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE agents (
    id TEXT PRIMARY KEY,
    -- 属するチャンネル。メンバーはアーカイブしていないエージェントで、position が入った順。
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    title TEXT,
    workspace TEXT,
    branch TEXT,
    -- 人格の名前（.tanacode/agents か .claude/agents の定義）。本文・model・tools は依頼のたびに定義から読む。
    persona TEXT,
    -- 最後に読めた人格の本文。定義のファイルが消えたときだけ使う予備。
    persona_prompt TEXT NOT NULL,
    -- アイコン。テンプレートなら番号、取り込んだ画像ならデータ領域からの相対パス（avatars/…）。
    icon_template INTEGER,
    icon_path TEXT,
    -- 前の版の権限のモード。今の版は 'auto' を書いて読まない（どのエージェントも auto で動く）。
    permission_mode TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    is_archived INTEGER NOT NULL DEFAULT 0,
    archived_at INTEGER,
    -- チャンネルと一緒にアーカイブした（チャンネルを戻すと一緒に戻る）。
    archived_with_channel INTEGER NOT NULL DEFAULT 0,
    interrupted INTEGER NOT NULL,
    -- ワークスペースのほかに使ってよいフォルダ（JSON の文字列の配列）。
    added_folders TEXT NOT NULL DEFAULT '[]',
    -- チャンネルの 2 つ目以降の作業フォルダと、そこで働く場所（`work_folder::WorkFolder` の JSON の配列）。
    work_folders TEXT NOT NULL DEFAULT '[]',
    -- 作業フォルダと追加フォルダの外を読み書きしようとしたファイル（`outside_reads::Entry` の JSON の配列）。
    outside_files TEXT NOT NULL DEFAULT '[]',
    provider_session TEXT,
    -- このエージェントの接続（connections の id）とモデル。NULL なら既定の接続とモデルを使う。
    connection_id TEXT,
    model TEXT,
    -- 切った、各社の側で動くツールの名前（JSON の文字列の配列）。空ならどれも使う。
    builtins_off TEXT NOT NULL DEFAULT '[]',
    -- 手で決めたコンテキストの大きさ（トークン）。NULL ならモデルから読み、アプリの上限で抑える。
    context_size INTEGER,
    -- エフォート。NULL なら接続のエフォート。
    effort TEXT,
    -- 最後につないだ Remote Control のセッションの ID（次につなぐとき付け直す）。NULL ならまだつないでいない。
    remote_session TEXT,
    -- 接続に渡らないまま終わった依頼（`handover::Undelivered` の JSON の配列）。次の依頼で渡す。
    undelivered TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX agents_channel ON agents(channel, position);
-- 会話の見た目（1 件 1 行、seq は 0 から）。
CREATE TABLE agent_entries (
    agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (agent, seq)
) WITHOUT ROWID;
-- モデルに渡す履歴（1 件 1 行）。
CREATE TABLE agent_messages (
    agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (agent, seq)
) WITHOUT ROWID;
-- 動いている間に届き、まだ始めていないメンション（届いた順）。
CREATE TABLE agent_inbox (
    agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    data TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (agent, seq)
) WITHOUT ROWID;
";

const POSTS: &str = "
CREATE TABLE posts (
    rowid INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    parent TEXT,
    -- 書いた人。人なら NULL、エージェントの ID。
    author TEXT,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    position INTEGER NOT NULL,
    mentions TEXT NOT NULL,
    quiet TEXT NOT NULL,
    reactions TEXT NOT NULL,
    -- 書き手が本文を直した時刻と、消した時刻（行は消さない）。
    edited_at INTEGER,
    deleted_at INTEGER,
    -- 添えた画像のファイル名（JSON の配列。ファイルはデータ領域の post_images/ に置く）。
    images TEXT NOT NULL DEFAULT '[]',
    -- 人に頼むカード（JSON。実行許可・質問・記録と、答えたかどうか）。ふつうの投稿なら NULL。
    card TEXT,
    -- 引用した投稿（channel::PostQuote の JSON。版 59 で足した列）。元の中身は写さない。引用が無ければ NULL。
    quote TEXT,
    -- エージェントが付けたファイルの絶対パス（JSON の配列。バージョン 63 で追加した列）。ファイルはコピーしない。
    files TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX posts_channel ON posts(channel, position);
CREATE INDEX posts_parent ON posts(parent);
CREATE VIRTUAL TABLE posts_fts USING fts5(
    text, content='posts', content_rowid='rowid', tokenize='trigram'
);
CREATE TRIGGER posts_fts_insert AFTER INSERT ON posts BEGIN
    INSERT INTO posts_fts(rowid, text) VALUES (new.rowid, new.text);
END;
CREATE TRIGGER posts_fts_delete AFTER DELETE ON posts BEGIN
    INSERT INTO posts_fts(posts_fts, rowid, text) VALUES ('delete', old.rowid, old.text);
END;
CREATE TRIGGER posts_fts_update AFTER UPDATE OF text ON posts BEGIN
    INSERT INTO posts_fts(posts_fts, rowid, text) VALUES ('delete', old.rowid, old.text);
    INSERT INTO posts_fts(rowid, text) VALUES (new.rowid, new.text);
END;
";

/// 訳した文（`translate::Translations` の覚え）。キーは原文そのもの（本文が直されたら別の行になる。消した投稿の行は消す）。
/// `translate::MAX_CACHED` を超えたら、訳した時刻（`translated_at`）の古いものから消します（画面の中の覚えも同じ順で捨てる）。
const TRANSLATIONS: &str = "
CREATE TABLE IF NOT EXISTS translations (
    source TEXT PRIMARY KEY,
    translated TEXT NOT NULL,
    translated_at INTEGER NOT NULL
);
";

/// 自分、アプリの設定、自作のスタンプ。自分と設定は 1 行だけの表です。
/// 画像はデータベースに入れず、データ領域のファイルをその場所からの相対パスで指します。
/// API キーはここに置かず、OS のキーチェーンに保存します。
const SETTINGS: &str = "
CREATE TABLE user_profile (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    name TEXT NOT NULL,
    icon_template INTEGER,
    icon_path TEXT
);
CREATE TABLE app_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- 前回使った接続先・モデル・ワークスペース。permission_mode は前の版の権限のモード（今の版は 'auto' を書いて読まない）。
    provider TEXT,
    model TEXT,
    workspace TEXT,
    permission_mode TEXT NOT NULL,
    -- OpenAI 互換 API の接続先と、Claude Code CLI の場所。
    compatible_base_url TEXT,
    claude_path TEXT,
    -- 自動の最適化圧縮を始めるコンテキストの割合（0 は切る）と、コンテキストの大きさ（空なら接続先ごとの既定）。
    auto_compact INTEGER NOT NULL DEFAULT 80,
    context_window INTEGER,
    -- 通知を出すか。plain_notices は以前のバージョンの設定で、読み書きしない。
    notifications INTEGER NOT NULL DEFAULT 1,
    plain_notices INTEGER NOT NULL DEFAULT 1,
    -- 画面の言語（system・ja・en）。
    language TEXT NOT NULL DEFAULT 'system',
    remote_enabled INTEGER NOT NULL DEFAULT 0,
    remote_port INTEGER NOT NULL DEFAULT 47413,
    remote_url TEXT NOT NULL DEFAULT '',
    -- Homebrew で入れたとき、終了するときに新しいバージョンを入れるか。
    update_on_quit INTEGER NOT NULL DEFAULT 1,
    -- 既定のエフォート。NULL ならモデルの既定。
    effort TEXT,
    -- 画面の言語でない返事と投稿を自動で訳すか。
    auto_translate INTEGER NOT NULL DEFAULT 0,
    -- 利用枠の上限で止まったエージェントを、枠が戻ったら自動で再開するか（既定は入）。
    usage_resume INTEGER NOT NULL DEFAULT 1,
    -- ソース管理の変更の見せ方（list・tree）。
    scm_layout TEXT NOT NULL DEFAULT 'list',
    -- 古いアーカイブを消すまでの日数（`archive_retention::Retention` の id。7・30・90・never）。
    archive_retention TEXT NOT NULL DEFAULT 'never',
    -- 立ち上げたままの CLI を、使わずにこの分数がたったら閉じる（0 は閉じない）。既定の 30 は
    -- `provider::DEFAULT_LIVE_IDLE_MINUTES` とそろえる（表の定義は定数から組めないので、そろっていることをテストで確かめる）。
    live_idle_minutes INTEGER NOT NULL DEFAULT 30,
    -- 言語サーバーのプラグインを勧めない（おすすめの「全部出さない」。0 は勧める）。
    lsp_recommendation_off INTEGER NOT NULL DEFAULT 0,
    -- 判定に使う接続（connections の id）とモデル。NULL なら、そのエージェントと同じ接続とモデル（既定）。
    judge_connection TEXT,
    judge_model TEXT
);
-- 登録した接続（`settings::ConnectionProfile`）。キーはここに置かず、id をアカウントにしてキーチェーンに置く。
CREATE TABLE connections (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    -- ProviderKind の id。
    kind TEXT NOT NULL,
    -- OpenAI 互換 API の接続先。ほかの種類では空。
    base_url TEXT NOT NULL DEFAULT '',
    position INTEGER NOT NULL,
    -- Claude Code の設定フォルダ（CLAUDE_CONFIG_DIR）。空なら CLI の既定。ほかの種類では空。
    claude_dir TEXT NOT NULL DEFAULT '',
    -- 前の版のエフォート。版 29 からは app_settings.effort（既定のモデルと並ぶ）を使い、ここは使わない。
    effort TEXT NOT NULL DEFAULT '',
    -- 接続の色（settings::ProfileColor の id）。
    color TEXT NOT NULL DEFAULT '',
    -- Remote Control を使うか（1 は使う。Claude Code の接続だけ。既定は切）。
    remote_control INTEGER NOT NULL DEFAULT 0,
    -- サーバーを使うときだけ動かす起動コマンド（OpenAI 互換 API の接続だけ。空なら起動しない）と、使わずに止めるまでの
    -- 分数（0 は止めない。既定の 10 は provider::DEFAULT_SERVER_IDLE_MINUTES とそろえる）。
    server_command TEXT NOT NULL DEFAULT '',
    server_idle_minutes INTEGER NOT NULL DEFAULT 10,
    -- CLI の側に登録してある MCP サーバーも使うか（1 は使う。Claude Code と Codex の接続だけ。既定は切）。
    cli_mcp INTEGER NOT NULL DEFAULT 0
);
-- 確認なしで通すと決めたツール（`permission::tool_id` の形）。
CREATE TABLE tool_permissions (
    tool TEXT PRIMARY KEY
);
-- 切った tanacode-ex のツールの群（`tool_groups::ToolGroup::id`）。無い群は入。
CREATE TABLE tool_groups_off (
    tool_group TEXT PRIMARY KEY
);
-- モデルに渡さない MCP のツール（`permission::mcp_tool_id` の形）。無いツールは渡す。
CREATE TABLE mcp_tools_off (
    tool TEXT PRIMARY KEY
);
-- 勧めない言語サーバーのプラグイン（おすすめの「このプラグインは出さない」。`name@marketplace`）。
CREATE TABLE lsp_recommendation_never (
    plugin TEXT PRIMARY KEY
);
-- サイトごとに控えた 1Password のアイテムのリンク（`onepassword::CredentialLink`。秘密は控えません）。
CREATE TABLE credential_links (
    site TEXT PRIMARY KEY,
    link TEXT NOT NULL
);
-- 内蔵ブラウザで、エージェントに確認なしで許す先（`browser_hosts::normalize` の形。既定の localhost などに足す物）。
CREATE TABLE browser_hosts (
    host TEXT PRIMARY KEY
);
CREATE TABLE stamps (
    name TEXT PRIMARY KEY,
    meaning TEXT NOT NULL,
    -- データ領域からの相対パス（stamps/…）。
    image_path TEXT NOT NULL,
    position INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
";

/// アーカイブしたチャンネルを消すとき、投稿・会話・モデルの履歴を 1 つのトランザクションで消す行の数。
/// 投稿 5 万件を 1 つのトランザクションで消すと 300ms ほど書き込みの錠を持つ（release）ので、分けて消す。
pub(crate) const DELETE_BATCH: usize = 2_000;

/// 少しずつ消すトランザクションの間にあける間（待っているほかのつながりに錠を渡すため）。
const DELETE_BATCH_PAUSE: std::time::Duration = std::time::Duration::from_millis(30);

/// テストだけ: 少しずつ消すトランザクションを書き終えるたびに呼ぶもの（文ごとに消した行の数を受け取る）。
#[cfg(test)]
type AfterDeleteBatch = Box<dyn FnMut(&[usize])>;

#[cfg(test)]
thread_local! {
    /// テストだけ: 少しずつ消すトランザクションを 1 つ書き終えるたびに、文ごとに消した行の数を渡して呼ぶ
    /// （錠を放した間に、ほかのつながりが書けるかを確かめるため）。消している糸のものだけを呼ぶ。
    static AFTER_DELETE_BATCH: std::cell::RefCell<Option<AfterDeleteBatch>> =
        const { std::cell::RefCell::new(None) };
}

/// `agents.outside_files` の列を読みます。読めない列は空の一覧（表示だけの物で、作業には使わない）、読めた配列の中の
/// 知らない行は読み飛ばします。
fn outside_files_from(text: &str) -> Vec<crate::outside_reads::Entry> {
    serde_json::from_str::<Vec<Value>>(text)
        .unwrap_or_default()
        .iter()
        .filter_map(crate::outside_reads::Entry::from_value)
        .collect()
}

/// 比べるためのパスの正規化。シンボリックリンクをたどった形にします。無いフォルダ（もう消えた・まだ無い）は、
/// いちばん長いある上のフォルダをたどった形に、残りを足します。残り（無いフォルダなのでシンボリックリンクではない）の
/// `..` は字の上で畳みます（`.` と末尾の `/` は `Path::components` が除く）。
fn normalized(path: &Path) -> PathBuf {
    use std::path::Component;
    let parts: Vec<Component> = path.components().collect();
    let append = |mut base: PathBuf, rest: &[Component]| {
        for part in rest {
            match part {
                Component::ParentDir => {
                    base.pop();
                }
                Component::CurDir => {}
                other => base.push(other.as_os_str()),
            }
        }
        base
    };
    for split in (1..=parts.len()).rev() {
        let base: PathBuf = parts[..split].iter().collect();
        if let Ok(real) = base.canonicalize() {
            return append(real, &parts[split..]);
        }
    }
    append(PathBuf::new(), &parts)
}

/// チャンネルがあって、アーカイブしているか（トランザクションの中でも外でも使う）。
fn channel_archived(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT 1 FROM channels WHERE id = ?1 AND is_archived")?
        .exists([id])
}

/// 消すものが使っていたファイル（投稿の画像の名前と、アバターの `avatars/…` のパス）。消し始めの印に持たせる。
type DeletionFiles = (Vec<String>, Vec<String>);

/// チャンネルの行があるか（消し始めの印を書いたあとの確かめ直し。戻す操作は印で断るので、アーカイブしたままのはず）。
fn channel_exists(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT 1 FROM channels WHERE id = ?1")?
        .exists([id])
}

/// エージェントの行があるか（消し始めの印を書いたあとの確かめ直し）。
fn agent_exists(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT 1 FROM agents WHERE id = ?1")?
        .exists([id])
}

/// 消し始めの印を消します（トランザクションの中で）。
fn forget_deletion(
    conn: &Connection,
    kind: crate::archive_retention::Kind,
    id: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM archive_deletions WHERE kind = ?1 AND id = ?2",
        params![kind.id(), id],
    )
    .map(|_| ())
}

/// エージェントを古いアーカイブとして消してよい形か:エージェントがアーカイブしていて、チャンネルは生きていて
/// （チャンネルごとのアーカイブはチャンネルを消す側が扱う）、そのチャンネルのマスターではない。
fn agent_deletable(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "SELECT 1 FROM agents JOIN channels ON channels.id = agents.channel
         WHERE agents.id = ?1 AND agents.is_archived AND NOT channels.is_archived
             AND channels.master != agents.id",
    )?
    .exists([id])
}

/// 消したあとの、ほかの行が参照していない画像とアバターのファイル（消した行が使っていたものの中から）。
/// 画像は投稿・予約した投稿・届いたメンション、アバターはエージェント・名簿・テンプレ・自分のアイコンを見ます。
fn unused_files(
    conn: &Connection,
    images: Vec<String>,
    avatars: Vec<String>,
) -> rusqlite::Result<Vec<Orphan>> {
    let mut orphans = Vec::new();
    let mut image_used = conn.prepare(
        "SELECT 1 FROM posts, json_each(posts.images) AS image WHERE image.value = ?1
         UNION ALL
         SELECT 1 FROM scheduled_posts, json_each(scheduled_posts.images) AS image
             WHERE image.value = ?1
         UNION ALL
         SELECT 1 FROM agent_inbox, json_each(agent_inbox.data, '$.images') AS image
             WHERE json_valid(agent_inbox.data) AND image.value = ?1",
    )?;
    for image in images {
        if crate::post_image::valid_name(&image) && !image_used.exists([&image])? {
            orphans.push(Orphan::PostImage(image));
        }
    }
    let mut avatar_used = conn.prepare(
        "SELECT 1 FROM agents WHERE icon_path = ?1
         UNION ALL SELECT 1 FROM departed_agents WHERE icon_path = ?1
         UNION ALL SELECT 1 FROM agent_templates WHERE icon_path = ?1
         UNION ALL SELECT 1 FROM user_profile WHERE icon_path = ?1",
    )?;
    for avatar in avatars {
        let file = avatar
            .strip_prefix(&format!("{AVATARS_DIR}/"))
            .filter(|file| Path::new(file).file_name() == Some(std::ffi::OsStr::new(file)));
        if let Some(file) = file
            && !avatar_used.exists([&avatar])?
        {
            orphans.push(Orphan::Avatar(file.to_owned()));
        }
    }
    Ok(orphans)
}

/// `Db::posts_by_ids` の SQL。`+channel` は、チャンネルの索引を使わせず、投稿の ID の索引で 1 件ずつ引かせるため
/// （チャンネルの索引を選ぶと、数件を引くのに、そのチャンネルの投稿を全部なめる。画面の糸で読む道なので）。
fn posts_by_ids_sql() -> String {
    format!(
        "SELECT {POST_COLUMNS}, position FROM posts
         WHERE +channel = ?1 AND id IN (SELECT value FROM json_each(?2))"
    )
}

/// 古いアーカイブとして消したエージェントの名前と顔（`Avatar::id` の形）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DepartedAgent {
    pub id: String,
    pub channel: String,
    pub name: String,
    pub icon: Option<String>,
    /// 消した時刻。
    pub departed_at: u64,
}

/// 1 人のエージェントの会話の中身。
#[derive(Default)]
pub(crate) struct Conversation {
    /// 見た目の行。
    pub entries: Vec<store::Entry>,
    /// `entries` の行の印。
    pub marks: store::EntryMarks,
    /// `entries` の行を初めて書いた時刻。
    pub times: Vec<u64>,
    /// モデルに渡す履歴。
    pub history: Vec<crate::runtime::Message>,
}

/// 消した行だけが使っていて、もうどこからも参照されないファイル（データ領域の中）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Orphan {
    /// 投稿の画像（`post_images/` の中の名前）。
    PostImage(String),
    /// 取り込んだアバター（`avatars/` の中の名前）。
    Avatar(String),
}

impl Orphan {
    /// データ領域 `data_dir` の中の場所。
    pub(crate) fn path_in(&self, data_dir: &Path) -> PathBuf {
        match self {
            Self::PostImage(name) => crate::post_image::dir_in(data_dir).join(name),
            Self::Avatar(name) => crate::image_dirs::avatars(data_dir).join(name),
        }
    }
}

/// 検索で見つかった投稿。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hit {
    pub channel: String,
    pub post: Post,
}

pub(crate) struct Db {
    conn: Connection,
}

/// Claude Code の会話 ID を控えます（控え済みなら何もしない。最初に控えた時刻を残す）。
fn record_claude_session(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO claude_sessions (id, recorded_at) VALUES (?1, ?2)",
        params![id, now],
    )?;
    Ok(())
}

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// 前の版のデータベース（と WAL の付属ファイル）を、同じフォルダの `.v{版}.bak` に移します。
fn set_aside(path: &Path, version: i64) {
    for suffix in ["", "-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{suffix}", path.display()));
        if from.exists() {
            let to = PathBuf::from(format!("{}.v{version}.bak{suffix}", path.display()));
            let _ = std::fs::rename(&from, &to);
        }
    }
}

/// データ領域の中のデータベースのファイル。
pub(crate) fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("tanacode.db")
}

/// 前の版（種類ごとに 1 つの接続）の設定を、接続の表に移します。
/// 既定の接続に選んでいた種類、エージェントが使っていた種類、互換 API の URL か Claude Code の場所を
/// 決めていた種類、キーチェーンにキーを保存していた種類を、種類の ID と同じ ID の接続にします
/// （ID が同じなので、キーチェーンのキーも、エージェントと既定の接続の値も、そのまま使えます）。
fn migrate_connections(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    let (provider, base_url, claude_path) = tx
        .query_row(
            "SELECT provider, compatible_base_url, claude_path FROM app_settings WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            },
        )
        .optional()?
        .unwrap_or_default();
    let used: Vec<String> = tx
        .prepare("SELECT DISTINCT connection_id FROM agents WHERE connection_id IS NOT NULL")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut position = 0;
    for kind in crate::ProviderKind::ALL {
        let id = kind.id();
        let keep = provider.as_deref() == Some(id)
            || used.iter().any(|used| used == id)
            || match kind {
                crate::ProviderKind::Compatible => !base_url.trim().is_empty(),
                crate::ProviderKind::Claude => !claude_path.trim().is_empty(),
                crate::ProviderKind::OpenAI | crate::ProviderKind::Gemini => {
                    crate::provider::saved_key(id).is_some()
                }
                crate::ProviderKind::Ollama
                | crate::ProviderKind::Codex
                | crate::ProviderKind::Antigravity => false,
            };
        if !keep {
            continue;
        }
        let url = if kind == crate::ProviderKind::Compatible {
            base_url.trim()
        } else {
            ""
        };
        tx.execute(
            "INSERT INTO connections (id, name, kind, base_url, position) VALUES (?1, ?2, ?1, ?3, ?4)",
            params![id, kind.label(), url, position],
        )?;
        position += 1;
    }
    Ok(())
}

/// 24 → 25: エージェントのテンプレの表と、チャンネルの作業フォルダの列を足します。
/// チャンネルの作業フォルダは、チャンネルマスターの作業フォルダにします。
/// 表に列が無ければ足します（同じ版を二度直しても壊れないように）。
/// 版 31 の途中の形（訳した時刻の列が `used_at`）で作った `translations` の列を、`translated_at` に直します。
fn rename_translated_at(conn: &Connection) -> rusqlite::Result<()> {
    let has = |column: &str| -> rusqlite::Result<bool> {
        conn.prepare("SELECT 1 FROM pragma_table_info('translations') WHERE name = ?1")?
            .exists([column])
    };
    if has("used_at")? && !has("translated_at")? {
        conn.execute_batch("ALTER TABLE translations RENAME COLUMN used_at TO translated_at;")?;
    }
    Ok(())
}

fn add_column(
    tx: &rusqlite::Transaction,
    table: &str,
    column: &str,
    declaration: &str,
) -> rusqlite::Result<()> {
    if !has_column(tx, table, column)? {
        tx.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {declaration};"
        ))?;
    }
    Ok(())
}

/// フォルダの並びを、列に置く JSON の文字列の配列にする。
fn paths_to_json(paths: &[PathBuf]) -> String {
    Value::from(
        paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
    )
    .to_string()
}

/// [`paths_to_json`] で書いた列を読む。読めないときは空にする。
fn paths_from_json(text: &str) -> Vec<PathBuf> {
    serde_json::from_str::<Vec<String>>(text)
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

/// 表 `table` に列 `column` があるか。
fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.prepare(&format!(
        "SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"
    ))?
    .exists([column])
}

fn migrate_templates(tx: &rusqlite::Transaction) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE agent_templates (id TEXT PRIMARY KEY, name TEXT NOT NULL, persona TEXT,
            persona_prompt TEXT NOT NULL DEFAULT '', icon_template INTEGER, icon_path TEXT,
            connection_id TEXT, model TEXT, builtins_off TEXT NOT NULL DEFAULT '[]',
            position INTEGER NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
         ALTER TABLE channels ADD COLUMN workspace TEXT;
         UPDATE channels SET workspace =
            (SELECT workspace FROM agents WHERE agents.id = channels.master);",
    )
}

/// 受け箱の行の、届いたか分からない依頼の鍵（`StoredAgent::unsure`）。
const UNSURE_KEY: &str = "unsure";

impl Db {
    /// データベースを開きます。無ければ作り、前の版（`ADDITIVE_FROM` から後）なら、中身を引き継いで今の形へ移します。
    /// それより古い版は、移し替えを持たないので、`tanacode.db.v{版}.bak` へ退け（消さない）、新しく作ります。
    pub(crate) fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if path.exists() {
            let version = user_version(&Connection::open(path)?)?;
            if version > 0 && version < ADDITIVE_FROM {
                set_aside(path, version);
            }
        }
        Self::prepare(Connection::open(path)?)
    }

    /// 書き込みのトランザクション。始めるときに書き込みの錠を取る（IMMEDIATE）。DEFERRED では、読んでから書くあいだに
    /// ほかのつながり（裏で古いアーカイブを消す糸など）が書くと、待たずに「database is locked」（BUSY_SNAPSHOT）で
    /// 失敗するため。錠が塞がっていれば、`busy_timeout` の間だけ待つ。
    fn write_transaction(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
    }

    /// メモリの上だけのデータベース（テスト用）。
    #[cfg(test)]
    pub(crate) fn memory() -> rusqlite::Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(conn: Connection) -> rusqlite::Result<Self> {
        // 待つ時間を先に決める（裏の糸など、ほかのつながりが書いている間に開くと、WAL の切り替えや移し替えが
        // 錠を待たずに「database is locked」で失敗するため）。
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut db = Self { conn };
        db.migrate()?;
        // 版を上げずに足した表。前の版は知らない表に触れないので、同じ版のまま行き来できる。
        db.conn.execute_batch(PAST_USER_NAMES)?;
        db.conn.execute_batch(OUTPUT_FOLDERS)?;
        db.conn.execute_batch(DRAFT_QUOTES)?;
        db.conn.execute_batch(crate::scheduled::PARTS_SCHEMA)?;
        db.conn.execute_batch(crate::scheduled::ORIGIN_SCHEMA)?;
        Ok(db)
    }

    fn migrate(&mut self) -> rusqlite::Result<()> {
        let version = user_version(&self.conn)?;
        if version > SCHEMA_VERSION {
            // 新しい版のアプリが作ったもの。読み違えて壊さないよう、開かない。
            return Err(rusqlite::Error::InvalidQuery);
        }
        if version == SCHEMA_VERSION {
            return rename_translated_at(&self.conn);
        }
        let tx = self.write_transaction()?;
        if version >= ADDITIVE_FROM {
            if version < 7 {
                // 6 → 7: メモの表を足す。
                tx.execute_batch(crate::memo::SCHEMA)?;
            }
            if version < 8 {
                // 7 → 8: 最適化圧縮の設定の列を足す。
                tx.execute_batch(
                    "ALTER TABLE app_settings ADD COLUMN auto_compact INTEGER NOT NULL DEFAULT 80;
                     ALTER TABLE app_settings ADD COLUMN context_window INTEGER;",
                )?;
            }
            if version < 9 {
                // 8 → 9: 予約したメッセージの表を足す。
                tx.execute_batch(crate::scheduled::SCHEMA)?;
            }
            if version < 10 {
                // 9 → 10: エージェントの追加フォルダの列を足す。
                tx.execute_batch(
                    "ALTER TABLE agents ADD COLUMN added_folders TEXT NOT NULL DEFAULT '[]';",
                )?;
            }
            if version < 11 {
                // 10 → 11: 通知の設定の列を足す。
                tx.execute_batch(
                    "ALTER TABLE app_settings ADD COLUMN notifications INTEGER NOT NULL DEFAULT 1;
                     ALTER TABLE app_settings ADD COLUMN plain_notices INTEGER NOT NULL DEFAULT 1;",
                )?;
            }
            if version < 12 {
                // 11 → 12: ツールごとの「常に許可」の表を足す。
                tx.execute_batch("CREATE TABLE tool_permissions (tool TEXT PRIMARY KEY);")?;
            }
            if version < 13 {
                // 12 → 13: 1Password のアイテムのリンクの表を足す。
                tx.execute_batch(
                    "CREATE TABLE credential_links (site TEXT PRIMARY KEY, link TEXT NOT NULL);",
                )?;
            }
            if version < 14 {
                // 13 → 14: ワークフローの実行の表を足す。
                tx.execute_batch(crate::workflow::SCHEMA)?;
            }
            if version < 15 {
                // 14 → 15: 画面の言語の列を足す。
                tx.execute_batch(
                    "ALTER TABLE app_settings ADD COLUMN language TEXT NOT NULL DEFAULT 'system';",
                )?;
            }
            if version < 16 {
                // 15 → 16: 遠隔操作の端末と記録の表を足す。
                tx.execute_batch(crate::remote_auth::SCHEMA)?;
            }
            if version < 17 {
                // 16 → 17: 遠隔操作の待ち受けの設定の列を足す。
                tx.execute_batch(
                    "ALTER TABLE app_settings ADD COLUMN remote_enabled INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE app_settings ADD COLUMN remote_port INTEGER NOT NULL DEFAULT 47413;
                     ALTER TABLE app_settings ADD COLUMN remote_url TEXT NOT NULL DEFAULT '';",
                )?;
            }
            if version < 18 {
                // 17 → 18: 終了するときに更新するかの列を足す。
                tx.execute_batch(
                    "ALTER TABLE app_settings ADD COLUMN update_on_quit INTEGER NOT NULL DEFAULT 1;",
                )?;
            }
            if version < 19 {
                // 18 → 19: エージェントごとの接続先とモデルの列を足す（版 20 の名前で足す）。
                tx.execute_batch(
                    "ALTER TABLE agents ADD COLUMN connection_id TEXT;
                     ALTER TABLE agents ADD COLUMN model TEXT;",
                )?;
            }
            if version < 20 {
                // 19 → 20: 接続を複数登録できるよう、接続の表を足し、エージェントの列を接続の ID にする。
                // 前の版の接続（種類ごとに 1 つ）は、種類の ID を ID にした接続に移す（`migrate_connections`）。
                if version == 19 {
                    tx.execute_batch(
                        "ALTER TABLE agents RENAME COLUMN provider_kind TO connection_id;",
                    )?;
                }
                tx.execute_batch(
                    "CREATE TABLE connections (id TEXT PRIMARY KEY, name TEXT NOT NULL,
                        kind TEXT NOT NULL, base_url TEXT NOT NULL DEFAULT '',
                        position INTEGER NOT NULL);",
                )?;
                migrate_connections(&tx)?;
            }
            if version < 21 {
                // 20 → 21: 投稿に添えた画像の列を足す。
                tx.execute_batch(
                    "ALTER TABLE posts ADD COLUMN images TEXT NOT NULL DEFAULT '[]';",
                )?;
            }
            if version < 22 {
                // 21 → 22: エージェントごとに、各社の側で動くツールを切れる列を足す。
                tx.execute_batch(
                    "ALTER TABLE agents ADD COLUMN builtins_off TEXT NOT NULL DEFAULT '[]';",
                )?;
            }
            if version < 23 {
                // 22 → 23: 投稿に、人に頼むカードの列を足す。
                tx.execute_batch("ALTER TABLE posts ADD COLUMN card TEXT;")?;
            }
            if version < 24 {
                // 23 → 24: 接続ごとの Claude Code の設定フォルダとエフォートの列を足す。
                tx.execute_batch(
                    "ALTER TABLE connections ADD COLUMN claude_dir TEXT NOT NULL DEFAULT '';
                     ALTER TABLE connections ADD COLUMN effort TEXT NOT NULL DEFAULT '';",
                )?;
            }
            if version < 25 {
                // 24 → 25: エージェントのテンプレの表と、チャンネルの作業フォルダの列を足す。
                migrate_templates(&tx)?;
            }
            if version < 26 {
                // 25 → 26: エージェントとテンプレに、手で決めたコンテキストの大きさの列を足す。
                add_column(&tx, "agents", "context_size", "INTEGER")?;
                add_column(&tx, "agent_templates", "context_size", "INTEGER")?;
            }
            if version < 27 {
                // 26 → 27: チャンネルのメモの表を足す。
                tx.execute_batch(crate::channel_memo::SCHEMA)?;
            }
            if version < 28 {
                // 27 → 28: エージェントとテンプレに、エフォートの列を足す。
                add_column(&tx, "agents", "effort", "TEXT")?;
                add_column(&tx, "agent_templates", "effort", "TEXT")?;
            }
            if version < 29 {
                // 28 → 29: エフォートを接続から、既定のモデルと並ぶアプリの既定に移す（接続 → モデル → エフォート）。
                // 既定の接続（無ければ先頭の接続）のエフォートを持ってくる。接続の effort の列は使わなくなる。
                add_column(&tx, "app_settings", "effort", "TEXT")?;
                tx.execute_batch(
                    "UPDATE app_settings SET effort = coalesce(
                        (SELECT nullif(effort, '') FROM connections WHERE id = app_settings.provider),
                        (SELECT nullif(effort, '') FROM connections
                            WHERE app_settings.provider IS NULL
                               OR app_settings.provider NOT IN (SELECT id FROM connections)
                            ORDER BY position, id LIMIT 1));",
                )?;
            }
            if version < 30 {
                // 29 → 30: チャンネルとスレッドの予約した投稿の表を足す。
                tx.execute_batch(crate::scheduled::POST_SCHEMA)?;
            }
            if version < 31 {
                // 30 → 31: 自動で訳すかの列と、訳した文の表を足す。
                add_column(
                    &tx,
                    "app_settings",
                    "auto_translate",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
                tx.execute_batch(TRANSLATIONS)?;
            }
            if version < 32 {
                // 31 → 32: メンバーの確認をチャンネルマスターに任せるかの列を足す（古いチャンネルは既定のオン）。
                add_column(
                    &tx,
                    "channels",
                    "master_answers",
                    "INTEGER NOT NULL DEFAULT 1",
                )?;
            }
            if version < 33 {
                // 32 → 33: 利用枠が戻ったら自動で再開するかの列（既定は入）と、予約の送り手の列を足す。
                add_column(
                    &tx,
                    "app_settings",
                    "usage_resume",
                    "INTEGER NOT NULL DEFAULT 1",
                )?;
                add_column(
                    &tx,
                    "scheduled_messages",
                    "by_usage_limit",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            if version < 34 {
                // 33 → 34: アップデートのあとに続ける予約の送り手の列と、その予約に持ち越す 1 回だけの許可の列を足す（前の予約はどれも違う）。
                add_column(
                    &tx,
                    "scheduled_messages",
                    "by_update",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
                add_column(
                    &tx,
                    "scheduled_messages",
                    "grants",
                    "TEXT NOT NULL DEFAULT '[]'",
                )?;
            }
            if version < 35 {
                // 34 → 35: 途中で止まった作業を「続ける」予約の送り手の列を足す（前の予約はどれも違う）。
                add_column(
                    &tx,
                    "scheduled_messages",
                    "by_resume",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            if version < 36 {
                // 35 → 36: 遠隔操作の端末に、プッシュ通知の購読の列を足す（前の端末はどれも受け取らない）。
                add_column(&tx, "remote_devices", "push_subscription", "TEXT")?;
            }
            if version < 37 {
                // 36 → 37: ソース管理の変更の見せ方（一覧・ツリー）の列を足す（前の設定は一覧）。
                add_column(
                    &tx,
                    "app_settings",
                    "scm_layout",
                    "TEXT NOT NULL DEFAULT 'list'",
                )?;
            }
            if version < 38 {
                // 37 → 38: 切った tanacode-ex のツールの群の表を足す（前の設定はすべて入）。
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS tool_groups_off (tool_group TEXT PRIMARY KEY);",
                )?;
            }
            if version < 39 {
                // 38 → 39: 内蔵ブラウザでエージェントに許す先の表を足す（前の版は既定の先だけ）。
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS browser_hosts (host TEXT PRIMARY KEY);",
                )?;
            }
            if version < 40 {
                // 39 → 40: 古いアーカイブを消すまでの日数の列を足す（前の設定は消さない）。
                add_column(
                    &tx,
                    "app_settings",
                    "archive_retention",
                    "TEXT NOT NULL DEFAULT 'never'",
                )?;
            }
            if version < 41 {
                // 40 → 41: メンションの無い人の投稿もマスターに届けるかの列を足す（古いチャンネルは届けない）。
                add_column(
                    &tx,
                    "channels",
                    "master_hears_all",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            if version < 42 {
                // 41 → 42: 消したエージェントの名前と顔を残す名簿の表と、古いアーカイブを消し始めた印の表を足す。
                // 前の版にはエージェントを消す道が無いので、移し替えるものは無い（投稿の書き手は、まだあるエージェントの
                // 行から引ける）。
                // 前の版（40・41）で、アーカイブしたチャンネルの投稿・会話を分けて消している途中で止まったものには印が
                // 無く、中身が欠けているかを見分けられないので、アーカイブしたチャンネルとして残る（戻すこともでき、設定の
                // 日数でまた消す番になればふつうに消える。先に消えた投稿だけが使っていた画像のファイルは残る）。
                // 表は IF NOT EXISTS で作るので、もう表のある DB（開発中の形で版 41 にした DB など）でも失敗しない。
                tx.execute_batch(DEPARTED_AGENTS)?;
            }
            if version < 43 {
                // 42 → 43: フォルダの外を読み書きしようとしたファイルの列を足す（前のエージェントは空の一覧）。
                add_column(&tx, "agents", "outside_files", "TEXT NOT NULL DEFAULT '[]'")?;
            }
            if version < 44 {
                // 43 → 44: 接続の色の列を足す。前の Claude の接続には、並べる順に、ほかの Claude の接続がまだ使って
                // いない最初の色を付ける（新しく足す接続と同じ決め方。どれも同じ色で読まれて見分けられなくならない
                // ように）。点を出すのは Claude の接続だけなので、ほかの接続は既定の色のまま（数えない）。
                add_column(&tx, "connections", "color", "TEXT NOT NULL DEFAULT ''")?;
                let claude = crate::ProviderKind::Claude.id();
                let ids: Vec<String> = tx
                    .prepare(
                        "SELECT id FROM connections WHERE color = '' AND kind = ?1
                         ORDER BY position, id",
                    )?
                    .query_map([claude], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut used: Vec<crate::settings::ProfileColor> = tx
                    .prepare("SELECT color FROM connections WHERE color != '' AND kind = ?1")?
                    .query_map([claude], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .iter()
                    .filter_map(|id| crate::settings::ProfileColor::from_id(id))
                    .collect();
                for id in ids {
                    let color = crate::settings::ProfileColor::first_unused(&used);
                    used.push(color);
                    tx.execute(
                        "UPDATE connections SET color = ?2 WHERE id = ?1",
                        params![id, color.id()],
                    )?;
                }
            }
            if version < 45 {
                // 44 → 45: 受け取った Claude Code の会話 ID の表を足し、今あるエージェント（アーカイブも）が持つ
                // Claude Code の会話 ID を写す。それより前に捨てた ID は分からない（取り込みの候補は、会話ログの
                // ツール名でも外す）。
                tx.execute_batch(CLAUDE_SESSIONS)?;
                let sessions: Vec<String> = tx
                    .prepare(
                        "SELECT provider_session FROM agents WHERE provider_session IS NOT NULL",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let now = store::now_secs() as i64;
                for text in sessions {
                    if let Some(session) = serde_json::from_str(&text)
                        .ok()
                        .and_then(|value| store::provider_from_value(&value))
                        .filter(|session| {
                            crate::provider::ConversationSource::importable(session.kind)
                        })
                    {
                        record_claude_session(&tx, &session.id, now)?;
                    }
                }
            }
            if version < 46 {
                // 45 → 46: 人が読んだ所（チャンネル直下の列とスレッドの表）を足し、前の版のメンションの未読の印から
                // 最初の位置を作る（`ReadMarks::initial`。未読のメンションの手前まで、ほかは最後まで読んだことにする）。
                add_column(&tx, "channels", "read_top", "TEXT")?;
                tx.execute_batch(THREAD_READS)?;
                fill_read_marks(&tx)?;
            }
            if version < 47 {
                // 46 → 47: メンションの未読の印（`unread`・`unread_threads`）を外す。未読は既読の位置（版 46）から
                // 数えるようになった（版 46 へ移すときに、この印から既読の位置を作ってある）。
                // 列の無い形（テストで版だけを戻した DB など）でも失敗しない。
                for column in ["unread", "unread_threads"] {
                    if has_column(&tx, "channels", column)? {
                        tx.execute_batch(&format!("ALTER TABLE channels DROP COLUMN {column};"))?;
                    }
                }
            }
            if version < 48 {
                // 47 → 48: 立ち上げたままの CLI を、使わずに閉じるまでの分数を足す（前の版の設定は既定の分数になる）。
                add_column(
                    &tx,
                    "app_settings",
                    "live_idle_minutes",
                    &format!(
                        "INTEGER NOT NULL DEFAULT {}",
                        crate::provider::DEFAULT_LIVE_IDLE_MINUTES
                    ),
                )?;
            }
            if version < 49 {
                // 48 → 49: 接続の Remote Control の入れ切り（前の版の接続は切のまま）と、エージェントの Remote Control の
                // セッションの ID（前の版のエージェントはまだつないでいない）を足す。
                add_column(
                    &tx,
                    "connections",
                    "remote_control",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
                add_column(&tx, "agents", "remote_session", "TEXT")?;
            }
            if version < 50 {
                // 49 → 50: チャンネルとスレッドの下書きの表を足す（前の版は下書きを持たない）。
                tx.execute_batch(DRAFTS)?;
            }
            if version < 51 {
                // 50 → 51: 後で見る投稿の表を足す（前の版は印を持たない）。
                tx.execute_batch(SAVED_POSTS)?;
            }
            if version < 52 {
                // 51 → 52: モデルに渡さない MCP のツールの表を足す（前の版はすべて渡す）。
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS mcp_tools_off (tool TEXT PRIMARY KEY);",
                )?;
            }
            if version < 53 {
                // 52 → 53: 言語サーバーのプラグインのおすすめを止める決めを足す（前の版は勧める）。
                add_column(
                    &tx,
                    "app_settings",
                    "lsp_recommendation_off",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS lsp_recommendation_never (plugin TEXT PRIMARY KEY);",
                )?;
            }
            if version < 54 {
                // 53 → 54: 人が入れた予約に、入力欄の文から拾った MCP の resource の列を足す（前の予約は持たない）。
                add_column(
                    &tx,
                    "scheduled_messages",
                    "resources",
                    "TEXT NOT NULL DEFAULT '[]'",
                )?;
            }
            if version < 55 {
                // 54 → 55: 判定に使う接続とモデルの列を足す（前の版の設定は、そのエージェントと同じ接続とモデル）。
                add_column(&tx, "app_settings", "judge_connection", "TEXT")?;
                add_column(&tx, "app_settings", "judge_model", "TEXT")?;
            }
            if version < 56 {
                // 55 → 56: 裏のコマンドの知らせ（終わったら起こす）の送り手の列を足す（前の予約はどれも違う）。
                add_column(
                    &tx,
                    "scheduled_messages",
                    "by_background",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            if version < 57 {
                // 56 → 57: スレッドの名前の表を足す（前の版は名前を持たない）。
                tx.execute_batch(THREAD_NAMES)?;
            }
            if version < 58 {
                // 57 → 58: 接続に渡らないまま終わった依頼の列を足す（前の版は控えていない）。
                add_column(&tx, "agents", "undelivered", "TEXT NOT NULL DEFAULT '[]'")?;
            }
            if version < 59 {
                // 58 → 59: 引用した投稿の列を足す（前の版の投稿・下書き・予約には引用が無い）。
                for table in ["posts", "drafts", "scheduled_posts"] {
                    add_column(&tx, table, "quote", "TEXT")?;
                }
            }
            if version < 60 {
                // 59 → 60: 1 対 1 の予約に、引用した会話の行の列を足す（前の版の予約には引用が無い）。
                add_column(&tx, "scheduled_messages", "quote", "TEXT")?;
            }
            if version < 61 {
                // 60 → 61: 接続の起動コマンドと、使わずに止めるまでの分数を足す（前の版の接続は、何も起動しない）。
                add_column(
                    &tx,
                    "connections",
                    "server_command",
                    "TEXT NOT NULL DEFAULT ''",
                )?;
                add_column(
                    &tx,
                    "connections",
                    "server_idle_minutes",
                    &format!(
                        "INTEGER NOT NULL DEFAULT {}",
                        crate::provider::DEFAULT_SERVER_IDLE_MINUTES
                    ),
                )?;
            }
            if version < 62 {
                // 61 → 62: CLI の側の MCP サーバーも使うかの列を足す（前の版の接続は切のまま）。
                add_column(&tx, "connections", "cli_mcp", "INTEGER NOT NULL DEFAULT 0")?;
            }
            if version < 63 {
                // 62 → 63: 投稿に付けたファイルのパスの列を追加する（以前のバージョンの投稿には無い）。
                add_column(&tx, "posts", "files", "TEXT NOT NULL DEFAULT '[]'")?;
            }
            if version < 64 {
                // 63 → 64: 2 つ目以降の作業フォルダの列を追加する（以前のバージョンのチャンネルは 1 つだけ）。
                add_column(&tx, "channels", "folders", "TEXT NOT NULL DEFAULT '[]'")?;
                add_column(&tx, "agents", "work_folders", "TEXT NOT NULL DEFAULT '[]'")?;
            }
            if version < 65 {
                // 64 → 65: スレッドの名前をエージェントが付けたかの列を追加する（以前のバージョンの名前は、すべて人が付けた物）。
                add_column(
                    &tx,
                    "thread_names",
                    "by_agent",
                    "INTEGER NOT NULL DEFAULT 0",
                )?;
            }
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            return tx.commit();
        }
        tx.execute_batch(CHANNELS)?;
        tx.execute_batch(AGENTS)?;
        tx.execute_batch(DEPARTED_AGENTS)?;
        tx.execute_batch(THREAD_READS)?;
        tx.execute_batch(THREAD_NAMES)?;
        tx.execute_batch(POSTS)?;
        tx.execute_batch(SETTINGS)?;
        tx.execute_batch(TRANSLATIONS)?;
        tx.execute_batch(crate::memo::SCHEMA)?;
        tx.execute_batch(crate::channel_memo::SCHEMA)?;
        tx.execute_batch(crate::scheduled::SCHEMA)?;
        tx.execute_batch(crate::scheduled::POST_SCHEMA)?;
        tx.execute_batch(crate::workflow::SCHEMA)?;
        tx.execute_batch(crate::remote_auth::SCHEMA)?;
        tx.execute_batch(CLAUDE_SESSIONS)?;
        tx.execute_batch(DRAFTS)?;
        tx.execute_batch(SAVED_POSTS)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()
    }

    /// スレッドの名前を書きます（`None` なら行を消す）。`by_agent` は、エージェントが付けた名前か。
    pub(crate) fn save_thread_name(
        &mut self,
        channel: &str,
        root: &str,
        name: Option<&str>,
        by_agent: bool,
    ) -> rusqlite::Result<()> {
        match name {
            Some(name) => self.conn.execute(
                "INSERT INTO thread_names (channel, root, name, by_agent) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(channel, root)
                 DO UPDATE SET name = excluded.name, by_agent = excluded.by_agent",
                params![channel, root, name, by_agent],
            )?,
            None => self.conn.execute(
                "DELETE FROM thread_names WHERE channel = ?1 AND root = ?2",
                params![channel, root],
            )?,
        };
        Ok(())
    }

    /// スレッドの名前をすべて読みます（アーカイブしたチャンネルの物も）。
    pub(crate) fn load_thread_names(
        &self,
    ) -> rusqlite::Result<Vec<crate::thread_name::ThreadName>> {
        self.conn
            .prepare("SELECT channel, root, name, by_agent FROM thread_names")?
            .query_map([], |row| {
                Ok(crate::thread_name::ThreadName {
                    channel: row.get(0)?,
                    root: row.get(1)?,
                    name: row.get(2)?,
                    by_agent: row.get(3)?,
                })
            })?
            .collect()
    }

    /// 後で見る投稿をすべて書き直します（数は少ないので、一度消して入れ直す）。
    pub(crate) fn save_saved_posts(
        &mut self,
        items: &[crate::saved::SavedPost],
    ) -> rusqlite::Result<()> {
        let tx = self.write_transaction()?;
        tx.execute("DELETE FROM saved_posts", [])?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO saved_posts (post, channel, saved_at, remind_at, notified, done_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for item in items {
                insert.execute(params![
                    item.post,
                    item.channel,
                    item.saved_at as i64,
                    item.remind_at.map(|at| at as i64),
                    item.notified,
                    item.done_at.map(|at| at as i64),
                ])?;
            }
        }
        tx.commit()
    }

    /// 後で見る投稿をすべて読みます（並びは画面が決める）。
    pub(crate) fn load_saved_posts(&self) -> rusqlite::Result<Vec<crate::saved::SavedPost>> {
        let secs = |value: Option<i64>| value.map(|at| at.max(0) as u64);
        self.conn
            .prepare(
                "SELECT post, channel, saved_at, remind_at, notified, done_at FROM saved_posts
                 ORDER BY saved_at, post",
            )?
            .query_map([], |row| {
                Ok(crate::saved::SavedPost {
                    post: row.get(0)?,
                    channel: row.get(1)?,
                    saved_at: row.get::<_, i64>(2)?.max(0) as u64,
                    remind_at: secs(row.get(3)?),
                    notified: row.get(4)?,
                    done_at: secs(row.get(5)?),
                })
            })?
            .collect()
    }

    /// Claude Code の会話 ID を控えます（CLI から ID が分かったとき。控え済みなら何もしない）。
    pub(crate) fn record_claude_session(&mut self, id: &str) -> rusqlite::Result<()> {
        record_claude_session(&self.conn, id, store::now_secs() as i64)
    }

    /// 受け取った Claude Code の会話 ID を全部返します（既存の会話の取り込みの候補から外すため）。
    pub(crate) fn claude_sessions(&self) -> rusqlite::Result<std::collections::HashSet<String>> {
        self.conn
            .prepare("SELECT id FROM claude_sessions")?
            .query_map([], |row| row.get(0))?
            .collect()
    }

    // ---- エージェント ----

    /// エージェントを書きます。会話・履歴・待ち行列は、変わった行だけを書き、減った分を消します。
    /// 属するチャンネルを先に書いておきます（外部キー）。
    pub(crate) fn save_agent(&mut self, agent: &StoredAgent) -> rusqlite::Result<()> {
        let now = store::now_secs() as i64;
        let provider = agent
            .provider_session
            .as_ref()
            .map(|provider| store::provider_to_value(provider).to_string());
        let (icon_template, icon_path) = icon_columns(agent.icon.as_deref());
        let tx = self.write_transaction()?;
        // 取り込める種類の会話 ID は、エージェントが別の ID に移っても消えないよう、別の表にも控える。
        if let Some(session) = agent
            .provider_session
            .as_ref()
            .filter(|session| crate::provider::ConversationSource::importable(session.kind))
        {
            record_claude_session(&tx, &session.id, now)?;
        }
        tx.execute(
            "INSERT INTO agents (id, name, title, workspace, branch, persona, persona_prompt,
                icon_template, icon_path, permission_mode, created_at, updated_at, is_archived,
                archived_at, interrupted, provider_session, channel, added_folders, connection_id,
                model, builtins_off, context_size, effort, work_folders, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?16, ?8, ?9, ?10, ?11, ?12,
                CASE WHEN ?12 THEN ?11 END, ?13, ?14, ?15, ?17, ?18, ?19, ?20, ?21, ?22, ?23,
                (SELECT coalesce(max(position) + 1, 0) FROM agents WHERE channel = ?15))
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, title = excluded.title,
                channel = excluded.channel,
                workspace = excluded.workspace, branch = excluded.branch, persona = excluded.persona,
                persona_prompt = excluded.persona_prompt,
                icon_template = excluded.icon_template, icon_path = excluded.icon_path,
                permission_mode = excluded.permission_mode, updated_at = excluded.updated_at,
                archived_at = CASE
                    WHEN NOT excluded.is_archived THEN NULL
                    WHEN agents.is_archived THEN agents.archived_at
                    ELSE excluded.updated_at END,
                archived_with_channel = excluded.is_archived AND agents.archived_with_channel,
                is_archived = excluded.is_archived, interrupted = excluded.interrupted,
                provider_session = excluded.provider_session,
                added_folders = excluded.added_folders,
                connection_id = excluded.connection_id, model = excluded.model,
                builtins_off = excluded.builtins_off, context_size = excluded.context_size,
                effort = excluded.effort, work_folders = excluded.work_folders",
            params![
                agent.id,
                agent.name,
                agent.title,
                agent
                    .workspace
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                agent.branch,
                agent.persona,
                agent.persona_prompt,
                icon_path,
                crate::permission::STORED_MODE_ID,
                agent.created_at as i64,
                agent.updated_at as i64,
                agent.archived,
                agent.interrupted,
                provider,
                agent.channel,
                icon_template,
                paths_to_json(&agent.added_folders),
                agent.connection_id,
                agent.model,
                Value::from(agent.builtins_off.clone()).to_string(),
                agent.context_size.map(|size| size as i64),
                agent.effort,
                crate::work_folder::encode(&agent.work_folders),
            ],
        )?;
        let entries = agent.entries.iter().enumerate().map(|(at, entry)| {
            let mut value = store::entry_to_value(entry);
            store::add_mark(&mut value, agent.marks.get(&at));
            (kind_of(&value, "type"), value.to_string())
        });
        let messages = agent.history.iter().map(|message| {
            let value = store::message_to_value(message);
            (kind_of(&value, "role"), value.to_string())
        });
        match agent.conversation {
            store::Held::Full => {
                save_rows(&tx, Rows::ENTRIES, &agent.id, entries, now)?;
                save_rows(&tx, Rows::MESSAGES, &agent.id, messages, now)?;
            }
            // 見出しだけなら、保存した行は書き換えず、足した行だけを後ろに足す（読んでいない会話を空で上書きしない）。
            store::Held::Header => {
                append_rows(&tx, Rows::ENTRIES, &agent.id, entries, now)?;
                append_rows(&tx, Rows::MESSAGES, &agent.id, messages, now)?;
            }
        }
        let unsure = agent.unsure.iter().map(|delivery| (delivery, true));
        let waiting = agent.inbox.iter().map(|delivery| (delivery, false));
        let inbox = unsure.chain(waiting).map(|(delivery, unsure)| {
            let mut value = store::delivery_to_value(delivery);
            if unsure {
                value[UNSURE_KEY] = Value::Bool(true);
            }
            (String::new(), value.to_string())
        });
        save_rows(&tx, Rows::INBOX, &agent.id, inbox, now)?;
        tx.commit()
    }

    /// エージェントの Remote Control のセッションの ID を書きます（エージェントの行があるときだけ）。
    /// エージェントのほかの列とは別に書く（読み手が ID を受けた時に、会話を書き直さずに残す）。
    pub(crate) fn save_remote_session(
        &mut self,
        agent: &str,
        session: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE agents SET remote_session = ?2 WHERE id = ?1",
            params![agent, session],
        )?;
        Ok(())
    }

    /// エージェントごとの Remote Control のセッションの ID（まだつないでいないエージェントは入らない）。
    pub(crate) fn remote_sessions(
        &self,
    ) -> rusqlite::Result<std::collections::HashMap<String, String>> {
        let mut statement = self
            .conn
            .prepare("SELECT id, remote_session FROM agents WHERE remote_session IS NOT NULL")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    /// 投稿 `id` がもう無いか（消した・行が無い）。
    pub(crate) fn post_gone(&self, id: &str) -> rusqlite::Result<bool> {
        self.conn
            .prepare_cached(
                "SELECT NOT EXISTS (SELECT 1 FROM posts WHERE id = ?1 AND deleted_at IS NULL)",
            )?
            .query_row([id], |row| row.get(0))
    }

    /// エージェントの、接続に渡らないまま終わった依頼（`handover::Undelivered` の JSON の配列）を書きます。
    pub(crate) fn save_undelivered(&mut self, agent: &str, items: &Value) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE agents SET undelivered = ?2 WHERE id = ?1",
            params![agent, items.to_string()],
        )?;
        Ok(())
    }

    /// 保存した添付 `name` を、添付の名前を持つ所のどれかが指しているか（受け箱・渡らなかった依頼の控え・会話の添付・
    /// 下書き・予約した投稿・投稿。アーカイブした物も）。中身の読めない行が指していても残せるよう、JSON として解かずに
    /// 文字列で探します。元のファイル名を持つ物は `~` までで探します（uuid で 1 つに決まる。元の名前は JSON の書き方や
    /// ディスクの正規化で DB と形が変わることがある）。投稿済みの添付は起動のたびに探すので、投稿と予約を先に見ます。
    pub(crate) fn stored_name_used(&self, name: &str) -> rusqlite::Result<bool> {
        let name = name
            .split_inclusive(crate::post_file::SEPARATOR)
            .next()
            .unwrap_or(name);
        self.conn
            .prepare_cached(
                "SELECT 1 FROM posts WHERE instr(images, ?1)
                 UNION ALL SELECT 1 FROM scheduled_posts WHERE instr(images, ?1)
                 UNION ALL SELECT 1 FROM drafts WHERE instr(images, ?1)
                 UNION ALL SELECT 1 FROM agent_inbox WHERE instr(data, ?1)
                 UNION ALL SELECT 1 FROM agents WHERE instr(undelivered, ?1)
                 UNION ALL SELECT 1 FROM agent_entries WHERE kind = ?2 AND instr(data, ?1)
                 LIMIT 1",
            )?
            .exists(params![name, store::ATTACHED_FILES_KIND])
    }

    /// 接続に渡らないまま終わった依頼（無いエージェントは入らない）。
    pub(crate) fn undelivered(
        &self,
    ) -> rusqlite::Result<std::collections::HashMap<String, Vec<crate::handover::Undelivered>>>
    {
        let mut statement = self
            .conn
            .prepare("SELECT id, undelivered FROM agents WHERE undelivered <> '[]'")?;
        statement
            .query_map([], |row| {
                let value = serde_json::from_str(&row.get::<_, String>(1)?).unwrap_or(Value::Null);
                Ok((row.get(0)?, crate::handover::undelivered_from_value(&value)))
            })?
            .collect()
    }

    /// エージェントをすべて、見出しだけ読みます（会話の中身は `agent_conversation` で、要るときに読む）。並びは作った順。
    pub(crate) fn load_agents(&self) -> rusqlite::Result<Vec<StoredAgent>> {
        self.query_agents("1", [], store::Held::Header)
    }

    /// 1 人のエージェントを、会話の中身ごと読みます。
    pub(crate) fn agent(&self, id: &str) -> rusqlite::Result<Option<StoredAgent>> {
        Ok(self
            .query_agents("id = ?1", [id], store::Held::Full)?
            .into_iter()
            .next())
    }

    /// 1 人のエージェントの会話の中身を読みます。
    pub(crate) fn agent_conversation(&self, id: &str) -> rusqlite::Result<Conversation> {
        // 印の位置は、読めない行を飛ばしたあとの並びで数える。
        let (rows, times) = self.rows(Rows::ENTRIES, id, |value| {
            Some((
                store::entry_from_value(value)?,
                store::mark_from_value(value),
            ))
        })?;
        let (entries, marks): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let (history, _) = self.rows(Rows::MESSAGES, id, store::message_from_value)?;
        Ok(Conversation {
            entries,
            marks: marks
                .into_iter()
                .enumerate()
                .filter_map(|(at, mark)| Some((at, mark?)))
                .collect(),
            times,
            history,
        })
    }

    /// 1 人のエージェントの会話の、最後の見た目の行（無ければ `None`）。会話を読まずに、終わりの行を確かめるのに使う。
    pub(crate) fn last_entry(&self, id: &str) -> rusqlite::Result<Option<store::Entry>> {
        let text: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT data FROM agent_entries WHERE agent = ?1 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row([id], |row| row.get(0))
            .optional()?;
        Ok(text
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| store::entry_from_value(&value)))
    }

    fn query_agents<P: rusqlite::Params>(
        &self,
        filter: &str,
        params: P,
        held: store::Held,
    ) -> rusqlite::Result<Vec<StoredAgent>> {
        // 8 番目の欄は前の版の権限のモード（`permission_mode`）の場所。どのエージェントも auto で動くので読まず、
        // ほかの欄の番号を変えないよう NULL を置く。
        let mut statement = self.conn.prepare(&format!(
            "SELECT id, name, title, workspace, branch, persona, persona_prompt, icon_template,
                NULL, created_at, updated_at, is_archived, interrupted,
                provider_session, channel, icon_path, added_folders, connection_id, model,
                builtins_off, context_size, effort, outside_files, work_folders
             FROM agents WHERE {filter} ORDER BY created_at, id"
        ))?;
        let mut agents = statement
            .query_map(params, |row| {
                let provider: Option<String> = row.get(13)?;
                let provider = provider
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or(Value::Null);
                Ok(StoredAgent {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    channel: row.get(14)?,
                    title: row.get(2)?,
                    workspace: row.get::<_, Option<String>>(3)?.map(PathBuf::from),
                    branch: row.get(4)?,
                    added_folders: paths_from_json(&row.get::<_, String>(16)?),
                    persona: row.get(5)?,
                    persona_prompt: row.get(6)?,
                    icon: icon_id(row.get(7)?, row.get(15)?),
                    created_at: row.get::<_, i64>(9)? as u64,
                    updated_at: row.get::<_, i64>(10)? as u64,
                    archived: row.get(11)?,
                    interrupted: row.get(12)?,
                    conversation: held,
                    entries: Vec::new(),
                    marks: store::EntryMarks::new(),
                    history: Vec::new(),
                    provider_session: store::provider_from_value(&provider),
                    inbox: Vec::new(),
                    unsure: Vec::new(),
                    connection_id: row.get(17)?,
                    model: row.get(18)?,
                    builtins_off: serde_json::from_str(&row.get::<_, String>(19)?)
                        .unwrap_or_default(),
                    context_size: row.get::<_, Option<i64>>(20)?.map(|size| size as usize),
                    effort: row.get(21)?,
                    outside_files: outside_files_from(&row.get::<_, String>(22)?),
                    work_folders: crate::work_folder::decode(&row.get::<_, String>(23)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for agent in &mut agents {
            if held == store::Held::Full {
                let read = self.agent_conversation(&agent.id)?;
                (agent.entries, agent.marks, agent.history) =
                    (read.entries, read.marks, read.history);
            }
            let (inbox, _) = self.rows(Rows::INBOX, &agent.id, |value| {
                Some((
                    value[UNSURE_KEY] == true,
                    store::delivery_from_value(value)?,
                ))
            })?;
            for (unsure, delivery) in inbox {
                if unsure {
                    agent.unsure.push(delivery);
                } else {
                    agent.inbox.push(delivery);
                }
            }
        }
        Ok(agents)
    }

    /// エージェントの 1 件 1 行の表を、順に読みます（中身と、同じ並びの、行を初めて書いた時刻）。読めない行は飛ばします。
    fn rows<T>(
        &self,
        rows: Rows,
        agent: &str,
        convert: impl Fn(&Value) -> Option<T>,
    ) -> rusqlite::Result<(Vec<T>, Vec<u64>)> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT data, created_at FROM {} WHERE agent = ?1 ORDER BY seq",
            rows.table
        ))?;
        let items = statement
            .query_map([agent], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(items
            .iter()
            .filter_map(|(text, at)| {
                let value = serde_json::from_str::<Value>(text).ok()?;
                Some((convert(&value)?, *at))
            })
            .unzip())
    }

    // ---- エージェントのテンプレ ----

    /// テンプレを書きます（無ければ足し、あれば書き換えます）。
    pub(crate) fn save_template(&mut self, template: &StoredTemplate) -> rusqlite::Result<()> {
        let (icon_template, icon_path) = icon_columns(template.icon.as_deref());
        self.conn.execute(
            "INSERT INTO agent_templates (id, name, persona, persona_prompt, icon_template, icon_path,
                connection_id, model, builtins_off, created_at, updated_at, context_size, effort,
                position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                (SELECT coalesce(max(position) + 1, 0) FROM agent_templates))
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, persona = excluded.persona,
                persona_prompt = excluded.persona_prompt, icon_template = excluded.icon_template,
                icon_path = excluded.icon_path, connection_id = excluded.connection_id,
                model = excluded.model, builtins_off = excluded.builtins_off,
                context_size = excluded.context_size, effort = excluded.effort,
                updated_at = excluded.updated_at",
            params![
                template.id,
                template.name,
                template.persona,
                template.persona_prompt,
                icon_template,
                icon_path,
                template.connection_id,
                template.model,
                Value::from(template.builtins_off.clone()).to_string(),
                template.created_at as i64,
                template.updated_at as i64,
                template.context_size.map(|size| size as i64),
                template.effort,
            ],
        )?;
        Ok(())
    }

    /// テンプレを消します。
    pub(crate) fn delete_template(&mut self, id: &str) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM agent_templates WHERE id = ?1", [id])?;
        Ok(())
    }

    /// テンプレをすべて読みます。並びは足した順。
    pub(crate) fn load_templates(&self) -> rusqlite::Result<Vec<StoredTemplate>> {
        let mut statement = self.conn.prepare(
            "SELECT id, name, persona, persona_prompt, icon_template, icon_path, connection_id,
                model, builtins_off, created_at, updated_at, context_size, effort
             FROM agent_templates ORDER BY position, created_at, id",
        )?;
        statement
            .query_map([], |row| {
                Ok(StoredTemplate {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    persona: row.get(2)?,
                    persona_prompt: row.get(3)?,
                    icon: icon_id(row.get(4)?, row.get(5)?),
                    connection_id: row.get(6)?,
                    model: row.get(7)?,
                    builtins_off: serde_json::from_str(&row.get::<_, String>(8)?)
                        .unwrap_or_default(),
                    created_at: row.get::<_, i64>(9)? as u64,
                    updated_at: row.get::<_, i64>(10)? as u64,
                    context_size: row.get::<_, Option<i64>>(11)?.map(|size| size as usize),
                    effort: row.get(12)?,
                })
            })?
            .collect()
    }

    // ---- チャンネル ----

    /// チャンネルを、メンバーの並びと投稿ごと書きます。変わっていない投稿は書き直しません。
    /// メンバーは、そのチャンネルのアーカイブしていないエージェントなので、ここでは並び（`position`）だけを書きます。
    pub(crate) fn save_channel(&mut self, channel: &Channel) -> rusqlite::Result<()> {
        let tx = self.write_transaction()?;
        tx.execute(
            "INSERT INTO channels (id, name, master, created_at, updated_at, is_archived,
                archived_at, workspace, master_answers, master_hears_all, read_top, folders)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN ?6 THEN ?5 END, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, master = excluded.master,
                workspace = excluded.workspace, folders = excluded.folders,
                master_answers = excluded.master_answers,
                master_hears_all = excluded.master_hears_all,
                updated_at = excluded.updated_at,
                archived_at = CASE
                    WHEN NOT excluded.is_archived THEN NULL
                    WHEN channels.is_archived THEN channels.archived_at
                    ELSE excluded.updated_at END,
                is_archived = excluded.is_archived,
                read_top = excluded.read_top",
            params![
                channel.id,
                channel.name,
                channel.master,
                channel.created_at as i64,
                channel.updated_at as i64,
                channel.archived,
                channel
                    .workspace
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                CHANNEL_MASTER_ANSWERS,
                channel.master_hears_all,
                channel.read.top(),
                paths_to_json(&channel.folders),
            ],
        )?;
        {
            // アーカイブしたチャンネルのメンバーには、一緒にアーカイブした印を立てる。
            let mut member = tx.prepare(
                "UPDATE agents SET position = ?2,
                    archived_with_channel = archived_with_channel OR ?4
                 WHERE id = ?1 AND channel = ?3",
            )?;
            for (position, agent) in channel.members.iter().enumerate() {
                member.execute(params![
                    agent,
                    position as i64,
                    channel.id,
                    channel.archived
                ])?;
            }
            let mut post = tx.prepare(
                "INSERT INTO posts (id, channel, parent, author, text, created_at, position,
                    mentions, quiet, reactions, edited_at, deleted_at, images, card, quote, files)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(id) DO UPDATE SET text = excluded.text, position = excluded.position,
                    mentions = excluded.mentions, quiet = excluded.quiet,
                    reactions = excluded.reactions, edited_at = excluded.edited_at,
                    deleted_at = excluded.deleted_at, images = excluded.images,
                    card = excluded.card, files = excluded.files
                 WHERE posts.text IS NOT excluded.text OR posts.position IS NOT excluded.position
                    OR posts.mentions IS NOT excluded.mentions OR posts.quiet IS NOT excluded.quiet
                    OR posts.reactions IS NOT excluded.reactions
                    OR posts.edited_at IS NOT excluded.edited_at
                    OR posts.deleted_at IS NOT excluded.deleted_at
                    OR posts.images IS NOT excluded.images
                    OR posts.card IS NOT excluded.card
                    OR posts.files IS NOT excluded.files",
            )?;
            // 位置は、チャンネル全体の中の位置（手元に持つ窓の頭の位置から数える）。窓より前の投稿には触れない。
            let first = channel.posts.first();
            let mut deleted = Vec::new();
            for (position, item) in (first..).zip(channel.posts.iter()) {
                let written = post.execute(params![
                    item.id,
                    channel.id,
                    item.parent,
                    author_column(&item.author),
                    item.text,
                    item.created_at as i64,
                    position as i64,
                    json!(
                        item.mentions
                            .iter()
                            .map(channel::member_to_value)
                            .collect::<Vec<_>>()
                    )
                    .to_string(),
                    end_marks(&item.quiet),
                    channel::reactions_to_value(&item.reactions).to_string(),
                    item.edited_at.map(|at| at as i64),
                    item.deleted_at.map(|at| at as i64),
                    json!(item.images).to_string(),
                    item.card
                        .as_ref()
                        .map(|card| crate::card::to_value(card).to_string()),
                    // 引用は投稿したあとに変わらないので、上の書き直す列には入れない（書いた人・親と同じ）。
                    item.quote.as_ref().map(PostQuote::encode),
                    json!(item.files).to_string(),
                ])?;
                // 前から消してあって変わらない投稿は、書かれない（0 行）。
                if written > 0 && item.deleted() {
                    deleted.push(&item.id);
                }
            }
            // 消したことと一緒に書く（片方だけが残らない。書けなければ、次に消したことを書けたときに落とす）。
            for id in deleted {
                forget_quoted_parts(&tx, id)?;
            }
        }
        tx.commit()
    }

    /// 1 つの場所の既読の印だけを書きます（読むたびに投稿ごと書き直さないための軽い保存）。チャンネル直下の印は
    /// `save_channel` でも書きます。スレッドの印はここだけで書きます（印は進むだけで、外すことは無い）。
    pub(crate) fn save_read_mark(
        &mut self,
        channel: &str,
        place: channel::ReadPlace,
        post: &str,
    ) -> rusqlite::Result<()> {
        match place {
            channel::ReadPlace::Top => self.conn.execute(
                "UPDATE channels SET read_top = ?2 WHERE id = ?1",
                params![channel, post],
            )?,
            channel::ReadPlace::Thread(root) => self.conn.execute(
                "INSERT INTO thread_reads (channel, root, post) VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel, root) DO UPDATE SET post = excluded.post",
                params![channel, root, post],
            )?,
        };
        Ok(())
    }

    /// アーカイブしたチャンネルの（最後に変えた時刻・ID・名前）。投稿やメンバーは読みません。
    pub(crate) fn archived_channels(&self) -> rusqlite::Result<Vec<(u64, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT updated_at, id, name FROM channels WHERE is_archived ORDER BY created_at, id",
        )?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get(1)?, row.get(2)?))
            })?
            .collect()
    }

    /// チャンネルに属するエージェント（アーカイブしたものも）の ID。古いアーカイブを消すときに、メンバーの様子を見るのに使います。
    pub(crate) fn channel_agents(&self, channel: &str) -> rusqlite::Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT id FROM agents WHERE channel = ?1 ORDER BY position, created_at, id",
        )?;
        statement.query_map([channel], |row| row.get(0))?.collect()
    }

    /// チャンネルの最後に動いた時刻を書き換えます（古いアーカイブを消すテストで、時計を進める代わりに使う）。
    #[cfg(test)]
    pub(crate) fn set_channel_updated_at(&self, id: &str, at: u64) {
        self.conn
            .execute(
                "UPDATE channels SET updated_at = ?1 WHERE id = ?2",
                params![at as i64, id],
            )
            .unwrap();
    }

    /// 消し始めて途中で止まった形を作ります（テスト用）: 印を書き、投稿だけを先に消しておく。
    #[cfg(test)]
    pub(crate) fn interrupt_channel_deletion(&self, id: &str, images: &[&str]) {
        self.conn
            .execute(
                "INSERT INTO archive_deletions (kind, id, images, avatars, started_at)
                 VALUES (?1, ?2, ?3, '[]', 0)",
                params![
                    crate::archive_retention::Kind::Channel.id(),
                    id,
                    json!(images).to_string()
                ],
            )
            .unwrap();
        self.conn
            .execute("DELETE FROM posts WHERE channel = ?1", [id])
            .unwrap();
    }

    /// エージェントの最後に動いた時刻を書き換えます（古いアーカイブを消すテストとスクショで、時計を進める代わりに使う）。
    #[cfg(test)]
    pub(crate) fn set_agent_updated_at(&self, id: &str, at: u64) {
        self.conn
            .execute(
                "UPDATE agents SET updated_at = ?1 WHERE id = ?2",
                params![at as i64, id],
            )
            .unwrap();
    }

    /// アーカイブしたチャンネルを、会話・メンバーのエージェント（会話・メモ・予約）・チャンネルのメモ・予約した投稿ごと
    /// 消します（外部キーの ON DELETE CASCADE）。外部キーの無いワークフローの実行の記録も消します。
    /// 消した行だけが使っていた画像とアバターのファイル（ほかの行が参照していないもの）を返します（ファイルは消さない）。
    /// 戻されていれば（アーカイブしていなければ）何もせず `None` を返します。
    ///
    /// 投稿や会話の多いチャンネルでも、ほかのつながり（画面の糸の保存）を長く待たせないよう、投稿・会話・モデルの履歴を
    /// `DELETE_BATCH` 行ずつ別のトランザクションで先に消し、最後のトランザクションで残りを消します。
    ///
    /// 確かめ直しの分け方: 消すかどうか（設定の日数・作業中・予約・受け箱など）は、画面と糸が `archive_retention::decide`
    /// で決めます（糸は自分の番が来たときに決め直す）。ここは、消し始めの印を書くトランザクションで「消してよい形か」
    /// （アーカイブしているか）だけを確かめ、印を書いたあと（もう戻せない）の分けたトランザクションでは「行がまだあるか」
    /// だけを確かめ直します。途中でやめると半分消えた形が残るので、印を書いたら消し切ります（止まっても、起動したら続ける）。
    pub(crate) fn delete_archived_channel(
        &mut self,
        id: &str,
    ) -> rusqlite::Result<Option<Vec<Orphan>>> {
        // 消し始めの印を書き、消す行が使っているファイルを集めて印に持たせる（少しずつ消すと、最後には投稿が残って
        // いないため。途中で止まって起動し直しても、印から読み直して取り残さない）。
        let collect = |conn: &Connection| -> rusqlite::Result<(Vec<String>, Vec<String>)> {
            let images = conn
                .prepare(
                    "SELECT DISTINCT image.value FROM posts, json_each(posts.images) AS image
                         WHERE posts.channel = ?1
                     UNION
                     SELECT DISTINCT image.value FROM scheduled_posts, json_each(scheduled_posts.images) AS image
                         WHERE scheduled_posts.channel = ?1
                     UNION
                     SELECT DISTINCT image.value FROM agent_inbox, json_each(agent_inbox.data, '$.images') AS image
                         WHERE json_valid(agent_inbox.data)
                             AND agent_inbox.agent IN (SELECT id FROM agents WHERE channel = ?1)
                     UNION
                     SELECT DISTINCT file.value FROM agent_entries, json_each(agent_entries.data, '$.files') AS file
                         WHERE agent_entries.kind = ?2 AND json_valid(agent_entries.data)
                             AND agent_entries.agent IN (SELECT id FROM agents WHERE channel = ?1)",
                )?
                .query_map([id, store::ATTACHED_FILES_KIND], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            // メンバーと、前に消したメンバー（名簿。チャンネルと一緒に消える）のアバター。
            let avatars = conn
                .prepare(
                    "SELECT icon_path FROM agents WHERE channel = ?1 AND icon_path IS NOT NULL
                     UNION
                     SELECT icon_path FROM departed_agents WHERE channel = ?1 AND icon_path IS NOT NULL",
                )?
                .query_map([id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((images, avatars))
        };
        let deletable = |conn: &Connection| channel_archived(conn, id);
        let Some((images, avatars)) = self.begin_deletion(
            crate::archive_retention::Kind::Channel,
            id,
            &deletable,
            &collect,
        )?
        else {
            return Ok(None);
        };
        // 大きな表を少しずつ消す。印を書いたあとは戻せないので、行がまだあるかだけを確かめ直す。
        let still = |conn: &Connection| channel_exists(conn, id);
        if !self.delete_in_batches(
            &still,
            id,
            &[
                "DELETE FROM posts WHERE rowid IN
                    (SELECT rowid FROM posts WHERE channel = ?1 LIMIT ?2)",
                "DELETE FROM agent_entries WHERE (agent, seq) IN
                    (SELECT agent, seq FROM agent_entries
                     WHERE agent IN (SELECT id FROM agents WHERE channel = ?1) LIMIT ?2)",
                "DELETE FROM agent_messages WHERE (agent, seq) IN
                    (SELECT agent, seq FROM agent_messages
                     WHERE agent IN (SELECT id FROM agents WHERE channel = ?1) LIMIT ?2)",
            ],
        )? {
            self.forget_deletion(crate::archive_retention::Kind::Channel, id)?;
            return Ok(None);
        }
        let tx = self.write_transaction()?;
        if !channel_exists(&tx, id)? {
            forget_deletion(&tx, crate::archive_retention::Kind::Channel, id)?;
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "DELETE FROM workflow_runs WHERE agent IN (SELECT id FROM agents WHERE channel = ?1)",
            [id],
        )?;
        // メンバーを消し始めた印も、チャンネルと一緒に消える。
        tx.execute(
            "DELETE FROM archive_deletions
             WHERE kind = ?2 AND id IN (SELECT id FROM agents WHERE channel = ?1)",
            params![id, crate::archive_retention::Kind::Agent.id()],
        )?;
        tx.execute("DELETE FROM agents WHERE channel = ?1", [id])?;
        tx.execute("DELETE FROM channels WHERE id = ?1", [id])?;
        forget_deletion(&tx, crate::archive_retention::Kind::Channel, id)?;
        // 消したあとも、ほかの行が参照していれば残す。
        let orphans = unused_files(&tx, images, avatars)?;
        tx.commit()?;
        Ok(Some(orphans))
    }

    /// 生きているチャンネルの中でアーカイブしたエージェントを、会話・メモ・予約・届いたメンションごと消します。
    /// 名前と顔は名簿（`departed_agents`）に残し、チャンネルに残る投稿の書き手を出せるようにします（アバターのファイルは
    /// 名簿が使うので残す）。届いたメンションの画像のうち、ほかの行が参照していないものを返します（ファイルは消さない）。
    /// 消せない形（戻した・チャンネルごとアーカイブした・チャンネルマスター・もう無い）なら何もせず `None`。
    /// 会話とモデルの履歴は、チャンネルと同じく `DELETE_BATCH` 行ずつ別のトランザクションで先に消します。
    pub(crate) fn delete_archived_agent(
        &mut self,
        id: &str,
    ) -> rusqlite::Result<Option<Vec<Orphan>>> {
        let collect = |conn: &Connection| -> rusqlite::Result<(Vec<String>, Vec<String>)> {
            let images = conn
                .prepare(
                    "SELECT DISTINCT image.value FROM agent_inbox, json_each(agent_inbox.data, '$.images') AS image
                         WHERE json_valid(agent_inbox.data) AND agent_inbox.agent = ?1
                     UNION
                     SELECT DISTINCT file.value FROM agent_entries, json_each(agent_entries.data, '$.files') AS file
                         WHERE agent_entries.agent = ?1 AND agent_entries.kind = ?2
                             AND json_valid(agent_entries.data)",
                )?
                .query_map([id, store::ATTACHED_FILES_KIND], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((images, Vec::new()))
        };
        let deletable = |conn: &Connection| agent_deletable(conn, id);
        let Some((images, _)) = self.begin_deletion(
            crate::archive_retention::Kind::Agent,
            id,
            &deletable,
            &collect,
        )?
        else {
            return Ok(None);
        };
        // 印を書いたあとは戻せないので、行がまだあるかだけを確かめ直す。
        let still = |conn: &Connection| agent_exists(conn, id);
        if !self.delete_in_batches(
            &still,
            id,
            &[
                "DELETE FROM agent_entries WHERE (agent, seq) IN
                    (SELECT agent, seq FROM agent_entries WHERE agent = ?1 LIMIT ?2)",
                "DELETE FROM agent_messages WHERE (agent, seq) IN
                    (SELECT agent, seq FROM agent_messages WHERE agent = ?1 LIMIT ?2)",
            ],
        )? {
            self.forget_deletion(crate::archive_retention::Kind::Agent, id)?;
            return Ok(None);
        }
        let tx = self.write_transaction()?;
        if !agent_exists(&tx, id)? {
            forget_deletion(&tx, crate::archive_retention::Kind::Agent, id)?;
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "INSERT OR REPLACE INTO departed_agents
                (id, channel, name, icon_template, icon_path, departed_at)
             SELECT id, channel, name, icon_template, icon_path, ?2 FROM agents WHERE id = ?1",
            params![id, store::now_secs() as i64],
        )?;
        tx.execute("DELETE FROM workflow_runs WHERE agent = ?1", [id])?;
        tx.execute("DELETE FROM agents WHERE id = ?1", [id])?;
        forget_deletion(&tx, crate::archive_retention::Kind::Agent, id)?;
        let orphans = unused_files(&tx, images, Vec::new())?;
        tx.commit()?;
        Ok(Some(orphans))
    }

    /// 消し始めの印を書きます。印がもうあれば（途中で止まって起動し直した）、印に持たせたファイルの一覧を返します。
    /// 無ければ、`deletable` で消してよい形かを確かめ、`collect` で消すものが使っているファイルを集め、印と一緒に書きます。
    /// 消してよい形でなければ何もせず `None`。印を書いたあとは戻せません（戻す操作が `deletion_started` で断る）。
    fn begin_deletion(
        &mut self,
        kind: crate::archive_retention::Kind,
        id: &str,
        deletable: &dyn Fn(&Connection) -> rusqlite::Result<bool>,
        collect: &dyn Fn(&Connection) -> rusqlite::Result<DeletionFiles>,
    ) -> rusqlite::Result<Option<DeletionFiles>> {
        let started = |conn: &Connection| -> rusqlite::Result<Option<(Vec<String>, Vec<String>)>> {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT images, avatars FROM archive_deletions WHERE kind = ?1 AND id = ?2",
                    params![kind.id(), id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            // 印のファイルの一覧が読めなければ、どのファイルも消さない側に倒す（空の一覧。行は消し切る）。
            Ok(row.map(|(images, avatars)| {
                (
                    serde_json::from_str(&images).unwrap_or_default(),
                    serde_json::from_str(&avatars).unwrap_or_default(),
                )
            }))
        };
        if let Some(files) = started(&self.conn)? {
            return Ok(Some(files));
        }
        if !deletable(&self.conn)? {
            return Ok(None);
        }
        // 集めるのは書き込みの錠の外で（投稿の多いチャンネルでは時間がかかり、画面の糸の保存を待たせるため）。
        // アーカイブしたものの投稿や受け箱は増えないので、錠を取ってから確かめ直すのは印と消してよい形だけでよい。
        let (images, avatars) = collect(&self.conn)?;
        let tx = self.write_transaction()?;
        let files = match started(&tx)? {
            Some(files) => files,
            None => {
                if !deletable(&tx)? {
                    return Ok(None);
                }
                tx.execute(
                    "INSERT INTO archive_deletions (kind, id, images, avatars, started_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        kind.id(),
                        id,
                        json!(images).to_string(),
                        json!(avatars).to_string(),
                        store::now_secs() as i64
                    ],
                )?;
                (images, avatars)
            }
        };
        tx.commit()?;
        Ok(Some(files))
    }

    /// 消し始めの印を消します（消すものがもう無かったとき）。
    fn forget_deletion(
        &mut self,
        kind: crate::archive_retention::Kind,
        id: &str,
    ) -> rusqlite::Result<()> {
        let tx = self.write_transaction()?;
        forget_deletion(&tx, kind, id)?;
        tx.commit()
    }

    /// 消し始めていて、まだ消し終わっていないもの（起動したら、最初の片付けを待たずに続きを消し切る）。
    pub(crate) fn started_deletions(
        &self,
    ) -> rusqlite::Result<Vec<(crate::archive_retention::Kind, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT kind, id FROM archive_deletions ORDER BY started_at, kind, id")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // この版の知らない種類の印は、ここでは扱わない（読み飛ばすだけで、印は消さない）。
        Ok(rows
            .into_iter()
            .filter_map(|(kind, id)| {
                crate::archive_retention::Kind::from_id(&kind).map(|kind| (kind, id))
            })
            .collect())
    }

    /// 消し始めたか（印があるか）。印のあるものは戻せません。読めなければ、消し始めた側（戻さない側）に倒します
    /// （半分消えたものを戻さないため）。
    pub(crate) fn deletion_started(&self, kind: crate::archive_retention::Kind, id: &str) -> bool {
        self.conn
            .prepare_cached("SELECT 1 FROM archive_deletions WHERE kind = ?1 AND id = ?2")
            .and_then(|mut statement| statement.exists(params![kind.id(), id]))
            .unwrap_or(true)
    }

    /// 大きな表の行を、`DELETE_BATCH` 行ずつ別のトランザクションで消します（`statements` は ?1 に `id`、?2 に行の数）。
    /// どのトランザクションの中でも `still` で消してよいかを確かめ直し、だめなら偽を返してやめます。
    /// 錠を放したすぐあとに取り直すと、待っているほかのつながり（間をあけて取りに来る）がいつまでも取れないので、
    /// トランザクションの間に `DELETE_BATCH_PAUSE` をあけます。
    fn delete_in_batches(
        &mut self,
        still: &dyn Fn(&Connection) -> rusqlite::Result<bool>,
        id: &str,
        statements: &[&str],
    ) -> rusqlite::Result<bool> {
        loop {
            let tx = self.write_transaction()?;
            if !still(&tx)? {
                return Ok(false);
            }
            let mut counts = Vec::with_capacity(statements.len());
            for statement in statements {
                counts.push(tx.execute(statement, params![id, DELETE_BATCH as i64])?);
            }
            tx.commit()?;
            #[cfg(test)]
            AFTER_DELETE_BATCH.with_borrow_mut(|hook| {
                if let Some(hook) = hook {
                    hook(&counts);
                }
            });
            if counts.iter().sum::<usize>() == 0 {
                return Ok(true);
            }
            std::thread::sleep(DELETE_BATCH_PAUSE);
        }
    }

    /// エージェントの受け箱に、まだ始めていない依頼が残っているか（残っていれば、古いアーカイブとして消さない）。
    pub(crate) fn has_inbox(&self, agent: &str) -> rusqlite::Result<bool> {
        self.conn
            .prepare_cached("SELECT 1 FROM agent_inbox WHERE agent = ?1")?
            .exists([agent])
    }

    /// エージェントの「フォルダの外」の一覧を書きます（`save_agent` とは別に、足したり消したりするたびに書く）。
    /// エージェントの行がまだ無ければ書かずに偽を返します。
    pub(crate) fn save_outside_files(
        &mut self,
        agent: &str,
        files: &[crate::outside_reads::Entry],
    ) -> rusqlite::Result<bool> {
        let value = Value::from(
            files
                .iter()
                .map(crate::outside_reads::Entry::to_value)
                .collect::<Vec<_>>(),
        );
        let tx = self.write_transaction()?;
        let changed = tx.execute(
            "UPDATE agents SET outside_files = ?2 WHERE id = ?1",
            params![agent, value.to_string()],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// 消すもの（`deleting` のエージェントと、`deleting_channel` のチャンネル）のほかに、`path` の worktree か、その下の
    /// フォルダを使っているものがあるか（worktree を片付けてよいかの確かめ）。エージェントの作業フォルダと追加フォルダ、
    /// チャンネルの作業フォルダを見ます。書き方の違い（シンボリックリンク・/var と /private/var・末尾の /）は正規化して
    /// 比べます。worktree の上のフォルダ（チャンネルの作業フォルダのリポジトリなど）は「使っている」に数えません。
    /// データベースが読めない・`path` を正規化できないときは、片付けない側（使っている）に倒します。
    pub(crate) fn workspace_in_use(
        &self,
        path: &Path,
        deleting: &[String],
        deleting_channel: Option<&str>,
    ) -> bool {
        let Ok(target) = path.canonicalize() else {
            return true;
        };
        let used = || -> rusqlite::Result<Vec<String>> {
            let mut folders = Vec::new();
            let mut statement = self
                .conn
                .prepare("SELECT id, workspace, added_folders, work_folders FROM agents")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (id, workspace, added, work) = row?;
                if deleting.contains(&id) {
                    continue;
                }
                folders.extend(workspace);
                let work = crate::work_folder::decode(&work).into_iter();
                folders.extend(work.map(|folder| folder.path.to_string_lossy().into_owned()));
                // 追加フォルダが読めなければ、worktree そのものを使っている扱いにする（片付けない側）。
                match serde_json::from_str::<Vec<String>>(&added) {
                    Ok(added) => folders.extend(added),
                    Err(_) => folders.push(target.to_string_lossy().into_owned()),
                }
            }
            let mut statement = self
                .conn
                .prepare("SELECT id, workspace, folders FROM channels")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (id, workspace, others) = row?;
                if deleting_channel != Some(id.as_str()) {
                    folders.extend(workspace);
                    let others = paths_from_json(&others).into_iter();
                    folders.extend(others.map(|path| path.to_string_lossy().into_owned()));
                }
            }
            Ok(folders)
        };
        let Ok(folders) = used() else {
            return true;
        };
        folders
            .iter()
            .any(|folder| normalized(Path::new(folder)).starts_with(&target))
    }

    /// 消したエージェントの名前と顔の名簿（読み込むときに、アーカイブしたエージェントと同じ所に並べる）。
    pub(crate) fn departed_agents(&self) -> rusqlite::Result<Vec<DepartedAgent>> {
        let mut statement = self.conn.prepare(
            "SELECT id, channel, name, icon_template, icon_path, departed_at
             FROM departed_agents ORDER BY id",
        )?;
        statement
            .query_map([], |row| {
                Ok(DepartedAgent {
                    id: row.get(0)?,
                    channel: row.get(1)?,
                    name: row.get(2)?,
                    icon: icon_id(row.get(3)?, row.get(4)?),
                    departed_at: row.get::<_, i64>(5)? as u64,
                })
            })?
            .collect()
    }

    /// 生きている（アーカイブしていない）チャンネルの中でアーカイブしたエージェントの（最後に動いた時刻・ID・名前・
    /// チャンネルの ID）。チャンネルマスターは除きます（消さない）。
    pub(crate) fn archived_agents_in_open_channels(
        &self,
    ) -> rusqlite::Result<Vec<(u64, String, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT agents.updated_at, agents.id, agents.name, agents.channel
             FROM agents JOIN channels ON channels.id = agents.channel
             WHERE agents.is_archived AND NOT channels.is_archived AND channels.master != agents.id
             ORDER BY agents.created_at, agents.id",
        )?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u64,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                ))
            })?
            .collect()
    }

    /// データベースのファイルの場所（メモリの上のデータベースなら `None`）。裏の糸で別のつながりを開くのに使います。
    pub(crate) fn file_path(&self) -> Option<PathBuf> {
        self.conn
            .path()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// 下書きをすべて書き直します（場所の数は少ないので、一度消して入れ直す）。
    pub(crate) fn save_drafts(&mut self, drafts: &[StoredDraft]) -> rusqlite::Result<()> {
        let tx = self.write_transaction()?;
        tx.execute("DELETE FROM drafts", [])?;
        tx.execute("DELETE FROM draft_quotes", [])?;
        {
            let mut quotes = tx.prepare(
                "INSERT INTO draft_quotes (kind, id, text, quotes) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO drafts (kind, id, channel, text, images, pastes, updated_at, quote)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            let now = store::now_secs() as i64;
            for draft in drafts {
                insert.execute(params![
                    draft.kind,
                    draft.id,
                    draft.channel,
                    draft.text,
                    json!(draft.images).to_string(),
                    json!(draft.pastes).to_string(),
                    now,
                    draft.quote.as_ref().map(PostQuote::encode)
                ])?;
                quotes.execute(params![
                    draft.kind,
                    draft.id,
                    draft.text,
                    crate::judge::TextPart::list_value(&draft.inserted).to_string()
                ])?;
            }
        }
        tx.commit()
    }

    /// 下書きをすべて読みます（並びは種類と ID の順。種類の名前は読む側が確かめる）。
    pub(crate) fn load_drafts(&self) -> rusqlite::Result<Vec<StoredDraft>> {
        let list = |text: String| -> Vec<String> {
            serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
        };
        self.conn
            .prepare(
                "SELECT d.kind, d.id, d.channel, d.text, d.images, d.pastes, d.quote, q.quotes
                 FROM drafts d
                 LEFT JOIN draft_quotes q
                     ON q.kind = d.kind AND q.id = d.id AND q.text = d.text
                 ORDER BY d.kind, d.id",
            )?
            .query_map([], |row| {
                Ok(StoredDraft {
                    kind: row.get(0)?,
                    id: row.get(1)?,
                    channel: row.get(2)?,
                    text: row.get(3)?,
                    images: list(row.get(4)?),
                    pastes: list(row.get(5)?),
                    quote: quote_from_column(row.get(6)?),
                    // 行が無ければ（以前のバージョンの下書き）、分けられない文。
                    inserted: row
                        .get::<_, Option<String>>(7)?
                        .and_then(|inserted| serde_json::from_str(&inserted).ok())
                        .and_then(|inserted| crate::judge::TextPart::list_from(&inserted)),
                })
            })?
            .collect()
    }

    /// 読むだけの別のつながりで開きます（裏の糸で投稿を探すため。形を直さない・書かない）。WAL なので、画面の糸が
    /// 書いている間も読めます。
    pub(crate) fn open_reader(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self { conn })
    }

    /// チャンネルを、アーカイブした物も含めてすべて、投稿ごと読みます（テストで保存の形を確かめるのに使う）。
    #[cfg(test)]
    pub(crate) fn load_channels(&self) -> rusqlite::Result<Vec<Channel>> {
        self.query_channels("1", [])
    }

    /// 開いている（アーカイブしていない）チャンネルを、投稿ごと読みます。アーカイブしたチャンネルの投稿は読みません
    /// （戻すときに `channel` で読む）。並びは作った順。
    pub(crate) fn open_channels(&self) -> rusqlite::Result<Vec<Channel>> {
        self.query_channels("NOT is_archived", [])
    }

    /// 1 つのチャンネルを、投稿ごと読みます（アーカイブしたチャンネルを戻すとき）。
    pub(crate) fn channel(&self, id: &str) -> rusqlite::Result<Option<Channel>> {
        Ok(self.query_channels("id = ?1", [id])?.into_iter().next())
    }

    /// 保存してあるチャンネル（アーカイブした物も）の ID。
    pub(crate) fn channel_ids(&self) -> rusqlite::Result<Vec<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT id FROM channels ORDER BY created_at, id")?;
        statement.query_map([], |row| row.get(0))?.collect()
    }

    /// 消していない投稿（アーカイブしたチャンネルの物も）の ID。
    pub(crate) fn live_post_ids(&self) -> rusqlite::Result<std::collections::HashSet<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT id FROM posts WHERE deleted_at IS NULL")?;
        statement.query_map([], |row| row.get(0))?.collect()
    }

    // ---- 窓の外の投稿も読む物（エージェントの履歴のツール）のための読み口 ----
    // 手元の投稿から読む `Channel` のメソッドと同じ答えを返します（`app` のテストで比べる）。

    /// チャンネルの投稿のうち、ID が `ids` の物と、その全体の中の位置（無い物は入らない。並びは決めない）。
    pub(crate) fn posts_by_ids(
        &self,
        channel: &str,
        ids: &[String],
    ) -> rusqlite::Result<Vec<(usize, Post)>> {
        let mut statement = self.conn.prepare_cached(&posts_by_ids_sql())?;
        statement
            .query_map(params![channel, json!(ids).to_string()], |row| {
                Ok((
                    row.get::<_, i64>(POST_COLUMN_COUNT)? as usize,
                    post_from_row(row)?,
                ))
            })?
            .collect()
    }

    /// チャンネルの、全体の位置が `[from, to)` の投稿（位置の順）。窓を広げる・区切りの要約を作るとき（裏の糸）に
    /// 読みます。
    pub(crate) fn posts_range(
        &self,
        channel: &str,
        from: usize,
        to: usize,
    ) -> rusqlite::Result<Vec<Post>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {POST_COLUMNS} FROM posts
             WHERE channel = ?1 AND position >= ?2 AND position < ?3 ORDER BY position"
        ))?;
        statement
            .query_map(params![channel, from as i64, to as i64], post_from_row)?
            .collect()
    }

    /// チャンネルの、全体の位置が `before` より前で、直下に出る最後の投稿（消した根は、消していない返信があるときだけ。
    /// `Channel::top_level` と同じ）。窓の頭の行の日付の区切りとまとめを決めるのに使います。
    pub(crate) fn last_top_before(
        &self,
        channel: &str,
        before: usize,
    ) -> rusqlite::Result<Option<Post>> {
        let columns = POST_COLUMNS
            .split(',')
            .map(|column| format!("p.{}", column.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        self.conn
            .prepare_cached(&format!(
                "SELECT {columns} FROM posts p
                 WHERE p.channel = ?1 AND p.position < ?2 AND p.parent IS NULL
                   AND (p.deleted_at IS NULL OR EXISTS (
                     SELECT 1 FROM posts r WHERE r.parent = p.id AND r.deleted_at IS NULL))
                 ORDER BY p.position DESC LIMIT 1"
            ))?
            .query_row(params![channel, before as i64], post_from_row)
            .optional()
    }

    /// 投稿 `id` が属するチャンネルの ID（アーカイブしたチャンネルの物も）。無ければ `None`。
    pub(crate) fn post_channel(&self, id: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .prepare_cached("SELECT channel FROM posts WHERE id = ?1")?
            .query_row([id], |row| row.get(0))
            .optional()
    }

    /// チャンネルの投稿 `id` と、その位置（チャンネル全体の中の位置）。無ければ `None`。
    pub(crate) fn post(&self, channel: &str, id: &str) -> rusqlite::Result<Option<(usize, Post)>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {POST_COLUMNS}, position FROM posts WHERE channel = ?1 AND id = ?2"
        ))?;
        statement
            .query_row([channel, id], |row| {
                Ok((
                    row.get::<_, i64>(POST_COLUMN_COUNT)? as usize,
                    post_from_row(row)?,
                ))
            })
            .optional()
    }

    /// 手元に持っていない（窓の外の）投稿を書き直し、チャンネルの最後に動いた時刻（`updated_at`）も同じ
    /// トランザクションで書きます（位置と書いた人・親は変えない）。
    pub(crate) fn save_posts<'a>(
        &mut self,
        channel: &str,
        posts: impl IntoIterator<Item = &'a Post>,
        updated_at: u64,
    ) -> rusqlite::Result<()> {
        let tx = self.write_transaction()?;
        tx.execute(
            "UPDATE channels SET updated_at = ?2 WHERE id = ?1",
            params![channel, updated_at as i64],
        )?;
        for post in posts {
            tx.prepare_cached(
                "UPDATE posts SET text = ?3, mentions = ?4, quiet = ?5, reactions = ?6,
                    edited_at = ?7, deleted_at = ?8, images = ?9, card = ?10, files = ?11
                 WHERE channel = ?1 AND id = ?2",
            )?
            .execute(params![
                channel,
                post.id,
                post.text,
                json!(
                    post.mentions
                        .iter()
                        .map(channel::member_to_value)
                        .collect::<Vec<_>>()
                )
                .to_string(),
                end_marks(&post.quiet),
                channel::reactions_to_value(&post.reactions).to_string(),
                post.edited_at.map(|at| at as i64),
                post.deleted_at.map(|at| at as i64),
                json!(post.images).to_string(),
                post.card
                    .as_ref()
                    .map(|card| crate::card::to_value(card).to_string()),
                json!(post.files).to_string(),
            ])?;
            if post.deleted() {
                forget_quoted_parts(&tx, &post.id)?;
            }
        }
        tx.commit()
    }

    /// 投稿が属するスレッドの根の ID（チャンネル直下の投稿なら、その投稿自身）。無ければ `None`。
    pub(crate) fn post_root(&self, channel: &str, id: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .prepare_cached(
                "SELECT coalesce(parent, id) FROM posts WHERE channel = ?1 AND id = ?2",
            )?
            .query_row([channel, id], |row| row.get(0))
            .optional()
    }

    /// スレッドの根（消していても。あれば先頭）と、消していない返信（作った順）。
    pub(crate) fn thread_posts(&self, channel: &str, root: &str) -> rusqlite::Result<Vec<Post>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {POST_COLUMNS} FROM posts
             WHERE channel = ?1 AND (id = ?2 OR (parent = ?2 AND deleted_at IS NULL))
             ORDER BY id = ?2 DESC, position"
        ))?;
        statement
            .query_map([channel, root], post_from_row)?
            .collect()
    }

    /// チャンネル直下の投稿を新しい順に、`before`（根の ID）より前から `limit` 件と、それぞれの消していない返信の数。
    /// 消した投稿は、返信が残っているものだけ（`Channel::top_level` と同じ）。`before` が直下に出る投稿でなければ空。
    pub(crate) fn top_level_page(
        &self,
        channel: &str,
        before: Option<&str>,
        limit: usize,
    ) -> rusqlite::Result<TopLevelPage> {
        const SHOWN: &str = "p.parent IS NULL AND (p.deleted_at IS NULL OR EXISTS (
                SELECT 1 FROM posts r WHERE r.parent = p.id AND r.deleted_at IS NULL))";
        let below = match before {
            Some(before) => {
                let at: Option<i64> = self
                    .conn
                    .prepare_cached(&format!(
                        "SELECT p.position FROM posts p WHERE p.channel = ?1 AND p.id = ?2 AND {SHOWN}"
                    ))?
                    .query_row([channel, before], |row| row.get(0))
                    .optional()?;
                match at {
                    Some(at) => at,
                    None => return Ok(TopLevelPage::default()),
                }
            }
            None => i64::MAX,
        };
        let columns = POST_COLUMNS
            .split(", ")
            .map(|column| format!("p.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {columns}, (SELECT count(*) FROM posts r
                    WHERE r.parent = p.id AND r.deleted_at IS NULL)
             FROM posts p WHERE p.channel = ?1 AND p.position < ?2 AND {SHOWN}
             ORDER BY p.position DESC LIMIT ?3"
        ))?;
        let mut page = statement
            .query_map(params![channel, below, limit as i64 + 1], |row| {
                Ok((
                    post_from_row(row)?,
                    row.get::<_, i64>(POST_COLUMN_COUNT)? as usize,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = page.len() > limit;
        page.truncate(limit);
        Ok(TopLevelPage { posts: page, more })
    }

    /// エージェント `agent` へのメンションのうち消していない物を、作った時刻の新しい順（同じなら並びの逆）に `limit` 件と、
    /// 同じスレッドでそのあとに本人が（消していない）投稿をしたか。
    pub(crate) fn mentions_of(
        &self,
        channel: &str,
        agent: &str,
        limit: usize,
    ) -> rusqlite::Result<Vec<(Post, bool)>> {
        let columns = POST_COLUMNS
            .split(", ")
            .map(|column| format!("p.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {columns}, EXISTS (SELECT 1 FROM posts o
                    WHERE o.channel = p.channel AND o.position > p.position AND o.author = ?2
                        AND o.deleted_at IS NULL AND o.parent = coalesce(p.parent, p.id))
             FROM posts p
             WHERE p.channel = ?1 AND p.deleted_at IS NULL AND EXISTS (
                SELECT 1 FROM json_each(p.mentions) m
                WHERE json_extract(m.value, '$.type') = 'agent' AND json_extract(m.value, '$.id') = ?2)
             ORDER BY p.created_at DESC, p.position DESC LIMIT ?3"
        ))?;
        statement
            .query_map(params![channel, agent, limit as i64], |row| {
                Ok((post_from_row(row)?, row.get(POST_COLUMN_COUNT)?))
            })?
            .collect()
    }

    /// `filter` に合うチャンネルを、メンバー・投稿・既読の印ごと読みます。並びは作った順。
    /// アーカイブしたチャンネルのメンバーは、チャンネルと一緒にアーカイブしたエージェントです。
    fn query_channels<P: rusqlite::Params>(
        &self,
        filter: &str,
        params: P,
    ) -> rusqlite::Result<Vec<Channel>> {
        // 7 番目の欄は前の版の `master_answers` の場所（読まない。ほかの欄の番号を変えないよう NULL を置く）。
        let mut statement = self.conn.prepare(&format!(
            "SELECT id, name, master, created_at, updated_at, is_archived,
                workspace, NULL, master_hears_all, read_top, folders
             FROM channels WHERE {filter} ORDER BY created_at, id"
        ))?;
        let mut channels = statement
            .query_map(params, |row| {
                Ok(Channel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    master: row.get(2)?,
                    workspace: row.get::<_, Option<String>>(6)?.map(PathBuf::from),
                    master_hears_all: row.get(8)?,
                    members: Vec::new(),
                    created_at: row.get::<_, i64>(3)? as u64,
                    updated_at: row.get::<_, i64>(4)? as u64,
                    archived: row.get(5)?,
                    posts: Default::default(),
                    // スレッドの印は、下でチャンネルごとに読んでから付ける。
                    read: channel::ReadMarks::from_parts(row.get(9)?, Default::default()),
                    counts: Default::default(),
                    // 読む口は、読んだ側（アプリ）が付ける。
                    archive: Default::default(),
                    prefix: Default::default(),
                    before_head: None,
                    folders: paths_from_json(&row.get::<_, String>(10)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut members = self.conn.prepare(
            "SELECT id FROM agents WHERE channel = ?1
                AND CASE WHEN ?2 THEN is_archived AND archived_with_channel ELSE NOT is_archived END
             ORDER BY position, created_at, id",
        )?;
        let mut posts = self.conn.prepare(&format!(
            "SELECT {POST_COLUMNS} FROM posts WHERE channel = ?1 ORDER BY position"
        ))?;
        let mut thread_reads = self
            .conn
            .prepare("SELECT root, post FROM thread_reads WHERE channel = ?1")?;
        for channel in &mut channels {
            channel.members = members
                .query_map(params![channel.id, channel.archived], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            // メンバーの頭はいつもチャンネルマスター（交代したマスターは、エージェントの並びでは後ろにいる）。
            channel.members.retain(|member| member != &channel.master);
            channel.members.insert(0, channel.master.clone());
            channel.posts = posts
                .query_map([&channel.id], post_from_row)?
                .collect::<rusqlite::Result<_>>()?;
            let threads = thread_reads
                .query_map([&channel.id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            channel.read =
                channel::ReadMarks::from_parts(channel.read.top().map(str::to_owned), threads);
        }
        Ok(channels)
    }

    // ---- 自分と設定 ----

    // ---- 訳した文 ----

    /// 訳した文を（新しいものから `MAX_CACHED` 件）、古いものから順に読みます（`translate::Translations::preload` に渡す）。
    pub(crate) fn translations(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT source, translated FROM (SELECT rowid, * FROM translations
                ORDER BY translated_at DESC, rowid DESC LIMIT ?1) ORDER BY translated_at, rowid",
        )?;
        statement
            .query_map([crate::translate::MAX_CACHED as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect()
    }

    /// 消した投稿の原文の訳を消します。
    pub(crate) fn delete_translation(&mut self, source: &str) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM translations WHERE source = ?1", [source])?;
        Ok(())
    }

    /// 訳した文を残します（同じ原文なら上書き）。多くなったら、古く訳したものから消します。
    pub(crate) fn save_translations(
        &mut self,
        entries: &[(String, String)],
    ) -> rusqlite::Result<()> {
        let now = store::now_secs() as i64;
        let tx = self.write_transaction()?;
        for (source, translated) in entries {
            tx.execute(
                "INSERT INTO translations (source, translated, translated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(source) DO UPDATE SET translated = excluded.translated,
                    translated_at = excluded.translated_at",
                params![source, translated, now],
            )?;
        }
        tx.execute(
            "DELETE FROM translations WHERE rowid NOT IN
                (SELECT rowid FROM translations ORDER BY translated_at DESC, rowid DESC LIMIT ?1)",
            [crate::translate::MAX_CACHED as i64],
        )?;
        tx.commit()
    }

    /// 自分、アプリの設定、自作のスタンプを読みます。まだ一度も書いていなければ `None`。
    pub(crate) fn load_settings(&self) -> rusqlite::Result<Option<Settings>> {
        let user = self
            .conn
            .query_row(
                "SELECT name, icon_template, icon_path FROM user_profile WHERE id = 1",
                [],
                |row| Ok((row.get::<_, String>(0)?, icon_id(row.get(1)?, row.get(2)?))),
            )
            .optional()?;
        let Some((user_name, user_icon)) = user else {
            return Ok(None);
        };
        let mut settings = self
            .conn
            .query_row(
                // NULL は、以前のバージョンの権限のモードと完了の通知の場所（読まない。ほかの列の番号を変えないように置く）。
                "SELECT provider, model, workspace, NULL, compatible_base_url, claude_path,
                    auto_compact, context_window, notifications, NULL, language,
                    remote_enabled, remote_port, remote_url, update_on_quit, effort,
                    auto_translate, usage_resume, scm_layout, archive_retention
                 FROM app_settings WHERE id = 1",
                [],
                |row| {
                    Ok(Settings {
                        provider: row.get(0)?,
                        model: row.get(1)?,
                        workspace: row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                        compatible_base_url: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        claude_path: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                        auto_compact: row.get::<_, i64>(6)?.clamp(0, 100) as u8,
                        context_window: row
                            .get::<_, Option<i64>>(7)?
                            .filter(|window| *window > 0)
                            .map(|window| window as usize),
                        notifications: row.get(8)?,
                        language: row.get(10)?,
                        remote_enabled: row.get(11)?,
                        remote_port: u16::try_from(row.get::<_, i64>(12)?)
                            .unwrap_or(crate::settings::DEFAULT_REMOTE_PORT),
                        remote_url: row.get(13)?,
                        update_on_quit: row.get(14)?,
                        effort: row.get(15)?,
                        auto_translate: row.get(16)?,
                        usage_resume: row.get(17)?,
                        scm_layout: crate::scm_tree::ScmLayout::from_id(&row.get::<_, String>(18)?),
                        archive_retention: crate::archive_retention::Retention::from_id(
                            &row.get::<_, String>(19)?,
                        ),
                        ..Settings::default()
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        settings.user_name = user_name;
        settings.user_icon = user_icon;
        if let Some(minutes) = self
            .conn
            .query_row(
                "SELECT live_idle_minutes FROM app_settings WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        {
            settings.live_idle_minutes = u32::try_from(minutes.max(0)).unwrap_or(u32::MAX);
        }
        settings.lsp_recommendation_off = self
            .conn
            .query_row(
                "SELECT lsp_recommendation_off FROM app_settings WHERE id = 1",
                [],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        // 判定に使うモデルは、接続とモデルがそろっているときだけ読む（片方だけなら、そのエージェントと同じ）。
        settings.judge_model = self
            .conn
            .query_row(
                "SELECT judge_connection, judge_model FROM app_settings WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                },
            )
            .optional()?
            .and_then(|(connection, model)| {
                Some(crate::settings::JudgeModel {
                    connection: connection.filter(|id| !id.is_empty())?,
                    model: model.filter(|model| !model.is_empty())?,
                })
            });
        let mut statement = self
            .conn
            .prepare("SELECT plugin FROM lsp_recommendation_never ORDER BY plugin")?;
        settings.lsp_recommendation_never = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self
            .conn
            .prepare("SELECT tool FROM tool_permissions ORDER BY tool")?;
        settings.always_allow = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self
            .conn
            .prepare("SELECT tool_group FROM tool_groups_off ORDER BY tool_group")?;
        settings.tool_groups_off = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self
            .conn
            .prepare("SELECT tool FROM mcp_tools_off ORDER BY tool")?;
        settings.mcp_tools_off = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self
            .conn
            .prepare("SELECT name FROM past_user_names ORDER BY position")?;
        settings.past_user_names = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self
            .conn
            .prepare("SELECT site, link FROM credential_links ORDER BY site")?;
        let links = statement
            .query_map([], |row| {
                Ok(crate::onepassword::CredentialLink {
                    site: row.get(0)?,
                    link: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        settings.credential_links = crate::onepassword::clean_links(links);
        let mut statement = self
            .conn
            .prepare("SELECT host FROM browser_hosts ORDER BY host")?;
        let hosts = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // 読み戻すときも書き方をそろえ、読めない物（手で書き換えた・前の決まりの物）は落とす。
        settings.browser_hosts = crate::browser_hosts::keep_valid(&hosts);
        let mut statement = self.conn.prepare("SELECT folder FROM output_folders")?;
        let folders = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        settings.output_folders = crate::output_folders::keep_valid(&folders);
        let mut statement = self.conn.prepare(
            "SELECT id, name, kind, base_url, claude_dir, color, remote_control, server_command,
                    server_idle_minutes, cli_mcp
                 FROM connections ORDER BY position, id",
        )?;
        settings.connections = statement
            .query_map([], |row| {
                Ok((
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ),
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    (row.get::<_, bool>(6)?, row.get::<_, bool>(9)?),
                    crate::settings::ServerSettings {
                        command: row.get(7)?,
                        idle_minutes: row.get(8)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(
                |(
                    (id, name, kind),
                    base_url,
                    claude_dir,
                    color,
                    (remote_control, cli_mcp),
                    server,
                )| {
                    let kind = crate::ProviderKind::from_id(&kind)?;
                    Some(crate::settings::ConnectionProfile {
                        kind,
                        id,
                        name,
                        base_url,
                        claude_dir,
                        // 知らない色（新しい版の DB を古い版で開いたとき）は、既定の色で読む（tanacode の checkColor と同じ）。
                        color: crate::settings::ProfileColor::from_id(&color).unwrap_or_default(),
                        // Claude Code の接続だけが使う（手で書き換えたほかの種類の値は切で読む）。
                        remote_control: kind == crate::ProviderKind::Claude && remote_control,
                        // CLI で動く接続だけが使う（同じく、ほかの種類の値は切で読む）。
                        cli_mcp: kind.uses_cli() && cli_mcp,
                        server,
                    })
                },
            )
            .collect();
        let mut statement = self.conn.prepare(
            "SELECT name, meaning, image_path FROM stamps ORDER BY position, created_at",
        )?;
        settings.stamps = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(name, meaning, path)| {
                let file = file_in(&path, STAMPS_DIR)?;
                Some(Stamp {
                    look: Look::Image(file.to_owned()),
                    name,
                    meaning,
                })
            })
            .collect();
        Ok(Some(settings))
    }

    /// 自分、アプリの設定、自作のスタンプを書きます。一覧から外したスタンプの行は消します。
    pub(crate) fn save_settings(&mut self, settings: &Settings) -> rusqlite::Result<()> {
        let now = store::now_secs() as i64;
        let (icon_template, icon_path) = icon_columns(settings.user_icon.as_deref());
        let text = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
        let tx = self.write_transaction()?;
        tx.execute(
            "INSERT INTO user_profile (id, name, icon_template, icon_path) VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name,
                icon_template = excluded.icon_template, icon_path = excluded.icon_path",
            params![settings.user_name, icon_template, icon_path],
        )?;
        tx.execute(
            "INSERT INTO app_settings (id, provider, model, workspace, permission_mode,
                compatible_base_url, claude_path, auto_compact, context_window, notifications,
                language, remote_enabled, remote_port, remote_url, update_on_quit,
                effort, auto_translate, usage_resume, scm_layout, archive_retention)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                ?17, COALESCE(?18, 'list'), COALESCE(?19, 'never'))
             ON CONFLICT(id) DO UPDATE SET provider = excluded.provider, model = excluded.model,
                workspace = excluded.workspace, permission_mode = excluded.permission_mode,
                compatible_base_url = excluded.compatible_base_url,
                claude_path = excluded.claude_path, auto_compact = excluded.auto_compact,
                context_window = excluded.context_window,
                notifications = excluded.notifications,
                language = excluded.language, remote_enabled = excluded.remote_enabled,
                remote_port = excluded.remote_port, remote_url = excluded.remote_url,
                update_on_quit = excluded.update_on_quit, effort = excluded.effort,
                auto_translate = excluded.auto_translate,
                usage_resume = excluded.usage_resume, scm_layout = COALESCE(?18, app_settings.scm_layout),
                archive_retention = COALESCE(?19, app_settings.archive_retention)",
            params![
                settings.provider,
                settings.model,
                settings
                    .workspace
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                crate::permission::STORED_MODE_ID,
                text(&settings.compatible_base_url),
                text(&settings.claude_path),
                settings.auto_compact as i64,
                settings.context_window.map(|window| window as i64),
                settings.notifications,
                settings.language,
                settings.remote_enabled,
                settings.remote_port as i64,
                settings.remote_url,
                settings.update_on_quit,
                settings.effort,
                settings.auto_translate,
                settings.usage_resume,
                settings.scm_layout.map(crate::scm_tree::ScmLayout::id),
                settings
                    .archive_retention
                    .map(crate::archive_retention::Retention::id),
            ],
        )?;
        tx.execute(
            "UPDATE app_settings SET live_idle_minutes = ?1, lsp_recommendation_off = ?2,
                judge_connection = ?3, judge_model = ?4 WHERE id = 1",
            params![
                i64::from(settings.live_idle_minutes),
                settings.lsp_recommendation_off,
                settings
                    .judge_model
                    .as_ref()
                    .map(|chosen| chosen.connection.as_str()),
                settings
                    .judge_model
                    .as_ref()
                    .map(|chosen| chosen.model.as_str()),
            ],
        )?;
        tx.execute("DELETE FROM lsp_recommendation_never", [])?;
        for plugin in &settings.lsp_recommendation_never {
            tx.execute(
                "INSERT INTO lsp_recommendation_never (plugin) VALUES (?1)",
                [plugin],
            )?;
        }
        tx.execute("DELETE FROM connections", [])?;
        for (position, connection) in settings.connections.iter().enumerate() {
            tx.execute(
                "INSERT INTO connections
                     (id, name, kind, base_url, position, claude_dir, color, remote_control,
                      server_command, server_idle_minutes, cli_mcp)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    connection.id,
                    connection.name,
                    connection.kind.id(),
                    connection.base_url,
                    position as i64,
                    connection.claude_dir,
                    connection.color.id(),
                    connection.remote_control,
                    connection.server.command,
                    connection.server.idle_minutes,
                    connection.cli_mcp,
                ],
            )?;
        }
        let mut names = Vec::new();
        for (position, stamp) in settings.stamps.iter().enumerate() {
            let Look::Image(file) = &stamp.look else {
                continue;
            };
            tx.execute(
                "INSERT INTO stamps (name, meaning, image_path, position, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(name) DO UPDATE SET meaning = excluded.meaning,
                    image_path = excluded.image_path, position = excluded.position",
                params![
                    stamp.name,
                    stamp.meaning,
                    format!("{STAMPS_DIR}/{file}"),
                    position as i64,
                    now
                ],
            )?;
            names.push(stamp.name.clone());
        }
        tx.execute(
            "DELETE FROM stamps WHERE name NOT IN (SELECT value FROM json_each(?1))",
            [json!(names).to_string()],
        )?;
        tx.execute("DELETE FROM tool_permissions", [])?;
        for tool in &settings.always_allow {
            tx.execute("INSERT INTO tool_permissions (tool) VALUES (?1)", [tool])?;
        }
        tx.execute("DELETE FROM past_user_names", [])?;
        for (position, name) in settings.past_user_names.iter().enumerate() {
            tx.execute(
                "INSERT OR IGNORE INTO past_user_names (name, position) VALUES (?1, ?2)",
                params![name, position as i64],
            )?;
        }
        tx.execute("DELETE FROM mcp_tools_off", [])?;
        for tool in &settings.mcp_tools_off {
            tx.execute("INSERT INTO mcp_tools_off (tool) VALUES (?1)", [tool])?;
        }
        tx.execute("DELETE FROM tool_groups_off", [])?;
        for group in &settings.tool_groups_off {
            tx.execute(
                "INSERT INTO tool_groups_off (tool_group) VALUES (?1)",
                [group],
            )?;
        }
        tx.execute("DELETE FROM credential_links", [])?;
        for link in &settings.credential_links {
            tx.execute(
                "INSERT OR REPLACE INTO credential_links (site, link) VALUES (?1, ?2)",
                [&link.site, &link.link],
            )?;
        }
        tx.execute("DELETE FROM output_folders", [])?;
        for folder in &settings.output_folders {
            tx.execute(
                "INSERT OR IGNORE INTO output_folders (folder) VALUES (?1)",
                [folder],
            )?;
        }
        tx.execute("DELETE FROM browser_hosts", [])?;
        for host in &settings.browser_hosts {
            tx.execute(
                "INSERT OR IGNORE INTO browser_hosts (host) VALUES (?1)",
                [host],
            )?;
        }
        tx.commit()
    }

    // ---- 検索 ----

    /// `channels` の中の投稿を、本文で探します。空白で区切った語をすべて含むものを、合う順に返します。
    /// 3 文字以上の語は全文検索の索引で、それより短い語が混ざれば本文をそのまま照らして探します。
    /// `author` を渡すと、その人が書いた投稿だけにします（人の検索の画面の絞り込み。エージェントのツールは `None`）。
    pub(crate) fn search(
        &self,
        query: &str,
        channels: &[String],
        author: Option<&Member>,
        limit: usize,
    ) -> rusqlite::Result<Vec<Hit>> {
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() || channels.is_empty() {
            return Ok(Vec::new());
        }
        let channels = json!(channels).to_string();
        let limit = limit as i64;
        // 書いた人の条件。人は `author` が NULL、エージェントはその ID（`author_column`）。ID は最後の引数で渡す。
        let author_id = author.and_then(author_column);
        let author_condition = |at: usize| match author {
            None => String::new(),
            Some(Member::User) => "AND p.author IS NULL".to_owned(),
            Some(Member::Agent(_)) => format!("AND p.author = ?{at}"),
        };
        let columns = POST_COLUMNS
            .split(", ")
            .map(|column| format!("p.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<Hit> {
            Ok(Hit {
                channel: row.get(POST_COLUMN_COUNT)?,
                post: post_from_row(row)?,
            })
        };
        if search_by_rank(query) {
            let matcher = terms
                .iter()
                .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            let author_condition = author_condition(4);
            let mut statement = self.conn.prepare(&format!(
                "SELECT {columns}, p.channel FROM posts_fts f JOIN posts p ON p.rowid = f.rowid
                 WHERE posts_fts MATCH ?1 AND p.channel IN (SELECT value FROM json_each(?2))
                    AND p.deleted_at IS NULL {author_condition}
                 ORDER BY f.rank LIMIT ?3"
            ))?;
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&matcher, &channels, &limit];
            if let Some(id) = &author_id {
                values.push(id);
            }
            statement.query_map(values.as_slice(), map)?.collect()
        } else {
            let patterns: Vec<String> = terms
                .iter()
                .map(|term| {
                    let escaped = term
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_");
                    format!("%{escaped}%")
                })
                .collect();
            let conditions = (0..patterns.len())
                .map(|index| format!("p.text LIKE ?{} ESCAPE '\\'", index + 3))
                .collect::<Vec<_>>()
                .join(" AND ");
            let author_condition = author_condition(patterns.len() + 3);
            let mut statement = self.conn.prepare(&format!(
                "SELECT {columns}, p.channel FROM posts p
                 WHERE p.channel IN (SELECT value FROM json_each(?1)) AND p.deleted_at IS NULL
                    AND {conditions} {author_condition}
                 ORDER BY p.created_at DESC, p.position DESC LIMIT ?2"
            ))?;
            let mut values: Vec<&dyn rusqlite::ToSql> = vec![&channels, &limit];
            values.extend(
                patterns
                    .iter()
                    .map(|pattern| pattern as &dyn rusqlite::ToSql),
            );
            if let Some(id) = &author_id {
                values.push(id);
            }
            statement.query_map(values.as_slice(), map)?.collect()
        }
    }

    /// 書き込みを断る・戻す（テスト用。保存できないときの動きを確かめる。読むのはできる）。
    #[cfg(test)]
    pub(crate) fn set_read_only_for_test(&self, on: bool) {
        self.conn.pragma_update(None, "query_only", on).unwrap();
    }

    /// 投稿の表を隠す・戻す（テスト用。投稿を読めないときの動きを確かめる）。
    #[cfg(test)]
    pub(crate) fn hide_posts_for_test(&self, hidden: bool) {
        let (from, to) = if hidden {
            ("posts", "posts_hidden")
        } else {
            ("posts_hidden", "posts")
        };
        self.conn
            .execute(&format!("ALTER TABLE {from} RENAME TO {to}"), [])
            .unwrap();
    }

    /// 会話の見た目の表を隠す・戻す（テスト用。会話を読めないときの動きを確かめる）。
    #[cfg(test)]
    pub(crate) fn hide_entries_for_test(&self, hidden: bool) {
        let (from, to) = if hidden {
            ("agent_entries", "agent_entries_hidden")
        } else {
            ("agent_entries_hidden", "agent_entries")
        };
        self.conn
            .execute(&format!("ALTER TABLE {from} RENAME TO {to}"), [])
            .unwrap();
    }

    /// 表の行の数（テスト用）。
    #[cfg(test)]
    fn count(&self, table: &str) -> i64 {
        self.conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }
}

/// エージェントの 1 件 1 行の表。
#[derive(Clone, Copy)]
struct Rows {
    table: &'static str,
    /// 種類の列（`kind`・`role`）。無ければ `None`。
    kind: Option<&'static str>,
}

impl Rows {
    const ENTRIES: Self = Self {
        table: "agent_entries",
        kind: Some("kind"),
    };
    const MESSAGES: Self = Self {
        table: "agent_messages",
        kind: Some("role"),
    };
    const INBOX: Self = Self {
        table: "agent_inbox",
        kind: None,
    };
}

impl Rows {
    /// 会話の中身を持つ表（見た目・モデルに渡す履歴・届いたメンション）。
    const CONVERSATION: [Self; 3] = [Self::ENTRIES, Self::MESSAGES, Self::INBOX];
}

/// 保存した会話（どのチャンネル・エージェントの物も、アーカイブした物も）の中身（JSON の字）を、1 行ずつ `visit` に
/// 渡します。読むだけの接続で開きます（アプリが開いている接続とぶつからない）。ツールが作ったファイルを片付ける前に、
/// まだ会話が指している物を集めるのに使います（`read_media::prune_media`）。
pub(crate) fn visit_saved_conversations(
    path: &Path,
    mut visit: impl FnMut(&str),
) -> rusqlite::Result<()> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for rows in Rows::CONVERSATION {
        let mut statement = conn.prepare(&format!("SELECT data FROM {}", rows.table))?;
        let mut found = statement.query([])?;
        while let Some(row) = found.next()? {
            let data: String = row.get(0)?;
            visit(&data);
        }
    }
    Ok(())
}

/// 1 人のエージェント（`agent`）の保存した会話のうち、ツールの結果の行（画面の記録の `tools`、モデルに渡す履歴の
/// `tool`）だけの中身を、1 行ずつ `visit` に渡します。人やほかのエージェントの文・届いたメンションは渡しません。
/// そのエージェントのツールが置いた物か（`mcp_read_output` が読んでよいか）を確かめるのに使います。
pub(crate) fn visit_agent_tool_results(
    path: &Path,
    agent: &str,
    mut visit: impl FnMut(&str),
) -> rusqlite::Result<()> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for (rows, kind) in [
        (Rows::ENTRIES, TOOLS_ENTRY_KIND),
        (Rows::MESSAGES, TOOL_MESSAGE_ROLE),
    ] {
        let Some(column) = rows.kind else {
            continue;
        };
        let mut statement = conn.prepare(&format!(
            "SELECT data FROM {} WHERE agent = ?1 AND {column} = ?2",
            rows.table
        ))?;
        let mut found = statement.query(params![agent, kind])?;
        while let Some(row) = found.next()? {
            let data: String = row.get(0)?;
            visit(&data);
        }
    }
    Ok(())
}

/// エージェント `agent` が見られる添付か（置き場のファイルの名前 `name`）。見られるのは、参加しているチャンネル（スレッドも。
/// アーカイブしたチャンネルを除く）の消していない投稿の添付と、自分との 1 対 1 の依頼に人が添えた物です。どちらも記録が
/// 正本で、送る前の物（下書き・予約・受け箱）は入りません。読むだけの接続で開きます。
pub(crate) fn agent_sees_attachment(
    path: &Path,
    agent: &str,
    name: &str,
) -> rusqlite::Result<bool> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.prepare(
        "SELECT 1 FROM agents
             JOIN channels ON channels.id = agents.channel
             JOIN posts ON posts.channel = channels.id, json_each(posts.images) AS image
             WHERE agents.id = ?1 AND NOT agents.is_archived AND NOT channels.is_archived
                 AND posts.deleted_at IS NULL AND posts.images != '[]' AND image.value = ?2
         UNION ALL
         SELECT 1 FROM agent_entries, json_each(agent_entries.data, '$.files') AS file
             WHERE agent_entries.agent = ?1 AND agent_entries.kind = ?3
                 AND json_valid(agent_entries.data) AND file.value = ?2",
    )?
    .exists(params![agent, name, store::ATTACHED_FILES_KIND])
}

/// 画面の記録の、ツールの行の種類（`store::entry_to_value` の `type`）。
const TOOLS_ENTRY_KIND: &str = "tools";
/// モデルに渡す履歴の、ツールの結果の役（`store::message_to_value` の `role`）。
const TOOL_MESSAGE_ROLE: &str = "tool";

/// エージェントの 1 件 1 行の表の、保存した行の後ろに `items` を足します（保存した行には触れない）。
fn append_rows(
    tx: &Transaction<'_>,
    rows: Rows,
    agent: &str,
    items: impl Iterator<Item = (String, String)>,
    now: i64,
) -> rusqlite::Result<()> {
    let table = rows.table;
    let first: i64 = tx
        .prepare_cached(&format!(
            "SELECT coalesce(max(seq) + 1, 0) FROM {table} WHERE agent = ?1"
        ))?
        .query_row([agent], |row| row.get(0))?;
    let mut write = match rows.kind {
        Some(kind) => tx.prepare_cached(&format!(
            "INSERT INTO {table} (agent, seq, {kind}, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)"
        ))?,
        None => tx.prepare_cached(&format!(
            "INSERT INTO {table} (agent, seq, data, created_at) VALUES (?1, ?2, ?4, ?5)"
        ))?,
    };
    for (seq, (kind, data)) in (first..).zip(items) {
        write.execute(params![agent, seq, kind, data, now])?;
    }
    Ok(())
}

/// 1 件 1 行の表に、`items`（種類と JSON）を `seq` の順に書きます。中身が変わった行だけを書き換え、
/// `items` より後ろの行は消します。`created_at` は行を初めて書いた時刻です。
fn save_rows(
    tx: &Transaction<'_>,
    rows: Rows,
    agent: &str,
    items: impl Iterator<Item = (String, String)>,
    now: i64,
) -> rusqlite::Result<()> {
    let table = rows.table;
    let mut write = match rows.kind {
        Some(kind) => tx.prepare_cached(&format!(
            "INSERT INTO {table} (agent, seq, {kind}, data, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(agent, seq) DO UPDATE SET {kind} = excluded.{kind}, data = excluded.data
             WHERE {table}.data IS NOT excluded.data"
        ))?,
        None => tx.prepare_cached(&format!(
            "INSERT INTO {table} (agent, seq, data, created_at) VALUES (?1, ?2, ?4, ?5)
             ON CONFLICT(agent, seq) DO UPDATE SET data = excluded.data
             WHERE {table}.data IS NOT excluded.data"
        ))?,
    };
    let mut count = 0i64;
    for (kind, data) in items {
        write.execute(params![agent, count, kind, data, now])?;
        count += 1;
    }
    tx.prepare_cached(&format!(
        "DELETE FROM {table} WHERE agent = ?1 AND seq >= ?2"
    ))?
    .execute(params![agent, count])?;
    Ok(())
}

/// 取り込んだアイコンの画像の置き場（データ領域からの相対）。
const AVATARS_DIR: &str = "avatars";
/// 自作のスタンプの画像の置き場（データ領域からの相対）。
const STAMPS_DIR: &str = "stamps";

/// 保存したパス（`avatars/….png`）から、`dir` の中のファイル名を取り出します。
/// ほかの場所を指すものは読みません。
fn file_in<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let file = path.strip_prefix(dir)?.strip_prefix('/')?;
    let plain = !file.is_empty()
        && !file.starts_with('.')
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
    plain.then_some(file)
}

/// アイコン（`Avatar::id` の形）を、テンプレートの番号と画像のパスの列に分けます。
fn icon_columns(icon: Option<&str>) -> (Option<i64>, Option<String>) {
    match icon.and_then(Avatar::from_id) {
        Some(Avatar::Template(index)) => (Some(index as i64), None),
        Some(Avatar::Image(file)) => (None, Some(format!("{AVATARS_DIR}/{file}"))),
        None => (None, None),
    }
}

/// テンプレートの番号と画像のパスの列から、アイコン（`Avatar::id` の形）に戻します。
fn icon_id(template: Option<i64>, path: Option<String>) -> Option<String> {
    let avatar = match (template, path) {
        (Some(index), _) => Avatar::from_id(&format!("template:{index}")),
        (None, Some(path)) => {
            file_in(&path, AVATARS_DIR).and_then(|file| Avatar::from_id(&format!("image:{file}")))
        }
        (None, None) => None,
    };
    avatar.map(|avatar| avatar.id())
}

fn kind_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// 投稿の検索（`Db::search`）が、全文検索の順位で並べるか（どの語も 3 字以上。trigram で引ける）。偽なら、
/// 本文の部分一致を作った時刻の新しい順（同じなら並びの逆）に並べる。
pub(crate) fn search_by_rank(query: &str) -> bool {
    let mut terms = query.split_whitespace().peekable();
    terms.peek().is_some() && terms.all(|term| term.chars().count() >= 3)
}

/// チャンネル直下の投稿の 1 ページ（`Db::top_level_page`）。
#[derive(Debug, Default)]
pub(crate) struct TopLevelPage {
    /// 新しい順の投稿と、それぞれの消していない返信の数。
    pub posts: Vec<(Post, usize)>,
    /// さらに前の投稿があるか。
    pub more: bool,
}

const POST_COLUMNS: &str = "id, parent, author, text, created_at, mentions, quiet, reactions, edited_at, deleted_at, images, card, quote, files";
const POST_COLUMN_COUNT: usize = 14;

/// 版 46 に移すとき、チャンネルごとに最初の既読の位置を作って書きます（`ReadMarks::initial`）。
fn fill_read_marks(tx: &Transaction) -> rusqlite::Result<()> {
    // 下で投稿を今の列（`POST_COLUMNS`）で読むので、あとの版で足す列を先に足しておく（足してあれば何もしない）。
    add_column(tx, "posts", "quote", "TEXT")?;
    add_column(tx, "posts", "files", "TEXT NOT NULL DEFAULT '[]'")?;
    // 印の列の無い形（版 47 の形で版だけを戻した DB など）では、未読の印は無いものとする。
    let query = if has_column(tx, "channels", "unread")? {
        "SELECT id, unread, unread_threads FROM channels"
    } else {
        "SELECT id, 0, '[]' FROM channels"
    };
    let channels: Vec<(String, bool, String)> = tx
        .prepare(query)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut posts = tx.prepare(&format!(
        "SELECT {POST_COLUMNS} FROM posts WHERE channel = ?1 ORDER BY position"
    ))?;
    let mut top = tx.prepare("UPDATE channels SET read_top = ?2 WHERE id = ?1")?;
    let mut thread = tx
        .prepare("INSERT OR REPLACE INTO thread_reads (channel, root, post) VALUES (?1, ?2, ?3)")?;
    for (id, unread, threads) in channels {
        let list: Vec<Post> = posts
            .query_map([&id], post_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        let threads: Vec<String> = serde_json::from_str(&threads).unwrap_or_default();
        let marks = channel::ReadMarks::initial(&list, unread, &threads);
        top.execute(params![id, marks.top()])?;
        for (root, post) in marks.threads() {
            thread.execute(params![id, root, post])?;
        }
    }
    Ok(())
}

fn author_column(member: &Member) -> Option<&str> {
    match member {
        Member::User => None,
        Member::Agent(id) => Some(id),
    }
}

fn end_marks(marks: &[channel::EndMark]) -> String {
    marks
        .iter()
        .map(channel::EndMark::to_value)
        .collect::<Value>()
        .to_string()
}

fn post_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Post> {
    let json = |index: usize| -> rusqlite::Result<Value> {
        let text: String = row.get(index)?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    };
    Ok(Post {
        id: row.get(0)?,
        parent: row.get(1)?,
        author: row
            .get::<_, Option<String>>(2)?
            .map_or(Member::User, Member::Agent),
        text: row.get(3)?,
        created_at: row.get::<_, i64>(4)? as u64,
        mentions: store::list(&json(5)?, channel::member_from_value),
        quiet: store::list(&json(6)?, channel::EndMark::from_value),
        reactions: channel::reactions_from_value(&json(7)?),
        edited_at: row.get::<_, Option<i64>>(8)?.map(|at| at as u64),
        deleted_at: row.get::<_, Option<i64>>(9)?.map(|at| at as u64),
        images: store::list(&json(10)?, |name| {
            name.as_str()
                .filter(|name| crate::post_image::valid_name(name))
                .map(str::to_owned)
        }),
        card: row
            .get::<_, Option<String>>(11)?
            .and_then(|text| serde_json::from_str(&text).ok())
            .and_then(|value| crate::card::from_value(&value)),
        quote: quote_from_column(row.get(12)?),
        files: store::list(&json(13)?, |path| {
            path.as_str()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        }),
    })
}

/// 消した投稿 `post` を引用した物（投稿・下書き・予約・受け箱・渡らなかった依頼の控え。手元に読んでいない投稿と、アーカイブ
/// した物も）から、引用した所の場所と指紋を落とします。投稿を消したことを書くトランザクションの中で呼びます。
fn forget_quoted_parts(tx: &Transaction, post: &str) -> rusqlite::Result<()> {
    for (table, column) in [
        ("posts", "quote"),
        ("drafts", "quote"),
        ("scheduled_posts", "quote"),
        ("agent_inbox", "data"),
        ("agents", "undelivered"),
    ] {
        let found: Vec<String> = tx
            .prepare(&format!(
                "SELECT DISTINCT {column} FROM {table}
                 WHERE instr({column}, ?1) AND instr({column}, '\"{}\"')",
                channel::PART_KEY
            ))?
            .query_map([post], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // 主キーの形が表ごとに違うので、行は中身で指す（同じ中身なら、どの行も同じ形になる）。
        for text in found {
            let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if channel::strip_parts(&mut value, post) {
                tx.execute(
                    &format!("UPDATE {table} SET {column} = ?2 WHERE {column} = ?1"),
                    params![text, value.to_string()],
                )?;
            }
        }
    }
    Ok(())
}

/// `quote` の列の値（無ければ NULL）を、引用した投稿に戻します。
fn quote_from_column(text: Option<String>) -> Option<PostQuote> {
    text.as_deref().and_then(PostQuote::decode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        channel::{ReadMarks, ReadPlace, tests::sample},
        store::tests::agent,
    };

    /// `id` のチャンネル（メンバーなし）。
    fn channel_with_id(id: &str, master: &str) -> Channel {
        Channel {
            id: id.to_owned(),
            ..Channel::new("general".to_owned(), master.to_owned())
        }
    }

    /// `channel` の中の `id` のエージェント。
    fn member(id: &str, channel: &str, created_at: u64) -> StoredAgent {
        StoredAgent {
            channel: channel.to_owned(),
            ..agent(id, created_at)
        }
    }

    #[test]
    fn ツールが作ったファイルは_保存した会話が指す物を残し_どこからも指されない古い物だけを片付ける()
     {
        use crate::attachment::{Attached, Role};
        use crate::runtime::Message;
        let data = tempfile::tempdir().unwrap();
        let media = data.path().join("media");
        let shots = crate::browser::shots_dir_in(data.path());
        std::fs::create_dir_all(&media).unwrap();
        std::fs::create_dir_all(&shots).unwrap();
        let file = |dir: &Path, name: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let in_history = file(&media, "history.pdf");
        let in_archive = file(&shots, "screenshot-1-archived.png");
        let in_entries = file(&media, "entry.png");
        let orphan_media = file(&media, "orphan.png");
        let orphan_shot = file(&shots, "screenshot-2-orphan.png");
        let tool = |attachments: Vec<Attached>| Message::Tool {
            id: "1".to_owned(),
            name: "read_workspace_file".to_owned(),
            content: "読みました".to_owned(),
            is_error: false,
            attachments,
        };

        let mut db = Db::open(&path_in(data.path())).unwrap();
        // 生きているチャンネルのエージェント: 履歴が PDF を、見た目の行がもう 1 つを指す。
        let mut open = sample();
        open.id = "open".to_owned();
        db.save_channel(&open).unwrap();
        let mut living = member("living", &open.id, 1);
        living.history = vec![tool(vec![Attached::pdf(in_history.clone(), 2)])];
        living.entries = vec![crate::store::Entry::User(format!(
            "見て: {}",
            in_entries.display()
        ))];
        db.save_agent(&living).unwrap();
        // アーカイブしたチャンネルの、アーカイブしたエージェント: 履歴がスクリーンショットを指す。
        let mut closed = sample();
        closed.id = "closed".to_owned();
        closed.archived = true;
        db.save_channel(&closed).unwrap();
        let mut archived = member("archived", &closed.id, 2);
        archived.archived = true;
        archived.history = vec![tool(vec![Attached::new(in_archive.clone(), Role::Image)])];
        db.save_agent(&archived).unwrap();

        // 書いたばかりの物は、指されていなくても残す（アプリが開いている接続とぶつからずに読める）。
        let now = std::time::SystemTime::now();
        assert_eq!(crate::read_media::prune_data(data.path(), now), Some(0));
        // 30 日より古くなっても、どこかの会話が指している物は残し、どこからも指されない物だけを消す。
        let later = now + std::time::Duration::from_secs(31 * 24 * 60 * 60);
        assert_eq!(crate::read_media::prune_data(data.path(), later), Some(2));
        for kept in [&in_history, &in_archive, &in_entries] {
            assert!(kept.exists(), "{}", kept.display());
        }
        assert!(!orphan_media.exists() && !orphan_shot.exists());

        // 保存した会話を読めないとき（データベースが無い）は、何も消さない。
        let empty = tempfile::tempdir().unwrap();
        let lonely = file(&empty.path().join("media"), "a.png");
        assert_eq!(crate::read_media::prune_data(empty.path(), later), None);
        assert!(lonely.exists());
    }

    #[test]
    fn 前の版のデータベースは退けて作り直す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE sessions (id TEXT); PRAGMA user_version = 5;")
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(db.count("agents"), 0);
        assert!(dir.path().join("tanacode.db.v5.bak").exists());
        // 今の版なら、そのまま開く。
        drop(db);
        Db::open(&path).unwrap();
        assert!(
            !dir.path()
                .join(format!("tanacode.db.v{SCHEMA_VERSION}.bak"))
                .exists()
        );
    }

    #[test]
    fn 版6のデータベースはメモの表を足して使い続ける() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE memo_notes; DROP TABLE memo_cards; DROP TABLE memo_lists;
                     DROP TABLE scheduled_messages;
                     ALTER TABLE app_settings DROP COLUMN auto_compact;
                     ALTER TABLE app_settings DROP COLUMN context_window;
                     ALTER TABLE app_settings DROP COLUMN notifications;
                     ALTER TABLE app_settings DROP COLUMN plain_notices;
                     ALTER TABLE app_settings DROP COLUMN language;
                     ALTER TABLE app_settings DROP COLUMN remote_enabled;
                     ALTER TABLE app_settings DROP COLUMN remote_port;
                     ALTER TABLE app_settings DROP COLUMN remote_url;
                     ALTER TABLE app_settings DROP COLUMN update_on_quit;
                     ALTER TABLE agents DROP COLUMN added_folders;
                     ALTER TABLE agents DROP COLUMN connection_id;
                     ALTER TABLE agents DROP COLUMN model;
                     DROP TABLE connections;
                     ALTER TABLE posts DROP COLUMN images;
                     ALTER TABLE agents DROP COLUMN builtins_off;
                     ALTER TABLE posts DROP COLUMN card;
                     DROP TABLE tool_permissions; DROP TABLE credential_links;
                     DROP TABLE browser_hosts;
                     DROP TABLE workflow_runs;
                     DROP TABLE remote_devices; DROP TABLE remote_log;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 6;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(db.count("channels"), 1);
        assert_eq!(db.count("memo_lists"), 0);
        assert_eq!(db.count("remote_devices"), 0);
        assert!(!dir.path().join("tanacode.db.v6.bak").exists());
        // 足した列も読み書きできる。
        let mut db = db;
        let settings = Settings {
            auto_compact: 40,
            context_window: Some(128_000),
            ..Settings::default()
        };
        db.save_settings(&settings).unwrap();
        let loaded = db.load_settings().unwrap().unwrap();
        assert_eq!(
            (loaded.auto_compact, loaded.context_window),
            (40, Some(128_000))
        );
    }

    #[test]
    fn 版38のデータベースは許す先の表を足し_保存した先を読み戻し_読めない物は落とす() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let db = Db::open(&path).unwrap();
            db.conn
                .execute_batch("DROP TABLE browser_hosts; PRAGMA user_version = 38;")
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 前の版の設定は、足した先が無い（既定の先だけ）
        let before = db.load_settings().unwrap().unwrap_or_default();
        assert!(before.browser_hosts.is_empty());
        let settings = Settings {
            browser_hosts: vec!["*.example.test".to_owned(), "myapp.test".to_owned()],
            ..before
        };
        db.save_settings(&settings).unwrap();
        assert_eq!(
            db.load_settings().unwrap().unwrap().browser_hosts,
            settings.browser_hosts
        );
        // 手で書き換えた読めない物は、読み戻すときに落とす
        db.conn
            .execute_batch(
                "INSERT INTO browser_hosts (host) VALUES ('*.com'), ('x y'), ('localhost');",
            )
            .unwrap();
        assert_eq!(
            db.load_settings().unwrap().unwrap().browser_hosts,
            settings.browser_hosts
        );
    }

    #[test]
    fn 版21のデータベースはツールの入れ切りの列を足し_どれも使う形で読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE agents DROP COLUMN builtins_off;
                     ALTER TABLE posts DROP COLUMN card;
                     ALTER TABLE connections DROP COLUMN claude_dir;
                     ALTER TABLE connections DROP COLUMN effort;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 21;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let mut agent = db.agent("s-1").unwrap().unwrap();
        assert!(agent.builtins_off.is_empty());
        agent.builtins_off = vec!["image_generation".to_owned()];
        db.save_agent(&agent).unwrap();
        assert_eq!(
            db.agent("s-1").unwrap().unwrap().builtins_off,
            vec!["image_generation".to_owned()]
        );
    }

    #[test]
    fn 版51のデータベースは_mcp_のツールをすべて渡す形で足し_渡さないツールを読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE mcp_tools_off;
                     PRAGMA user_version = 51;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は、どのツールも渡すまま。
        assert!(settings.mcp_tools_off.is_empty());
        assert_eq!(settings.user_name, "me");
        let off: std::collections::BTreeSet<String> = [
            crate::permission::mcp_tool_id("github", "delete_repo"),
            crate::permission::mcp_tool_id("slack", "post"),
        ]
        .into_iter()
        .collect();
        db.save_settings(&crate::settings::Settings {
            mcp_tools_off: off.clone(),
            ..settings
        })
        .unwrap();
        assert_eq!(db.load_settings().unwrap().unwrap().mcp_tools_off, off);
    }

    #[test]
    fn 版52のデータベースは言語サーバーを勧める形で足し_止める決めを読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE lsp_recommendation_never;
                     ALTER TABLE app_settings DROP COLUMN lsp_recommendation_off;
                     PRAGMA user_version = 52;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は、勧めるまま。
        assert!(!settings.lsp_recommendation_off);
        assert!(settings.lsp_recommendation_never.is_empty());
        assert_eq!(settings.user_name, "me");
        let never: std::collections::BTreeSet<String> =
            ["rust-analyzer-lsp@claude-plugins-official".to_owned()]
                .into_iter()
                .collect();
        db.save_settings(&crate::settings::Settings {
            lsp_recommendation_off: true,
            lsp_recommendation_never: never.clone(),
            ..settings
        })
        .unwrap();
        let read = db.load_settings().unwrap().unwrap();
        assert!(read.lsp_recommendation_off);
        assert_eq!(read.lsp_recommendation_never, never);
    }

    #[test]
    fn 確認なしに書けるフォルダの表が無いデータベースは空で始まり_登録できない行は読まない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings::default())
                .unwrap();
            db.conn.execute_batch("DROP TABLE output_folders;").unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let mut settings = db.load_settings().unwrap().unwrap();
        assert!(settings.output_folders.is_empty());
        settings.output_folders = vec![".claude/design-briefs".to_owned()];
        db.save_settings(&settings).unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO output_folders (folder) VALUES ('.claude'), ('.claude/agents'), ('/');",
            )
            .unwrap();
        let read = db.load_settings().unwrap().unwrap();
        assert_eq!(read.output_folders, [".claude/design-briefs"]);
    }

    #[test]
    fn 前に使った名前の表が無いデータベースは_版を上げずに表を足し_変えた名前を古い順に読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch("DROP TABLE past_user_names;")
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let mut settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.user_name, "me");
        assert!(settings.past_user_names.is_empty());
        for name in ["taro", "jiro", "me", "hanako"] {
            settings.rename_user(name.to_owned());
        }
        db.save_settings(&settings).unwrap();
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.user_name, "hanako");
        assert_eq!(settings.past_user_names, ["taro", "jiro", "me"]);
    }

    #[test]
    fn 版54のデータベースは判定に使うモデルをエージェントと同じで足し_選んだ物を読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN judge_connection;
                     ALTER TABLE app_settings DROP COLUMN judge_model;
                     PRAGMA user_version = 54;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は、そのエージェントと同じ接続とモデル。
        assert_eq!(settings.judge_model, None);
        assert_eq!(settings.user_name, "me");
        let chosen = crate::settings::JudgeModel {
            connection: "c1".to_owned(),
            model: "haiku".to_owned(),
        };
        db.save_settings(&crate::settings::Settings {
            judge_model: Some(chosen.clone()),
            ..settings.clone()
        })
        .unwrap();
        assert_eq!(
            db.load_settings().unwrap().unwrap().judge_model,
            Some(chosen)
        );
        // 「そのエージェントと同じ」に戻すと、列を空にする。
        db.save_settings(&settings).unwrap();
        assert_eq!(db.load_settings().unwrap().unwrap().judge_model, None);
    }

    #[test]
    fn 版37のデータベースはツールの群をすべて入で足し_切った群と知らない群を読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE tool_groups_off;
                     PRAGMA user_version = 37;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は、すべての群が入のまま
        assert!(settings.tool_groups_off.is_empty());
        assert_eq!(settings.user_name, "me");
        let mut off = std::collections::BTreeSet::new();
        crate::tool_groups::set(&mut off, crate::tool_groups::ToolGroup::Browser, false);
        // 後の版が足した群の ID も、読み戻して残す
        off.insert("later_group".to_owned());
        db.save_settings(&crate::settings::Settings {
            tool_groups_off: off.clone(),
            ..settings
        })
        .unwrap();
        assert_eq!(db.load_settings().unwrap().unwrap().tool_groups_off, off);
    }

    #[test]
    fn 版36のデータベースはソース管理の見せ方を一覧で足し_ツリーを読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN scm_layout;
                     PRAGMA user_version = 36;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は一覧のまま、ほかの値も変わらない
        assert_eq!(settings.scm_layout, Some(crate::scm_tree::ScmLayout::List));
        assert_eq!(settings.user_name, "me");
        db.save_settings(&crate::settings::Settings {
            scm_layout: Some(crate::scm_tree::ScmLayout::Tree),
            ..settings
        })
        .unwrap();
        assert_eq!(
            db.load_settings().unwrap().unwrap().scm_layout,
            Some(crate::scm_tree::ScmLayout::Tree)
        );
    }

    #[test]
    fn 知らないソース管理の見せ方は_読んでも保存し直しても残す() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(&path_in(dir.path())).unwrap();
        db.save_settings(&crate::settings::Settings::default())
            .unwrap();
        // 後の版が足した見せ方
        db.conn
            .execute("UPDATE app_settings SET scm_layout = 'grid'", [])
            .unwrap();
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.scm_layout, None);
        // ほかの設定を変えて保存しても、見せ方は残る
        db.save_settings(&crate::settings::Settings {
            notifications: false,
            ..settings
        })
        .unwrap();
        let stored: String = db
            .conn
            .query_row("SELECT scm_layout FROM app_settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(stored, "grid");
        assert!(!db.load_settings().unwrap().unwrap().notifications);
    }

    #[test]
    fn 版35のデータベースは端末にプッシュ通知の購読の列を足し_前の端末は受け取らない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let db = Db::open(&path).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE remote_devices DROP COLUMN push_subscription;
                     INSERT INTO remote_devices
                       (id, name, created_at, credential_id, public_key, binding_key)
                     VALUES ('d-1', 'iPhone', 1000, 'c-1', x'04', x'04');
                     PRAGMA user_version = 35;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let push: Option<String> = db
            .conn
            .query_row(
                "SELECT push_subscription FROM remote_devices WHERE id = 'd-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(push, None);
        drop(db);
        // 移したあとも、遠隔操作の端末を読み書きでき、新しい端末に購読を置ける
        let auth = crate::remote_auth::RemoteAuth::open(&path).unwrap();
        assert_eq!(auth.lock().devices()[0].id, "d-1");
        let rp = crate::remote_auth::tests::rp();
        let mut phone = crate::remote_auth::tests::Phone::new();
        phone.pair(&auth, &rp);
        let token = phone.login(&auth, &rp).unwrap().token;
        let session = auth.lock().session(&token, false).unwrap();
        let subscription = crate::remote_push::test_subscription("https://web.push.apple.com/a");
        assert!(auth.lock().set_push(&session, &subscription));
        let stored = auth.lock().push_subscriptions();
        assert_eq!(stored.len(), 1);
        assert_ne!(stored[0].0, "d-1");
        assert_eq!(auth.lock().devices().len(), 2);
    }

    #[test]
    fn 版29のデータベースは予約した投稿の表を足し_前の予約もそのまま読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "INSERT INTO scheduled_messages (id, agent, text, at, created_at, state, by_agent)
                     VALUES ('m-1', 's-1', 'まとめる', 2000, 1000, 'waiting', 0);
                     DROP TABLE scheduled_posts;
                     PRAGMA user_version = 29;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(db.count("scheduled_posts"), 0);
        drop(db);
        let store = crate::scheduled::Scheduled::open(&path).unwrap();
        assert_eq!(store.list(None)[0].text, "まとめる");
        let post = store
            .add_post(
                "c-1",
                Some("p-1"),
                "あとで",
                &["s-1.png".to_owned()],
                3_000,
                1_000,
            )
            .unwrap();
        drop(store);
        let store = crate::scheduled::Scheduled::open(&path).unwrap();
        assert_eq!(store.get_post(&post.id), Some(post));
    }

    #[test]
    fn 版20のデータベースは投稿の画像の列を足し_画像の無い投稿として読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        channel.post(Member::User, "メモ".to_owned(), None, Vec::new());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE posts DROP COLUMN images;
                     ALTER TABLE agents DROP COLUMN builtins_off;
                     ALTER TABLE posts DROP COLUMN card;
                     ALTER TABLE connections DROP COLUMN claude_dir;
                     ALTER TABLE connections DROP COLUMN effort;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 20;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let loaded = db.load_channels().unwrap();
        assert!(loaded[0].posts[0].images.is_empty());
        channel.posts[0].images = vec![format!("{}-1.png", channel.posts[0].id)];
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
    }

    #[test]
    fn バージョン62のデータベースは投稿のファイルの列を追加し_パスを保存して読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        channel.post(Member::User, "メモ".to_owned(), None, Vec::new());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE posts DROP COLUMN files;
                     PRAGMA user_version = 62;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let loaded = |db: &Db| db.load_channels().unwrap()[0].posts[0].clone();
        assert_eq!(loaded(&db), channel.posts[0]);
        let files = |names: &[&str]| -> Vec<PathBuf> { names.iter().map(PathBuf::from).collect() };
        // チャンネルごとの保存でも、読み込んでいない投稿 1 件の保存でも残る。
        channel.posts[0].files = files(&["/work/結果.mp4", "/work/a.md"]);
        db.save_channel(&channel).unwrap();
        assert_eq!(loaded(&db).files, channel.posts[0].files);
        let mut post = loaded(&db);
        post.files = files(&["/work/b.md"]);
        db.save_posts("c-1", [&post], 1).unwrap();
        assert_eq!(loaded(&db), post);
        // 絶対パスでない物は読まない。
        db.conn
            .execute("UPDATE posts SET files = '[\"a.md\", 1, \"/b.md\"]'", [])
            .unwrap();
        assert_eq!(loaded(&db).files, files(&["/b.md"]));
    }

    #[test]
    fn 版25のデータベースはコンテキストの大きさの列を足し_自動のまま読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&member("s-1", "c-1", 1)).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE agents DROP COLUMN context_size;
                     ALTER TABLE agent_templates DROP COLUMN context_size;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 25;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let mut agent = db.agent("s-1").unwrap().unwrap();
        assert_eq!(agent.context_size, None);
        agent.context_size = Some(250_000);
        db.save_agent(&agent).unwrap();
        assert_eq!(
            db.agent("s-1").unwrap().unwrap().context_size,
            Some(250_000)
        );
    }

    #[test]
    fn 交代したチャンネルマスターは読み戻してもマスターで_メンバーの頭に来る() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.save_agent(&member("s-1", "c-1", 1)).unwrap();
            db.save_agent(&member("s-2", "c-1", 2)).unwrap();
            channel.master = "s-2".to_owned();
            db.save_channel(&channel).unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        let loaded = db.load_channels().unwrap();
        assert_eq!(loaded[0].master, "s-2");
        assert_eq!(loaded[0].members, vec!["s-2".to_owned(), "s-1".to_owned()]);
        // 交代したまま一緒にアーカイブしたチャンネルも、読み戻すとマスターが頭に来る。
        channel.members = vec!["s-2".to_owned(), "s-1".to_owned()];
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        for (id, created_at) in [("s-1", 1), ("s-2", 2)] {
            db.save_agent(&StoredAgent {
                archived: true,
                ..member(id, "c-1", created_at)
            })
            .unwrap();
        }
        let archived = db.load_channels().unwrap();
        assert!(archived[0].archived);
        assert_eq!(archived[0].master, "s-2");
        assert_eq!(
            archived[0].members,
            vec!["s-2".to_owned(), "s-1".to_owned()]
        );
    }

    #[test]
    fn マスターのエージェントの行が無いチャンネルも_マスターを頭にして読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut db = Db::open(&path).unwrap();
        // マスター（s-gone）の行は無く、メンバー（s-1）の行だけがある。
        db.save_channel(&channel_with_id("c-1", "s-gone")).unwrap();
        db.save_agent(&member("s-1", "c-1", 1)).unwrap();
        let loaded = db.load_channels().unwrap();
        assert_eq!(loaded[0].master, "s-gone");
        assert_eq!(
            loaded[0].members,
            vec!["s-gone".to_owned(), "s-1".to_owned()]
        );
    }

    #[test]
    fn 版24のデータベースはテンプレの表とチャンネルのフォルダを足し_フォルダはチャンネルマスターから取る()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&StoredAgent {
                workspace: Some(PathBuf::from("/tmp/project")),
                ..member("s-1", "c-1", 1)
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 24;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let channels = db.load_channels().unwrap();
        assert_eq!(channels[0].workspace, Some(PathBuf::from("/tmp/project")));
        assert!(db.load_templates().unwrap().is_empty());
        // テンプレを書いて読み戻し、書き換えて、消せる。
        let mut template = StoredTemplate {
            id: "t-1".to_owned(),
            name: "reviewer".to_owned(),
            persona: Some("reviewer".to_owned()),
            persona_prompt: "コードを読む".to_owned(),
            icon: Some("template:3".to_owned()),
            connection_id: Some("c1".to_owned()),
            model: Some("gpt-5".to_owned()),
            builtins_off: vec!["web_search".to_owned()],
            context_size: Some(600_000),
            effort: Some("max".to_owned()),
            created_at: 1,
            updated_at: 2,
        };
        db.save_template(&template).unwrap();
        assert_eq!(db.load_templates().unwrap(), vec![template.clone()]);
        template.name = "checker".to_owned();
        db.save_template(&template).unwrap();
        assert_eq!(db.load_templates().unwrap(), vec![template.clone()]);
        db.delete_template("t-1").unwrap();
        assert!(db.load_templates().unwrap().is_empty());
    }

    #[test]
    fn 版23のデータベースは接続の設定フォルダとエフォートの列を足し_既定のまま読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let profile = crate::settings::ConnectionProfile {
            id: "c1".to_owned(),
            name: "Claude Code".to_owned(),
            kind: crate::ProviderKind::Claude,
            base_url: String::new(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        };
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                connections: vec![profile.clone()],
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE connections DROP COLUMN claude_dir;
                     ALTER TABLE connections DROP COLUMN effort;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 23;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.connections, vec![profile.clone()]);
        // 足した列に書いた値も読み戻せる。
        let work = crate::settings::ConnectionProfile {
            claude_dir: "/Users/me/.claude-work".to_owned(),
            ..profile
        };
        db.save_settings(&crate::settings::Settings {
            connections: vec![work.clone()],
            ..settings
        })
        .unwrap();
        assert_eq!(db.load_settings().unwrap().unwrap().connections, vec![work]);
    }

    #[test]
    fn 版22のデータベースは投稿のカードの列を足し_カードと答えた記録を読み戻す() {
        use crate::card::{Card, CardAnswer, CardKind};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        let root = channel.post(Member::User, "ビルドして".to_owned(), None, Vec::new());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE posts DROP COLUMN card;
                     ALTER TABLE connections DROP COLUMN claude_dir;
                     ALTER TABLE connections DROP COLUMN effort;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 22;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
        let card = Card {
            to_master: false,
            agent: "s-1".to_owned(),
            label: "Ollama".to_owned(),
            origin: Some(root.clone()),
            kind: CardKind::Permission {
                description: None,
                detail: crate::permission::PermissionDetail::Command {
                    command: "cargo build".to_owned(),
                    timeout_secs: 60,
                    background: false,
                },
                skill_call: None,
            },
            answered: None,
        };
        let id = channel.post_card(
            Member::Agent("s-1".to_owned()),
            "許可をお願いします".to_owned(),
            Some(root),
            vec![Member::User],
            card,
        );
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
        // 答えた記録だけが変わっても書き直す。
        let post = channel.posts.iter_mut().find(|post| post.id == id).unwrap();
        post.card.as_mut().unwrap().answered = Some(CardAnswer {
            at: 5,
            text: "許可しました".to_owned(),
            answers: Vec::new(),
            declined: false,
            closed: false,
            delivered: None,
            reason: None,
            by_master: false,
        });
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
    }

    #[test]
    fn マスターに確認を任せるかの列は読まず_保存すると前の版のために真を書く() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let channel = channel_with_id("c-1", "s-1");
        let column = |db: &Db| -> bool {
            db.conn
                .query_row(
                    "SELECT master_answers FROM channels WHERE id = 'c-1'",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            assert!(column(&db));
            // 前の版でオフにしたチャンネルも、読めて、保存し直すと真になる。
            db.conn
                .execute("UPDATE channels SET master_answers = 0", [])
                .unwrap();
            let loaded = db.load_channels().unwrap();
            assert_eq!(loaded.len(), 1);
            db.save_channel(&loaded[0]).unwrap();
            assert!(column(&db));
            // 版 31 に戻す（列が無かったころ）。
            db.conn
                .execute_batch(
                    "ALTER TABLE channels DROP COLUMN master_answers;
                     PRAGMA user_version = 31;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 列が無かったころのチャンネルも読め、列は既定の真で足される。
        assert_eq!(db.load_channels().unwrap().len(), 1);
        assert!(column(&db));
    }

    #[test]
    fn 権限のモードの列には_auto_を書き_読まない() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(&path_in(dir.path())).unwrap();
        let settings = Settings {
            user_name: "me".to_owned(),
            ..Settings::default()
        };
        db.save_settings(&settings).unwrap();
        let stored: String = db
            .conn
            .query_row(
                "SELECT permission_mode FROM app_settings WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, crate::permission::STORED_MODE_ID);
        // 前の版の値（プランなど）が残っていても読める（読まない）。
        db.conn
            .execute("UPDATE app_settings SET permission_mode = 'plan'", [])
            .unwrap();
        assert!(db.load_settings().unwrap().is_some());
    }

    #[test]
    fn メンション以外にも反応するかは保存して読み戻し_古いチャンネルは反応しない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut on = channel_with_id("c-1", "s-1");
        on.master_hears_all = true;
        let off = channel_with_id("c-2", "s-2");
        assert!(!off.master_hears_all);
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&on).unwrap();
            db.save_channel(&off).unwrap();
            let loaded = db.load_channels().unwrap();
            assert!(loaded[0].master_hears_all);
            assert!(!loaded[1].master_hears_all);
            // 切り替えて保存し直せる。
            on.master_hears_all = false;
            db.save_channel(&on).unwrap();
            assert!(!db.load_channels().unwrap()[0].master_hears_all);
            // 版 40 に戻す（列が無かったころ）。
            db.conn
                .execute_batch(
                    "ALTER TABLE channels DROP COLUMN master_hears_all;
                     PRAGMA user_version = 40;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 列が無かったころのチャンネルは、既定の「反応しない」として読む。ほかの設定は残る。
        let loaded = db.load_channels().unwrap();
        assert!(loaded.iter().all(|channel| !channel.master_hears_all));
    }

    #[test]
    fn 記録のカードは保存して読み戻せる() {
        use crate::card::{Card, CardKind, LogEntry, LogKind, LogOutcome};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        let card = Card {
            to_master: false,
            agent: "s-2".to_owned(),
            label: "alice".to_owned(),
            origin: None,
            kind: CardKind::MasterLog {
                member: "s-2".to_owned(),
                entries: vec![
                    LogEntry {
                        at: 1,
                        kind: LogKind::File,
                        target: "src/a.rs".to_owned(),
                        outcome: LogOutcome::Passed(Some(crate::card::PassedClass::Known(
                            crate::card::SafeClass::Edit,
                        ))),
                        reason: None,
                    },
                    LogEntry {
                        at: 2,
                        kind: LogKind::Command,
                        target: "git push".to_owned(),
                        outcome: LogOutcome::Allowed,
                        reason: Some("README だけ".to_owned()),
                    },
                ],
            },
            answered: None,
        };
        channel.post_card(
            Member::Agent("s-1".to_owned()),
            "記録".to_owned(),
            None,
            Vec::new(),
            card,
        );
        let mut db = Db::open(&path).unwrap();
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
    }

    #[test]
    fn 知らない種類と読めない中身のカードは保存し直しても消えない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        let root = channel.post(Member::User, "ビルドして".to_owned(), None, Vec::new());
        // 新しい版の種類と、知っている種類でも中身の読めないもの（コマンドの時間が無い）。
        let saved = [
            serde_json::json!({
                "agent": "s-1", "label": "マスター", "origin": null, "answered": null,
                "kind": {"type": "master_log", "entries": [{"at": 1, "target": "src/a.rs"}]},
            }),
            serde_json::json!({
                "agent": "s-1", "label": "Ollama", "origin": null, "answered": null,
                "kind": {"type": "permission", "detail": {"type": "command", "command": "ls"}},
            }),
        ];
        let mut ids = Vec::new();
        for value in &saved {
            let card = crate::card::from_value(value).expect("読めないカードも残す");
            assert!(!card.waiting());
            ids.push(channel.post_card(
                Member::Agent("s-1".to_owned()),
                "カード".to_owned(),
                Some(root.clone()),
                Vec::new(),
                card,
            ));
        }
        let mut db = Db::open(&path).unwrap();
        db.save_channel(&channel).unwrap();
        let loaded = db.load_channels().unwrap().remove(0);
        assert_eq!(loaded.posts, channel.posts);
        // 読み戻したものを保存し直しても、元の JSON のまま。
        db.save_channel(&loaded).unwrap();
        let again = db.load_channels().unwrap().remove(0);
        for (id, value) in ids.iter().zip(&saved) {
            let post = again.posts.iter().find(|post| &post.id == id).unwrap();
            assert_eq!(crate::card::to_value(post.card.as_ref().unwrap()), *value);
        }
    }

    #[test]
    fn 版18のデータベースはエージェントの接続先とモデルの列を足し_既定のままで読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&StoredAgent {
                connection_id: None,
                builtins_off: Vec::new(),
                model: None,
                ..agent("s-1", 10)
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE agents DROP COLUMN connection_id;
                     ALTER TABLE agents DROP COLUMN model;
                     DROP TABLE connections;
                     ALTER TABLE posts DROP COLUMN images;
                     ALTER TABLE agents DROP COLUMN builtins_off;
                     ALTER TABLE posts DROP COLUMN card;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 18;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let loaded = db.agent("s-1").unwrap().unwrap();
        assert_eq!((loaded.connection_id, loaded.model), (None, None));
        db.save_agent(&agent("s-1", 10)).unwrap();
        let loaded = db.agent("s-1").unwrap().unwrap();
        assert_eq!(
            (loaded.connection_id.as_deref(), loaded.model.as_deref()),
            (Some("gemini"), Some("gemini-2.5-pro"))
        );
    }

    #[test]
    fn 版19のデータベースは種類ごとの接続先を_使っていた種類の接続に移す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            // エージェントは Gemini を選んでいた。
            db.save_agent(&agent("s-1", 10)).unwrap();
            db.save_settings(&crate::settings::Settings {
                provider: Some("compatible".to_owned()),
                compatible_base_url: " https://example.com/v1 ".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE agents RENAME COLUMN connection_id TO provider_kind;
                     DROP TABLE connections;
                     ALTER TABLE posts DROP COLUMN images;
                     ALTER TABLE agents DROP COLUMN builtins_off;
                     ALTER TABLE posts DROP COLUMN card;
                     DROP TABLE agent_templates;
                     ALTER TABLE channels DROP COLUMN workspace;
                     DROP TABLE channel_memo_notes; DROP TABLE channel_memo_cards;

                     PRAGMA user_version = 19;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        let moved: Vec<_> = settings
            .connections
            .iter()
            .map(|profile| (profile.id.as_str(), profile.kind, profile.base_url.as_str()))
            .collect();
        assert_eq!(
            moved,
            vec![
                ("gemini", crate::ProviderKind::Gemini, ""),
                (
                    "compatible",
                    crate::ProviderKind::Compatible,
                    "https://example.com/v1"
                ),
            ]
        );
        assert_eq!(settings.provider.as_deref(), Some("compatible"));
        let loaded = db.agent("s-1").unwrap().unwrap();
        assert_eq!(loaded.connection_id.as_deref(), Some("gemini"));
    }

    #[test]
    fn エージェントを保存して作った順に読み戻せ_上書きすると最新になる() {
        let mut db = Db::memory().unwrap();
        db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
        let first = agent("s-1", 10);
        let second = StoredAgent {
            name: "claude-2".to_owned(),
            title: None,
            workspace: None,
            provider_session: None,
            connection_id: None,
            builtins_off: Vec::new(),
            model: None,
            inbox: Vec::new(),
            history: Vec::new(),
            entries: Vec::new(),
            ..agent("s-2", 20)
        };
        db.save_agent(&second).unwrap();
        db.save_agent(&first).unwrap();
        // 一覧は見出しだけ（会話の中身は空で、読んでいない印が付く）。中身は 1 人ずつ読む。
        let header = |agent: &StoredAgent| StoredAgent {
            conversation: store::Held::Header,
            entries: Vec::new(),
            history: Vec::new(),
            ..agent.clone()
        };
        assert_eq!(
            db.load_agents().unwrap(),
            vec![header(&first), header(&second)]
        );
        let Conversation {
            entries,
            times,
            history,
            ..
        } = db.agent_conversation("s-1").unwrap();
        assert_eq!(times.len(), entries.len());
        assert_eq!(
            (entries, history),
            (first.entries.clone(), first.history.clone())
        );
        // 見出しだけを保存しても、会話の行は消えない。
        db.save_agent(&header(&first)).unwrap();
        assert_eq!(db.agent("s-1").unwrap(), Some(first.clone()));
        // 見出しだけに足した行は、保存した行の後ろへ続きの番号で足す（見た目の行も履歴も）。
        let added_entry = store::Entry::User("続き".to_owned());
        let added_message = crate::runtime::Message::User("続き".to_owned());
        db.save_agent(&StoredAgent {
            entries: vec![added_entry.clone()],
            history: vec![added_message.clone()],
            ..header(&first)
        })
        .unwrap();
        let seqs = |table: &str| -> Vec<i64> {
            db.conn
                .prepare(&format!(
                    "SELECT seq FROM {table} WHERE agent = 's-1' ORDER BY seq"
                ))
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            seqs("agent_entries"),
            (0..=first.entries.len() as i64).collect::<Vec<_>>()
        );
        assert_eq!(
            seqs("agent_messages"),
            (0..=first.history.len() as i64).collect::<Vec<_>>()
        );
        let Conversation {
            entries, history, ..
        } = db.agent_conversation("s-1").unwrap();
        assert_eq!(entries.last(), Some(&added_entry));
        assert_eq!(history.last(), Some(&added_message));
        assert_eq!(entries[..first.entries.len()], first.entries[..]);
        assert_eq!(history[..first.history.len()], first.history[..]);
        db.save_agent(&first).unwrap();
        let mut changed = first;
        changed.archived = true;
        changed.title = Some("名前を変えた".to_owned());
        db.save_agent(&changed).unwrap();
        assert_eq!(db.agent("s-1").unwrap(), Some(changed));
        assert_eq!(db.agent("none").unwrap(), None);
        assert_eq!(db.count("agents"), 2);
    }

    #[test]
    fn 会話は_1_件_1_行で_変わった行だけを書き_減った分を消す() {
        let mut db = Db::memory().unwrap();
        db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
        let mut saved = agent("s-1", 10);
        db.save_agent(&saved).unwrap();
        let rows = |db: &Db| -> Vec<(i64, String, i64)> {
            db.conn
                .prepare("SELECT seq, kind, created_at FROM agent_entries ORDER BY seq")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = rows(&db);
        assert_eq!(before.len(), saved.entries.len());
        assert_eq!(before[0].1, "user");
        // 古い行の時刻をずらしておき、書き直していないことを確かめる。
        db.conn
            .execute("UPDATE agent_entries SET created_at = 1", [])
            .unwrap();
        saved.entries.push(store::Entry::User("続き".to_owned()));
        db.save_agent(&saved).unwrap();
        let after = rows(&db);
        assert_eq!(after.len(), before.len() + 1);
        assert!(after[..before.len()].iter().all(|row| row.2 == 1));
        assert!(after.last().unwrap().2 > 1);
        // 減らすと、後ろの行を消す。
        saved.entries.truncate(1);
        saved.history.clear();
        saved.inbox.clear();
        db.save_agent(&saved).unwrap();
        assert_eq!(db.count("agent_entries"), 1);
        assert_eq!(db.count("agent_messages"), 0);
        assert_eq!(db.count("agent_inbox"), 0);
        assert_eq!(db.agent("s-1").unwrap(), Some(saved));
    }

    #[test]
    fn チャンネルをメンバーと投稿とスタンプごと読み戻せる() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        db.save_channel(&channel).unwrap();
        db.save_agent(&member("s-master", &channel.id, 1)).unwrap();
        db.save_agent(&member("s-a", &channel.id, 2)).unwrap();
        assert_eq!(db.load_channels().unwrap(), vec![channel.clone()]);
        // 投稿を足し、スタンプを外して書き直す。
        channel.post(Member::User, "続き".to_owned(), None, vec![]);
        let reply = channel.posts[2].id.clone();
        channel.react(&reply, "LGTM", &Member::User, false);
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap(), vec![channel]);
        assert_eq!(db.count("posts"), 5);
    }

    #[test]
    fn 起動時は開いているチャンネルだけを投稿ごと読み_アーカイブした物は_1_つずつ読める() {
        let mut db = Db::memory().unwrap();
        let open = sample();
        db.save_channel(&open).unwrap();
        db.save_agent(&member("s-master", &open.id, 1)).unwrap();
        let mut closed = sample();
        closed.id = "closed".to_owned();
        closed.archived = true;
        for post in closed.posts.iter_mut() {
            post.id = format!("closed-{}", post.id);
            post.parent = post
                .parent
                .as_ref()
                .map(|parent| format!("closed-{parent}"));
        }
        let deleted = closed.posts[0].id.clone();
        closed.posts.iter_mut().next().unwrap().deleted_at = Some(9);
        db.save_channel(&closed).unwrap();
        let all = db.load_channels().unwrap();
        let opened: Vec<Channel> = all
            .iter()
            .filter(|channel| !channel.archived)
            .cloned()
            .collect();
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].id, open.id);
        assert_eq!(db.open_channels().unwrap(), opened);
        assert_eq!(
            db.channel("closed").unwrap().as_ref(),
            all.iter().find(|channel| channel.id == "closed")
        );
        assert_eq!(db.channel("none").unwrap(), None);
        assert_eq!(
            db.channel_ids().unwrap(),
            all.iter()
                .map(|channel| channel.id.clone())
                .collect::<Vec<_>>()
        );
        // 消していない投稿の ID は、アーカイブしたチャンネルの物も入る（手元の全部の投稿から作った物と同じ）。
        let live: std::collections::HashSet<String> = all
            .iter()
            .flat_map(|channel| channel.posts.iter())
            .filter(|post| !post.deleted())
            .map(|post| post.id.clone())
            .collect();
        assert_eq!(db.live_post_ids().unwrap(), live);
        assert!(!live.contains(&deleted));
        assert!(live.iter().any(|id| id.starts_with("closed-")));
    }

    #[test]
    fn アーカイブしたチャンネルは会話とメンバーごと消せ_戻したものは消さない() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        db.save_channel(&channel).unwrap();
        let mut master = member("s-master", &channel.id, 1);
        let mut coder = member("s-a", &channel.id, 2);
        for agent in [&master, &coder] {
            db.save_agent(agent).unwrap();
        }
        // ほかのチャンネルは残る
        let mut other = sample();
        other.id = "other".to_owned();
        db.save_channel(&other).unwrap();
        db.save_agent(&member("o-master", &other.id, 1)).unwrap();
        assert_eq!(db.channel_agents(&channel.id).unwrap(), ["s-master", "s-a"]);
        // アーカイブしていなければ消さない
        assert_eq!(db.delete_archived_channel(&channel.id).unwrap(), None);
        assert_eq!(db.count("agents"), 3);
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        for agent in [&mut master, &mut coder] {
            agent.archived = true;
            db.save_agent(agent).unwrap();
        }
        // 消すチャンネルとメンバーに、メモ・チャンネルのメモ・予約・ワークフローの記録を 1 つずつ置く。
        // ほかのチャンネルにも同じものを置き、そちらは残ることを確かめる。
        for (channel_id, agent) in [(channel.id.as_str(), "s-a"), ("other", "o-master")] {
            db.conn
                .execute_batch(&format!(
                    "INSERT INTO memo_lists (agent, name, kind, description, position, created_at, updated_at)
                         VALUES ('{agent}', 'やること', 'todo', '', 0, 0, 0);
                     INSERT INTO memo_cards (list, number, title, body, created_at, updated_at)
                         VALUES (last_insert_rowid(), 1, 't', '', 0, 0);
                     INSERT INTO memo_notes (card, seq, author, text, created_at)
                         VALUES (last_insert_rowid(), 1, 'agent', 'n', 0);
                     INSERT INTO channel_memo_cards (channel, section, number, title, body, author, created_at, updated_at)
                         VALUES ('{channel_id}', 'purpose', 1, 't', '', 'user', 0, 0);
                     INSERT INTO channel_memo_notes (card, seq, author, text, created_at)
                         VALUES (last_insert_rowid(), 1, 'user', 'n', 0);
                     INSERT INTO scheduled_messages (id, agent, text, at, created_at, state, by_agent)
                         VALUES ('m-{agent}', '{agent}', 'x', 0, 0, 'missed', 0);
                     INSERT INTO scheduled_posts (id, channel, text, at, created_at, state)
                         VALUES ('p-{channel_id}', '{channel_id}', 'x', 0, 0, 'missed');
                     INSERT INTO workflow_runs (id, agent, name, script, args, status, progress, created_at)
                         VALUES ('w-{agent}', '{agent}', 'w', '', '{{}}', 'done', '[]', 0);
                     INSERT INTO thread_reads (channel, root, post)
                         VALUES ('{channel_id}', 'r', 'p');"
                ))
                .unwrap();
        }
        let posts_before = db.count("posts");
        assert_eq!(
            db.delete_archived_channel(&channel.id).unwrap(),
            Some(vec![])
        );
        // チャンネル・メンバー・会話・投稿と、表ごとのメモ・予約・記録が消え、ほかのチャンネルの分は残る
        assert_eq!(db.count("channels"), 1);
        assert_eq!(db.count("agents"), 1);
        assert!(db.channel_agents(&channel.id).unwrap().is_empty());
        assert_eq!(db.count("agent_inbox"), 1);
        assert!(db.count("posts") < posts_before);
        for table in [
            "memo_lists",
            "memo_cards",
            "memo_notes",
            "channel_memo_cards",
            "channel_memo_notes",
            "scheduled_messages",
            "scheduled_posts",
            "workflow_runs",
            "thread_reads",
        ] {
            assert_eq!(db.count(table), 1, "{table}");
        }
        let agent_rows: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM agent_entries WHERE agent IN ('s-master', 's-a')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(agent_rows, 0);
        assert_eq!(db.load_channels().unwrap()[0].id, "other");
        // もう無いものは消さない
        assert_eq!(db.delete_archived_channel(&channel.id).unwrap(), None);
    }

    /// 投稿が `posts` 件・メンバー 2 人のアーカイブしたチャンネルを、ファイルのデータベースに作ります。
    pub(crate) fn big_archived_channel(db: &mut Db, posts: usize) -> String {
        let mut channel = sample();
        channel.archived = true;
        for index in 0..posts {
            channel.post(
                Member::User,
                format!("投稿 {index} {}", "あ".repeat(200)),
                None,
                vec![],
            );
        }
        db.save_channel(&channel).unwrap();
        for (position, id) in ["big-master", "big-a"].iter().enumerate() {
            let mut agent = member(id, &channel.id, position as u64);
            agent.archived = true;
            db.save_agent(&agent).unwrap();
        }
        channel.id
    }

    #[test]
    fn 投稿が数万の大きなチャンネルは分けて消し_間ごとに画面の糸が書き込める() {
        // 待ちの長さは機械の負荷で揺れるので測らない。1 つのトランザクションで消す行の数が上限以下であることと、
        // トランザクションの間ごとに、待たない（busy_timeout 0）別のつながりが書き込めることを数で確かめる。
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut db = Db::open(&path).unwrap();
        let posts = 20_000;
        let id = big_archived_channel(&mut db, posts);
        // 見本のチャンネルにはじめからある投稿も含めた数
        let posts = db.count("posts") as usize;
        assert!(posts >= 20_000);
        // 画面の糸の代わり: 錠を待たないつながり（錠が放されていなければ、すぐ BUSY で失敗する）
        let mut ui = Db::open(&path).unwrap();
        ui.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        let batches = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Vec<usize>>::new()));
        let writes = std::rc::Rc::new(std::cell::Cell::new(0usize));
        {
            let batches = batches.clone();
            let writes = writes.clone();
            AFTER_DELETE_BATCH.set(Some(Box::new(move |counts: &[usize]| {
                batches.borrow_mut().push(counts.to_vec());
                ui.save_settings(&crate::settings::Settings::default())
                    .expect("消すトランザクションの間に、画面の糸が待たずに書き込める");
                writes.set(writes.get() + 1);
            })));
        }
        let deleted = db.delete_archived_channel(&id);
        AFTER_DELETE_BATCH.set(None);
        assert!(deleted.unwrap().is_some());
        assert_eq!(db.count("posts"), 0);
        let batches = batches.borrow();
        // どのトランザクションでも、文ごとに消す行は上限以下
        assert!(
            batches
                .iter()
                .flatten()
                .all(|&removed| removed <= DELETE_BATCH),
            "{batches:?}"
        );
        // 投稿はすべて分けたトランザクションで消え（最後のトランザクションには残らない）、上限で割った数より多く分けた
        let posts_removed: usize = batches.iter().map(|counts| counts[0]).sum();
        assert_eq!(posts_removed, posts);
        assert!(batches.len() > posts / DELETE_BATCH, "{}", batches.len());
        // 間ごとに 1 回、画面の糸が書き込めた
        assert_eq!(writes.get(), batches.len());
    }

    #[test]
    fn worktreeを使っているかは_下のフォルダ・追加フォルダ・チャンネル・書き方の違いも見る() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("worktrees").join("wt");
        std::fs::create_dir_all(worktree.join("sub")).unwrap();
        // 書き方の違い: シンボリックリンク（一時フォルダは macOS では /var の下で、/private/var へのリンク）
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&worktree, &link).unwrap();
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        db.save_channel(&channel).unwrap();
        let mut owner = member("owner", &channel.id, 1);
        owner.workspace = Some(worktree.clone());
        db.save_agent(&owner).unwrap();
        let owner_only = ["owner".to_owned()];
        // 持ち主だけなら使っていない
        assert!(!db.workspace_in_use(&worktree, &owner_only, None));
        let check = |db: &mut Db, use_folder: &dyn Fn(&mut StoredAgent)| {
            let mut other = member("other", &channel.id, 2);
            use_folder(&mut other);
            db.save_agent(&other).unwrap();
            let used = db.workspace_in_use(&worktree, &owner_only, None);
            // 同じ消す対象のメンバーなら「ほか」に数えない
            let together =
                db.workspace_in_use(&worktree, &["owner".to_owned(), "other".to_owned()], None);
            (used, together)
        };
        // 末尾の / の付いた同じフォルダ
        let trailing = PathBuf::from(format!("{}/", worktree.display()));
        assert_eq!(
            check(&mut db, &|agent| agent.workspace = Some(trailing.clone())),
            (true, false)
        );
        // 2 つ目以降の作業フォルダで働く場所
        let place = crate::work_folder::WorkFolder::in_place(&worktree.join("sub"));
        assert_eq!(
            check(&mut db, &|agent| agent.work_folders = vec![place.clone()]),
            (true, false)
        );
        // シンボリックリンクを通した同じフォルダ
        assert_eq!(
            check(&mut db, &|agent| agent.workspace = Some(link.clone())),
            (true, false)
        );
        // 下のフォルダ（無いフォルダも、ある上のフォルダから見る）
        assert_eq!(
            check(&mut db, &|agent| agent.workspace =
                Some(worktree.join("sub"))),
            (true, false)
        );
        assert_eq!(
            check(&mut db, &|agent| agent.workspace = Some(link.join("gone"))),
            (true, false)
        );
        // 無いフォルダの途中の `..` も畳んで比べる（中に戻る・外に出る）
        assert_eq!(
            check(&mut db, &|agent| agent.workspace =
                Some(link.join("gone").join("..").join("sub"))),
            (true, false)
        );
        assert_eq!(
            check(&mut db, &|agent| agent.workspace =
                Some(worktree.join("gone").join("..").join("..").join("wt2"))),
            (false, false)
        );
        // 追加フォルダ
        assert_eq!(
            check(&mut db, &|agent| {
                agent.workspace = None;
                agent.added_folders = vec![link.join("sub")];
            }),
            (true, false)
        );
        // 上のフォルダ（リポジトリ）や、ほかのフォルダは使っていない
        assert_eq!(
            check(&mut db, &|agent| {
                agent.workspace = Some(dir.path().to_path_buf());
                agent.added_folders = vec![dir.path().join("worktrees").join("wt2")];
            }),
            (false, false)
        );
        // チャンネルの作業フォルダ。チャンネルごと消すときは数えない
        channel.workspace = Some(link.join("sub"));
        db.save_channel(&channel).unwrap();
        assert!(db.workspace_in_use(&worktree, &owner_only, None));
        assert!(!db.workspace_in_use(
            &worktree,
            &["owner".to_owned(), "other".to_owned()],
            Some(&channel.id)
        ));
        // 正規化できない（無い）worktree は、使っている側に倒す
        assert!(db.workspace_in_use(&dir.path().join("missing"), &owner_only, None));
    }

    #[test]
    fn 印のファイルの一覧が読めなければファイルは消さず_印が読めなければ戻さない() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        // 画像 a.png の付いた投稿を消しかけたところで止まった形
        db.interrupt_channel_deletion(&channel.id, &["a.png"]);
        db.conn
            .execute("UPDATE archive_deletions SET images = 'こわれた'", [])
            .unwrap();
        // 行は消し切り、どのファイルも消さない（空の一覧）
        assert_eq!(
            db.delete_archived_channel(&channel.id).unwrap(),
            Some(vec![])
        );
        assert_eq!(db.count("channels"), 0);
        // 印の表が読めなければ、消し始めた側（戻さない側）
        db.conn
            .execute_batch("DROP TABLE archive_deletions")
            .unwrap();
        assert!(db.deletion_started(crate::archive_retention::Kind::Channel, "どれでも"));
    }

    #[test]
    fn 届いたファイルのカードは会話の行に保存して読み戻せる() {
        use crate::store::{Entry, SentFiles};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let channel = sample();
        let sent = Entry::SentFiles(SentFiles {
            paths: vec![PathBuf::from("/w/report.md")],
            caption: Some("結果です".to_owned()),
            refusal: None,
        });
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            let mut agent = member("s-a", &channel.id, 1);
            agent.entries = vec![Entry::User("渡して".to_owned()), sent.clone()];
            db.save_agent(&agent).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let loaded = db.agent("s-a").unwrap().unwrap();
        assert_eq!(loaded.entries, vec![Entry::User("渡して".to_owned()), sent]);
        // 行の種類の列は `sent_files`（前の版は知らない種類の行を読み飛ばすので、DB の版は上げない）
        let kind: String = db
            .conn
            .query_row(
                "SELECT kind FROM agent_entries WHERE agent = 's-a' ORDER BY seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kind, "sent_files");
    }

    #[test]
    fn 接続の色は保存して読み戻し_版43の接続には並べる順に使っていない色を付ける() {
        use crate::settings::{ConnectionProfile, ProfileColor, Settings};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let profile =
            |id: &str, kind: crate::ProviderKind, color: ProfileColor| ConnectionProfile {
                id: id.to_owned(),
                name: id.to_owned(),
                kind,
                base_url: String::new(),
                claude_dir: String::new(),
                color,
                remote_control: false,
                cli_mcp: false,
                server: Default::default(),
            };
        let settings = Settings {
            connections: vec![
                profile("work", crate::ProviderKind::Claude, ProfileColor::Pink),
                profile("api", crate::ProviderKind::OpenAI, ProfileColor::Blue),
                profile("home", crate::ProviderKind::Claude, ProfileColor::Purple),
            ],
            ..Settings::default()
        };
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&settings).unwrap();
            assert_eq!(
                db.load_settings().unwrap().unwrap().connections,
                settings.connections
            );
            // 知らない色（新しい版の DB を古い版で開いたとき）は、既定の色で読む
            db.conn
                .execute(
                    "UPDATE connections SET color = 'teal' WHERE id = 'work'",
                    [],
                )
                .unwrap();
            assert_eq!(
                db.load_settings().unwrap().unwrap().connections[0].color,
                ProfileColor::Blue
            );
            // 版 43（色の列が無い）に戻す
            db.conn
                .execute_batch(
                    "ALTER TABLE connections DROP COLUMN color;
                     PRAGMA user_version = 43;",
                )
                .unwrap();
        }
        let colors = |db: &Db| -> Vec<ProfileColor> {
            db.load_settings()
                .unwrap()
                .unwrap()
                .connections
                .iter()
                .map(|profile| profile.color)
                .collect()
        };
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 前の Claude の接続は、並べる順に、まだ使っていない最初の色（同じ色にはならない）。Claude 以外は既定の色
        assert_eq!(
            colors(&db),
            [ProfileColor::Blue, ProfileColor::Blue, ProfileColor::Orange]
        );
        // 列はあるが 1 行だけ色を書いた形（Claude の home は青、Claude 以外の api は橙）から移すと、色の無い Claude の
        // work は、Claude の接続が使っている青を避ける。Claude 以外の橙は「使っている」に数えないので、橙になる
        db.conn
            .execute_batch(
                "UPDATE connections SET color = '';
                 UPDATE connections SET color = 'blue' WHERE id = 'home';
                 UPDATE connections SET color = 'orange' WHERE id = 'api';
                 PRAGMA user_version = 43;",
            )
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(
            colors(&db),
            [
                ProfileColor::Orange,
                ProfileColor::Orange,
                ProfileColor::Blue
            ]
        );
    }

    #[test]
    fn 版56と57と新しい_db_のどれでも_スレッドの名前と渡らなかった依頼の控えの両方ができる() {
        let downgrades = [
            // 版 56: どちらも無い。
            Some(
                "DROP TABLE thread_names; ALTER TABLE agents DROP COLUMN undelivered;
                 PRAGMA user_version = 56;",
            ),
            // 版 57: スレッドの名前はある。
            Some("ALTER TABLE agents DROP COLUMN undelivered; PRAGMA user_version = 57;"),
            None,
        ];
        for downgrade in downgrades {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            let channel = sample();
            let root = channel.posts[0].id.clone();
            {
                let mut db = Db::open(&path).unwrap();
                db.save_channel(&channel).unwrap();
                db.save_agent(&member("s-a", &channel.id, 1)).unwrap();
                if let Some(downgrade) = downgrade {
                    db.conn.execute_batch(downgrade).unwrap();
                }
            }
            let mut db = Db::open(&path).unwrap();
            assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
            assert!(db.undelivered().unwrap().is_empty());
            assert_eq!(db.count("thread_names"), 0);
            db.save_thread_name(&channel.id, &root, Some("名前"), false)
                .unwrap();
            assert_eq!(db.count("thread_names"), 1);
            let items = vec![crate::handover::Undelivered {
                prompt: "頼む".to_owned(),
                ..Default::default()
            }];
            db.save_undelivered("s-a", &crate::handover::undelivered_to_value(&items))
                .unwrap();
            // エージェントをほかの所から書き直しても、控えは残る。
            db.save_agent(&member("s-a", &channel.id, 2)).unwrap();
            assert_eq!(db.undelivered().unwrap()["s-a"], items);
        }
    }

    #[test]
    fn claude_code_の会話_id_は控えて残し_古いアーカイブを消しても消えず_版44からは今のエージェントの_id_を写す()
     {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let channel = sample();
        let with_session = |id: &str, kind: crate::ProviderKind, session: &str| StoredAgent {
            provider_session: Some(crate::runtime::ProviderSession {
                kind,
                id: session.to_owned(),
                workspace: PathBuf::from("/w"),
                history_len: 2,
                wrap_up_left: false,
            }),
            ..member(id, &channel.id, 1)
        };
        let ids = |db: &Db| {
            let mut ids: Vec<String> = db.claude_sessions().unwrap().into_iter().collect();
            ids.sort();
            ids
        };
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.save_agent(&with_session("s-a", crate::ProviderKind::Claude, "c-1"))
                .unwrap();
            // 同じエージェントが別の会話に移っても、前の ID は残る
            db.save_agent(&with_session("s-a", crate::ProviderKind::Claude, "c-2"))
                .unwrap();
            // Claude Code でない会話は控えない
            db.save_agent(&with_session("s-b", crate::ProviderKind::OpenAI, "o-1"))
                .unwrap();
            assert_eq!(ids(&db), ["c-1", "c-2"]);
        }
        // 開き直しても残り、古いアーカイブとしてエージェントを消しても消えない
        let mut db = Db::open(&path).unwrap();
        assert_eq!(ids(&db), ["c-1", "c-2"]);
        let mut archived = with_session("s-a", crate::ProviderKind::Claude, "c-2");
        archived.archived = true;
        db.save_agent(&archived).unwrap();
        assert!(db.delete_archived_agent("s-a").unwrap().is_some());
        assert_eq!(ids(&db), ["c-1", "c-2"]);
        // 版 44（表が無い）から開くと、表を足し、今あるエージェント（Claude Code の会話だけ）の ID を写す
        db.save_agent(&with_session("s-c", crate::ProviderKind::Claude, "c-3"))
            .unwrap();
        db.conn
            .execute_batch("DROP TABLE claude_sessions; PRAGMA user_version = 44;")
            .unwrap();
        drop(db);
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(ids(&db), ["c-3"]);
        // 移したあとも、また控えられる
        db.save_agent(&with_session("s-c", crate::ProviderKind::Claude, "c-4"))
            .unwrap();
        assert_eq!(ids(&db), ["c-3", "c-4"]);
    }

    #[test]
    fn 既読の位置は保存して読み戻し_版45からは前の未読の印から作り_版47で印の列を外す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = sample();
        let root = channel.posts[0].id.clone();
        let first_reply = channel.posts[1].id.clone();
        let memo = channel.posts[3].id.clone();
        {
            let mut db = Db::open(&path).unwrap();
            // まだ見ていないチャンネルは、印が無いまま読み戻す
            db.save_channel(&channel).unwrap();
            assert_eq!(db.load_channels().unwrap()[0].read, ReadMarks::default());
            // 印だけの軽い保存で、チャンネル直下とスレッドの印を書く
            assert!(channel.mark_read(ReadPlace::Top));
            assert!(channel.mark_read(ReadPlace::Thread(&root)));
            db.save_read_mark(&channel.id, ReadPlace::Top, &memo)
                .unwrap();
            db.save_read_mark(&channel.id, ReadPlace::Thread(&root), &channel.posts[2].id)
                .unwrap();
        }
        // 開き直しても残る
        let mut db = Db::open(&path).unwrap();
        let loaded = db.load_channels().unwrap().remove(0);
        assert_eq!(loaded.read, channel.read);
        assert_eq!(loaded.read.top(), Some(memo.as_str()));
        // チャンネルごとの保存も、チャンネル直下の印を書き、スレッドの印を消さない
        channel.read.set(ReadPlace::Top, root.clone());
        db.save_channel(&channel).unwrap();
        let loaded = db.load_channels().unwrap().remove(0);
        assert_eq!(loaded.read.top(), Some(root.as_str()));
        assert_eq!(loaded.read.threads(), channel.read.threads());
        // スレッドの印は進めると書き換わる
        db.save_read_mark(&channel.id, ReadPlace::Thread(&root), &first_reply)
            .unwrap();
        assert_eq!(
            db.load_channels().unwrap()[0].read.threads().get(&root),
            Some(&first_reply)
        );
        // 版 45（列も表も無い）から開くと、前のメンションの未読の印から作る。スレッドは人へのメンション
        // （最後の返信）の手前まで、チャンネル直下（未読なし）は最後まで読んだことにする
        db.conn
            .execute_batch(&format!(
                "DROP TABLE thread_reads; ALTER TABLE channels DROP COLUMN read_top;
                 ALTER TABLE channels ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE channels ADD COLUMN unread_threads TEXT NOT NULL DEFAULT '[]';
                 UPDATE channels SET unread_threads = '[\"{root}\"]';
                 PRAGMA user_version = 45;"
            ))
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 版 47 で、前の未読の印の列は外す
        for column in ["unread", "unread_threads"] {
            let left: bool = db
                .conn
                .prepare("SELECT 1 FROM pragma_table_info('channels') WHERE name = ?1")
                .unwrap()
                .exists([column])
                .unwrap();
            assert!(!left, "{column}");
        }
        let migrated = db.load_channels().unwrap().remove(0);
        assert_eq!(migrated.read.top(), Some(memo.as_str()));
        assert_eq!(
            migrated.read.threads().get(&root).map(String::as_str),
            Some(first_reply.as_str())
        );
        assert_eq!(migrated.unread_mentions(ReadPlace::Thread(&root)), 1);
        assert!(migrated.unread_posts(ReadPlace::Top).is_empty());
    }

    #[test]
    fn フォルダの外の一覧はエージェントごとに保存して読み戻し_版42からは空の一覧で読める() {
        use crate::outside_reads::{Access, Entry, Unit};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let channel = sample();
        let files = vec![
            Entry {
                path: PathBuf::from("/src/lib"),
                unit: Unit::Folder,
                access: Access::Read,
                refused: true,
            },
            Entry {
                path: PathBuf::from("/etc/hosts"),
                unit: Unit::File,
                access: Access::Write,
                refused: true,
            },
        ];
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.save_agent(&member("s-master", &channel.id, 1)).unwrap();
            db.save_agent(&member("s-a", &channel.id, 2)).unwrap();
            // 行の無いエージェントには書かない（呼ぶ側が先に保存し直す）
            assert!(!db.save_outside_files("missing", &files).unwrap());
            assert!(db.save_outside_files("s-a", &files).unwrap());
            // エージェントを保存し直しても、一覧は消えない（`save_agent` は書かない）
            db.save_agent(&member("s-a", &channel.id, 2)).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.agent("s-a").unwrap().unwrap().outside_files, files);
        assert!(
            db.agent("s-master")
                .unwrap()
                .unwrap()
                .outside_files
                .is_empty()
        );
        // 読めない列は空の一覧、知らない種類の行は読み飛ばす
        db.conn
            .execute(
                "UPDATE agents SET outside_files =
                    '[{\"path\":\"/x\",\"unit\":\"board\",\"access\":\"read\"},{\"path\":\"/y\",\"unit\":\"file\",\"access\":\"read\"}]'
                 WHERE id = 's-a'",
                [],
            )
            .unwrap();
        assert_eq!(
            db.agent("s-a").unwrap().unwrap().outside_files,
            vec![Entry {
                path: PathBuf::from("/y"),
                unit: Unit::File,
                access: Access::Read,
                refused: false,
            }]
        );
        db.conn
            .execute(
                "UPDATE agents SET outside_files = 'こわれた' WHERE id = 's-a'",
                [],
            )
            .unwrap();
        assert!(db.agent("s-a").unwrap().unwrap().outside_files.is_empty());
        // 版 42（列が無い）から開くと、列を足して前のエージェントは空の一覧で読め、また書ける
        db.conn
            .execute_batch(
                "ALTER TABLE agents DROP COLUMN outside_files;
                 PRAGMA user_version = 42;",
            )
            .unwrap();
        drop(db);
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert!(db.agent("s-a").unwrap().unwrap().outside_files.is_empty());
        assert!(db.save_outside_files("s-a", &files).unwrap());
        assert_eq!(db.agent("s-a").unwrap().unwrap().outside_files, files);
        // 古いアーカイブとしてエージェントを消すと、一覧も一緒に消える（エージェントの行に持つ）
        let mut archived = member("s-a", &channel.id, 2);
        archived.archived = true;
        db.save_agent(&archived).unwrap();
        assert!(db.delete_archived_agent("s-a").unwrap().is_some());
        let left: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM agents WHERE outside_files != '[]'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn 版40と41のデータベースは名簿と印の表を足し_前のエージェントはそのまま読める() {
        // 版 40（マスターの列も無い）・版 41（表が無い）・版 41 でもう表がある（IF NOT EXISTS で失敗しない）
        let downgrades = [
            (
                "DROP TABLE departed_agents;
                 DROP TABLE archive_deletions;
                 ALTER TABLE channels DROP COLUMN master_hears_all;
                 PRAGMA user_version = 40;",
                40,
            ),
            (
                "DROP TABLE departed_agents;
                 DROP TABLE archive_deletions;
                 PRAGMA user_version = 41;",
                41,
            ),
            ("PRAGMA user_version = 41;", 41),
        ];
        for (downgrade, version) in downgrades {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            let channel = sample();
            {
                let mut db = Db::open(&path).unwrap();
                db.save_channel(&channel).unwrap();
                db.save_agent(&member("s-master", &channel.id, 1)).unwrap();
                db.conn.execute_batch(downgrade).unwrap();
                assert_eq!(user_version(&db.conn).unwrap(), version);
            }
            let db = Db::open(&path).unwrap();
            assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION, "{version}");
            // 前の版にはエージェントを消す道が無いので、名簿と印は空で、前のエージェントとチャンネルはそのまま読める
            assert!(db.departed_agents().unwrap().is_empty());
            assert!(db.started_deletions().unwrap().is_empty());
            assert!(db.agent("s-master").unwrap().is_some());
            assert_eq!(db.load_channels().unwrap().len(), 1);
        }
    }

    #[test]
    fn 生きているチャンネルのアーカイブしたエージェントを消し_名前と顔を名簿に残す() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        db.save_channel(&channel).unwrap();
        db.save_agent(&member("s-master", &channel.id, 1)).unwrap();
        let mut coder = member("s-a", &channel.id, 2);
        coder.name = "coder".to_owned();
        coder.icon = Some("image:coder.png".to_owned());
        db.save_agent(&coder).unwrap();
        // coder の投稿
        channel.post(
            Member::Agent("s-a".to_owned()),
            "直しました".to_owned(),
            None,
            vec![],
        );
        db.save_channel(&channel).unwrap();
        // アーカイブしていなければ消さない。チャンネルマスターは消さない
        assert_eq!(db.delete_archived_agent("s-a").unwrap(), None);
        let mut master = member("s-master", &channel.id, 1);
        master.archived = true;
        db.save_agent(&master).unwrap();
        assert_eq!(db.delete_archived_agent("s-master").unwrap(), None);
        coder.archived = true;
        db.save_agent(&coder).unwrap();
        // 届いたまま残っていたメンションの画像（保存のあとに置く。保存は受け箱を書き直すため）
        db.conn
            .execute(
                "INSERT INTO agent_inbox (agent, seq, data, created_at)
                 VALUES ('s-a', 99, '{\"images\":[\"inbox.png\"]}', 0)",
                [],
            )
            .unwrap();
        // 1 対 1 の依頼に人が添えたファイル
        db.conn
            .execute(
                "INSERT INTO agent_entries (agent, seq, kind, data, created_at)
                 VALUES ('s-a', 99, ?1, '{\"files\":[\"chat-1~a.csv\"]}', 0)",
                [store::ATTACHED_FILES_KIND],
            )
            .unwrap();
        let posts = db.count("posts");
        // アバターは名簿が使うので残し、届いたメンションだけが使っていた画像と、会話だけが使っていたファイルは返す
        let mut orphans = db.delete_archived_agent("s-a").unwrap().unwrap();
        orphans.sort_by_key(|orphan| format!("{orphan:?}"));
        assert_eq!(
            orphans,
            [
                Orphan::PostImage("chat-1~a.csv".to_owned()),
                Orphan::PostImage("inbox.png".to_owned()),
            ]
        );
        assert!(db.agent("s-a").unwrap().is_none());
        assert_eq!(db.count("posts"), posts);
        let departed = db.departed_agents().unwrap();
        assert!(departed[0].departed_at > 0);
        assert_eq!(
            departed,
            [DepartedAgent {
                id: "s-a".to_owned(),
                channel: channel.id.clone(),
                name: "coder".to_owned(),
                icon: Some("image:coder.png".to_owned()),
                departed_at: departed[0].departed_at,
            }]
        );
        let entries: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM agent_entries WHERE agent = 's-a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(entries, 0);
        // チャンネルごとアーカイブしたエージェントは、ここでは消さない（チャンネルを消す側が扱う）
        let mut other = sample();
        other.id = "other".to_owned();
        other.archived = true;
        db.save_channel(&other).unwrap();
        let mut inside = member("o-a", "other", 1);
        inside.archived = true;
        db.save_agent(&inside).unwrap();
        assert_eq!(db.delete_archived_agent("o-a").unwrap(), None);
        // チャンネルを消すと名簿も消え、名簿だけが使っていたアバターを返す
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        let orphans = db.delete_archived_channel(&channel.id).unwrap().unwrap();
        assert!(orphans.contains(&Orphan::Avatar("coder.png".to_owned())));
        assert!(db.departed_agents().unwrap().is_empty());
    }

    #[test]
    fn 消したチャンネルだけが使っていた画像とアバターを返し_ほかが使っているものは返さない() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        channel.archived = true;
        let mut kept = sample();
        kept.id = "kept".to_owned();
        db.save_channel(&kept).unwrap();
        let post_with = |channel: &mut Channel, images: &[&str]| {
            channel.post(Member::User, "画像".to_owned(), None, vec![]);
            channel.posts.last_mut().unwrap().images =
                images.iter().map(|image| (*image).to_owned()).collect();
        };
        // 投稿の画像: only.png は消すチャンネルだけ、shared.png はほかのチャンネルの投稿でも使う
        post_with(&mut channel, &["only.png", "shared.png"]);
        post_with(&mut kept, &["shared.png"]);
        db.save_channel(&channel).unwrap();
        db.save_channel(&kept).unwrap();
        // 予約した投稿の画像も見る（ここでは残すチャンネルの予約が使う）
        db.conn
            .execute(
                "INSERT INTO scheduled_posts (id, channel, text, images, at, created_at, state)
                 VALUES ('p', 'kept', 'x', '[\"scheduled.png\"]', 0, 0, 'waiting')",
                [],
            )
            .unwrap();
        post_with(&mut channel, &["scheduled.png"]);
        // 残すチャンネルのエージェントに届いていて、まだ読んでいないメンションの画像も「使っている」
        db.save_agent(&member("k-a", "kept", 1)).unwrap();
        db.conn
            .execute(
                "INSERT INTO agent_inbox (agent, seq, data, created_at)
                 VALUES ('k-a', 99, '{\"images\":[\"inbox.png\"]}', 0)",
                [],
            )
            .unwrap();
        post_with(&mut channel, &["inbox.png"]);
        db.save_channel(&channel).unwrap();
        // アバター: lone.png は消すエージェントだけ、template.png はテンプレも使う
        let mut lone = member("s-a", &channel.id, 1);
        lone.icon = Some("image:lone.png".to_owned());
        lone.archived = true;
        let mut shared = member("s-b", &channel.id, 2);
        shared.icon = Some("image:template.png".to_owned());
        shared.archived = true;
        db.save_agent(&lone).unwrap();
        db.save_agent(&shared).unwrap();
        // 消すエージェントにだけ届いていたメンションの画像は、ほかが使っていなければ消す
        db.conn
            .execute(
                "INSERT INTO agent_inbox (agent, seq, data, created_at)
                 VALUES ('s-a', 99, '{\"images\":[\"inbox-only.png\"]}', 0)",
                [],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO agent_templates (id, name, icon_path, position, created_at, updated_at)
                 VALUES ('t', 'tester', 'avatars/template.png', 0, 0, 0)",
                [],
            )
            .unwrap();
        let mut orphans = db.delete_archived_channel(&channel.id).unwrap().unwrap();
        orphans.sort_by_key(|orphan| format!("{orphan:?}"));
        assert_eq!(
            orphans,
            [
                Orphan::Avatar("lone.png".to_owned()),
                Orphan::PostImage("inbox-only.png".to_owned()),
                Orphan::PostImage("only.png".to_owned()),
            ]
        );
        assert_eq!(
            Orphan::PostImage("only.png".to_owned()).path_in(Path::new("/data")),
            Path::new("/data/post_images/only.png")
        );
        assert_eq!(
            Orphan::Avatar("lone.png".to_owned()).path_in(Path::new("/data")),
            Path::new("/data/avatars/lone.png")
        );
    }

    #[test]
    fn 新しいデータベースの使わずに閉じるまでの分数の既定は名前付きの定数とそろっている() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&path_in(dir.path())).unwrap();
        let default: String = db
            .conn
            .query_row(
                "SELECT dflt_value FROM pragma_table_info('app_settings') WHERE name = 'live_idle_minutes'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            default,
            crate::provider::DEFAULT_LIVE_IDLE_MINUTES.to_string()
        );
    }

    #[test]
    fn 版47のデータベースは使わずに閉じるまでの分数を既定で足し_変えた分数を読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                live_idle_minutes: 7,
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN live_idle_minutes;
                     PRAGMA user_version = 47;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は既定の分数になり、ほかの値は変わらない（表の既定と、名前付きの定数がそろっている）。
        assert_eq!(
            settings.live_idle_minutes,
            crate::provider::DEFAULT_LIVE_IDLE_MINUTES
        );
        assert_eq!(settings.user_name, "me");
        for minutes in [0, 90] {
            db.save_settings(&crate::settings::Settings {
                live_idle_minutes: minutes,
                ..settings.clone()
            })
            .unwrap();
            assert_eq!(
                db.load_settings().unwrap().unwrap().live_idle_minutes,
                minutes
            );
        }
    }

    #[test]
    fn 版61のデータベースは_cli_の側の_mcp_の列を足し_切で読む() {
        use crate::settings::{ConnectionProfile, Settings};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let connection = |id: &str, kind| ConnectionProfile {
            id: id.to_owned(),
            name: id.to_owned(),
            kind,
            base_url: String::new(),
            claude_dir: String::new(),
            color: Default::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        };
        let before = vec![
            connection("claude", crate::ProviderKind::Claude),
            connection("codex", crate::ProviderKind::Codex),
        ];
        let save = |db: &mut Db, connections: &[ConnectionProfile]| {
            db.save_settings(&Settings {
                connections: connections.to_vec(),
                ..Settings::default()
            })
            .unwrap();
        };
        {
            let mut db = Db::open(&path).unwrap();
            save(&mut db, &before);
            db.conn
                .execute_batch(
                    "ALTER TABLE connections DROP COLUMN cli_mcp;
                     PRAGMA user_version = 61;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let connections = |db: &Db| db.load_settings().unwrap().unwrap().connections;
        assert_eq!(connections(&db), before);
        let on: Vec<_> = before
            .into_iter()
            .map(|profile| ConnectionProfile {
                cli_mcp: true,
                ..profile
            })
            .collect();
        save(&mut db, &on);
        assert_eq!(connections(&db), on);
        // CLI で動かない接続に書いてあっても、切で読む。
        db.conn
            .execute_batch("UPDATE connections SET kind = 'openai';")
            .unwrap();
        assert!(connections(&db).iter().all(|profile| !profile.cli_mcp));
    }

    #[test]
    fn 版60のデータベースは接続の起動コマンドの列を足し_何も起動しない形で読む() {
        use crate::settings::{ConnectionProfile, ServerSettings, Settings};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let local = ConnectionProfile {
            id: "local".to_owned(),
            name: "ローカル".to_owned(),
            kind: crate::ProviderKind::Compatible,
            base_url: "http://127.0.0.1:8000/v1".to_owned(),
            claude_dir: String::new(),
            color: Default::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        };
        let save = |db: &mut Db, connection: &ConnectionProfile| {
            db.save_settings(&Settings {
                connections: vec![connection.clone()],
                ..Settings::default()
            })
            .unwrap();
        };
        {
            let mut db = Db::open(&path).unwrap();
            save(&mut db, &local);
            db.conn
                .execute_batch(
                    "ALTER TABLE connections DROP COLUMN server_command;
                     ALTER TABLE connections DROP COLUMN server_idle_minutes;
                     PRAGMA user_version = 60;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let connections = |db: &Db| db.load_settings().unwrap().unwrap().connections;
        assert_eq!(connections(&db), vec![local.clone()]);
        assert!(connections(&db)[0].server.command.is_empty());
        // 入れた値を読み戻せる（0 は止めない）。
        let set = ConnectionProfile {
            server: ServerSettings {
                command: "~/my llm/start.sh".to_owned(),
                idle_minutes: 0,
            },
            ..local
        };
        save(&mut db, &set);
        assert_eq!(connections(&db), vec![set]);
        // 新しく作る表の既定も、設定の既定とそろっている。
        db.conn
            .execute_batch(
                "INSERT INTO connections (id, name, kind, position)
                     VALUES ('new', 'n', 'compatible', 9);",
            )
            .unwrap();
        assert_eq!(connections(&db)[1].server, ServerSettings::default());
    }

    #[test]
    fn 版48のデータベースは接続の_remote_control_とエージェントのセッションの_id_を足し_読み戻す() {
        use crate::settings::{ConnectionProfile, ProfileColor, Settings};
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let claude = ConnectionProfile {
            id: "work".to_owned(),
            name: "Claude（仕事）".to_owned(),
            kind: crate::ProviderKind::Claude,
            base_url: String::new(),
            claude_dir: String::new(),
            color: ProfileColor::Pink,
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        };
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&Settings {
                connections: vec![claude.clone()],
                ..Settings::default()
            })
            .unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE connections DROP COLUMN remote_control;
                     ALTER TABLE agents DROP COLUMN remote_session;
                     PRAGMA user_version = 48;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        // 前の版のエージェントは、まだつないでいない。保存した ID を読み戻せ、エージェントを書き直しても消えない。
        assert!(db.remote_sessions().unwrap().is_empty());
        db.save_remote_session("s-1", Some("bridge-1")).unwrap();
        let agent = db.agent("s-1").unwrap().unwrap();
        db.save_agent(&agent).unwrap();
        assert_eq!(
            db.remote_sessions().unwrap().get("s-1").map(String::as_str),
            Some("bridge-1")
        );
        // 前の版の接続は切のまま、ほかの値は変わらない。
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.connections, vec![claude.clone()]);
        // 入れた値を読み戻せる。
        let on = ConnectionProfile {
            remote_control: true,
            cli_mcp: false,
            server: Default::default(),
            ..claude
        };
        db.save_settings(&Settings {
            connections: vec![on.clone()],
            ..settings.clone()
        })
        .unwrap();
        assert_eq!(db.load_settings().unwrap().unwrap().connections, vec![on]);
        // Claude Code 以外の接続に書いてあっても、切で読む（使わない）。
        db.conn
            .execute_batch(
                "UPDATE connections SET kind = 'openai', remote_control = 1 WHERE id = 'work';",
            )
            .unwrap();
        assert!(!db.load_settings().unwrap().unwrap().connections[0].remote_control);
    }

    #[test]
    fn 版39のデータベースは古いアーカイブを消さない設定を足し_選んだ日数と知らない値を読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN archive_retention;
                     PRAGMA user_version = 39;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        // 前の版の設定は「消さない」のまま、ほかの値も変わらない
        assert_eq!(
            settings.archive_retention,
            Some(crate::archive_retention::Retention::Never)
        );
        assert_eq!(settings.user_name, "me");
        db.save_settings(&crate::settings::Settings {
            archive_retention: Some(crate::archive_retention::Retention::Days30),
            ..settings
        })
        .unwrap();
        assert_eq!(
            db.load_settings().unwrap().unwrap().archive_retention,
            Some(crate::archive_retention::Retention::Days30)
        );
        // 後の版が足した日数は、読んでも保存し直しても残す
        db.conn
            .execute("UPDATE app_settings SET archive_retention = '365'", [])
            .unwrap();
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.archive_retention, None);
        db.save_settings(&crate::settings::Settings {
            notifications: false,
            ..settings
        })
        .unwrap();
        let stored: String = db
            .conn
            .query_row("SELECT archive_retention FROM app_settings", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, "365");
    }

    #[test]
    fn アーカイブは行を消さず印を立て_チャンネルと一緒のものだけが一緒に戻る() {
        let mut db = Db::memory().unwrap();
        let mut channel = sample();
        db.save_channel(&channel).unwrap();
        let mut master = member("s-master", &channel.id, 1);
        let mut alone = member("s-a", &channel.id, 2);
        let mut with = member("s-b", &channel.id, 3);
        for agent in [&master, &alone, &with] {
            db.save_agent(agent).unwrap();
        }
        channel.members.push("s-b".to_owned());
        db.save_channel(&channel).unwrap();
        // s-a だけを先にアーカイブして、チャンネルから抜く。
        alone.archived = true;
        db.save_agent(&alone).unwrap();
        channel.members.retain(|member| member != "s-a");
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].members, ["s-master", "s-b"]);
        // チャンネルごとアーカイブする（メンバーの並びは残したまま）。
        channel.archived = true;
        db.save_channel(&channel).unwrap();
        for agent in [&mut master, &mut with] {
            agent.archived = true;
            db.save_agent(agent).unwrap();
        }
        let archived = db.load_channels().unwrap();
        assert!(archived[0].archived);
        assert_eq!(archived[0].members, ["s-master", "s-b"]);
        // 何も消えていない。
        assert_eq!(db.count("agents"), 3);
        assert_eq!(db.count("posts"), 4);
        assert!(db.count("agent_entries") > 0);
        assert_eq!(db.count("agent_inbox"), 3);
        let archived_at: Vec<Option<i64>> = db
            .conn
            .prepare("SELECT archived_at FROM agents ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(archived_at.iter().all(Option::is_some));
        // 戻すと印が消え、メンバーに戻る。
        channel.archived = false;
        db.save_channel(&channel).unwrap();
        for agent in [&mut master, &mut with] {
            agent.archived = false;
            db.save_agent(agent).unwrap();
        }
        assert_eq!(db.load_channels().unwrap()[0].members, ["s-master", "s-b"]);
        let flags: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM agents WHERE archived_with_channel OR archived_at IS NOT NULL
                    AND NOT is_archived",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(flags, 0);
    }

    #[test]
    fn 下書きは保存して読み戻し_書き直すと前の物は消え_版49からは空の表を足す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let draft =
            |kind: &str, id: &str, text: &str, images: &[&str], pastes: &[&str]| StoredDraft {
                inserted: Some(Vec::new()),
                kind: kind.to_owned(),
                id: id.to_owned(),
                channel: "c-1".to_owned(),
                text: text.to_owned(),
                images: images.iter().map(|name| (*name).to_owned()).collect(),
                pastes: pastes.iter().map(|paste| (*paste).to_owned()).collect(),
                quote: (kind == "thread").then(|| PostQuote::whole("p-2".to_owned())),
            };
        let drafts = vec![
            draft(
                "channel",
                "c-1",
                "チャンネルの書きかけ",
                &["draft-a.png"],
                &[],
            ),
            draft("thread", "p-1", "返信の書きかけ", &[], &["貼った長い文"]),
        ];
        {
            let mut db = Db::open(&path).unwrap();
            assert!(db.load_drafts().unwrap().is_empty());
            db.save_drafts(&drafts).unwrap();
        }
        // 開き直しても残る
        let mut db = Db::open(&path).unwrap();
        assert_eq!(db.load_drafts().unwrap(), drafts);
        // 書き直すと、無くなった場所の下書きは消える
        db.save_drafts(&drafts[1..]).unwrap();
        assert_eq!(db.load_drafts().unwrap(), drafts[1..]);
        // 版 49（表が無い）から開くと、空の表を足す
        db.conn
            .execute_batch("DROP TABLE drafts; PRAGMA user_version = 49;")
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert!(db.load_drafts().unwrap().is_empty());
    }

    #[test]
    fn 投稿を_id_でまとめて引くときは_id_の索引を使い_チャンネルの投稿をなめない() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&path_in(dir.path())).unwrap();
        let plan: Vec<String> = db
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", posts_by_ids_sql()))
            .unwrap()
            .query_map(params!["c", "[\"p\"]"], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("posts USING INDEX") && step.contains("(id=?)")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|step| step.contains("posts_channel")),
            "{plan:?}"
        );
    }

    #[test]
    fn スレッドの名前は保存して読み戻し_チャンネルと一緒に消え_版56からは空の表を足す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let names = |db: &Db| -> Vec<(String, String)> {
            db.load_thread_names()
                .unwrap()
                .into_iter()
                .map(|item| (item.root, item.name))
                .collect()
        };
        let mut db = Db::open(&path).unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO channels (id, name, master, created_at, updated_at)
                 VALUES ('c-1', 'general', 'm', 1, 1);",
            )
            .unwrap();
        db.save_thread_name("c-1", "p-1", Some("税率"), true)
            .unwrap();
        db.save_thread_name("c-1", "p-1", Some("税率の設定"), false)
            .unwrap();
        db.save_thread_name("c-1", "p-2", Some("画面"), false)
            .unwrap();
        db.save_thread_name("c-1", "p-2", None, false).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(names(&db), [("p-1".to_owned(), "税率の設定".to_owned())]);
        db.conn
            .execute("DELETE FROM channels WHERE id = 'c-1'", [])
            .unwrap();
        assert!(names(&db).is_empty());
        // 版 56（表が無い）から開くと、ほかの表はそのままに、空の表を足す
        db.conn
            .execute_batch("DROP TABLE thread_names; PRAGMA user_version = 56;")
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert!(names(&db).is_empty());
    }

    #[test]
    fn スレッドの名前は付けた側も保存し_バージョン64の名前は人が付けた物として読む() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let names = |db: &Db| -> Vec<(String, bool)> {
            let mut names: Vec<(String, bool)> = db
                .load_thread_names()
                .unwrap()
                .into_iter()
                .map(|item| (item.name, item.by_agent))
                .collect();
            names.sort();
            names
        };
        let mut db = Db::open(&path).unwrap();
        db.conn
            .execute_batch(
                "INSERT INTO channels (id, name, master, created_at, updated_at)
                 VALUES ('c-1', 'general', 'm', 1, 1);",
            )
            .unwrap();
        db.save_thread_name("c-1", "p-1", Some("a"), true).unwrap();
        db.save_thread_name("c-1", "p-2", Some("b"), false).unwrap();
        db.save_thread_name("c-1", "p-3", Some("c"), true).unwrap();
        // 人が付け直すと、人の名前になる
        db.save_thread_name("c-1", "p-3", Some("c"), false).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        let named = |a: bool| {
            vec![
                ("a".to_owned(), a),
                ("b".to_owned(), false),
                ("c".to_owned(), false),
            ]
        };
        assert_eq!(names(&db), named(true));
        db.conn
            .execute_batch(
                "ALTER TABLE thread_names DROP COLUMN by_agent; PRAGMA user_version = 64;",
            )
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(names(&db), named(false));
    }

    #[test]
    fn 引用した投稿は_id_だけを保存して読み戻し_版58と45の投稿と下書きと予約は引用なしで読める() {
        let quote_of = |id: &str| Some(PostQuote::whole(id.to_owned()));
        // 版 58（引用の列が無い）と、移すときに投稿を読む版 45（既読の位置を作る）の形。
        for old in [58, 45] {
            let dir = tempfile::tempdir().unwrap();
            let path = path_in(dir.path());
            let mut channel = channel_with_id("c-1", "s-1");
            let first = channel.post(Member::User, "元の本文".to_owned(), None, Vec::new());
            channel.post_quoting(
                Member::User,
                "返事".to_owned(),
                None,
                Vec::new(),
                quote_of(&first),
            );
            let draft = StoredDraft {
                inserted: Some(Vec::new()),
                kind: "channel".to_owned(),
                id: "c-1".to_owned(),
                channel: "c-1".to_owned(),
                text: "書きかけ".to_owned(),
                images: Vec::new(),
                pastes: Vec::new(),
                quote: quote_of(&first),
            };
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.save_drafts(std::slice::from_ref(&draft)).unwrap();
            let store = crate::scheduled::Scheduled::open(&path).unwrap();
            let post = store
                .add_post_quoting("c-1", None, ("あとで", &[], quote_of(&first)), 3_000, 1_000)
                .unwrap();
            // どの道でも、引用ごと読み戻せる。
            assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
            assert_eq!(db.load_drafts().unwrap(), std::slice::from_ref(&draft));
            assert_eq!(store.get_post(&post.id).unwrap().quote, quote_of(&first));
            // 元の本文は、引用の列に写さない。
            let column: String = db
                .conn
                .query_row(
                    "SELECT quote FROM posts WHERE quote IS NOT NULL",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(
                column.contains(&first) && !column.contains("元の本文"),
                "{column}"
            );
            drop(store);
            db.conn
                .execute_batch(&format!(
                    "ALTER TABLE posts DROP COLUMN quote;
                     ALTER TABLE drafts DROP COLUMN quote;
                     ALTER TABLE scheduled_posts DROP COLUMN quote;
                     PRAGMA user_version = {old};"
                ))
                .unwrap();
            drop(db);
            let db = Db::open(&path).unwrap();
            assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
            let loaded = &db.load_channels().unwrap()[0].posts;
            assert_eq!(loaded.len(), 2, "版 {old}");
            assert_eq!(loaded[1].text, "返事");
            assert!(loaded.iter().all(|post| post.quote.is_none()));
            let drafts = db.load_drafts().unwrap();
            assert_eq!(
                (drafts[0].text.as_str(), &drafts[0].quote),
                ("書きかけ", &None)
            );
            let store = crate::scheduled::Scheduled::open(&path).unwrap();
            let loaded = store.get_post(&post.id).unwrap();
            assert_eq!((loaded.text.as_str(), loaded.quote), ("あとで", None));
        }
    }

    #[test]
    fn 後で見る投稿は保存して読み戻し_版50からは空の表を足す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let items = vec![
            crate::saved::SavedPost {
                post: "p-1".to_owned(),
                channel: "c-1".to_owned(),
                saved_at: 10,
                remind_at: Some(100),
                notified: true,
                done_at: None,
            },
            crate::saved::SavedPost {
                post: "p-2".to_owned(),
                channel: "c-1".to_owned(),
                saved_at: 20,
                remind_at: None,
                notified: false,
                done_at: Some(30),
            },
        ];
        {
            let mut db = Db::open(&path).unwrap();
            assert!(db.load_saved_posts().unwrap().is_empty());
            db.save_saved_posts(&items).unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(db.load_saved_posts().unwrap(), items);
        db.save_saved_posts(&items[1..]).unwrap();
        assert_eq!(db.load_saved_posts().unwrap(), items[1..]);
        // 版 50（表が無い）から開くと、ほかの表はそのままに、空の表を足す
        db.conn
            .execute_batch("DROP TABLE saved_posts; PRAGMA user_version = 50;")
            .unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert!(db.load_saved_posts().unwrap().is_empty());
    }

    #[test]
    fn 投稿を日本語の語で探せ_参加しているチャンネルの中だけを見る() {
        let mut db = Db::memory().unwrap();
        let channel = sample();
        let mut other = Channel::new("other".to_owned(), "s-other".to_owned());
        other.post(Member::User, "ログイン画面の別件".to_owned(), None, vec![]);
        db.save_channel(&channel).unwrap();
        db.save_channel(&other).unwrap();
        let mine = vec![channel.id.clone()];
        let texts = |query: &str, channels: &[String]| -> Vec<String> {
            db.search(query, channels, None, 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.post.text)
                .collect()
        };
        // 書いた人で絞る（人・エージェント。3 文字以上の語の索引と、短い語の照らし合わせの両方）
        let by = |query: &str, author: &Member| -> Vec<String> {
            db.search(query, &mine, Some(author), 10)
                .unwrap()
                .into_iter()
                .map(|hit| hit.post.text)
                .collect()
        };
        let agent = Member::Agent("s-a".to_owned());
        assert_eq!(by("できました", &agent), ["@Aoi できました"]);
        assert!(by("できました", &Member::User).is_empty());
        assert_eq!(by("メモ", &Member::User), ["メモ"]);
        assert!(by("メモ", &agent).is_empty());
        assert!(by("お願い", &Member::Agent("s-none".to_owned())).is_empty());
        assert_eq!(texts("ログイン画面", &mine), ["ログイン画面を作りたい"]);
        assert_eq!(texts("フォーム お願い", &mine), ["@a フォームをお願い"]);
        // 3 文字に満たない語も探せる。
        assert_eq!(texts("メモ", &mine), ["メモ"]);
        assert_eq!(
            texts("ログイン画面", &[channel.id.clone(), other.id.clone()]).len(),
            2
        );
        assert!(texts("見当たらない語", &mine).is_empty());
        assert!(texts("  ", &mine).is_empty());
        // 記号の混じった語でも、そのまま文字として探す。
        assert!(texts("\"OR*", &mine).is_empty());
        assert!(texts("%", &mine).is_empty());
        let hit = &db.search("できました", &mine, None, 10).unwrap()[0];
        assert_eq!(hit.channel, channel.id);
        assert_eq!(hit.post.parent, Some(channel.posts[0].id.clone()));
    }

    #[test]
    fn 書き直した本文で探せ_ファイルに保存して開き直せる() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = sample();
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            channel.posts[3].text = "書き換えたメモ書き".to_owned();
            db.save_channel(&channel).unwrap();
            db.save_agent(&member("s-a", &channel.id, 1)).unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.load_channels().unwrap(), vec![channel.clone()]);
        assert_eq!(db.load_agents().unwrap().len(), 1);
        let found = db
            .search("書き換えた", &[channel.id.clone()], None, 10)
            .unwrap();
        assert_eq!(found.len(), 1);
        assert!(
            db.search("メモだけ", &[channel.id], None, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn 直した印と消した印を保存し_消した投稿は探さない() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(&path_in(dir.path())).unwrap();
        let mut channel = sample();
        let memo = channel.posts[3].id.clone();
        channel
            .edit(&memo, &Member::User, "直したメモ書き".to_owned())
            .unwrap();
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
        assert_eq!(
            db.search("直したメモ", &[channel.id.clone()], None, 10)
                .unwrap()
                .len(),
            1
        );
        channel.delete(&memo, &Member::User).unwrap();
        db.save_channel(&channel).unwrap();
        assert_eq!(db.load_channels().unwrap()[0].posts, channel.posts);
        assert!(
            db.search("直したメモ", &[channel.id.clone()], None, 10)
                .unwrap()
                .is_empty()
        );
        assert!(db.search("メ", &[channel.id], None, 10).unwrap().is_empty());
    }

    #[test]
    fn 版32のデータベースは自動の再開を入で足し_前の予約を人とエージェントの予約として読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN usage_resume;
                     ALTER TABLE scheduled_messages DROP COLUMN by_usage_limit;
                     INSERT INTO scheduled_messages (id, agent, text, at, created_at, state, by_agent)
                     VALUES ('m-1', 's-1', '人の予約', 2000, 1000, 'waiting', 0),
                            ('m-2', 's-1', '起こし', 3000, 1000, 'waiting', 1);
                     PRAGMA user_version = 32;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        assert!(settings.usage_resume);
        db.save_settings(&crate::settings::Settings {
            usage_resume: false,
            ..settings
        })
        .unwrap();
        assert!(!db.load_settings().unwrap().unwrap().usage_resume);
        drop(db);
        use crate::scheduled::{By, Scheduled};
        let store = Scheduled::open(&path).unwrap();
        let by: Vec<By> = store.list(None).iter().map(|m| m.by).collect();
        assert_eq!(by, vec![By::User, By::Agent]);
        // 利用枠の再開の予約は、開き直しても読み戻す。
        let resume = store
            .add("s-1", "続けて", 4_000, By::UsageLimit, 1_000)
            .unwrap();
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.get(&resume.id), Some(resume.clone()));
        // 開き直したときに時刻を大きく過ぎていたら、送らずに「時刻を過ぎていた」にする（人に任せる）。
        let missed = store.tick(4_000 + crate::scheduled::LATE_SECS + 1);
        assert!(
            missed
                .iter()
                .any(|m| m.id == resume.id && m.by == By::UsageLimit)
        );
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(
            store.get(&resume.id).map(|m| m.state),
            Some(crate::scheduled::State::Missed)
        );
    }

    #[test]
    fn 版63のデータベースは作業フォルダの列を足し_今までのフォルダは変えない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut channel = channel_with_id("c-1", "s-1");
        channel.workspace = Some(PathBuf::from("/work/back"));
        let mut agent = crate::store::tests::agent("s-1", 10);
        agent.work_folders = Vec::new();
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel).unwrap();
            db.save_agent(&agent).unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE channels DROP COLUMN folders;
                     ALTER TABLE agents DROP COLUMN work_folders;
                     PRAGMA user_version = 63;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let read = db.open_channels().unwrap().remove(0);
        assert_eq!(read.workspace, channel.workspace);
        assert!(read.folders.is_empty());
        let stored = db.agent("s-1").unwrap().unwrap();
        assert_eq!(stored.workspace, agent.workspace);
        assert!(stored.work_folders.is_empty());
        // 足したフォルダは、書いて読み戻せる。
        channel.folders = vec![PathBuf::from("/work/front")];
        db.save_channel(&channel).unwrap();
        assert_eq!(db.open_channels().unwrap()[0].folders, channel.folders);
    }

    #[test]
    fn 版55のデータベースは裏のコマンドの知らせの列を足し_開き直しても知らせを失わず二重にしない() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE scheduled_messages DROP COLUMN by_background;
                     INSERT INTO scheduled_messages
                        (id, agent, text, at, created_at, state, by_agent)
                     VALUES ('m-1', 's-1', '見に行く', 2000, 1000, 'waiting', 1);
                     PRAGMA user_version = 55;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        drop(db);
        use crate::scheduled::{By, Scheduled, State};
        let store = Scheduled::open(&path).unwrap();
        // 前の版の予約の送り手は変わらない。
        assert_eq!(store.get("m-1").map(|m| m.by), Some(By::Agent));
        // 手が空くのを待っている知らせを残して閉じた。
        let now = 1_800_000_000;
        let news = store
            .add_due(
                "s-1",
                "- bg-1 (cargo build): exited with code 0.",
                By::Background,
                now,
            )
            .unwrap();
        let late = store
            .add_due(
                "s-1",
                "- bg-2 (npm test): exited with code 1.",
                By::Background,
                now - 3_600,
            )
            .unwrap();
        drop(store);
        // 開き直すと、時刻を待つ物に戻り（裏の作業はもう無いので、知らせの本文だけで届く）、予約と同じ決めで見回る:
        // すぐ開き直したら届け、大きく遅れて気づいた物は起こさずに人に任せる。
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(
            store.get(&news.id).map(|m| (m.by, m.state)),
            Some((By::Background, State::Waiting))
        );
        let missed: Vec<String> = store.tick(now + 1).into_iter().map(|m| m.id).collect();
        assert!(
            missed.contains(&late.id) && !missed.contains(&news.id),
            "{missed:?}"
        );
        assert_eq!(
            store
                .sending()
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            vec![news.id.clone()]
        );
        // 届けたら消える（もう一度見回っても、二重に送らない）。
        store.remove(&news.id);
        assert!(store.tick(now + 2).is_empty());
        assert!(store.sending().is_empty());
        drop(store);
        // エージェントを消すと、残った知らせも一緒に消える。
        let db = Db::open(&path).unwrap();
        db.conn
            .execute("DELETE FROM agents WHERE id = 's-1'", [])
            .unwrap();
        drop(db);
        let store = Scheduled::open(&path).unwrap();
        assert!(store.list(Some("s-1")).is_empty());
    }

    #[test]
    fn 版53のデータベースは予約の_resource_の列を足し_前の予約は空で読む() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE scheduled_messages DROP COLUMN resources;
                     INSERT INTO scheduled_messages
                        (id, agent, text, at, created_at, state, by_agent)
                     VALUES ('m-1', 's-1', '見て @github:issue://123', 2000, 1000, 'waiting', 0);
                     PRAGMA user_version = 53;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        drop(db);
        use crate::scheduled::{By, Scheduled};
        let store = Scheduled::open(&path).unwrap();
        // 前の版の予約は、拾った物を持っていない（字のまま送る）。
        assert!(store.resources("m-1").is_empty());
        // 新しく持たせた物は、開き直しても読み戻す。
        let message = store
            .add("s-1", "見て @github:issue://123", 5_000, By::User, 1_000)
            .unwrap();
        let mention = crate::mcp::ResourceMention {
            server: "github".to_owned(),
            uri: "issue://123".to_owned(),
        };
        store.set_resources(&message.id, std::slice::from_ref(&mention));
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.resources(&message.id), [mention]);
    }

    #[test]
    fn 版59の会話と予約はそのまま読め_行の印と予約の引用は開き直しても残る() {
        use crate::scheduled::{By, Scheduled};
        use crate::store::EntryMark;
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let first = agent("s-1", 10);
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&first).unwrap();
            // 印の無い行は、前の版と同じ形で書く。
            let marked: i64 = db
                .conn
                .query_row(
                    "SELECT count(*) FROM agent_entries
                     WHERE json_extract(data, '$.entry_id') IS NOT NULL
                         OR json_extract(data, '$.quote') IS NOT NULL",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(marked, 0);
            db.conn
                .execute_batch(
                    "ALTER TABLE scheduled_messages DROP COLUMN quote;
                     INSERT INTO scheduled_messages
                        (id, agent, text, at, created_at, state, by_agent)
                     VALUES ('m-1', 's-1', '見て', 2000, 1000, 'waiting', 0);
                     PRAGMA user_version = 59;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        assert_eq!(db.agent("s-1").unwrap(), Some(first.clone()));
        let marks = store::EntryMarks::from([
            (
                0,
                EntryMark {
                    id: Some("e-1".to_owned()),
                    ..EntryMark::default()
                },
            ),
            (
                1,
                EntryMark {
                    quote: Some("e-1".to_owned()),
                    ..EntryMark::default()
                },
            ),
        ]);
        let marked = StoredAgent { marks, ..first };
        db.save_agent(&marked).unwrap();
        assert_eq!(db.agent("s-1").unwrap(), Some(marked));
        drop(db);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.get("m-1").unwrap().quote, None);
        let quote = PostQuote::whole("e-1".to_owned());
        let message = store.add("s-1", "見て", 5_000, By::User, 1_000).unwrap();
        store.set_quote(&message.id, &quote);
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.remove(&message.id).unwrap().quote, Some(quote));
    }

    #[test]
    fn 版34のデータベースは続ける予約の列を足し_前の予約の送り手と許可を変えずに読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE scheduled_messages DROP COLUMN by_resume;
                     INSERT INTO scheduled_messages
                        (id, agent, text, at, created_at, state, by_agent, by_usage_limit, by_update, grants)
                     VALUES ('m-1', 's-1', '人の予約', 2000, 1000, 'waiting', 0, 0, 0, '[]'),
                            ('m-2', 's-1', '続けて', 3000, 1000, 'waiting', 0, 0, 1, '[{\"granted_at\":5}]');
                     PRAGMA user_version = 34;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        drop(db);
        use crate::scheduled::{By, Scheduled};
        let store = Scheduled::open(&path).unwrap();
        let by: Vec<By> = store.list(None).iter().map(|m| m.by).collect();
        assert_eq!(by, vec![By::User, By::Update]);
        assert_eq!(store.grants("m-2"), r#"[{"granted_at":5}]"#);
        // 途中で止まった作業を続ける予約は、開き直しても読み戻す。
        let resume = store
            .add("s-1", "続けて", 5_000, By::Resume, 1_000)
            .unwrap();
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.get(&resume.id), Some(resume));
    }

    #[test]
    fn 版33のデータベースはアップデートの予約の列を足し_前の予約の送り手を変えずに読み戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_channel(&channel_with_id("c-1", "s-1")).unwrap();
            db.save_agent(&crate::store::tests::agent("s-1", 10))
                .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE scheduled_messages DROP COLUMN by_update;
                     ALTER TABLE scheduled_messages DROP COLUMN grants;
                     ALTER TABLE scheduled_messages DROP COLUMN by_resume;
                     INSERT INTO scheduled_messages
                        (id, agent, text, at, created_at, state, by_agent, by_usage_limit)
                     VALUES ('m-1', 's-1', '人の予約', 2000, 1000, 'waiting', 0, 0),
                            ('m-2', 's-1', '起こし', 3000, 1000, 'waiting', 1, 0),
                            ('m-3', 's-1', '続けて', 4000, 1000, 'waiting', 0, 1);
                     PRAGMA user_version = 33;",
                )
                .unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        drop(db);
        use crate::scheduled::{By, Scheduled};
        let store = Scheduled::open(&path).unwrap();
        let by: Vec<By> = store.list(None).iter().map(|m| m.by).collect();
        assert_eq!(by, vec![By::User, By::Agent, By::UsageLimit]);
        // アップデートのあとに続ける予約は、開き直しても読み戻す。
        let resume = store
            .add("s-1", "続けて", 5_000, By::Update, 1_000)
            .unwrap();
        store.set_grants(&resume.id, r#"[{"age_secs":5}]"#);
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.get(&resume.id), Some(resume.clone()));
        // 持ち越す許可も読み戻す。前の予約は空の配列。
        assert_eq!(store.grants(&resume.id), r#"[{"age_secs":5}]"#);
        assert_eq!(store.grants("m-1"), "[]");
    }

    #[test]
    fn 版30のデータベースは自動で訳す設定を切で足し_訳した文を残して読み戻せる() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let mut db = Db::open(&path).unwrap();
            db.save_settings(&crate::settings::Settings {
                user_name: "me".to_owned(),
                ..crate::settings::Settings::default()
            })
            .unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE app_settings DROP COLUMN auto_translate;
                     DROP TABLE translations;
                     PRAGMA user_version = 30;",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(user_version(&db.conn).unwrap(), SCHEMA_VERSION);
        let settings = db.load_settings().unwrap().unwrap();
        assert_eq!(settings.user_name, "me");
        assert!(!settings.auto_translate);
        assert!(db.translations().unwrap().is_empty());
        // 入にして残すと読み戻せる。
        db.save_settings(&crate::settings::Settings {
            auto_translate: true,
            ..settings
        })
        .unwrap();
        assert!(db.load_settings().unwrap().unwrap().auto_translate);
        // 訳した文は原文ごとに 1 行。同じ原文は上書きし、古いものから順に読む。
        db.save_translations(&[
            ("Hello there, friend.".to_owned(), "こんにちは。".to_owned()),
            ("Second message here.".to_owned(), "2 つ目。".to_owned()),
        ])
        .unwrap();
        db.save_translations(&[("Hello there, friend.".to_owned(), "やあ。".to_owned())])
            .unwrap();
        let mut loaded = db.translations().unwrap();
        loaded.sort();
        assert_eq!(
            loaded,
            vec![
                ("Hello there, friend.".to_owned(), "やあ。".to_owned()),
                ("Second message here.".to_owned(), "2 つ目。".to_owned()),
            ]
        );
        drop(db);
        // 開き直しても残っている。投稿を消したら、その原文の行も消す。
        let mut db = Db::open(&path).unwrap();
        assert_eq!(db.translations().unwrap().len(), 2);
        db.delete_translation("Hello there, friend.").unwrap();
        assert_eq!(
            db.translations().unwrap(),
            vec![("Second message here.".to_owned(), "2 つ目。".to_owned())]
        );
    }

    #[test]
    fn 版31の途中の形の訳の表は_訳した時刻の列の名前を直して読める() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        {
            let db = Db::open(&path).unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE translations;
                     CREATE TABLE translations (source TEXT PRIMARY KEY,
                        translated TEXT NOT NULL, used_at INTEGER NOT NULL);
                     INSERT INTO translations VALUES ('Old English text.', '前の訳。', 1);",
                )
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert_eq!(
            db.translations().unwrap(),
            vec![("Old English text.".to_owned(), "前の訳。".to_owned())]
        );
        db.save_translations(&[("New text here.".to_owned(), "新しい訳。".to_owned())])
            .unwrap();
        assert_eq!(db.translations().unwrap().len(), 2);
    }

    #[test]
    fn 訳した文は上限を超えたら古いものから消す() {
        let mut db = Db::memory().unwrap();
        let entries: Vec<(String, String)> = (0..crate::translate::MAX_CACHED + 5)
            .map(|index| (format!("source {index}"), format!("訳 {index}")))
            .collect();
        db.save_translations(&entries).unwrap();
        let loaded = db.translations().unwrap();
        assert_eq!(loaded.len(), crate::translate::MAX_CACHED);
        assert!(!loaded.iter().any(|(source, _)| source == "source 0"));
        assert_eq!(
            loaded.last().map(|(source, _)| source.as_str()),
            Some(format!("source {}", crate::translate::MAX_CACHED + 4).as_str())
        );
    }
}
