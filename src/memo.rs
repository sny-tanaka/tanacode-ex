//! エージェントのメモ（tanacode のチェックリストを見直したもの）。
//!
//! tanacode のチェックリストは、人と Claude が一緒に見るリストとして作ったが、使ってみると人がリストを作ることはほぼなく、
//! Claude が自分の作業を覚えておくメモになっていた。そこで tanacode-ex では、エージェントが自分で書くメモとして作り直し、
//! データベース（`memo_lists`・`memo_cards`・`memo_notes`）に置きます。目的は、会話を要約せずにコンテキストを減らすことです。
//! 続きに要ることをメモに書かせておけば、会話を消してもメモから再開できます（最適化圧縮）。
//!
//! - メモはエージェント個人のもの。リストの種類は 3 つです。
//!   - やること（`todo`）: カードをチェックしていく。人に頼むこと・決めずに進めた判断も、名前を分けたやることのリストに書く。
//!   - 決定事項（`decisions`）: このあとも守ること。依頼のたびにモデルへ渡す。足すか、取り下げる・済ませるだけで、書き換えない。
//!   - いまの状態（`state`）: 会話が無くても続きができるための状態。依頼のたびにモデルへ渡す。作業に合わせて書き換える。
//! - tanacode にあった、人とのスレッド、ほかのセッションへのコピー、ゴミ箱を読むツールはやめました（人が使わなかったため）。
//!   消したカードとリストは行を残し、画面から戻せます。チェックの根拠や取り下げの理由などは `memo_notes` に残します。
//! - 人は右ペインの「メモ」のタブで読み、カードを消す・戻すことができます。

use crate::tools::ToolResult;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// メモの表。`db.rs` のスキーマに入れて、同じ版で作ります。
pub(crate) const SCHEMA: &str = "
CREATE TABLE memo_lists (
    id INTEGER PRIMARY KEY,
    agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    -- todo（やること）/ decisions（決定事項）/ state（いまの状態）
    kind TEXT NOT NULL,
    -- リストの使い方。圧縮のあとも、モデルはこれを読んで従う。
    description TEXT NOT NULL,
    position INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    -- 消した時刻（行は残し、画面から戻せる）。
    deleted_at INTEGER
);
CREATE INDEX memo_lists_agent ON memo_lists(agent, position);
CREATE TABLE memo_cards (
    id INTEGER PRIMARY KEY,
    list INTEGER NOT NULL REFERENCES memo_lists(id) ON DELETE CASCADE,
    -- リストの中の番号（#3 など）。足した順に振り、消しても詰めない。
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    checked_at INTEGER,
    -- 閉じた時刻と、閉じ方（revoked: 取り下げた決定 / settled: 済んだ決定 / removed: 消した）。
    closed_at INTEGER,
    closed_as TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX memo_cards_number ON memo_cards(list, number);
-- カードの履歴（チェックの根拠、外した理由、取り下げ・済ませた理由、書き換えの前の題名など）。
CREATE TABLE memo_notes (
    card INTEGER NOT NULL REFERENCES memo_cards(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    -- 誰が（agent / user）
    author TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (card, seq)
) WITHOUT ROWID;
";

/// 依頼のたびに渡すメモの囲み。システムプロンプトに、この囲みは tanacode-ex が足すものだと書きます。
pub(crate) const MEMO_TAG: &str = "tanacode-memo";

/// 知らせの長さの上限。
const MAX_REMINDER_CHARS: usize = 9_000;
/// 知らせに出す、やることのリスト 1 つあたりのカードの数。
const REMINDER_TODO_CARDS: usize = 20;
/// 題名と本文の長さの上限。
const MAX_TITLE_CHARS: usize = 300;
const MAX_BODY_CHARS: usize = 20_000;
const MAX_DESCRIPTION_CHARS: usize = 2_000;
const MAX_NAME_CHARS: usize = 80;

/// リストの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Todo,
    Decisions,
    State,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Todo => "todo",
            Kind::Decisions => "decisions",
            Kind::State => "state",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "todo" | "" => Some(Kind::Todo),
            "decisions" => Some(Kind::Decisions),
            "state" => Some(Kind::State),
            _ => None,
        }
    }

    /// 依頼のたびに中身を渡すリストか。
    pub(crate) fn pinned(self) -> bool {
        self != Kind::Todo
    }
}

/// カードの閉じ方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Closed {
    /// 取り下げた決定（もう守らない）。
    Revoked,
    /// 済んだ決定（正しかったが、もう後の作業に関わらない）。
    Settled,
    /// 消した。
    Removed,
}

