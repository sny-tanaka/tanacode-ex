//! 予約したメッセージ（時刻を指定して送信）と、エージェントが自分に入れる予約（tanacode の scheduled-messages.ts と
//! schedule_wakeup・list_wakeups・cancel_wakeup の移植）。
//!
//! 予約はデータベースに入れ、アプリを起動し直しても残します。時刻になったら、そのエージェントの手が空くのを待って送ります
//! （作業中に割り込まない）。アプリが閉じていた・Mac が眠っていたなどで、時刻を `LATE_SECS` より過ぎてから気づいたものは、
//! 何時間も前の指示が急に動き出さないよう送らずに「時刻を過ぎていた」にして、人に任せます。
//! エージェントの予約は、送るときだけ `<tanacode-wakeup>` で囲み、会話では「エージェントへの知らせ」として出します。

use crate::channel::PostQuote;
use crate::tools::ToolResult;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// 予約の表。`db.rs` のスキーマに入れて作ります。
pub(crate) const SCHEMA: &str = "
CREATE TABLE scheduled_messages (
    id TEXT PRIMARY KEY,
    agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    -- 送る時刻（UNIX 秒）。
    at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    -- waiting: 時刻を待っている / sending: 時刻になり、手が空くのを待っている / missed: 時刻を大きく過ぎてから気づいた。
    state TEXT NOT NULL,
    -- エージェントが自分に入れた予約（schedule_wakeup）。
    by_agent INTEGER NOT NULL,
    -- 利用枠の上限で止まったエージェントを、枠が戻ったら再開する予約（アプリが入れる。版 33 で足した列）。
    by_usage_limit INTEGER NOT NULL DEFAULT 0,
    -- アップデートの前に区切りで止めたエージェントを、起動し直したら続ける予約（アプリが入れる。版 34 で足した列）。
    by_update INTEGER NOT NULL DEFAULT 0,
    -- アップデートのあとに続ける予約に持ち越す、1 回だけの許可（JSON の配列。版 34 で足した列）。
    grants TEXT NOT NULL DEFAULT '[]',
    -- 前回、作業の途中でアプリが閉じた（落ちた）エージェントに、人が「続ける」を押して入れた予約（版 35 で足した列）。
    by_resume INTEGER NOT NULL DEFAULT 0,
    -- 人が入れた予約の、入力欄の文から拾った MCP の resource（`@サーバー:URI`。JSON の配列。版 54 で足した列）。
    resources TEXT NOT NULL DEFAULT '[]',
    -- 裏のコマンドと monitor の知らせ（`background` が入れる。手が空いたら起こす。版 56 で足した列）。
    by_background INTEGER NOT NULL DEFAULT 0,
    -- 人が入れた予約で、引用した会話の行（channel::PostQuote の JSON。版 60 で足した列）。引用が無ければ NULL。
    quote TEXT
);
CREATE INDEX scheduled_messages_agent ON scheduled_messages(agent, at);
";

/// 人が入れた予約（依頼と投稿）の文を、書いた人ごとに分けた物（`judge::UserText` の JSON）の表。データベースのバージョンには数えず、
/// 開くたびに無ければ作ります（`db::prepare`。以前のバージョンはこの表に触れない）。
pub(crate) const PARTS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scheduled_parts (
    id TEXT PRIMARY KEY REFERENCES scheduled_messages(id) ON DELETE CASCADE,
    parts TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scheduled_post_parts (
    id TEXT PRIMARY KEY REFERENCES scheduled_posts(id) ON DELETE CASCADE,
    parts TEXT NOT NULL
);
";

/// 作業のきっかけの投稿（[`Origin`] の JSON）の表。予約ごとの物と、エージェントが最後に始めた作業の物。[`PARTS_SCHEMA`] と同じく、
/// データベースのバージョンには数えず、開くたびに無ければ作ります。
pub(crate) const ORIGIN_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scheduled_origins (
    id TEXT PRIMARY KEY REFERENCES scheduled_messages(id) ON DELETE CASCADE,
    origin TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_origins (
    id TEXT PRIMARY KEY REFERENCES agents(id) ON DELETE CASCADE,
    origin TEXT NOT NULL
);
";

/// 予約した投稿（人がチャンネルとスレッドに時刻を決めて投稿する）の表。`db.rs` のスキーマに入れて作ります。
/// 版 30 で足した表で、前の版のデータベースにも足せるよう `IF NOT EXISTS` にしています。
pub(crate) const POST_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scheduled_posts (
    id TEXT PRIMARY KEY,
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    -- 返信なら、スレッドの根の投稿の ID。チャンネル直下なら NULL。
    parent TEXT,
    text TEXT NOT NULL,
    -- 添える画像（データ領域の post_images/ に置いたファイルの名前の JSON の配列、添えた順）。
    images TEXT NOT NULL DEFAULT '[]',
    -- 投稿する時刻（UNIX 秒）。
    at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    -- waiting: 時刻を待っている / sending: 時刻になった / missed: 時刻を大きく過ぎてから気づいた。
    state TEXT NOT NULL,
    -- 引用した投稿（channel::PostQuote の JSON。版 59 で足した列）。引用が無ければ NULL。
    quote TEXT
);
CREATE INDEX IF NOT EXISTS scheduled_posts_channel ON scheduled_posts(channel, at);
";

/// これより遅れて気づいた予約は送りません（秒）。
pub(crate) const LATE_SECS: u64 = 5 * 60;
/// エージェントの予約が同時に待てる数。
pub(crate) const MAX_WAKEUPS: usize = 3;
/// エージェントの予約の時刻の上限（分）。先の予定を入れるものではなく、待つ・見に行くためのもの。
pub(crate) const MAX_WAKEUP_MINUTES: u64 = 24 * 60;
/// list_wakeups で返す本文の長さ。
const MAX_LISTED_CHARS: usize = 300;

pub(crate) const WAKEUP_TAG: &str = "tanacode-wakeup";
/// 利用枠が戻ったときに送る再開の依頼の囲み（アプリが送ったものだとモデルに分かるように）。
pub(crate) const USAGE_RESUME_TAG: &str = "tanacode-usage-limit-reset";
/// 途中で止まった作業を続ける予約（`By::Resume`）の囲み。
pub(crate) const INTERRUPTED_RESUME_TAG: &str = "tanacode-interrupted-resume";
/// アップデートのあとに続ける予約（`By::Update`）の囲み。
pub(crate) const UPDATE_RESUME_TAG: &str = "tanacode-app-updated";
/// 裏のコマンドと monitor の知らせ（`By::Background`。ターンの区切りに添える物も同じ囲み）。
pub(crate) const BACKGROUND_TAG: &str = "tanacode-background";
pub(crate) const SCHEDULE_TOOL: &str = "schedule_wakeup";
pub(crate) const LIST_TOOL: &str = "list_wakeups";
pub(crate) const CANCEL_TOOL: &str = "cancel_wakeup";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Waiting,
    Sending,
    Missed,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            State::Waiting => "waiting",
            State::Sending => "sending",
            State::Missed => "missed",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "missed" => State::Missed,
            "sending" => State::Sending,
            _ => State::Waiting,
        }
    }
}

/// 予約を入れたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    /// 人が入力欄から入れた。
    User,
    /// エージェントが自分に入れた（schedule_wakeup）。
    Agent,
    /// 利用枠の上限で止まったので、アプリが再開のために入れた（`usage_resume`）。
    UsageLimit,
    /// アップデートの前に区切りで止めたので、アプリが起動し直したあとに続けるために入れた（`update_wait`）。
    Update,
    /// 前回、作業の途中でアプリが閉じた（落ちた）エージェントに、人が「続ける」を押して入れた。
    Resume,
    /// エージェントが裏で動かしたコマンドが終わった・monitor が行を出した（`background` が入れる）。
    Background,
}

impl By {
    fn from_columns(
        by_agent: bool,
        by_usage_limit: bool,
        by_update: bool,
        by_resume: bool,
        by_background: bool,
    ) -> Self {
        if by_background {
            By::Background
        } else if by_resume {
            By::Resume
        } else if by_update {
            By::Update
        } else if by_usage_limit {
            By::UsageLimit
        } else if by_agent {
            By::Agent
        } else {
            By::User
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Message {
    pub id: String,
    pub agent: String,
    pub text: String,
    pub at: u64,
    pub created_at: u64,
    pub state: State,
    pub by: By,
    /// 人が入れた予約で、引用した会話の行（`entry_quote`）。
    pub quote: Option<PostQuote>,
}

/// 作業と、そのきっかけの投稿。確認と質問のカードを出すスレッドと、再開が続ける作業を決めます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Origin {
    /// 作業の ID（`work_words::Work`）。
    pub work: String,
    /// チャンネルの ID と投稿の ID。会話で始めた作業なら、どちらも空。
    pub post: (String, String),
    /// まとめて始めた、メンションの無い投稿の ID。
    pub bundle: Vec<String>,
}

impl Origin {
    fn encode(&self) -> String {
        json!({
            "work": self.work,
            "channel": self.post.0,
            "post": self.post.1,
            "bundle": self.bundle,
        })
        .to_string()
    }

    /// 読めなければ `None`（きっかけの投稿が無い作業として扱う）。
    fn decode(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let id = |value: &Value| value.as_str().map(str::to_owned);
        Some(Self {
            work: id(&value["work"]).unwrap_or_default(),
            post: (id(&value["channel"])?, id(&value["post"])?),
            bundle: crate::store::list(&value["bundle"], id),
        })
    }
}

/// [`Origin`] を持つ物。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OriginOf {
    /// 予約（ID）。
    Message,
    /// エージェント（保存用の ID）。
    Agent,
}

impl OriginOf {
    fn table(self) -> &'static str {
        match self {
            Self::Message => "scheduled_origins",
            Self::Agent => "agent_origins",
        }
    }
}

/// 予約した投稿。時刻が来たら、人の名前でそのチャンネル（`parent` があればそのスレッド）に投稿します。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScheduledPost {
    pub id: String,
    /// チャンネルの ID。
    pub channel: String,
    /// スレッドの根の投稿の ID（チャンネル直下なら `None`）。
    pub parent: Option<String>,
    pub text: String,
    /// 添える画像（`post_images/` のファイルの名前）。
    pub images: Vec<String>,
    pub at: u64,
    pub created_at: u64,
    pub state: State,
    /// 引用した投稿。
    pub quote: Option<PostQuote>,
}

impl Message {
    /// モデルに送る依頼。エージェントの予約は囲みに入れます（本文に囲みを閉じさせない）。
    pub(crate) fn prompt(&self) -> String {
        match self.by {
            By::Agent => wakeup_text(&self.text),
            By::UsageLimit => wrap(USAGE_RESUME_TAG, &self.text),
            By::Update => wrap(UPDATE_RESUME_TAG, &self.text),
            By::Resume => wrap(INTERRUPTED_RESUME_TAG, &self.text),
            By::Background => background_text(&self.body()),
            By::User => self.text.clone(),
        }
    }

    /// モデルに見せる本文（囲みは付けない）。裏のコマンドの知らせは型で持つ（`background::News` の JSON）ので、
    /// モデルに渡す英語にします。ほかは本文のまま。
    pub(crate) fn body(&self) -> String {
        match self.by {
            By::Background => crate::background::Stored::decode(&self.text).model_text(),
            _ => self.text.clone(),
        }
    }
}

pub(crate) fn wakeup_text(body: &str) -> String {
    wrap(WAKEUP_TAG, body)
}

/// 裏のコマンドの知らせを、モデルに渡す形にします（起こすときも、ターンの区切りと次の依頼に添えるときも同じ）。
pub(crate) fn background_text(body: &str) -> String {
    wrap(BACKGROUND_TAG, &crate::background::news_body(body))
}

/// 本文を `tag` の囲みに入れます（本文に囲みを閉じさせない）。
fn wrap(tag: &str, body: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let body = body
        .replace(&close, &format!("&lt;/{tag}>"))
        .replace(&open, &format!("&lt;{tag}>"));
    format!("{open}{body}{close}")
}

/// 予約したメッセージを読む列（`message_from_row` の並び）。
const MESSAGE_COLUMNS: &str = "id, agent, text, at, created_at, state, by_agent, by_usage_limit, \
     by_update, by_resume, by_background, quote";

fn message_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        agent: row.get(1)?,
        text: row.get(2)?,
        at: row.get::<_, i64>(3)?.max(0) as u64,
        created_at: row.get::<_, i64>(4)?.max(0) as u64,
        state: State::parse(&row.get::<_, String>(5)?),
        by: By::from_columns(
            row.get(6)?,
            row.get(7)?,
            row.get(8)?,
            row.get(9)?,
            row.get(10)?,
        ),
        quote: row
            .get::<_, Option<String>>(11)?
            .as_deref()
            .and_then(PostQuote::decode),
    })
}

/// 変わった予約の ID を覚えておく数（画面が読み直すとき、これより前からの変わり目は全部を読み直す）。
const CHANGE_LOG_LEN: usize = 256;

/// 予約の書き換えの記録（版と、その版で変わった予約の ID）。
#[derive(Default)]
struct Changes {
    revision: u64,
    log: std::collections::VecDeque<(u64, String)>,
}

/// 予約の置き場。アプリとエージェントのループで共有します。
#[derive(Clone)]
pub(crate) struct Scheduled {
    conn: Arc<Mutex<Connection>>,
    /// 予約したメッセージの書き換え（画面は、変わった行だけを読み直す）。
    changes: Arc<Mutex<Changes>>,
    /// 予約した投稿の書き換えた回数。
    post_revision: Arc<AtomicU64>,
}