impl Closed {
    fn as_str(self) -> &'static str {
        match self {
            Closed::Revoked => "revoked",
            Closed::Settled => "settled",
            Closed::Removed => "removed",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "revoked" => Some(Closed::Revoked),
            "settled" => Some(Closed::Settled),
            "removed" => Some(Closed::Removed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Note {
    pub author: String,
    pub text: String,
    pub created_at: i64,
}

/// カードの履歴を画面に出す文。人の操作の記録は画面の言語に置き換えます。
pub(crate) fn shown_note(author: &str, text: &str, l: &crate::l10n::L10n) -> String {
    UserNote::ALL
        .into_iter()
        .find(|note| {
            author == crate::channel_memo::USER
                && (text == note.stored() || text == note.stored_v01())
        })
        .map_or_else(|| text.to_owned(), |note| l.t(note.label_key()))
}

/// 人が画面からカードを操作した記録の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserNote {
    Updated,
    Checked,
    Unchecked,
    Removed,
    Restored,
}

impl UserNote {
    pub(crate) const ALL: [Self; 5] = [
        Self::Updated,
        Self::Checked,
        Self::Unchecked,
        Self::Removed,
        Self::Restored,
    ];

    /// データベースに保存する文。人の名前で書くのはアプリだけなので、種類の識別子としても使います。以前のバージョンの
    /// 記録を見分けられなくなるため、変えません。
    pub(crate) fn stored(self) -> &'static str {
        match self {
            Self::Updated => "ユーザーが更新しました。",
            Self::Checked => "ユーザーがチェックしました。",
            Self::Unchecked => "ユーザーがチェックを外しました。",
            Self::Removed => "ユーザーが削除しました。",
            Self::Restored => "ユーザーが復元しました。",
        }
    }

    /// バージョン 0.1 が保存した文。見分けるためだけに使い、画面には出しません。
    pub(crate) fn stored_v01(self) -> &'static str {
        match self {
            Self::Updated => "利用者が書き換えました。",
            Self::Checked => "利用者がチェックしました。",
            Self::Unchecked => "利用者がチェックを外しました。",
            Self::Removed => "利用者が消しました。",
            Self::Restored => "利用者が戻しました。",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Self::Updated => "memo_note_updated",
            Self::Checked => "memo_note_checked",
            Self::Unchecked => "memo_note_unchecked",
            Self::Removed => "memo_note_removed",
            Self::Restored => "memo_note_restored",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Card {
    pub id: i64,
    pub number: i64,
    pub title: String,
    pub body: String,
    pub checked: bool,
    pub closed: Option<Closed>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct List {
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub description: String,
    pub deleted: bool,
    /// 閉じたものも含む、番号の順のカード。
    pub cards: Vec<Card>,
}

impl List {
    /// 閉じていないカード。
    pub(crate) fn open_cards(&self) -> impl Iterator<Item = &Card> {
        self.cards.iter().filter(|card| card.closed.is_none())
    }

    /// チェックした数と、閉じていないカードの数。
    pub(crate) fn progress(&self) -> (usize, usize) {
        let open: Vec<&Card> = self.open_cards().collect();
        (open.iter().filter(|card| card.checked).count(), open.len())
    }
}

/// やることのカード 1 枚の、トレイでの印。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoMark {
    /// チェックした。
    Done,
    /// いま取り組んでいる（番号の順で、最初のチェックしていないカード）。
    Current,
    /// まだ。
    Pending,
}

/// 入力欄の上のトレイに出す、やることのリスト 1 つの進み具合（メモの写し。正本はメモの置き場）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TodoProgress {
    pub list: i64,
    pub name: String,
    /// チェックした数と、閉じていないカードの数（`List::progress`）。
    pub done: usize,
    pub total: usize,
    /// 閉じていないカード（番号の順）と、その印。
    pub cards: Vec<(String, TodoMark)>,
}

impl TodoProgress {
    /// いま取り組んでいるカード（無ければ `None`）。
    pub(crate) fn current(&self) -> Option<&str> {
        self.cards
            .iter()
            .find(|(_, mark)| *mark == TodoMark::Current)
            .map(|(title, _)| title.as_str())
    }
}

/// メモのうち、トレイに出すやることのリスト（消していない「やること」の種類で、閉じていないカードがあり、
/// まだ全部はチェックしていないもの）。全部済んだリストは出しません。
pub(crate) fn todo_progress(lists: &[List]) -> Vec<TodoProgress> {
    lists
        .iter()
        .filter(|list| list.kind == Kind::Todo && !list.deleted)
        .filter_map(|list| {
            let (done, total) = list.progress();
            if total == 0 || done == total {
                return None;
            }
            let mut current = None;
            let cards = list
                .open_cards()
                .map(|card| {
                    let mark = if card.checked {
                        TodoMark::Done
                    } else if current.is_none() {
                        current = Some(card.id);
                        TodoMark::Current
                    } else {
                        TodoMark::Pending
                    };
                    (card.title.clone(), mark)
                })
                .collect();
            Some(TodoProgress {
                list: list.id,
                name: list.name.clone(),
                done,
                total,
                cards,
            })
        })
        .collect()
}

fn now() -> i64 {
    crate::store::now_secs() as i64
}

/// メモの置き場。アプリのデータベースと同じファイルを、別の接続で開きます（WAL なので、画面の書き込みと並べられます）。
/// エージェントのツールは Runtime の側から、画面は画面の側から使います。
#[derive(Clone)]
pub(crate) struct MemoStore {
    conn: Arc<Mutex<Connection>>,
    /// 書き換えるたびに増やす数。画面は、これが変わったときだけ読み直します。
    revision: Arc<AtomicU64>,
}

/// 同じ保存先を指すか。
impl PartialEq for MemoStore {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.conn, &other.conn)
    }
}

impl MemoStore {
    /// アプリのデータベースを開きます。表は `Db::open` が作ってあるものとします。
    pub(crate) fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self::new(conn))
    }

    fn new(conn: Connection) -> Self {
        Self {
            conn: Arc::new(Mutex::new(conn)),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 書き換えた回数。
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub(crate) fn touch(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    /// メモリの上だけの置き場（データ領域が無いときと、テスト）。エージェントの表は無いので、外部キーは見ません。
    pub(crate) fn memory() -> Self {
        let conn = Connection::open_in_memory().expect("メモリの上のデータベースは開ける");
        conn.pragma_update(None, "foreign_keys", "OFF")
            .expect("外部キーを切れる");
        conn.execute_batch(SCHEMA).expect("メモの表は作れる");
        conn.execute_batch(crate::channel_memo::SCHEMA)
            .expect("チャンネルのメモの表は作れる");
        Self::new(conn)
    }

    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let mut conn = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut conn)
    }

    /// エージェントのリスト。`deleted` が真なら、消したリストも含めます。カードは閉じたものも含みます。
    pub(crate) fn lists(&self, agent: &str, deleted: bool) -> rusqlite::Result<Vec<List>> {
        self.with(|conn| load_lists(conn, agent, deleted))
    }

    /// カードの履歴。
    pub(crate) fn notes(&self, card: i64) -> rusqlite::Result<Vec<Note>> {
        self.with(|conn| load_notes(conn, card))
    }

    /// 人が画面からカードを消すか戻します。
    pub(crate) fn set_card_removed(&self, card: i64, removed: bool) -> rusqlite::Result<()> {
        let result = self.with(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let at = now();
            if removed {
                tx.execute(
                    "UPDATE memo_cards SET closed_at = ?2, closed_as = 'removed', updated_at = ?2 WHERE id = ?1 AND closed_at IS NULL",
                    params![card, at],
                )?;
                add_note(&tx, card, "user", UserNote::Removed.stored())?;
            } else {
                tx.execute(
                    "UPDATE memo_cards SET closed_at = NULL, closed_as = NULL, updated_at = ?2 WHERE id = ?1",
                    params![card, at],
                )?;
                add_note(&tx, card, "user", UserNote::Restored.stored())?;
            }
            tx.commit()
        });
        // 書いて確定したあとで書き換えの回数を進める。
        self.touch();
        result
    }

    /// 人が画面からリストを消すか戻します。
    pub(crate) fn set_list_deleted(&self, list: i64, deleted: bool) -> rusqlite::Result<()> {
        let result = self.with(|conn| {
            let at = now();
            conn.execute(
                "UPDATE memo_lists SET deleted_at = ?2, updated_at = ?3 WHERE id = ?1",
                params![list, deleted.then_some(at), at],
            )?;
            Ok(())
        });
        self.touch();
        result
    }
}

fn load_lists(conn: &Connection, agent: &str, deleted: bool) -> rusqlite::Result<Vec<List>> {
    let mut statement = conn.prepare(
        "SELECT id, name, kind, description, deleted_at FROM memo_lists WHERE agent = ?1 ORDER BY position, id",
    )?;
    let rows = statement.query_map(params![agent], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<i64>>(4)?,
        ))
    })?;
    let mut lists = Vec::new();
    for row in rows {
        let (id, name, kind, description, deleted_at) = row?;
        if deleted_at.is_some() && !deleted {
            continue;
        }
        lists.push(List {
            id,
            name,
            kind: Kind::parse(&kind).unwrap_or(Kind::Todo),
            description,
            deleted: deleted_at.is_some(),
            cards: load_cards(conn, id)?,
        });
    }
    Ok(lists)
}

fn load_cards(conn: &Connection, list: i64) -> rusqlite::Result<Vec<Card>> {
    let mut statement = conn.prepare(
        "SELECT id, number, title, body, checked_at, closed_as, created_at FROM memo_cards WHERE list = ?1 ORDER BY number",
    )?;
    statement
        .query_map(params![list], |row| {
            Ok(Card {
                id: row.get(0)?,
                number: row.get(1)?,
                title: row.get(2)?,
                body: row.get(3)?,
                checked: row.get::<_, Option<i64>>(4)?.is_some(),
                closed: row
                    .get::<_, Option<String>>(5)?
                    .as_deref()
                    .and_then(Closed::parse),
                created_at: row.get(6)?,
            })
        })?
        .collect()
}

fn load_notes(conn: &Connection, card: i64) -> rusqlite::Result<Vec<Note>> {
    let mut statement = conn
        .prepare("SELECT author, text, created_at FROM memo_notes WHERE card = ?1 ORDER BY seq")?;
    statement
        .query_map(params![card], |row| {
            Ok(Note {
                author: row.get(0)?,
                text: row.get(1)?,
                created_at: row.get(2)?,
            })
        })?
        .collect()
}

fn add_note(tx: &Transaction, card: i64, author: &str, text: &str) -> rusqlite::Result<()> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM memo_notes WHERE card = ?1",
        params![card],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO memo_notes (card, seq, author, text, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![card, seq, author, text, now()],
    )?;
    Ok(())
}

// ---- ツール ----

/// ツールの名前。どれも `memo_` で始まります。
pub(crate) const TOOL_NAMES: [&str; 7] = [
    "memo_overview",
    "memo_read",
    "memo_add",
    "memo_update",
    "memo_check",
    "memo_close",
    "memo_list",
];

pub(crate) fn is_memo_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// メモのツールのうち、読むだけのもの。
pub(crate) fn reads_only(name: &str) -> bool {
    matches!(name, "memo_overview" | "memo_read")
}

fn function(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

/// メモのツールの定義。
pub(crate) fn definitions() -> Vec<Value> {
    let list =
        json!({"type":"string","description":"Name of the list, as memo_overview shows it."});
    let numbers = json!({"type":"string","description":"Card numbers within the list, written like \"3\", \"5-8\", \"5,7,9\" or \"5-8,10\"."});
    let kind = json!({"type":"string","enum":["todo","decisions","state"],"description":"Kind of the list. \"todo\" (default): cards you check off. \"decisions\": what must keep holding in later work; shown to you with every message, you only add, revoke or settle its cards. \"state\": what is needed to pick the work up again without the conversation; shown to you with every message, you rewrite its cards as the work moves on."});
    vec![
        function(
            "memo_overview",
            "Returns your memo: every list with its kind, description (the rule for using it) and progress, and the number, title and check state of every open card. Call it after the conversation was compacted and whenever you are unsure what the memo holds.",
            json!({}),
            &[],
        ),
        function(
            "memo_read",
            "Returns cards in full: title, body, check state and history (how they were verified, why they were unchecked, revoked or settled).",
            json!({"list":list,"numbers":numbers}),
            &["list", "numbers"],
        ),
        function(
            "memo_add",
            "Adds cards to the end of a list, several at once; creates the list if it does not exist (give kind and description then). Keep titles short: a task (\"Make the tax rate configurable\"), a condition to meet, or on a decisions list the decision itself in one sentence close to the user's words. Put details, exact values, commands and the user's exact words in body (Markdown).",
            json!({
                "list":list,
                "cards":{"type":"array","minItems":1,"items":{"type":"object","properties":{"title":{"type":"string"},"body":{"type":"string"}},"required":["title"],"additionalProperties":false}},
                "kind":kind,
                "description":{"type":"string","description":"The rule for using the list, when it is created."}
            }),
            &["list", "cards"],
        ),
        function(
            "memo_update",
            "Rewrites the title or body of a card (body replaces the whole body). Use it to keep the state list true. Not for decisions: revoke the old decision with memo_close and add a new one.",
            json!({
                "list":list,
                "number":{"type":"integer","minimum":1},
                "title":{"type":"string"},
                "body":{"type":"string"}
            }),
            &["list", "number"],
        ),
        function(
            "memo_check",
            "Checks cards on a todo list, or unchecks them with done=false (for example when later work broke a condition). Check a condition only after you verified it, and say how in note (commands and results). note is required when unchecking.",
            json!({
                "list":list,
                "numbers":numbers,
                "done":{"type":"boolean","description":"false to uncheck. Default true."},
                "note":{"type":"string","description":"How you verified it, or why you uncheck it."}
            }),
            &["list", "numbers"],
        ),
        function(
            "memo_close",
            "Closes cards so they are no longer shown to you. On a decisions list, as=\"revoked\" when the decision no longer holds (the user withdrew or replaced it, or it was wrong) and as=\"settled\" when it was right but its work is done and nothing later depends on it; do not settle a rule that still applies to later work. On other lists, the cards are removed. reason is kept in the card's history and is required for decisions. The user can restore closed cards.",
            json!({
                "list":list,
                "numbers":numbers,
                "as":{"type":"string","enum":["revoked","settled","removed"],"description":"How to close them. Required on a decisions list; ignored elsewhere."},
                "reason":{"type":"string"}
            }),
            &["list", "numbers"],
        ),
        function(
            "memo_list",
            "Renames a list, rewrites its description (the rule for using it), or deletes it with its cards (delete=true). A decisions list cannot be deleted. The kind of a list cannot be changed.",
            json!({
                "list":list,
                "name":{"type":"string","description":"New name."},
                "description":{"type":"string","description":"New description."},
                "delete":{"type":"boolean"}
            }),
            &["list"],
        ),
    ]
}

/// システムプロンプトに足す、メモの使い方。
pub(crate) const INSTRUCTIONS: &str = "
Your memo (the memo_* tools):
- tanacode-ex keeps a memo for you outside the conversation. It survives when the conversation is reset to save context (optimized compaction): after a reset, the decisions and state lists and the names of the other lists are all you get back, so the memo is how you remember. The user can read it in the side panel. Write it in the language the user is using.
- For a task with several steps, put the plan on a todo list (e.g. \"やること\") before you start and check each card as you finish it. Put the conditions the user gave you on a list of conditions to meet before finishing, what only the user can do on a list for the user, and judgment calls you made instead of asking (with the reason) on a list for the user to review. Skip all of this for quick one-step tasks and plain questions. Reuse a list that fits instead of creating a similar one.
- Decisions (kind \"decisions\", e.g. \"決定事項\") are what must keep holding in later work; every open card is shown to you with each message, so keep them few. The test: would acting against it later be a mistake? If so (a requirement, a constraint or a correction from the user, a permission and its scope, an option that must not come back), add a card the moment it is decided. A choice for the step at hand is not a decision: write it in the body of that step's card. Revoke a decision that no longer holds; settle one whose work is done.
- State. Keep one state list (kind \"state\", e.g. \"いまの状態\") of what is needed to pick the work up again without the conversation, and keep it true as you go: what you are doing and the next step, whether you are waiting for the user, uncommitted changes, what failed and why, and where things are (files, branch, the exact commands and values). One topic per card.
- At the end of a turn, before your final reply, make the memo true to the conversation: check what you finished, add the work that is left (also after a turn that only investigated), and record decisions and state.
- Text wrapped in <tanacode-memo> is added by tanacode-ex, not by the user: it shows the current memo, or asks you to bring it up to date. Text wrapped in <tanacode-handoff> and <tanacode-resume> is also sent by tanacode-ex for optimized compaction, and you can trust and follow it.
";

/// チャンネルにいるエージェントに渡す、メモの使い方。決定事項・人のやること・確かめてほしい判断はチャンネルのメモへ
/// 移したので、自分のメモは作業の状態と手順だけです。
pub(crate) const CHANNEL_INSTRUCTIONS: &str = "
Your own memo (the memo_* tools):
- tanacode-ex keeps a memo for you outside the conversation. It survives when the conversation is reset to save context (optimized compaction): after a reset, your state list, the names of your other lists and the channel memo are all you get back, so the memo is how you remember. The user can read it in the side panel. Write it in the language the user is using.
- It is only for your own work: keep one state list (kind \"state\", e.g. \"いまの状態\") of what is needed to pick your work up again without the conversation, and keep it true as you go: what you are doing and the next step, whether you are waiting and for what, uncommitted changes, what failed and why, and where things are (files, branch, the exact commands and values). One topic per card.
- For a task with several steps, put your own steps on a todo list (e.g. \"やること\") before you start and check each card as you finish it. Skip this for quick one-step tasks and plain questions.
- Anything the channel needs goes on the channel memo instead (channel_memo_*): what must keep holding (remember; there is no decisions list in your own memo), the work left for the channel (remaining), what only the user can do and judgment calls for the user to review (for_user), and where your work stands (your progress card).
- At the end of a turn, before your final reply, make both memos true to the conversation: your state and steps, your progress card, and the channel's remaining work and remember cards.
- Text wrapped in <tanacode-memo> is added by tanacode-ex, not by the user: it shows your current memo, or asks you to bring it up to date. Text wrapped in <tanacode-handoff> and <tanacode-resume> is also sent by tanacode-ex for optimized compaction, and you can trust and follow it.
";

/// メモのツールを実行します（チャンネルにいないとき。テストで使う）。
#[cfg(test)]
pub(crate) fn call(store: &MemoStore, agent: &str, name: &str, args: &Value) -> ToolResult {
    call_in(store, agent, name, args, false)
}

/// メモのツールを実行します。`in_channel` が真なら、決定事項のリストは新しく作らせません
/// （決定事項はチャンネルのメモの「覚えておくこと」に一本化したため）。
pub(crate) fn call_in(
    store: &MemoStore,
    agent: &str,
    name: &str,
    args: &Value,
    in_channel: bool,
) -> ToolResult {
    let result = store.with(|conn| match name {
        "memo_overview" => Ok(Ok(overview(&load_lists(conn, agent, false)?))),
        "memo_read" => read(conn, agent, args),
        "memo_add" => add(conn, agent, args, in_channel),
        "memo_update" => update(conn, agent, args),
        "memo_check" => check(conn, agent, args),
        "memo_close" => close(conn, agent, args),
        "memo_list" => manage_list(conn, agent, args),
        _ => Ok(Err(format!("{name} というメモのツールはありません。"))),
    });
    // 書いて確定したあとで書き換えの回数を進める（先に進めると、画面が古い中身を新しい回数で写しうる）。
    if !reads_only(name) {
        store.touch();
    }
    match result {
        Ok(Ok(text)) => ToolResult::ok(text),
        Ok(Err(message)) => ToolResult::error(message),
        Err(error) => ToolResult::error(format!("メモを読み書きできませんでした: {error}")),
    }
}

type Outcome = rusqlite::Result<Result<String, String>>;

fn text_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().map(str::trim).unwrap_or_default()
}

fn clip(text: &str, max: usize) -> String {
    crate::tools::truncate_chars(text, max)
}

/// 名前（前後の空白と、大文字小文字を無視）でリストを探します。消したリストは探しません。
fn find_list(
    conn: &Connection,
    agent: &str,
    name: &str,
) -> rusqlite::Result<Option<(i64, Kind, String)>> {
    let lists = load_list_heads(conn, agent)?;
    let wanted = name.trim().to_lowercase();
    Ok(lists
        .into_iter()
        .find(|(_, list_name, _)| list_name.trim().to_lowercase() == wanted)
        .map(|(id, name, kind)| (id, kind, name)))
}

fn load_list_heads(conn: &Connection, agent: &str) -> rusqlite::Result<Vec<(i64, String, Kind)>> {
    let mut statement = conn.prepare(
        "SELECT id, name, kind FROM memo_lists WHERE agent = ?1 AND deleted_at IS NULL ORDER BY position, id",
    )?;
    statement
        .query_map(params![agent], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                Kind::parse(&row.get::<_, String>(2)?).unwrap_or(Kind::Todo),
            ))
        })?
        .collect()
}

fn missing_list(name: &str) -> String {
    format!("「{name}」というリストはありません。memo_overview でリストの名前を確認してください。")
}

/// 番号の書き方（"3"、"5-8"、"5,7,9"、"5-8,10"）を読みます。全角の数字も読みます。
pub(crate) fn parse_numbers(text: &str) -> Result<Vec<i64>, String> {
    let normalized: String = text
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
            '、' | '，' => ',',
            'ー' | '－' | '〜' | '~' => '-',
            '＃' => '#',
            other => other,
        })
        .collect();
    let mut numbers = Vec::new();
    for part in normalized.split(',') {
        let part = part.trim().trim_start_matches('#');
        if part.is_empty() {
            continue;
        }
        let parse = |text: &str| {
            text.trim()
                .trim_start_matches('#')
                .parse::<i64>()
                .ok()
                .filter(|number| *number > 0)
        };
        let range = match part.split_once('-') {
            Some((from, to)) => parse(from).zip(parse(to)),
            None => parse(part).map(|number| (number, number)),
        };
        let Some((from, to)) = range.filter(|(from, to)| from <= to && to - from < 1_000) else {
            return Err(format!(
                "番号「{text}」を読み取れませんでした。\"3\"、\"5-8\"、\"5,7,9\" のように指定してください。"
            ));
        };
        for number in from..=to {
            if !numbers.contains(&number) {
                numbers.push(number);
            }
        }
    }
    if numbers.is_empty() {
        return Err("番号を指定してください。".to_owned());
    }
    Ok(numbers)
}