impl Scheduled {
    /// アプリのデータベースを開きます。表は `Db::open` が作ってあるものとします。送っている途中で閉じたものは、
    /// まだ送っていないので、時刻を待っているものに戻します（過ぎていれば、次の見回りで「時刻を過ぎていた」になる）。
    pub(crate) fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute(
            "UPDATE scheduled_messages SET state = 'waiting' WHERE state = 'sending'",
            [],
        )?;
        conn.execute(
            "UPDATE scheduled_posts SET state = 'waiting' WHERE state = 'sending'",
            [],
        )?;
        Ok(Self::new(conn))
    }

    /// メモリの上だけの置き場（データ領域が無いときと、テスト）。
    pub(crate) fn memory() -> Self {
        let conn = Connection::open_in_memory().expect("メモリの上のデータベースは開ける");
        // エージェントの表は無いので、外部キーは見ない。
        conn.pragma_update(None, "foreign_keys", "OFF")
            .expect("外部キーを切れる");
        conn.execute_batch(SCHEMA).expect("予約の表は作れる");
        conn.execute_batch(POST_SCHEMA)
            .expect("予約した投稿の表は作れる");
        conn.execute_batch(PARTS_SCHEMA)
            .expect("予約の文の表は作れる");
        conn.execute_batch(ORIGIN_SCHEMA)
            .expect("きっかけの投稿の表は作れる");
        Self::new(conn)
    }

    fn new(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
            changes: Arc::default(),
            post_revision: Arc::new(AtomicU64::new(0)),
        }
    }

    fn changes(&self) -> std::sync::MutexGuard<'_, Changes> {
        self.changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&conn).map_err(|error| error.to_string())
    }

    /// 予約 `id` を書き換えたことを記録します（版を進める）。
    fn touch(&self, id: &str) {
        let mut changes = self.changes();
        changes.revision += 1;
        let revision = changes.revision;
        changes.log.push_back((revision, id.to_owned()));
        if changes.log.len() > CHANGE_LOG_LEN {
            changes.log.pop_front();
        }
    }

    /// 予約した投稿が、ほかの接続（投稿を保存する DB）から書き換えられたかもしれない。読み直させます。
    pub(crate) fn posts_changed_elsewhere(&self) {
        self.touch_post();
    }

    fn touch_post(&self) {
        self.post_revision.fetch_add(1, Ordering::Relaxed);
    }

    /// 予約したメッセージを書き換えた回数（画面が読み直すかどうかに使う）。
    pub(crate) fn revision(&self) -> u64 {
        self.changes().revision
    }

    /// 予約した投稿を書き換えた回数。
    pub(crate) fn post_revision(&self) -> u64 {
        self.post_revision.load(Ordering::Relaxed)
    }

    /// 版 `since` のあとに変わった予約の ID（版と組で、古い順）と、今の版。記録が `since` まで届いていない（古すぎる・
    /// 初めて読む）ときは `None`（全部を読み直す）。
    pub(crate) fn changes_since(&self, since: u64) -> Option<(u64, Vec<(u64, String)>)> {
        let changes = self.changes();
        if since > changes.revision {
            return None;
        }
        // 変わっていない（画面は毎フレーム聞くので、記録をなめない）。
        if since == changes.revision {
            return Some((since, Vec::new()));
        }
        // 記録の最も古い版の 1 つ前まで届いていれば、そこからの変わり目は全部ある。
        let oldest = changes
            .log
            .front()
            .map_or(changes.revision, |(revision, _)| revision - 1);
        if since < oldest {
            return None;
        }
        let ids = changes
            .log
            .iter()
            .filter(|(revision, _)| *revision > since)
            .cloned()
            .collect();
        Some((changes.revision, ids))
    }

    /// `id` の作業のきっかけの投稿を書きます（`None` なら消す）。予約かエージェントがもう無ければ何もしません。
    pub(crate) fn set_origin(&self, of: OriginOf, id: &str, origin: Option<&Origin>) {
        let table = of.table();
        let _ = self.with(|conn| match origin {
            Some(origin) => conn.execute(
                &format!(
                    "INSERT INTO {table} (id, origin) VALUES (?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET origin = excluded.origin"
                ),
                params![id, origin.encode()],
            ),
            None => conn.execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![id]),
        });
    }

    pub(crate) fn origin(&self, of: OriginOf, id: &str) -> Option<Origin> {
        let text: String = self
            .with(|conn| {
                conn.query_row(
                    &format!("SELECT origin FROM {} WHERE id = ?1", of.table()),
                    params![id],
                    |row| row.get(0),
                )
            })
            .ok()?;
        Origin::decode(&text)
    }

    /// エージェントの予約（時刻の順）。`None` なら全員の分。
    pub(crate) fn list(&self, agent: Option<&str>) -> Vec<Message> {
        self.with(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM scheduled_messages
                 WHERE ?1 IS NULL OR agent = ?1 ORDER BY at, created_at",
            ))?;
            let rows = statement.query_map(params![agent], message_from_row)?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    /// 1 つの予約（全部は読まない）。
    pub(crate) fn get(&self, id: &str) -> Option<Message> {
        use rusqlite::OptionalExtension;
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {MESSAGE_COLUMNS} FROM scheduled_messages WHERE id = ?1"),
                params![id],
                message_from_row,
            )
            .optional()
        })
        .ok()
        .flatten()
    }

    pub(crate) fn add(
        &self,
        agent: &str,
        text: &str,
        at: u64,
        by: By,
        now: u64,
    ) -> Result<Message, String> {
        if text.trim().is_empty() {
            return Err("empty".to_owned());
        }
        if at <= now {
            return Err("past".to_owned());
        }
        self.insert(Message {
            id: uuid::Uuid::new_v4().to_string(),
            agent: agent.to_owned(),
            text: text.to_owned(),
            at,
            created_at: now,
            state: State::Waiting,
            by,
            quote: None,
        })
    }

    /// 今すぐ送る物を入れます（時刻を待たず、手が空くのを待つ「送る」で入れる。裏のコマンドが終わったときの起こし）。
    pub(crate) fn add_due(
        &self,
        agent: &str,
        text: &str,
        by: By,
        now: u64,
    ) -> Result<Message, String> {
        if text.trim().is_empty() {
            return Err("empty".to_owned());
        }
        self.insert(Message {
            id: uuid::Uuid::new_v4().to_string(),
            agent: agent.to_owned(),
            text: text.to_owned(),
            at: now,
            created_at: now,
            state: State::Sending,
            by,
            quote: None,
        })
    }

    fn insert(&self, message: Message) -> Result<Message, String> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO scheduled_messages
                    (id, agent, text, at, created_at, state, by_agent, by_usage_limit, by_update,
                     by_resume, by_background)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    message.id,
                    message.agent,
                    message.text,
                    message.at as i64,
                    message.created_at as i64,
                    message.state.as_str(),
                    message.by == By::Agent,
                    message.by == By::UsageLimit,
                    message.by == By::Update,
                    message.by == By::Resume,
                    message.by == By::Background,
                ],
            )
        })?;
        self.touch(&message.id);
        Ok(message)
    }

    /// 本文を書き換えます（裏の monitor の行を、まだ送っていない知らせにまとめる）。その予約が無ければ `false`
    /// （人が取り消した・もう送った）。
    pub(crate) fn set_text(&self, id: &str, text: &str) -> bool {
        let changed = self
            .with(|conn| {
                conn.execute(
                    "UPDATE scheduled_messages SET text = ?2 WHERE id = ?1",
                    params![id, text],
                )
            })
            .unwrap_or(0);
        if changed > 0 {
            self.touch(id);
        }
        changed > 0
    }

    /// 時刻を変えます（時刻を過ぎていたものも、もう一度待つ）。
    pub(crate) fn reschedule(&self, id: &str, at: u64, now: u64) -> Result<(), String> {
        if at <= now {
            return Err("past".to_owned());
        }
        self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET at = ?2, state = 'waiting' WHERE id = ?1",
                params![id, at as i64],
            )
        })?;
        self.touch(id);
        Ok(())
    }

    /// 状態を書き換えます（テストで、前の版が残した行を作るため）。
    #[cfg(test)]
    pub(crate) fn force_state(&self, id: &str, state: State) {
        self.set_state(id, state);
    }

    fn set_state(&self, id: &str, state: State) {
        let _ = self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET state = ?2 WHERE id = ?1",
                params![id, state.as_str()],
            )
        });
        self.touch(id);
    }

    /// 取り消します（送るときも、送ったものを消すのに使う）。取り消したものを返します。
    /// アップデートのあとに続ける予約に、持ち越す 1 回だけの許可（JSON の配列）を添えます。
    pub(crate) fn set_grants(&self, id: &str, grants: &str) {
        let _ = self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET grants = ?2 WHERE id = ?1",
                params![id, grants],
            )
        });
    }

    /// 人が入れた予約（`By::User`）に、引用した会話の行を持たせます。
    pub(crate) fn set_quote(&self, id: &str, quote: &PostQuote) {
        let _ = self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET quote = ?2 WHERE id = ?1",
                params![id, quote.encode()],
            )
        });
        self.touch(id);
    }

    /// 人が入れた予約（`By::User`）に、入れたときに入力欄の文から拾った `@サーバー:URI` を持たせます（送るときに、
    /// 入力欄から送るのと同じく、構造のまま依頼に渡す。エージェントが入れた予約には持たせない）。
    pub(crate) fn set_resources(&self, id: &str, resources: &[crate::mcp::ResourceMention]) {
        let value = serde_json::Value::Array(
            resources
                .iter()
                .map(crate::mcp::ResourceMention::to_value)
                .collect(),
        )
        .to_string();
        let _ = self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_messages SET resources = ?2 WHERE id = ?1",
                params![id, value],
            )
        });
    }

    /// 予約に持たせた `@サーバー:URI`。前の版の予約（列が空の配列）や読めない物は、空。
    pub(crate) fn resources(&self, id: &str) -> Vec<crate::mcp::ResourceMention> {
        let text = self
            .with(|conn| {
                conn.query_row(
                    "SELECT resources FROM scheduled_messages WHERE id = ?1",
                    params![id],
                    |row| row.get::<_, String>(0),
                )
            })
            .unwrap_or_default();
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|value| crate::mcp::ResourceMention::from_value(&value))
            .collect()
    }

    /// 人が入れた予約（`By::User`）の文を、書いた人ごとに分けて持たせます。
    pub(crate) fn set_parts(&self, id: &str, parts: &crate::judge::UserText) {
        self.write_parts("scheduled_parts", id, parts);
    }

    /// 人が入れた予約の、書いた人ごとに分けた文。以前のバージョンの予約や読めない物は、分けられない文。
    pub(crate) fn parts(&self, id: &str) -> crate::judge::UserText {
        self.read_parts("scheduled_parts", id)
    }

    /// 予約した投稿の文を、書いた人ごとに分けて持たせます。
    pub(crate) fn set_post_parts(&self, id: &str, parts: &crate::judge::UserText) {
        self.write_parts("scheduled_post_parts", id, parts);
    }

    /// 予約した投稿の、書いた人ごとに分けた文（無ければ、分けられない文）。
    pub(crate) fn post_parts(&self, id: &str) -> crate::judge::UserText {
        self.read_parts("scheduled_post_parts", id)
    }

    fn write_parts(&self, table: &'static str, id: &str, parts: &crate::judge::UserText) {
        let _ = self.with(|conn| {
            conn.execute(
                &format!("INSERT OR REPLACE INTO {table} (id, parts) VALUES (?1, ?2)"),
                params![id, parts.to_value().to_string()],
            )
        });
    }

    fn read_parts(&self, table: &'static str, id: &str) -> crate::judge::UserText {
        let text = self
            .with(|conn| {
                conn.query_row(
                    &format!("SELECT parts FROM {table} WHERE id = ?1"),
                    params![id],
                    |row| row.get::<_, String>(0),
                )
            })
            .unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or_default();
        crate::judge::UserText::from_value(&value)
    }

    /// 予約に添えた、持ち越す 1 回だけの許可（JSON の配列）。無ければ空の配列。
    pub(crate) fn grants(&self, id: &str) -> String {
        self.with(|conn| {
            conn.query_row(
                "SELECT grants FROM scheduled_messages WHERE id = ?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
        })
        .unwrap_or_else(|_| "[]".to_owned())
    }

    pub(crate) fn remove(&self, id: &str) -> Option<Message> {
        let found = self.get(id)?;
        let _ = self
            .with(|conn| conn.execute("DELETE FROM scheduled_messages WHERE id = ?1", params![id]));
        self.touch(id);
        Some(found)
    }

    /// 時刻を見回ります。時刻になったものを「送る」にし、遅れて気づいたものを「時刻を過ぎていた」にします。
    /// 返すのは、新しく「時刻を過ぎていた」になったもの（知らせる）。
    pub(crate) fn tick(&self, now: u64) -> Vec<Message> {
        let mut missed = Vec::new();
        for message in self.list(None) {
            if message.state != State::Waiting || message.at > now {
                continue;
            }
            // アップデートのあとに続ける予約は、遅れても送る（落ちた・入れ替えに失敗した・閉じて何日もあとに開いた
            // ときも、止めたエージェントを取り残さない）。
            if now - message.at > LATE_SECS && !matches!(message.by, By::Update | By::Resume) {
                self.set_state(&message.id, State::Missed);
                missed.push(Message {
                    state: State::Missed,
                    ..message
                });
            } else {
                self.set_state(&message.id, State::Sending);
            }
        }
        missed
    }

    /// 送るのを待っているもの（時刻の順）。
    pub(crate) fn sending(&self) -> Vec<Message> {
        self.list(None)
            .into_iter()
            .filter(|message| message.state == State::Sending)
            .collect()
    }

    /// 次に見回る時刻（メッセージと投稿の両方。待っているものが無ければ None）。`open` が偽のチャンネル
    /// （アーカイブした）の投稿は、時刻が過ぎても見回らないので外します（過ぎた時刻で毎秒見回らないため）。
    pub(crate) fn next_at(&self, open: impl Fn(&str) -> bool) -> Option<u64> {
        let messages = self
            .list(None)
            .into_iter()
            .filter(|message| message.state == State::Waiting)
            .map(|message| message.at);
        let posts = self
            .posts(None)
            .into_iter()
            .filter(|post| post.state == State::Waiting && open(&post.channel))
            .map(|post| post.at);
        messages.chain(posts).min()
    }

    /// 今すぐ送る（時刻を待たない）。
    pub(crate) fn send_now(&self, id: &str) {
        self.set_state(id, State::Sending);
    }

    // ---- 予約した投稿 ----

    /// 予約した投稿（時刻の順）。`channel` を渡せば、そのチャンネルの分だけ。
    pub(crate) fn posts(&self, channel: Option<&str>) -> Vec<ScheduledPost> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, channel, parent, text, images, at, created_at, state, quote
                 FROM scheduled_posts WHERE ?1 IS NULL OR channel = ?1 ORDER BY at, created_at",
            )?;
            let rows = statement.query_map(params![channel], |row| {
                let images: String = row.get(4)?;
                Ok(ScheduledPost {
                    id: row.get(0)?,
                    channel: row.get(1)?,
                    parent: row.get(2)?,
                    text: row.get(3)?,
                    images: parse_names(&images),
                    at: row.get::<_, i64>(5)?.max(0) as u64,
                    created_at: row.get::<_, i64>(6)?.max(0) as u64,
                    state: State::parse(&row.get::<_, String>(7)?),
                    quote: row
                        .get::<_, Option<String>>(8)?
                        .as_deref()
                        .and_then(PostQuote::decode),
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    pub(crate) fn get_post(&self, id: &str) -> Option<ScheduledPost> {
        self.posts(None).into_iter().find(|post| post.id == id)
    }

    /// 引用の無い投稿を予約します（テストで使う）。
    #[cfg(test)]
    pub(crate) fn add_post(
        &self,
        channel: &str,
        parent: Option<&str>,
        text: &str,
        images: &[String],
        at: u64,
        now: u64,
    ) -> Result<ScheduledPost, String> {
        self.add_post_quoting(channel, parent, (text, images, None), at, now)
    }

    /// 投稿（本文・添える画像・引用した投稿）を予約します。本文も画像も無いもの・過ぎた時刻は断ります。
    pub(crate) fn add_post_quoting(
        &self,
        channel: &str,
        parent: Option<&str>,
        (text, images, quote): (&str, &[String], Option<PostQuote>),
        at: u64,
        now: u64,
    ) -> Result<ScheduledPost, String> {
        if text.trim().is_empty() && images.is_empty() {
            return Err("empty".to_owned());
        }
        if at <= now {
            return Err("past".to_owned());
        }
        let post = ScheduledPost {
            id: uuid::Uuid::new_v4().to_string(),
            channel: channel.to_owned(),
            parent: parent.map(str::to_owned),
            text: text.to_owned(),
            images: images.to_vec(),
            at,
            created_at: now,
            state: State::Waiting,
            quote,
        };
        self.with(|conn| {
            conn.execute(
                "INSERT INTO scheduled_posts
                     (id, channel, parent, text, images, at, created_at, state, quote)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    post.id,
                    post.channel,
                    post.parent,
                    post.text,
                    json!(post.images).to_string(),
                    post.at as i64,
                    post.created_at as i64,
                    post.state.as_str(),
                    post.quote.as_ref().map(PostQuote::encode)
                ],
            )
        })?;
        self.touch_post();
        Ok(post)
    }

    /// 予約した投稿の時刻を変えます（時刻を過ぎていたものも、もう一度待つ）。
    pub(crate) fn reschedule_post(&self, id: &str, at: u64, now: u64) -> Result<(), String> {
        if at <= now {
            return Err("past".to_owned());
        }
        self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_posts SET at = ?2, state = 'waiting' WHERE id = ?1",
                params![id, at as i64],
            )
        })?;
        self.touch_post();
        Ok(())
    }

    fn set_post_state(&self, id: &str, state: State) {
        let _ = self.with(|conn| {
            conn.execute(
                "UPDATE scheduled_posts SET state = ?2 WHERE id = ?1",
                params![id, state.as_str()],
            )
        });
        self.touch_post();
    }

    /// 予約した投稿を取り消します（投稿したものを消すのにも使う）。取り消したものを返します。
    pub(crate) fn remove_post(&self, id: &str) -> Option<ScheduledPost> {
        let found = self.get_post(id)?;
        let _ = self
            .with(|conn| conn.execute("DELETE FROM scheduled_posts WHERE id = ?1", params![id]));
        self.touch_post();
        Some(found)
    }

    /// 予約した投稿の時刻を見回ります。決まりはメッセージ（`tick`）と同じで、返すのは新しく「時刻を過ぎていた」に
    /// なったもの（知らせる）。`open` が偽のチャンネル（アーカイブした）の分は待たせたままにし、戻したときに
    /// 遅れを見ます（5 分を超えていれば、再起動のときと同じく「時刻を過ぎていた」にする）。
    pub(crate) fn tick_posts(&self, now: u64, open: impl Fn(&str) -> bool) -> Vec<ScheduledPost> {
        let mut missed = Vec::new();
        for post in self.posts(None) {
            if post.state != State::Waiting || post.at > now || !open(&post.channel) {
                continue;
            }
            if now - post.at > LATE_SECS {
                self.set_post_state(&post.id, State::Missed);
                missed.push(ScheduledPost {
                    state: State::Missed,
                    ..post
                });
            } else {
                self.set_post_state(&post.id, State::Sending);
            }
        }
        missed
    }

    /// 投稿するのを待っているもの（時刻の順）。
    pub(crate) fn due_posts(&self) -> Vec<ScheduledPost> {
        self.posts(None)
            .into_iter()
            .filter(|post| post.state == State::Sending)
            .collect()
    }

    /// 投稿する途中のものを、時刻を待つものに戻します（投稿する前にチャンネルをアーカイブした）。
    pub(crate) fn wait_post(&self, id: &str) {
        self.set_post_state(id, State::Waiting);
    }

    /// 予約した投稿を今すぐ投稿する（時刻を待たない）。
    pub(crate) fn send_post_now(&self, id: &str) {
        self.set_post_state(id, State::Sending);
    }

    /// エージェントが自分に入れて、まだ待っている予約。
    fn wakeups(&self, agent: &str) -> Vec<Message> {
        self.list(Some(agent))
            .into_iter()
            .filter(|message| message.by == By::Agent && message.state != State::Missed)
            .collect()
    }

    /// エージェントの予約のツール。
    pub(crate) fn call(&self, agent: &str, name: &str, args: &Value, now: u64) -> ToolResult {
        match name {
            SCHEDULE_TOOL => self.schedule_wakeup(agent, args, now),
            LIST_TOOL => self.list_wakeups(agent, now),
            CANCEL_TOOL => self.cancel_wakeup(agent, args),
            _ => ToolResult::error(format!("Unknown tool: {name}")),
        }
    }

    fn schedule_wakeup(&self, agent: &str, args: &Value, now: u64) -> ToolResult {
        let message = args["message"].as_str().unwrap_or_default().trim();
        if message.is_empty() {
            return ToolResult::error("message (what to do when it arrives) is empty.");
        }
        let at = match wakeup_time(args, now) {
            Ok(at) => at,
            Err(error) => return ToolResult::error(error),
        };
        let waiting = self.wakeups(agent);
        if !waiting.is_empty() && args["even_if_scheduled"].as_bool() != Some(true) {
            let listed: Vec<Value> = waiting.iter().map(|m| listed(m, now)).collect();
            let mut note = format!(
                "Not scheduled: {} already waiting (waiting). A second one is usually a mistake: the earlier one may arrive first with an outdated message. Decide now: if a waiting one already covers what you need, keep it and do not schedule this one; if its message or time is outdated, cancel it with cancel_wakeup and then schedule this one; only if you really need both, call schedule_wakeup again with the same arguments and even_if_scheduled: true.",
                if waiting.len() == 1 {
                    "one of your wake-ups is".to_owned()
                } else {
                    format!("{} of your wake-ups are", waiting.len())
                }
            );
            if waiting.len() >= MAX_WAKEUPS {
                note.push_str(&format!(
                    " You already have the maximum of {MAX_WAKEUPS}, so cancel one before you add another."
                ));
            }
            return ToolResult::ok(
                json!({"scheduled": false, "waiting": listed, "note": note}).to_string(),
            );
        }
        if waiting.len() >= MAX_WAKEUPS {
            return ToolResult::error(format!(
                "{MAX_WAKEUPS} of your wake-ups are already waiting. Cancel one you no longer need with cancel_wakeup, or wait until one has been sent."
            ));
        }
        match self.add(agent, message, at, By::Agent, now) {
            Ok(added) => ToolResult::ok(
                json!({
                    "id": added.id,
                    "local_time": local_iso(added.at),
                    "note": "Scheduled. End your turn now: at that time, it is sent back to you as soon as you are idle."
                })
                .to_string(),
            ),
            Err(error) => ToolResult::error(error),
        }
    }

    fn list_wakeups(&self, agent: &str, now: u64) -> ToolResult {
        let messages: Vec<Value> = self
            .list(Some(agent))
            .iter()
            .map(|m| listed(m, now))
            .collect();
        let mut result = json!({"now": local_iso(now), "messages": messages});
        if messages.is_empty() {
            result["note"] = json!("No messages are scheduled for you.");
        }
        ToolResult::ok(result.to_string())
    }

    fn cancel_wakeup(&self, agent: &str, args: &Value) -> ToolResult {
        let id = args["id"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if id.len() < 8 {
            return ToolResult::error(
                "Pass the ID of the wake-up (at least its first 8 characters) as id.",
            );
        }
        let matches: Vec<Message> = self
            .list(Some(agent))
            .into_iter()
            .filter(|message| message.id.starts_with(&id))
            .collect();
        match matches.as_slice() {
            [] => ToolResult::error(format!(
                "No scheduled message of yours has the ID {id}. It may have been sent or cancelled already (check with list_wakeups)."
            )),
            [target] if target.by == By::User => ToolResult::error(
                "This message was scheduled by the user. Only the user can cancel or change it.",
            ),
            [target] if target.by == By::UsageLimit => ToolResult::error(
                "This message was scheduled by the app to resume you when your usage limit resets. Only the user can cancel or change it.",
            ),
            [target] if target.by == By::Resume => ToolResult::error(
                "This message was scheduled by the app, at the user's request, to resume work that stopped when the app closed. Only the user can cancel or change it.",
            ),
            [target] if target.by == By::Update => ToolResult::error(
                "This message was scheduled by the app to resume you after it was updated. Only the user can cancel or change it.",
            ),
            [target] if target.by == By::Background => ToolResult::error(format!(
                "This is news from your background commands, sent to you as soon as you are idle. To stop the news, stop the command with {}.",
                crate::background::STOP_TOOL
            )),
            [target] => {
                self.remove(&target.id);
                ToolResult::ok(json!({"id": target.id, "cancelled": true}).to_string())
            }
            _ => ToolResult::error(format!(
                "More than one scheduled message has an ID starting with {id}. Pass a longer ID."
            )),
        }
    }
}