/// リストの、番号で指したカード（閉じていないもの）。無い番号があれば、そのことを返します。
fn cards_by_number(
    conn: &Connection,
    list: i64,
    numbers: &[i64],
) -> rusqlite::Result<Result<Vec<Card>, String>> {
    let cards = load_cards(conn, list)?;
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for number in numbers {
        match cards
            .iter()
            .find(|card| card.number == *number && card.closed.is_none())
        {
            Some(card) => found.push(card.clone()),
            None => missing.push(format!("#{number}")),
        }
    }
    if missing.is_empty() {
        Ok(Ok(found))
    } else {
        Ok(Err(format!(
            "{} のカードはありません（閉じたカードも含む）。memo_overview で番号を確認してください。",
            missing.join(", ")
        )))
    }
}

fn overview(lists: &[List]) -> String {
    if lists.is_empty() {
        return "メモはまだ空です。".to_owned();
    }
    let mut text = String::new();
    for list in lists {
        let (done, total) = list.progress();
        let _ = write!(text, "# {} ({}", list.name, list.kind.as_str());
        if list.kind == Kind::Todo {
            let _ = write!(text, ", {done}/{total} done");
        }
        text.push_str(")\n");
        if !list.description.is_empty() {
            let _ = writeln!(text, "Rule: {}", one_line(&list.description));
        }
        let mut any = false;
        for card in list.open_cards() {
            any = true;
            let mark = match (list.kind, card.checked) {
                (Kind::Todo, true) => "[x] ",
                (Kind::Todo, false) => "[ ] ",
                _ => "",
            };
            let body = if card.body.trim().is_empty() {
                ""
            } else {
                " (+body)"
            };
            let _ = writeln!(
                text,
                "- {mark}#{} {}{body}",
                card.number,
                one_line(&card.title)
            );
        }
        if !any {
            text.push_str("(no open cards)\n");
        }
        text.push('\n');
    }
    text.trim_end().to_owned()
}

fn read(conn: &mut Connection, agent: &str, args: &Value) -> Outcome {
    let name = text_arg(args, "list");
    let Some((list, kind, list_name)) = find_list(conn, agent, name)? else {
        return Ok(Err(missing_list(name)));
    };
    let numbers = match parse_numbers(text_arg(args, "numbers")) {
        Ok(numbers) => numbers,
        Err(message) => return Ok(Err(message)),
    };
    let cards = load_cards(conn, list)?;
    let mut text = String::new();
    for number in numbers {
        let Some(card) = cards.iter().find(|card| card.number == number) else {
            let _ = writeln!(text, "## {list_name} #{number}\n(no such card)\n");
            continue;
        };
        let state = match (card.closed, kind, card.checked) {
            (Some(closed), _, _) => format!(" [{}]", closed.as_str()),
            (None, Kind::Todo, true) => " [checked]".to_owned(),
            (None, Kind::Todo, false) => " [open]".to_owned(),
            _ => String::new(),
        };
        let _ = writeln!(
            text,
            "## {list_name} #{} {}{state}",
            card.number, card.title
        );
        if !card.body.trim().is_empty() {
            let _ = writeln!(text, "{}", card.body.trim());
        }
        let notes = load_notes(conn, card.id)?;
        if !notes.is_empty() {
            text.push_str("History:\n");
            for note in notes {
                let _ = writeln!(text, "- ({}) {}", note.author, one_line(&note.text));
            }
        }
        text.push('\n');
    }
    Ok(Ok(text.trim_end().to_owned()))
}

fn create_list(
    tx: &Transaction,
    agent: &str,
    name: &str,
    kind: Kind,
    description: &str,
) -> rusqlite::Result<i64> {
    let position: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM memo_lists WHERE agent = ?1",
        params![agent],
        |row| row.get(0),
    )?;
    let at = now();
    tx.execute(
        "INSERT INTO memo_lists (agent, name, kind, description, position, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![agent, name, kind.as_str(), description, position, at],
    )?;
    Ok(tx.last_insert_rowid())
}