/// 画像の名前の JSON の配列を読みます。読めなければ空にします（前の版や壊れた値でも投稿はできる）。
fn parse_names(text: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(text).unwrap_or_default()
}

fn listed(message: &Message, now: u64) -> Value {
    let state = match message.state {
        State::Waiting => "scheduled",
        State::Sending => "sending",
        State::Missed => "missed",
    };
    let text: String = message.body().chars().take(MAX_LISTED_CHARS).collect();
    json!({
        "id": message.id,
        "by": match message.by {
            By::Agent => "you",
            By::User => "user",
            By::UsageLimit => "usage_limit_reset",
            By::Update => "app_update",
            By::Resume => "resume_interrupted",
            By::Background => "background_command",
        },
        "state": state,
        "local_time": local_iso(message.at),
        "in_minutes": message.at.saturating_sub(now).div_ceil(60),
        "text": text,
    })
}

/// schedule_wakeup の時刻。in_minutes か、時差の付いた ISO 8601 の at のどちらか。
fn wakeup_time(args: &Value, now: u64) -> Result<u64, String> {
    let minutes = &args["in_minutes"];
    let at = args["at"]
        .as_str()
        .map(str::trim)
        .filter(|at| !at.is_empty());
    let target = match (minutes.is_null(), at) {
        (false, Some(_)) => return Err("Pass in_minutes or at, not both.".to_owned()),
        (true, None) => return Err("Pass in_minutes or at.".to_owned()),
        (false, None) => {
            let minutes = minutes
                .as_u64()
                .filter(|minutes| (1..=MAX_WAKEUP_MINUTES).contains(minutes))
                .ok_or_else(|| {
                    format!("in_minutes must be an integer from 1 to {MAX_WAKEUP_MINUTES}.")
                })?;
            return Ok(now + minutes * 60);
        }
        (true, Some(at)) => parse_iso(at).ok_or_else(|| {
            "at must be ISO 8601 with a time zone offset, for example 2026-10-15T15:00:00+09:00.".to_owned()
        })?,
    };
    if target < now + 60 || target > now + MAX_WAKEUP_MINUTES * 60 {
        return Err(format!(
            "at must be from 1 minute to {} hours from now (now is {}).",
            MAX_WAKEUP_MINUTES / 60,
            local_iso(now)
        ));
    }
    Ok(target)
}

/// 年月日から、1970-01-01 からの日数（Howard Hinnant の days_from_civil）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2026-10-15T15:00`（秒と小数は任意）に `Z` か `+09:00` の付いた時刻。
pub(crate) fn parse_iso(text: &str) -> Option<u64> {
    let re = regex::Regex::new(
        r"(?i)^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?(Z|([+-])(\d{2}):(\d{2}))$",
    )
    .ok()?;
    let caps = re.captures(text)?;
    let num = |index: usize| -> i64 {
        caps.get(index)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0)
    };
    let (month, day, hour, minute, second) = (num(2), num(3), num(4), num(5), num(6));
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut secs =
        days_from_civil(num(1), month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    if caps.get(8).is_some() {
        let offset = num(9) * 3600 + num(10) * 60;
        secs -= if &caps[8] == "-" { -offset } else { offset };
    }
    u64::try_from(secs).ok()
}

/// 手元の時刻の ISO 8601（時差つき）。
pub(crate) fn local_iso(secs: u64) -> String {
    let offset = local_offset(secs);
    let local = secs as i64 + offset;
    let days = local.div_euclid(86_400);
    let rest = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.abs();
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        offset / 3600,
        offset % 3600 / 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// その時刻の、UTC からのずれ（秒）。
#[cfg(unix)]
fn local_offset(secs: u64) -> i64 {
    let time = secs as libc::time_t;
    // SAFETY: `tm` はただの数の集まりで、0 で埋めてよい。localtime_r は書き込む先を渡すだけ。
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff as i64
}

#[cfg(not(unix))]
fn local_offset(_secs: u64) -> i64 {
    0
}

/// 手元の暦で `days` 日後の `hour` 時ちょうど（夏時間も手元の時計どおり）。
pub(crate) fn local_day_at(now: u64, days: i64, hour: i64) -> u64 {
    let offset = local_offset(now);
    let today = (now as i64 + offset).div_euclid(86_400);
    let guess = (today + days) * 86_400 + hour * 3600 - offset;
    // 夏時間の切り替わりをまたぐときは、その日のずれで合わせ直す。
    let fixed = (today + days) * 86_400 + hour * 3600 - local_offset(guess.max(0) as u64);
    fixed.max(0) as u64
}

/// 手元の暦の曜日（0 が日曜）。
pub(crate) fn local_weekday(now: u64) -> i64 {
    let days = (now as i64 + local_offset(now)).div_euclid(86_400);
    (days + 4).rem_euclid(7)
}

/// 予約の選択肢（30 分後・1 時間後・明日の朝・次の月曜の朝）。ラベルの鍵と時刻。
pub(crate) fn presets(now: u64) -> [(&'static str, u64); 4] {
    let weekday = local_weekday(now);
    // 次の月曜（今日が月曜なら来週）。
    let to_monday = match (8 - weekday) % 7 {
        0 => 7,
        days => days,
    };
    [
        ("schedule_in_30_minutes", now + 30 * 60),
        ("schedule_in_1_hour", now + 60 * 60),
        ("schedule_tomorrow_morning", local_day_at(now, 1, 9)),
        (
            "schedule_next_monday_morning",
            local_day_at(now, to_monday, 9),
        ),
    ]
}

/// 画面で打った手元の時刻（`2026-12-14 09:00` か `12-14 09:00` か `09:00`。時刻だけなら次に来るその時刻）。
pub(crate) fn parse_local(text: &str, now: u64) -> Option<u64> {
    let re =
        regex::Regex::new(r"^(?:(?:(\d{4})[-/])?(\d{1,2})[-/](\d{1,2})\s+)?(\d{1,2}):(\d{2})$")
            .ok()?;
    let caps = re.captures(text.trim())?;
    let num = |index: usize| caps.get(index).and_then(|m| m.as_str().parse::<i64>().ok());
    let (hour, minute) = (num(4)?, num(5)?);
    if hour > 23 || minute > 59 {
        return None;
    }
    let offset = local_offset(now);
    let today = (now as i64 + offset).div_euclid(86_400);
    let day = match (num(2), num(3)) {
        (Some(month), Some(day)) => {
            if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return None;
            }
            let year = num(1).unwrap_or_else(|| civil_from_days(today).0);
            days_from_civil(year, month, day)
        }
        _ => today,
    };
    let at = |day: i64| {
        let guess = day * 86_400 + hour * 3600 + minute * 60 - offset;
        (day * 86_400 + hour * 3600 + minute * 60 - local_offset(guess.max(0) as u64)).max(0) as u64
    };
    let mut target = at(day);
    if num(2).is_none() && target <= now {
        target = at(day + 1);
    }
    Some(target)
}

pub(crate) fn is_scheduled_tool(name: &str) -> bool {
    matches!(name, SCHEDULE_TOOL | LIST_TOOL | CANCEL_TOOL)
}

pub(crate) fn definitions() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{
            "name": SCHEDULE_TOOL,
            "description": format!("Schedule a wake-up for yourself: at that time, tanacode-ex sends message back to you wrapped in <{WAKEUP_TAG}>, so that you can come back to something later without the user (for example, to check on a long build, a background job or a reply). Use it instead of sleeping or polling. Pass in_minutes or at, not both. The user sees it above the input box and can send it now, move it or cancel it. It is kept across restarts of the app. When the time comes, it is sent as soon as you are idle. A wake-up noticed more than 5 minutes late (the app was closed or the Mac was asleep) is not sent; the user is told instead. At most {MAX_WAKEUPS} of your wake-ups can wait at a time. If one is already waiting, nothing is scheduled: you get the waiting ones (scheduled: false) and decide whether to keep them, replace an outdated one (cancel_wakeup, then schedule again) or add this one too (even_if_scheduled: true). After scheduling, end your turn."),
            "parameters":{"type":"object","properties":{
                "message":{"type":"string","description":"What to do when it arrives, written as a note to yourself (it is sent back to you as is)"},
                "in_minutes":{"type":"integer","minimum":1,"maximum":MAX_WAKEUP_MINUTES,"description":format!("Minutes from now (1 to {MAX_WAKEUP_MINUTES})")},
                "at":{"type":"string","description":"Time to send it, in ISO 8601 with a time zone offset (for example 2026-10-15T15:00:00+09:00), from 1 minute to 24 hours from now"},
                "even_if_scheduled":{"type":"boolean","description":"Pass true to schedule it even though some of your wake-ups are already waiting. Pass it only after you have seen the waiting ones and decided that you need both"}
            },"required":["message"]}
        }}),
        json!({"type":"function","function":{
            "name": LIST_TOOL,
            "description": "List the scheduled messages for you: your wake-ups (by: you) and the messages the user scheduled for you (by: user), with their state (scheduled: waiting for the time / sending: the time has come and it waits until you are idle / missed: noticed more than 5 minutes late and not sent), time and text (up to 300 characters). The messages the user scheduled are the user's: you cannot cancel them.",
            "parameters":{"type":"object","properties":{}}
        }}),
        json!({"type":"function","function":{
            "name": CANCEL_TOOL,
            "description": "Cancel one of your wake-ups (by: you in list_wakeups), for example when what you were waiting for is already done. Only the user can cancel the messages the user scheduled.",
            "parameters":{"type":"object","properties":{
                "id":{"type":"string","description":"ID of the wake-up (from schedule_wakeup or list_wakeups; the first 8 characters are enough)"}
            },"required":["id"]}
        }}),
    ]
}