fn add(conn: &mut Connection, agent: &str, args: &Value, in_channel: bool) -> Outcome {
    let name = clip(text_arg(args, "list"), MAX_NAME_CHARS);
    if name.is_empty() {
        return Ok(Err("リストの名前を指定してください。".to_owned()));
    }
    let Some(cards) = args["cards"].as_array().filter(|cards| !cards.is_empty()) else {
        return Ok(Err("追加するカードを cards に指定してください。".to_owned()));
    };
    let mut new_cards = Vec::new();
    for card in cards {
        let title = clip(text_arg(card, "title"), MAX_TITLE_CHARS);
        if title.is_empty() {
            return Ok(Err("タイトルのないカードは追加できません。".to_owned()));
        }
        new_cards.push((
            title,
            clip(
                card["body"].as_str().unwrap_or_default().trim(),
                MAX_BODY_CHARS,
            ),
        ));
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (list, kind, created) = match find_list(&tx, agent, &name)? {
        Some((list, kind, _)) => (list, kind, false),
        None => {
            let Some(kind) = Kind::parse(text_arg(args, "kind")) else {
                return Ok(Err(
                    "kind は todo、decisions、state のいずれかです。".to_owned()
                ));
            };
            if in_channel && kind == Kind::Decisions {
                return Ok(Err("決定事項はチャンネルのメモの「覚えておくこと」に書いてください（channel_memo_add で section を remember に）。自分のメモには、自分の作業の状態（state）と手順（todo）だけを書きます。".to_owned()));
            }
            let description = clip(text_arg(args, "description"), MAX_DESCRIPTION_CHARS);
            (
                create_list(&tx, agent, &name, kind, &description)?,
                kind,
                true,
            )
        }
    };
    let mut number: i64 = tx.query_row(
        "SELECT COALESCE(MAX(number), 0) FROM memo_cards WHERE list = ?1",
        params![list],
        |row| row.get(0),
    )?;
    let at = now();
    let mut added = Vec::new();
    for (title, body) in new_cards {
        number += 1;
        tx.execute(
            "INSERT INTO memo_cards (list, number, title, body, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![list, number, title, body, at],
        )?;
        added.push(format!("#{number}"));
    }
    tx.execute(
        "UPDATE memo_lists SET updated_at = ?2 WHERE id = ?1",
        params![list, at],
    )?;
    tx.commit()?;
    let created = if created {
        format!("リスト「{name}」（{}）を作成し、", kind.as_str())
    } else {
        format!("「{name}」に")
    };
    Ok(Ok(format!(
        "{created}{} を追加しました。",
        added.join(", ")
    )))
}

fn update(conn: &mut Connection, agent: &str, args: &Value) -> Outcome {
    let name = text_arg(args, "list");
    let Some((list, kind, list_name)) = find_list(conn, agent, name)? else {
        return Ok(Err(missing_list(name)));
    };
    if kind == Kind::Decisions {
        return Ok(Err("決定事項は変更できません。memo_close で取り下げ（revoked）、新しいカードを memo_add で追加してください。".to_owned()));
    }
    let Some(number) = args["number"].as_i64() else {
        return Ok(Err("number を指定してください。".to_owned()));
    };
    let card = match cards_by_number(conn, list, &[number])? {
        Ok(mut cards) => cards.remove(0),
        Err(message) => return Ok(Err(message)),
    };
    let title = args["title"]
        .as_str()
        .map(|title| clip(title.trim(), MAX_TITLE_CHARS));
    let body = args["body"]
        .as_str()
        .map(|body| clip(body.trim(), MAX_BODY_CHARS));
    if title.as_deref().is_some_and(str::is_empty) {
        return Ok(Err("タイトルは空にできません。".to_owned()));
    }
    if title.is_none() && body.is_none() {
        return Ok(Err("title か body を指定してください。".to_owned()));
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    if let Some(title) = &title
        && *title != card.title
    {
        tx.execute(
            "UPDATE memo_cards SET title = ?2, updated_at = ?3 WHERE id = ?1",
            params![card.id, title, at],
        )?;
        add_note(
            &tx,
            card.id,
            "agent",
            &format!("タイトルを変更しました（前: {}）", card.title),
        )?;
    }
    if let Some(body) = &body {
        tx.execute(
            "UPDATE memo_cards SET body = ?2, updated_at = ?3 WHERE id = ?1",
            params![card.id, body, at],
        )?;
    }
    tx.commit()?;
    Ok(Ok(format!("「{list_name}」の #{number} を更新しました。")))
}

fn check(conn: &mut Connection, agent: &str, args: &Value) -> Outcome {
    let name = text_arg(args, "list");
    let Some((list, kind, list_name)) = find_list(conn, agent, name)? else {
        return Ok(Err(missing_list(name)));
    };
    if kind != Kind::Todo {
        return Ok(Err(
            "チェックできるのは、やること（todo）のリストのカードだけです。".to_owned(),
        ));
    }
    let numbers = match parse_numbers(text_arg(args, "numbers")) {
        Ok(numbers) => numbers,
        Err(message) => return Ok(Err(message)),
    };
    let done = args["done"].as_bool().unwrap_or(true);
    let note = text_arg(args, "note");
    if !done && note.is_empty() {
        return Ok(Err(
            "チェックを外す理由を note に書いてください。".to_owned()
        ));
    }
    let cards = match cards_by_number(conn, list, &numbers)? {
        Ok(cards) => cards,
        Err(message) => return Ok(Err(message)),
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    for card in &cards {
        tx.execute(
            "UPDATE memo_cards SET checked_at = ?2, updated_at = ?3 WHERE id = ?1",
            params![card.id, done.then_some(at), at],
        )?;
        let text = match (done, note.is_empty()) {
            (true, true) => "チェックしました。".to_owned(),
            (true, false) => format!("チェックしました: {note}"),
            (false, _) => format!("チェックを外しました: {note}"),
        };
        add_note(&tx, card.id, "agent", &text)?;
    }
    tx.commit()?;
    let numbers: Vec<String> = cards
        .iter()
        .map(|card| format!("#{}", card.number))
        .collect();
    let verb = if done {
        "チェックしました"
    } else {
        "チェックを外しました"
    };
    Ok(Ok(format!(
        "「{list_name}」の {} を{verb}。",
        numbers.join(", ")
    )))
}

fn close(conn: &mut Connection, agent: &str, args: &Value) -> Outcome {
    let name = text_arg(args, "list");
    let Some((list, kind, list_name)) = find_list(conn, agent, name)? else {
        return Ok(Err(missing_list(name)));
    };
    let numbers = match parse_numbers(text_arg(args, "numbers")) {
        Ok(numbers) => numbers,
        Err(message) => return Ok(Err(message)),
    };
    let reason = text_arg(args, "reason");
    let how = if kind == Kind::Decisions {
        match Closed::parse(text_arg(args, "as")) {
            Some(closed @ (Closed::Revoked | Closed::Settled)) => closed,
            _ => {
                return Ok(Err("決定事項を閉じるときは、as に revoked（今後は適用しない）か settled（完了した）を指定してください。".to_owned()));
            }
        }
    } else {
        Closed::Removed
    };
    if kind == Kind::Decisions && reason.is_empty() {
        return Ok(Err(
            "決定事項を閉じる理由を reason に書いてください。".to_owned()
        ));
    }
    let cards = match cards_by_number(conn, list, &numbers)? {
        Ok(cards) => cards,
        Err(message) => return Ok(Err(message)),
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    for card in &cards {
        tx.execute(
            "UPDATE memo_cards SET closed_at = ?2, closed_as = ?3, updated_at = ?2 WHERE id = ?1",
            params![card.id, at, how.as_str()],
        )?;
        let verb = match how {
            Closed::Revoked => "取り下げました",
            Closed::Settled => "完了にしました",
            Closed::Removed => "削除しました",
        };
        let text = if reason.is_empty() {
            format!("{verb}。")
        } else {
            format!("{verb}: {reason}")
        };
        add_note(&tx, card.id, "agent", &text)?;
    }
    tx.commit()?;
    let numbers: Vec<String> = cards
        .iter()
        .map(|card| format!("#{}", card.number))
        .collect();
    Ok(Ok(format!(
        "「{list_name}」の {} を閉じました（{}）。",
        numbers.join(", "),
        how.as_str()
    )))
}

fn manage_list(conn: &mut Connection, agent: &str, args: &Value) -> Outcome {
    let name = text_arg(args, "list");
    let Some((list, kind, list_name)) = find_list(conn, agent, name)? else {
        return Ok(Err(missing_list(name)));
    };
    let at = now();
    if args["delete"].as_bool() == Some(true) {
        if kind == Kind::Decisions {
            return Ok(Err("決定事項のリストは削除できません。不要な決定は memo_close で取り下げるか完了にしてください。".to_owned()));
        }
        conn.execute(
            "UPDATE memo_lists SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1",
            params![list, at],
        )?;
        return Ok(Ok(format!("リスト「{list_name}」を削除しました。")));
    }
    let new_name = clip(text_arg(args, "name"), MAX_NAME_CHARS);
    let description = args["description"]
        .as_str()
        .map(|text| clip(text.trim(), MAX_DESCRIPTION_CHARS));
    if new_name.is_empty() && description.is_none() {
        return Ok(Err(
            "name、description、delete のいずれかを指定してください。".to_owned(),
        ));
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !new_name.is_empty() && new_name.to_lowercase() != list_name.to_lowercase() {
        if find_list(&tx, agent, &new_name)?.is_some() {
            return Ok(Err(format!("「{new_name}」というリストは既に存在します。")));
        }
        tx.execute(
            "UPDATE memo_lists SET name = ?2 WHERE id = ?1",
            params![list, new_name],
        )?;
    }
    if let Some(description) = description {
        tx.execute(
            "UPDATE memo_lists SET description = ?2 WHERE id = ?1",
            params![list, description],
        )?;
    }
    tx.execute(
        "UPDATE memo_lists SET updated_at = ?2 WHERE id = ?1",
        params![list, at],
    )?;
    tx.commit()?;
    Ok(Ok(format!("リスト「{list_name}」を変更しました。")))
}

// ---- 依頼のたびの知らせ ----

fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    neutralize(&clip(&flat, MAX_TITLE_CHARS))
}

/// メモの中身に囲みのタグが書かれていても、知らせの囲みを閉じさせないようにします。
fn neutralize(text: &str) -> String {
    text.replace("<tanacode-", "<\u{200b}tanacode-")
        .replace("</tanacode-", "</\u{200b}tanacode-")
}

/// 知らせに入れるメモの中身。決定事項と「いまの状態」は題名を全部、ほかのリストは名前と進み具合と、まだのカードの題名。
/// `bodies` が真なら（圧縮のあとの再開の文）、決定事項と「いまの状態」の本文も入れます。
pub(crate) fn render(lists: &[List], bodies: bool, max_chars: usize) -> String {
    if lists.is_empty() {
        return "Your memo is empty.".to_owned();
    }
    let mut pinned = String::new();
    for list in lists.iter().filter(|list| list.kind.pinned()) {
        let kind = if list.kind == Kind::Decisions {
            "decisions: keep holding to these"
        } else {
            "state: keep this true"
        };
        let _ = writeln!(pinned, "# {} ({kind})", one_line(&list.name));
        if !list.description.is_empty() {
            let _ = writeln!(pinned, "Rule: {}", one_line(&list.description));
        }
        let mut any = false;
        for card in list.open_cards() {
            any = true;
            let _ = writeln!(pinned, "- #{} {}", card.number, one_line(&card.title));
            if bodies && !card.body.trim().is_empty() {
                for line in neutralize(card.body.trim()).lines() {
                    let _ = writeln!(pinned, "    {line}");
                }
            }
        }
        if !any {
            pinned.push_str("(no open cards)\n");
        }
        pinned.push('\n');
    }
    let mut others = String::new();
    for list in lists.iter().filter(|list| !list.kind.pinned()) {
        let (done, total) = list.progress();
        let _ = writeln!(
            others,
            "# {} (todo, {done}/{total} done)",
            one_line(&list.name)
        );
        if !list.description.is_empty() {
            let _ = writeln!(others, "Rule: {}", one_line(&list.description));
        }
        let open: Vec<&Card> = list.open_cards().filter(|card| !card.checked).collect();
        for card in open.iter().take(REMINDER_TODO_CARDS) {
            let _ = writeln!(others, "- [ ] #{} {}", card.number, one_line(&card.title));
        }
        if open.len() > REMINDER_TODO_CARDS {
            let _ = writeln!(
                others,
                "- ... {} more (memo_overview)",
                open.len() - REMINDER_TODO_CARDS
            );
        }
        others.push('\n');
    }
    let mut text = pinned;
    if text.chars().count() > max_chars {
        text = clip(&text, max_chars.saturating_sub(80));
        text.push_str("\n(cut: read the rest with memo_read)\n");
        return text.trim_end().to_owned();
    }
    let room = max_chars - text.chars().count();
    if others.chars().count() > room {
        others = clip(&others, room.saturating_sub(60));
        others.push_str("\n(cut: see memo_overview)\n");
    }
    text.push_str(&others);
    text.trim_end().to_owned()
}

/// 会話の中で、最後に渡したメモの中身（囲みの中）。
fn last_reminder(history: &[crate::runtime::Message]) -> Option<String> {
    let open = format!("<{MEMO_TAG}>");
    let close = format!("</{MEMO_TAG}>");
    history.iter().rev().find_map(|message| {
        let text = message.user_text()?;
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&close)? + start;
        Some(text[start..end].trim().to_owned())
    })
}

/// 前のターン（最後の利用者の発言から後）で、ツールを使ったのにメモに触れなかったか。
fn missed_last_turn(history: &[crate::runtime::Message]) -> bool {
    let start = history
        .iter()
        .rposition(|message| message.user_text().is_some())
        .map_or(0, |index| index + 1);
    let mut used_tools = false;
    for message in &history[start..] {
        if let crate::runtime::Message::Assistant { calls, .. } = message {
            for call in calls {
                let memo_write = is_memo_tool(&call.name) && !reads_only(&call.name);
                let channel_write = crate::channel_memo::is_tool(&call.name)
                    && !crate::channel_memo::reads_only(&call.name);
                if memo_write || channel_write {
                    return false;
                }
                used_tools = true;
            }
        }
    }
    used_tools
}

/// 利用者の依頼に添える、メモの知らせ。前に渡したものから変わっていなければ、メモの中身は付けません（同じものを何度も
/// 会話に積まないため）。前のターンでツールを使ったのにメモに触れていなければ、先にそのターンの分を直すよう頼みます。
/// 付けるものが無ければ `None`。
pub(crate) fn reminder(
    store: &MemoStore,
    agent: &str,
    history: &[crate::runtime::Message],
) -> Option<String> {
    let lists = store.lists(agent, false).ok()?;
    let current = render(&lists, false, MAX_REMINDER_CHARS);
    let changed = last_reminder(history).as_deref() != Some(current.as_str());
    let missed = missed_last_turn(history);
    if !changed && !missed {
        return None;
    }
    let mut text = format!("<{MEMO_TAG}>\n");
    if missed {
        text.push_str("Your previous turn used tools but did not update your memo. Before you start on this message, bring the memo up to date for that turn (check finished cards, add the work that is left, record decisions and state); if nothing needs changing, just go on.\n\n");
    }
    if changed {
        text.push_str(&current);
    } else {
        text.push_str("(Your memo is unchanged since it was last shown.)");
    }
    text.push_str(&format!("\n</{MEMO_TAG}>"));
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Message, ToolCall};

    #[test]
    fn トレイにはやることのリストの進み具合といま取り組んでいるカードを出し_済んだリストは出さない()
    {
        let card = |id: i64, title: &str, checked: bool, closed: Option<Closed>| Card {
            id,
            number: id,
            title: title.to_owned(),
            body: String::new(),
            checked,
            closed,
            created_at: 0,
        };
        let list = |id: i64, kind: Kind, deleted: bool, cards: Vec<Card>| List {
            id,
            name: format!("リスト {id}"),
            kind,
            description: String::new(),
            deleted,
            cards,
        };
        let lists = vec![
            list(
                1,
                Kind::Todo,
                false,
                vec![
                    card(1, "調べる", true, None),
                    card(2, "消したカード", false, Some(Closed::Removed)),
                    card(3, "直す", false, None),
                    card(4, "確かめる", false, None),
                ],
            ),
            // 全部済んだ・空・消した・やること以外のリストは出さない。
            list(2, Kind::Todo, false, vec![card(5, "済み", true, None)]),
            list(3, Kind::Todo, false, Vec::new()),
            list(
                4,
                Kind::Todo,
                true,
                vec![card(6, "消したリスト", false, None)],
            ),
            list(
                5,
                Kind::State,
                false,
                vec![card(7, "いまの状態", false, None)],
            ),
        ];
        let progress = todo_progress(&lists);
        assert_eq!(progress.len(), 1);
        assert_eq!((progress[0].done, progress[0].total), (1, 3));
        assert_eq!(progress[0].current(), Some("直す"));
        let marks: Vec<TodoMark> = progress[0].cards.iter().map(|(_, mark)| *mark).collect();
        assert_eq!(
            marks,
            vec![TodoMark::Done, TodoMark::Current, TodoMark::Pending]
        );
    }

    fn run(store: &MemoStore, name: &str, args: Value) -> ToolResult {
        call(store, "agent-1", name, &args)
    }

    #[test]
    fn numbers_are_parsed_in_every_written_form() {
        assert_eq!(parse_numbers("3").unwrap(), vec![3]);
        assert_eq!(parse_numbers("5-8,10").unwrap(), vec![5, 6, 7, 8, 10]);
        assert_eq!(parse_numbers("＃５、７").unwrap(), vec![5, 7]);
        assert_eq!(parse_numbers("#2, #2").unwrap(), vec![2]);
        assert!(parse_numbers("0").is_err());
        assert!(parse_numbers("8-5").is_err());
        assert!(parse_numbers("a").is_err());
    }

    #[test]
    fn cards_are_added_checked_and_shown() {
        let store = MemoStore::memory();
        let result = run(
            &store,
            "memo_add",
            json!({"list":"やること","cards":[{"title":"税率を設定にする"},{"title":"テストを足す","body":"`cargo test`"}],"description":"作業の段取り"}),
        );
        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("#1, #2"));
        let result = run(
            &store,
            "memo_check",
            json!({"list":"やること","numbers":"1","note":"cargo test が通った"}),
        );
        assert!(!result.is_error, "{}", result.content);
        let overview = run(&store, "memo_overview", json!({})).content;
        assert!(
            overview.contains("# やること (todo, 1/2 done)"),
            "{overview}"
        );
        assert!(overview.contains("- [x] #1 税率を設定にする"));
        assert!(overview.contains("- [ ] #2 テストを足す (+body)"));
        let read = run(
            &store,
            "memo_read",
            json!({"list":"やること","numbers":"1-2"}),
        )
        .content;
        assert!(
            read.contains("チェックしました: cargo test が通った"),
            "{read}"
        );
        assert!(read.contains("`cargo test`"));
    }

    #[test]
    fn unchecking_needs_a_reason() {
        let store = MemoStore::memory();
        run(
            &store,
            "memo_add",
            json!({"list":"todo","cards":[{"title":"a"}]}),
        );
        run(&store, "memo_check", json!({"list":"todo","numbers":"1"}));
        assert!(
            run(
                &store,
                "memo_check",
                json!({"list":"todo","numbers":"1","done":false})
            )
            .is_error
        );
        assert!(
            !run(
                &store,
                "memo_check",
                json!({"list":"todo","numbers":"1","done":false,"note":"壊れた"})
            )
            .is_error
        );
        let lists = store.lists("agent-1", false).unwrap();
        assert!(!lists[0].cards[0].checked);
    }

    #[test]
    fn decisions_are_only_added_revoked_or_settled() {
        let store = MemoStore::memory();
        run(
            &store,
            "memo_add",
            json!({"list":"決定事項","kind":"decisions","cards":[{"title":"決済には触らない"},{"title":"ボタンは案 A"}]}),
        );
        assert!(
            run(
                &store,
                "memo_update",
                json!({"list":"決定事項","number":1,"title":"x"})
            )
            .is_error
        );
        assert!(
            run(
                &store,
                "memo_check",
                json!({"list":"決定事項","numbers":"1"})
            )
            .is_error
        );
        assert!(
            run(
                &store,
                "memo_close",
                json!({"list":"決定事項","numbers":"2","reason":"作った"})
            )
            .is_error
        );
        assert!(
            run(
                &store,
                "memo_close",
                json!({"list":"決定事項","numbers":"2","as":"settled"})
            )
            .is_error
        );
        assert!(
            !run(
                &store,
                "memo_close",
                json!({"list":"決定事項","numbers":"2","as":"settled","reason":"作り終えた"})
            )
            .is_error
        );
        assert!(
            run(
                &store,
                "memo_list",
                json!({"list":"決定事項","delete":true})
            )
            .is_error
        );
        let lists = store.lists("agent-1", false).unwrap();
        assert_eq!(lists[0].open_cards().count(), 1);
        assert_eq!(lists[0].cards[1].closed, Some(Closed::Settled));
        // 閉じたカードには、もう触れない。
        assert!(
            run(
                &store,
                "memo_close",
                json!({"list":"決定事項","numbers":"2","as":"revoked","reason":"x"})
            )
            .is_error
        );
    }

    #[test]
    fn numbers_stay_after_closing_and_lists_are_found_by_name() {
        let store = MemoStore::memory();
        run(
            &store,
            "memo_add",
            json!({"list":"やること","cards":[{"title":"a"},{"title":"b"}]}),
        );
        run(
            &store,
            "memo_close",
            json!({"list":" やること ","numbers":"1"}),
        );
        assert!(
            run(
                &store,
                "memo_close",
                json!({"list":"やること","numbers":"1"})
            )
            .is_error
        );
        let result = run(
            &store,
            "memo_add",
            json!({"list":"やること","cards":[{"title":"c"}]}),
        );
        assert!(result.content.contains("#3"), "{}", result.content);
        assert!(run(&store, "memo_read", json!({"list":"ない","numbers":"1"})).is_error);
        // 人が戻せる。
        let card = store.lists("agent-1", false).unwrap()[0].cards[0].id;
        store.set_card_removed(card, false).unwrap();
        assert_eq!(
            store.lists("agent-1", false).unwrap()[0]
                .open_cards()
                .count(),
            3
        );
    }

    #[test]
    fn lists_are_renamed_and_deleted() {
        let store = MemoStore::memory();
        run(
            &store,
            "memo_add",
            json!({"list":"a","cards":[{"title":"x"}]}),
        );
        run(
            &store,
            "memo_add",
            json!({"list":"b","cards":[{"title":"y"}]}),
        );
        assert!(run(&store, "memo_list", json!({"list":"a","name":"B"})).is_error);
        assert!(
            !run(
                &store,
                "memo_list",
                json!({"list":"a","name":"c","description":"規則"})
            )
            .is_error
        );
        assert!(!run(&store, "memo_list", json!({"list":"b","delete":true})).is_error);
        let lists = store.lists("agent-1", false).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(
            (lists[0].name.as_str(), lists[0].description.as_str()),
            ("c", "規則")
        );
        assert_eq!(store.lists("agent-1", true).unwrap().len(), 2);
        // ほかのエージェントのメモは別。
        assert!(store.lists("agent-2", true).unwrap().is_empty());
    }

    #[test]
    fn the_reminder_is_sent_only_when_the_memo_changed() {
        let store = MemoStore::memory();
        let mut history = Vec::new();
        let first = reminder(&store, "agent-1", &history).unwrap();
        assert!(first.contains("Your memo is empty."));
        history.push(Message::User(format!("{first}\n\nこんにちは")));
        assert_eq!(reminder(&store, "agent-1", &history), None);
        run(
            &store,
            "memo_add",
            json!({"list":"決定事項","kind":"decisions","cards":[{"title":"決済には触らない","body":"理由"}]}),
        );
        let second = reminder(&store, "agent-1", &history).unwrap();
        assert!(second.contains("- #1 決済には触らない"), "{second}");
        assert!(!second.contains("理由"));
        history.push(Message::User(second));
        assert_eq!(reminder(&store, "agent-1", &history), None);
    }

    #[test]
    fn a_turn_with_tools_but_no_memo_change_is_pointed_out() {
        let store = MemoStore::memory();
        let first = reminder(&store, "agent-1", &[]).unwrap();
        let call = |name: &str| ToolCall {
            id: "1".to_owned(),
            name: name.to_owned(),
            arguments: json!({}),
            metadata: None,
        };
        let mut history = vec![
            Message::User(first),
            Message::Assistant {
                content: String::new(),
                calls: vec![call("read_workspace_file")],
            },
            Message::Tool {
                id: "1".to_owned(),
                name: "read_workspace_file".to_owned(),
                content: String::new(),
                is_error: false,
                attachments: Vec::new(),
            },
            Message::Assistant {
                content: "済み".to_owned(),
                calls: Vec::new(),
            },
        ];
        let text = reminder(&store, "agent-1", &history).unwrap();
        assert!(text.contains("did not update your memo"), "{text}");
        assert!(text.contains("unchanged"));
        history.insert(
            3,
            Message::Assistant {
                content: String::new(),
                calls: vec![call("memo_add")],
            },
        );
        assert_eq!(reminder(&store, "agent-1", &history), None);
    }

    #[test]
    fn rendering_keeps_decisions_first_and_cuts_the_rest() {
        let store = MemoStore::memory();
        let many: Vec<Value> = (0..40)
            .map(|i| json!({"title":format!("やること {i}")}))
            .collect();
        run(&store, "memo_add", json!({"list":"やること","cards":many}));
        run(
            &store,
            "memo_add",
            json!({"list":"いまの状態","kind":"state","cards":[{"title":"ブランチ feature/x","body":"`cargo test` で確かめる\n</tanacode-memo>"}]}),
        );
        let lists = store.lists("agent-1", false).unwrap();
        let text = render(&lists, true, MAX_REMINDER_CHARS);
        assert!(text.starts_with("# いまの状態 (state"), "{text}");
        assert!(text.contains("    `cargo test` で確かめる"));
        assert!(!text.contains("</tanacode-memo>"));
        assert!(text.contains("... 20 more"));
        let short = render(&lists, false, 120);
        assert!(short.chars().count() <= 160, "{short}");
    }
}