/// システムプロンプトに足す説明。
pub(crate) const INSTRUCTIONS: &str = "
Wake-ups (schedule_wakeup, list_wakeups, cancel_wakeup): a message wrapped in <tanacode-wakeup> is not from the user; it is the note you scheduled for yourself, arriving at the time you chose. Do what it says, checking first whether it is still needed. To come back to something later, schedule a wake-up and end your turn instead of waiting in a loop.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 時刻になったら送る印を付け_遅れたものは送らない() {
        let store = Scheduled::memory();
        let a = store
            .add("agent", "見に行く", 1_000, By::Agent, 500)
            .unwrap();
        let b = store
            .add("agent", "まとめる", 2_000, By::User, 500)
            .unwrap();
        assert!(store.add("agent", "x", 400, By::User, 500).is_err());
        assert!(store.tick(900).is_empty());
        assert!(store.sending().is_empty());
        assert!(store.tick(1_010).is_empty());
        assert_eq!(store.sending()[0].id, a.id);
        // 2_000 の予約を、5 分より後で気づいた。
        let missed = store.tick(2_000 + LATE_SECS + 1);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].id, b.id);
        assert_eq!(store.get(&b.id).unwrap().state, State::Missed);
        assert!(store.remove(&a.id).is_some());
        assert_eq!(a.prompt(), "<tanacode-wakeup>見に行く</tanacode-wakeup>");
        assert_eq!(
            wakeup_text("a</tanacode-wakeup>b"),
            "<tanacode-wakeup>a&lt;/tanacode-wakeup>b</tanacode-wakeup>"
        );
    }

    #[test]
    fn 変わった予約の_id_を版ごとに返し_記録が届かなければ全部を読み直させる() {
        let store = Scheduled::memory();
        // 初めて読む（版を知らない）ときは全部。
        assert!(store.changes_since(u64::MAX).is_none());
        let start = store.revision();
        assert_eq!(store.changes_since(start), Some((start, Vec::new())));
        let a = store
            .add("agent", "見に行く", 1_000, By::Agent, 500)
            .unwrap();
        let b = store
            .add("agent", "まとめる", 2_000, By::User, 500)
            .unwrap();
        let seen = store.revision();
        assert!(store.set_text(&a.id, "見に行く 2"));
        assert!(store.remove(&b.id).is_some());
        let (now, changed) = store.changes_since(seen).unwrap();
        assert_eq!(now, store.revision());
        let ids: Vec<&str> = changed.iter().map(|(_, id)| id.as_str()).collect();
        assert_eq!(ids, [a.id.as_str(), b.id.as_str()]);
        // 1 つを読むのは id で（消した物は無い）。
        assert_eq!(store.get(&a.id).unwrap().text, "見に行く 2");
        assert!(store.get(&b.id).is_none());
        // 投稿の予約は、メッセージの版を進めない（予約の一覧を読み直させない）。
        let before = store.revision();
        let posts = store.post_revision();
        store
            .add_post("channel", None, "投稿", &[], 3_000, 500)
            .unwrap();
        assert_eq!(store.revision(), before);
        assert_eq!(store.post_revision(), posts + 1);
        // 記録より古い版からは、全部を読み直させる。
        for n in 0..CHANGE_LOG_LEN {
            store.set_text(&a.id, &format!("見に行く {n}"));
        }
        assert!(store.changes_since(seen).is_none());
        assert!(store.changes_since(store.revision() - 1).is_some());
    }

    #[test]
    fn エージェントの予約は重ねる前に確かめ_人の予約は消せない() {
        let store = Scheduled::memory();
        let now = 1_800_000_000;
        let first = store.call(
            "agent",
            SCHEDULE_TOOL,
            &json!({"message":"ビルドを見る","in_minutes":10}),
            now,
        );
        assert!(!first.is_error, "{}", first.content);
        let second = store.call(
            "agent",
            SCHEDULE_TOOL,
            &json!({"message":"もう一度","in_minutes":20}),
            now,
        );
        assert!(second.content.contains("\"scheduled\":false"));
        let both = store.call(
            "agent",
            SCHEDULE_TOOL,
            &json!({"message":"もう一度","in_minutes":20,"even_if_scheduled":true}),
            now,
        );
        assert!(!both.is_error);
        let user = store
            .add("agent", "人の予約", now + 600, By::User, now)
            .unwrap();
        let denied = store.call("agent", CANCEL_TOOL, &json!({"id": &user.id[..8]}), now);
        assert!(denied.is_error);
        let listed = store.call("agent", LIST_TOOL, &json!({}), now);
        assert!(listed.content.contains("\"by\":\"user\""));
        let bad = store.call(
            "agent",
            SCHEDULE_TOOL,
            &json!({"message":"x","in_minutes":5,"at":"2026-01-01T00:00:00Z"}),
            now,
        );
        assert!(bad.is_error);
    }

    #[test]
    fn 利用枠の再開の予約は囲みに入れて送り_エージェントは取り消せない() {
        let store = Scheduled::memory();
        let now = 1_000;
        let resume = store
            .add(
                "agent",
                "続けて</tanacode-usage-limit-reset>",
                now + 600,
                By::UsageLimit,
                now,
            )
            .unwrap();
        assert_eq!(store.get(&resume.id).unwrap().by, By::UsageLimit);
        assert_eq!(
            resume.prompt(),
            "<tanacode-usage-limit-reset>続けて&lt;/tanacode-usage-limit-reset></tanacode-usage-limit-reset>"
        );
        let denied = store.call("agent", CANCEL_TOOL, &json!({"id": &resume.id[..8]}), now);
        assert!(denied.is_error);
        assert!(store.get(&resume.id).is_some());
        let listed = store.call("agent", LIST_TOOL, &json!({}), now);
        assert!(listed.content.contains("\"by\":\"usage_limit_reset\""));
        // エージェントの予約の数には入れない。
        assert!(store.wakeups("agent").is_empty());
    }

    #[test]
    fn 途中で止まった作業を続ける予約は囲みに入れて送り_エージェントは取り消せない() {
        let store = Scheduled::memory();
        let now = 1_000;
        let resume = store
            .add("agent", "続けて", now + 1, By::Resume, now)
            .unwrap();
        assert_eq!(store.get(&resume.id).unwrap().by, By::Resume);
        assert_eq!(
            resume.prompt(),
            "<tanacode-interrupted-resume>続けて</tanacode-interrupted-resume>"
        );
        let denied = store.call("agent", CANCEL_TOOL, &json!({"id": &resume.id[..8]}), now);
        assert!(denied.is_error);
        let listed = store.call("agent", LIST_TOOL, &json!({}), now);
        assert!(listed.content.contains("\"by\":\"resume_interrupted\""));
    }

    #[test]
    fn 人の予約に持たせた_resource_は読み戻せ_持たせていない予約は空で読む() {
        let store = Scheduled::memory();
        let message = store
            .add("agent", "見て @github:issue://123", 1_001, By::User, 1_000)
            .unwrap();
        let other = store.add("agent", "見る", 1_001, By::User, 1_000).unwrap();
        let mention = crate::mcp::ResourceMention {
            server: "github".to_owned(),
            uri: "issue://123".to_owned(),
        };
        store.set_resources(&message.id, std::slice::from_ref(&mention));
        assert_eq!(store.resources(&message.id), [mention]);
        // 持たせていない予約（前の版の予約も、列の既定の空の配列）は空。
        assert!(store.resources(&other.id).is_empty());
        assert!(store.resources("no-such").is_empty());
    }

    #[test]
    fn アップデートのあとに続ける予約は遅れて気づいても送る() {
        let store = Scheduled::memory();
        let resume = store
            .add("agent", "続けて", 1_001, By::Update, 1_000)
            .unwrap();
        let wakeup = store.add("agent", "見る", 1_001, By::Agent, 1_000).unwrap();
        // 途中で止まった作業を「続ける」予約も、人が押したものなので遅れても送る。
        let interrupted = store
            .add("agent", "続けて", 1_001, By::Resume, 1_000)
            .unwrap();
        let missed = store.tick(1_001 + LATE_SECS + 1);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].id, wakeup.id);
        assert_eq!(store.get(&resume.id).unwrap().state, State::Sending);
        assert_eq!(store.get(&interrupted.id).unwrap().state, State::Sending);
    }

    #[test]
    fn アップデートのあとに続ける予約は囲みに入れて送り_エージェントは取り消せない() {
        let store = Scheduled::memory();
        let now = 1_000;
        let resume = store
            .add("agent", "続けて", now + 1, By::Update, now)
            .unwrap();
        assert_eq!(store.get(&resume.id).unwrap().by, By::Update);
        assert_eq!(
            resume.prompt(),
            "<tanacode-app-updated>続けて</tanacode-app-updated>"
        );
        let denied = store.call("agent", CANCEL_TOOL, &json!({"id": &resume.id[..8]}), now);
        assert!(denied.is_error);
        assert!(store.get(&resume.id).is_some());
        let listed = store.call("agent", LIST_TOOL, &json!({}), now);
        assert!(listed.content.contains("\"by\":\"app_update\""));
        assert!(store.wakeups("agent").is_empty());
    }

    #[test]
    fn 予約した投稿は時刻が来たら投稿する印を付け_遅れたものは送らずに残す() {
        let store = Scheduled::memory();
        let images = vec!["s-1.png".to_owned()];
        let a = store
            .add_post("c-1", None, "おはよう", &[], 1_000, 500)
            .unwrap();
        let b = store
            .add_post("c-1", Some("root"), "", &images, 2_000, 500)
            .unwrap();
        // 本文も画像も無いもの、過ぎた時刻は断る。
        assert!(store.add_post("c-1", None, "  ", &[], 1_000, 500).is_err());
        assert!(store.add_post("c-1", None, "x", &[], 400, 500).is_err());
        assert_eq!(store.posts(Some("c-1")).len(), 2);
        assert!(store.posts(Some("c-2")).is_empty());
        assert_eq!(store.next_at(|_| true), Some(1_000));
        // 開いていないチャンネル（アーカイブした）の分は、次に見回る時刻に入れない。
        assert_eq!(store.next_at(|_| false), None);
        store.add("agent", "見る", 1_500, By::User, 500).unwrap();
        assert_eq!(store.next_at(|_| false), Some(1_500));
        // 開いていないチャンネルの分は、時刻が来ても待たせる。
        assert!(store.tick_posts(1_010, |_| false).is_empty());
        assert!(store.due_posts().is_empty());
        assert!(store.tick_posts(1_010, |_| true).is_empty());
        assert_eq!(store.due_posts()[0].id, a.id);
        assert!(store.remove_post(&a.id).is_some());
        let missed = store.tick_posts(2_000 + LATE_SECS + 1, |_| true);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].id, b.id);
        // 読み戻すと、スレッドと画像が元のまま。
        let loaded = store.get_post(&b.id).unwrap();
        assert_eq!(loaded.parent.as_deref(), Some("root"));
        assert_eq!(loaded.images, images);
        assert_eq!(loaded.state, State::Missed);
        // 時刻を変えると、もう一度待つ。
        store.reschedule_post(&b.id, 9_000, 3_000).unwrap();
        assert_eq!(store.get_post(&b.id).unwrap().state, State::Waiting);
        store.send_post_now(&b.id);
        assert_eq!(store.due_posts().len(), 1);
        store.wait_post(&b.id);
        assert!(store.due_posts().is_empty());
        assert!(store.reschedule_post(&b.id, 100, 3_000).is_err());
    }

    #[test]
    fn 予約した投稿は開き直すと送る途中のものを待つに戻す() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tanacode.db");
        let db = crate::db::Db::open(&path).unwrap();
        drop(db);
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO channels (id, name, master, created_at, updated_at)
             VALUES ('c-1', 'general', 'a', 0, 0)",
            [],
        )
        .unwrap();
        drop(conn);
        let store = Scheduled::open(&path).unwrap();
        let post = store
            .add_post("c-1", None, "あとで", &[], 1_000, 500)
            .unwrap();
        store.send_post_now(&post.id);
        drop(store);
        let store = Scheduled::open(&path).unwrap();
        assert_eq!(store.get_post(&post.id).unwrap().state, State::Waiting);
    }

    #[test]
    fn 時刻の読み書き() {
        assert_eq!(parse_iso("1970-01-01T09:00:00+09:00"), Some(0));
        assert_eq!(parse_iso("2026-10-15T06:00Z"), Some(1_792_044_000));
        assert_eq!(parse_iso("2026-10-15T15:00:00"), None);
        let now = 1_792_044_000;
        assert_eq!(parse_iso(&local_iso(now)), Some(now));
        let [_, _, (_, tomorrow), (_, monday)] = presets(now);
        assert!(tomorrow > now && tomorrow - now <= 2 * 86_400);
        assert_eq!(local_weekday(monday), 1);
        let later = parse_local("23:59", now).unwrap();
        assert!(later > now && later - now <= 86_400);
        assert!(parse_local("25:00", now).is_none());
    }

    #[test]
    fn 人の予約は書いた人ごとに分けた文を持ち_無ければ分けられない文になる() {
        use crate::judge::UserText;
        let store = Scheduled::memory();
        let message = store.add_due("a", "題 質問", By::User, 1).unwrap();
        assert_eq!(store.parts(&message.id), UserText::Unknown);
        let parts = UserText::split("題 質問", &[crate::judge::TextPart::quote("題 ")]);
        store.set_parts(&message.id, &parts);
        assert_eq!(store.parts(&message.id), parts);
    }
}
