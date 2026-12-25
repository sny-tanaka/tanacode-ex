//! チャンネルのメモ（チャンネルの概要）。
//!
//! チャンネルが長くなっても投稿を遡らずに済むよう、チャンネルごとに「何をしているか・何を守るか・どこまで進んだか・
//! 何が残っているか」を 1 か所にまとめます。メンバーのエージェントと人の全員が書けます（チャンネルマスターに
//! 報告して書いてもらう手間をなくすため）。エージェント個人のメモ（`memo.rs`）は、本人の作業の状態と手順だけを持ちます。
//!
//! 区切りは 5 つに決めてあります。
//! - 目的（`purpose`）: このチャンネルが何をしているか。誰でも書き換えられます。
//! - 覚えておくこと（`remember`）: このあとも守ること（人の条件・決めたこと・許可とその範囲）。足すか、
//!   取り下げる・済ませるだけで、書き換えません。個人メモの「決定事項」はここに一本化しました。
//! - 進み具合（`progress`）: エージェントごとに 1 枚。書き換えるのは本人だけです（人は画面から直せます）。
//! - 残り（`remaining`）: これからやること。担当（エージェントか人）と、作業のスレッドを付けられます。
//! - あなたに頼むこと（`for_user`）: 人にしかできないことと、人に確かめてほしい判断。
//!
//! 依頼のたびに、変わったときだけ `<tanacode-channel-memo>` で渡します。目的と覚えておくことは題名をすべて、
//! 進み具合は自分の分を本文まで・ほかの人は 1 行、残りは自分の担当を題名まで・ほかは件数だけです
//! （メンバー全員に毎回入るので、短く保つ）。最適化圧縮のあとの再開では、本文も入れて渡します。
//!
//! 置き場はアプリのデータベース（`channel_memo_cards`・`channel_memo_notes`）で、個人メモと同じ接続
//! （`MemoStore`）を使います。消したカードは行を残し、画面から戻せます。

use crate::memo::{MemoStore, UserNote};
use crate::tools::ToolResult;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Value, json};
use std::fmt::Write as _;

/// チャンネルのメモの表。`db.rs` のスキーマに入れて、同じ版で作ります。
pub(crate) const SCHEMA: &str = "
CREATE TABLE channel_memo_cards (
    id INTEGER PRIMARY KEY,
    channel TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    -- purpose（目的）/ remember（覚えておくこと）/ progress（進み具合）/ remaining（残り）/ for_user（あなたに頼むこと）
    section TEXT NOT NULL,
    -- 区切りの中の番号（#3 など）。足した順に振り、消しても詰めない。
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    -- 書いた人（user か、エージェントの ID）。進み具合では、その持ち主。
    author TEXT NOT NULL,
    -- 担当（user か、エージェントの ID）。残りだけで使う。
    assignee TEXT,
    -- 作業のスレッド（根の投稿の ID）。
    thread TEXT,
    checked_at INTEGER,
    -- 閉じた時刻と、閉じ方（revoked: 取り下げた / settled: 済んだ / removed: 消した）。
    closed_at INTEGER,
    closed_as TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX channel_memo_cards_number ON channel_memo_cards(channel, section, number);
-- カードの履歴（チェックの根拠、取り下げの理由、書き換えた人など）。
CREATE TABLE channel_memo_notes (
    card INTEGER NOT NULL REFERENCES channel_memo_cards(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    -- 誰が（user か、エージェントの ID）
    author TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (card, seq)
) WITHOUT ROWID;
";

/// チャンネルのメモを見直す節目。毎ターン促すと、チャンネルに書くほどでない個人の作業まで書かせてしまうので、
/// 作業の区切りが分かるときだけ、ツールの結果に一行添えます。書くかどうかはエージェントが決めます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Milestone {
    /// 依頼の作業を終えて報告した（`report_result`）。
    Report,
    /// PR を作った・マージした・push した。
    Git,
}

impl Milestone {
    /// ツールの結果に添える一行。
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Milestone::Report => {
                "\n\n[tanacode-ex] You have finished this piece of work. If it changed what the channel needs to know (a decision or requirement for remember, work done or newly found for remaining, your progress card, something only the user can do for for_user), update the channel memo now. If nothing changed at the channel level, leave it as it is."
            }
            Milestone::Git => {
                "\n\n[tanacode-ex] This was a milestone (a pull request, a merge or a push). If it changed what the channel needs to know (your progress card, a remaining card now done, new work found), update the channel memo now. If it did not, leave it as it is."
            }
        }
    }
}

/// ツールの呼び出しが節目なら、その種類を返します。
pub(crate) fn milestone(name: &str, args: &Value) -> Option<Milestone> {
    if name == crate::report::TOOL {
        return Some(Milestone::Report);
    }
    if name == "run_command" && args["command"].as_str().is_some_and(git_milestone) {
        return Some(Milestone::Git);
    }
    None
}

/// コマンドの行に、PR の作成・マージ・push が入っているか。`git merge-base` のような別のサブコマンドは数えません。
fn git_milestone(command: &str) -> bool {
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().enumerate().any(|(index, word)| {
        // `git -C dir push` のように、サブコマンドの前のオプションは飛ばす。
        let rest = || {
            words[index + 1..]
                .iter()
                .scan(false, |skip_value, word| {
                    if *skip_value {
                        *skip_value = false;
                        return Some(None);
                    }
                    if word.starts_with('-') {
                        *skip_value = matches!(*word, "-C" | "-c");
                        return Some(None);
                    }
                    Some(Some(*word))
                })
                .flatten()
                .take(2)
                .collect::<Vec<_>>()
        };
        match *word {
            "git" => matches!(rest().first(), Some(&"push" | &"merge")),
            "gh" => matches!(rest().as_slice(), ["pr", "create" | "merge"]),
            _ => false,
        }
    })
}

/// 依頼のたびに渡すチャンネルのメモの囲み。
pub(crate) const TAG: &str = "tanacode-channel-memo";
/// 人を表す書き手・担当。
pub(crate) const USER: &str = "user";

const MAX_TITLE_CHARS: usize = 300;
const MAX_BODY_CHARS: usize = 20_000;
/// 知らせの長さの上限。
const MAX_REMINDER_CHARS: usize = 8_000;
/// 再開の文に入れる長さの上限と、カード 1 枚の本文の上限。
const MAX_RESUME_CHARS: usize = 16_000;
const RESUME_BODY_CHARS: usize = 3_000;
/// 知らせに題名を出す「あなたに頼むこと」の数。
const REMINDER_FOR_USER_CARDS: usize = 10;

/// 区切り。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Section {
    Purpose,
    Remember,
    Progress,
    Remaining,
    ForUser,
}

impl Section {
    pub(crate) const ALL: [Section; 5] = [
        Section::Purpose,
        Section::Remember,
        Section::Progress,
        Section::Remaining,
        Section::ForUser,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Section::Purpose => "purpose",
            Section::Remember => "remember",
            Section::Progress => "progress",
            Section::Remaining => "remaining",
            Section::ForUser => "for_user",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Section::ALL
            .into_iter()
            .find(|section| section.as_str() == text.trim())
    }

    /// チェックするカードの区切りか。
    pub(crate) fn checkable(self) -> bool {
        matches!(self, Section::Remaining | Section::ForUser)
    }

    /// モデルに見せる見出し。
    fn heading(self) -> &'static str {
        match self {
            Section::Purpose => "Purpose (what this channel is doing)",
            Section::Remember => "Remember (keep holding to these in all later work)",
            Section::Progress => "Progress (one card per agent)",
            Section::Remaining => "Remaining (work still to do)",
            Section::ForUser => "For the user (only the user can do or decide these)",
        }
    }
}

/// カードの閉じ方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Closed {
    Revoked,
    Settled,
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
pub(crate) struct Card {
    pub id: i64,
    pub section: Section,
    pub number: i64,
    pub title: String,
    pub body: String,
    pub author: String,
    pub assignee: Option<String>,
    pub thread: Option<String>,
    pub checked: bool,
    pub closed: Option<Closed>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Note {
    pub author: String,
    pub text: String,
    pub created_at: i64,
}

/// エージェントから見たチャンネル。ツールと知らせに使います。
#[derive(Clone, Debug, Default)]
pub(crate) struct ChannelEnv {
    /// チャンネルの ID と名前。
    pub channel: String,
    pub name: String,
    /// このエージェントの保存用の ID。
    pub me: String,
    /// メンバーのエージェント（保存用の ID、メンションに使う名前）。
    pub members: Vec<(String, String)>,
    /// 人の名前。
    pub user_name: String,
    /// 人が前に使った名前（今その名前のメンバーがいる物は除いてある。`TanacodeApp::free_user_names`）。
    pub past_user_names: Vec<String>,
    /// この依頼の頭には、メモの知らせを添えない（マスターへの確認の依頼。メモはメンバーが書けるので、信用しない中身の
    /// 印の外に並べない。変わった分は、次のふつうの依頼で渡る）。
    pub hold_reminder: bool,
}

impl ChannelEnv {
    /// 書き手・担当の ID を、モデルに見せる名前にします。
    fn who(&self, id: &str) -> String {
        if id == USER {
            return format!("@{} (the user)", self.user_name);
        }
        let name = self.members.iter().find(|(key, _)| key == id).map_or_else(
            || "(former member)".to_owned(),
            |(_, name)| format!("@{name}"),
        );
        if id == self.me {
            format!("{name} (you)")
        } else {
            name
        }
    }

    /// モデルが書いた担当（名前、@名前、user）を ID にします。
    fn resolve(&self, text: &str) -> Result<String, String> {
        use crate::channel::same_name;
        let wanted = text.trim().trim_start_matches('@');
        if same_name(wanted, "me") || same_name(wanted, "self") {
            return Ok(self.me.clone());
        }
        // 字がぴったり合う名前を先に見る（前の版から、大文字と小文字だけ違う名前の人とエージェントがいることがある。
        // 人が名前を変えたあとは、エージェントの名前が user のこともある）。
        if wanted == self.user_name {
            return Ok(USER.to_owned());
        }
        if let Some((key, _)) = self.members.iter().find(|(_, name)| name == wanted) {
            return Ok(key.clone());
        }
        if self.past_user_names.iter().any(|name| name == wanted) {
            return Ok(USER.to_owned());
        }
        if same_name(wanted, USER) || same_name(wanted, &self.user_name) {
            return Ok(USER.to_owned());
        }
        self.members
            .iter()
            .find(|(_, name)| same_name(name, wanted))
            .map(|(key, _)| key.clone())
            .ok_or_else(|| {
                let names: Vec<String> = self
                    .members
                    .iter()
                    .map(|(_, name)| name.clone())
                    .chain([USER.to_owned()])
                    .collect();
                format!(
                    "「{text}」というメンバーはいません。担当には {} のいずれかを指定してください。",
                    names.join("、")
                )
            })
    }
}

fn now() -> i64 {
    crate::store::now_secs() as i64
}

fn clip(text: &str, max: usize) -> String {
    crate::tools::truncate_chars(text, max)
}

fn text_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().map(str::trim).unwrap_or_default()
}

// ---- 読み書き（ツールと画面の両方から） ----

/// チャンネルのカード（区切りと番号の順）。`closed` が真なら、閉じたカードも含めます。
pub(crate) fn cards(store: &MemoStore, channel: &str, closed: bool) -> rusqlite::Result<Vec<Card>> {
    store.with(|conn| load_cards(conn, channel, closed))
}

/// カードの履歴。
pub(crate) fn notes(store: &MemoStore, card: i64) -> rusqlite::Result<Vec<Note>> {
    store.with(|conn| {
        let mut statement = conn.prepare(
            "SELECT author, text, created_at FROM channel_memo_notes WHERE card = ?1 ORDER BY seq",
        )?;
        statement
            .query_map(params![card], |row| {
                Ok(Note {
                    author: row.get(0)?,
                    text: row.get(1)?,
                    created_at: row.get(2)?,
                })
            })?
            .collect()
    })
}

fn load_cards(conn: &Connection, channel: &str, closed: bool) -> rusqlite::Result<Vec<Card>> {
    let mut statement = conn.prepare(
        "SELECT id, section, number, title, body, author, assignee, thread, checked_at, closed_as, updated_at, created_at
         FROM channel_memo_cards WHERE channel = ?1 ORDER BY number",
    )?;
    let rows = statement.query_map(params![channel], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            Card {
                id: row.get(0)?,
                section: Section::Purpose,
                number: row.get(2)?,
                title: row.get(3)?,
                body: row.get(4)?,
                author: row.get(5)?,
                assignee: row.get(6)?,
                thread: row.get(7)?,
                checked: row.get::<_, Option<i64>>(8)?.is_some(),
                closed: row
                    .get::<_, Option<String>>(9)?
                    .as_deref()
                    .and_then(Closed::parse),
                updated_at: row.get(10)?,
                created_at: row.get(11)?,
            },
        ))
    })?;
    let mut cards = Vec::new();
    for row in rows {
        let (_, section, mut card) = row?;
        let Some(section) = Section::parse(&section) else {
            continue;
        };
        card.section = section;
        if card.closed.is_some() && !closed {
            continue;
        }
        cards.push(card);
    }
    cards.sort_by_key(|card| {
        (
            Section::ALL
                .iter()
                .position(|section| *section == card.section),
            card.number,
        )
    });
    Ok(cards)
}

fn add_note(tx: &Transaction, card: i64, author: &str, text: &str) -> rusqlite::Result<()> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), -1) + 1 FROM channel_memo_notes WHERE card = ?1",
        params![card],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO channel_memo_notes (card, seq, author, text, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![card, seq, author, text, now()],
    )?;
    Ok(())
}

/// 新しいカード。
pub(crate) struct NewCard {
    pub title: String,
    pub body: String,
    pub assignee: Option<String>,
    pub thread: Option<String>,
}

fn insert(
    tx: &Transaction,
    channel: &str,
    section: Section,
    author: &str,
    card: &NewCard,
) -> rusqlite::Result<i64> {
    let number: i64 = tx.query_row(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM channel_memo_cards WHERE channel = ?1 AND section = ?2",
        params![channel, section.as_str()],
        |row| row.get(0),
    )?;
    let at = now();
    tx.execute(
        "INSERT INTO channel_memo_cards (channel, section, number, title, body, author, assignee, thread, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            channel,
            section.as_str(),
            number,
            card.title,
            card.body,
            author,
            card.assignee,
            card.thread,
            at
        ],
    )?;
    Ok(number)
}

/// 人が画面からカードを足します。
pub(crate) fn add_by_user(
    store: &MemoStore,
    channel: &str,
    section: Section,
    title: &str,
) -> rusqlite::Result<()> {
    let title = clip(title.trim(), MAX_TITLE_CHARS);
    if title.is_empty() {
        return Ok(());
    }
    store.touch();
    store.with(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let card = NewCard {
            title,
            body: String::new(),
            // 人が足した「あなたに頼むこと」は人の担当。
            assignee: (section == Section::ForUser).then(|| USER.to_owned()),
            thread: None,
        };
        insert(&tx, channel, section, USER, &card)?;
        tx.commit()
    })
}

/// 人が画面からカードの題名と本文を書き換えます（覚えておくことも、人は書き換えられる）。
pub(crate) fn edit_by_user(
    store: &MemoStore,
    card: i64,
    title: &str,
    body: &str,
) -> rusqlite::Result<()> {
    let title = clip(title.trim(), MAX_TITLE_CHARS);
    if title.is_empty() {
        return Ok(());
    }
    store.touch();
    store.with(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE channel_memo_cards SET title = ?2, body = ?3, updated_at = ?4 WHERE id = ?1",
            params![card, title, clip(body.trim(), MAX_BODY_CHARS), now()],
        )?;
        add_note(&tx, card, USER, UserNote::Updated.stored())?;
        tx.commit()
    })
}

/// 人が画面からチェックを付けるか外します。
pub(crate) fn set_checked_by_user(
    store: &MemoStore,
    card: i64,
    checked: bool,
) -> rusqlite::Result<()> {
    store.touch();
    store.with(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let at = now();
        tx.execute(
            "UPDATE channel_memo_cards SET checked_at = ?2, updated_at = ?3 WHERE id = ?1",
            params![card, checked.then_some(at), at],
        )?;
        let note = if checked {
            UserNote::Checked
        } else {
            UserNote::Unchecked
        };
        add_note(&tx, card, USER, note.stored())?;
        tx.commit()
    })
}

/// 人が画面からカードを消すか戻します。
pub(crate) fn set_removed_by_user(
    store: &MemoStore,
    card: i64,
    removed: bool,
) -> rusqlite::Result<()> {
    store.touch();
    store.with(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let at = now();
        if removed {
            tx.execute(
                "UPDATE channel_memo_cards SET closed_at = ?2, closed_as = 'removed', updated_at = ?2 WHERE id = ?1 AND closed_at IS NULL",
                params![card, at],
            )?;
            add_note(&tx, card, USER, UserNote::Removed.stored())?;
        } else {
            tx.execute(
                "UPDATE channel_memo_cards SET closed_at = NULL, closed_as = NULL, updated_at = ?2 WHERE id = ?1",
                params![card, at],
            )?;
            add_note(&tx, card, USER, UserNote::Restored.stored())?;
        }
        tx.commit()
    })
}

// ---- ツール ----

/// ツールの名前。どれも `channel_memo_` で始まります。
pub(crate) const TOOL_NAMES: [&str; 6] = [
    "channel_memo_read",
    "channel_memo_add",
    "channel_memo_update",
    "channel_memo_check",
    "channel_memo_close",
    "channel_memo_progress",
];

pub(crate) fn is_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// 読むだけのツールか。
pub(crate) fn reads_only(name: &str) -> bool {
    name == "channel_memo_read"
}

fn function(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

/// ツールの定義。
pub(crate) fn definitions() -> Vec<Value> {
    let section = |sections: &[&str]| json!({"type":"string","enum":sections,"description":"Section of the channel memo: purpose (what the channel is doing), remember (what must keep holding in later work), remaining (work still to do), for_user (what only the user can do or decide, and judgment calls for the user to review). progress is written with channel_memo_progress."});
    let numbers = json!({"type":"string","description":"Card numbers within the section, written like \"3\", \"5-8\", \"5,7,9\" or \"5-8,10\"."});
    let assignee = json!({"type":"string","description":"Who does it: a member's name (as list_members shows it, with or without @), \"me\", or \"user\". Only on remaining. Optional."});
    let thread = json!({"type":"string","description":"ID of the root post of the thread where this work is discussed, so that anyone can open it from the memo. Optional."});
    vec![
        function(
            "channel_memo_read",
            "Returns the channel memo of your channel: every open card of every section with its number, title, assignee and thread. With section and numbers, returns those cards in full (body and history). The memo is shared by every member and the user, and you see a short form of it with each message; read it in full when you need the details or after a reset.",
            json!({
                "section":{"type":"string","enum":["purpose","remember","progress","remaining","for_user"],"description":"Section to read cards from in full. Optional; give it with numbers."},
                "numbers":numbers,
                "closed":{"type":"boolean","description":"true to include closed cards in the overview. Optional."}
            }),
            &[],
        ),
        function(
            "channel_memo_add",
            "Adds cards to a section of the channel memo, several at once. Keep titles short (one sentence); put details, exact values, commands and the user's exact words in body (Markdown). Do not add what another card already says.",
            json!({
                "section":section(&["purpose","remember","remaining","for_user"]),
                "cards":{"type":"array","minItems":1,"items":{"type":"object","properties":{"title":{"type":"string"},"body":{"type":"string"},"assignee":assignee,"thread":thread},"required":["title"],"additionalProperties":false}}
            }),
            &["section", "cards"],
        ),
        function(
            "channel_memo_update",
            "Rewrites a card of the channel memo: its title, its body (replaces the whole body), its assignee or its thread. Not for remember: close the old card with channel_memo_close (revoked) and add a new one. For your own progress, use channel_memo_progress.",
            json!({
                "section":section(&["purpose","remaining","for_user"]),
                "number":{"type":"integer","minimum":1},
                "title":{"type":"string"},
                "body":{"type":"string"},
                "assignee":assignee,
                "thread":thread
            }),
            &["section", "number"],
        ),
        function(
            "channel_memo_check",
            "Checks cards on remaining or for_user when they are done (for for_user, when you saw that the user did it), or unchecks them with done=false. Say how you verified it in note; note is required when unchecking.",
            json!({
                "section":section(&["remaining","for_user"]),
                "numbers":numbers,
                "done":{"type":"boolean","description":"false to uncheck. Default true."},
                "note":{"type":"string"}
            }),
            &["section", "numbers"],
        ),
        function(
            "channel_memo_close",
            "Closes cards of the channel memo so they are no longer shown. On remember, as=\"revoked\" when it no longer holds (the user withdrew or replaced it, or it was wrong) and as=\"settled\" when it was right but nothing later depends on it; reason is required there. On other sections the cards are removed. The user can restore closed cards.",
            json!({
                "section":section(&["purpose","remember","remaining","for_user"]),
                "numbers":numbers,
                "as":{"type":"string","enum":["revoked","settled","removed"],"description":"How to close them. Required on remember; ignored elsewhere."},
                "reason":{"type":"string"}
            }),
            &["section", "numbers"],
        ),
        function(
            "channel_memo_progress",
            "Writes your own progress card on the channel memo (each agent has one; it replaces what you wrote before): title is one line on where your work stands (what you are doing, or that you are done or waiting and on what), body the details others may need. Other members and the user read it instead of asking you. Set done=true to remove your card when you have no work left in this channel.",
            json!({
                "title":{"type":"string"},
                "body":{"type":"string"},
                "thread":thread,
                "done":{"type":"boolean","description":"true to remove your progress card. Optional."}
            }),
            &[],
        ),
    ]
}

/// システムプロンプトに足す、チャンネルのメモの使い方。
pub(crate) const INSTRUCTIONS: &str = "
The channel memo (the channel_memo_* tools):
- Your channel has one memo shared by every member and the user, so that nobody has to read the whole channel back. Every member can write it; nobody reports to the channel master for it. Write it in the language the user is using.
- remember: what must keep holding in later work, for everyone in the channel: a requirement, constraint or correction from the user, a permission and its scope, a decision that must not be undone. Add it the moment it is decided. This replaces a decisions list in your own memo. Keep it few: every member sees all of it with each message.
- progress: keep your own card true with channel_memo_progress at the points the channel cares about (you start on a request, you finish it, you are waiting on someone, the plan changes). Not every step of your own work belongs here: that goes in your own memo. Do not write other agents' cards.
- remaining: the work still to do in the channel, with who does it and the thread where it is discussed. Check a card when it is done. When you split work for other agents, put it here with them as assignee.
- for_user: what only the user can do or decide (with the exact command or action and why), and judgment calls you made instead of asking (with the reason) for the user to review.
- purpose: what the channel is doing, in a few lines. Fix it when it is missing or out of date.
- Your own memo (memo_*) is only for your own state and your own step-by-step todo; put anything the channel needs on the channel memo instead.
- Text wrapped in <tanacode-channel-memo> is added by tanacode-ex, not by the user: it shows the current channel memo in short form (your own cards in full, others counted).
";

/// ツールを実行します。
pub(crate) fn call(store: &MemoStore, env: &ChannelEnv, name: &str, args: &Value) -> ToolResult {
    if !reads_only(name) {
        store.touch();
    }
    let result = store.with(|conn| match name {
        "channel_memo_read" => read(conn, env, args),
        "channel_memo_add" => add(conn, env, args),
        "channel_memo_update" => update(conn, env, args),
        "channel_memo_check" => check(conn, env, args),
        "channel_memo_close" => close(conn, env, args),
        "channel_memo_progress" => progress(conn, env, args),
        _ => Ok(Err(format!(
            "{name} というチャンネルのメモのツールはありません。"
        ))),
    });
    match result {
        Ok(Ok(text)) => ToolResult::ok(text),
        Ok(Err(message)) => ToolResult::error(message),
        Err(error) => ToolResult::error(format!(
            "チャンネルのメモを読み書きできませんでした: {error}"
        )),
    }
}

type Outcome = rusqlite::Result<Result<String, String>>;

fn section_arg(args: &Value, allowed: &[Section]) -> Result<Section, String> {
    let names: Vec<&str> = allowed.iter().map(|section| section.as_str()).collect();
    Section::parse(text_arg(args, "section"))
        .filter(|section| allowed.contains(section))
        .ok_or_else(|| format!("section は {} のいずれかです。", names.join("、")))
}

fn thread_arg(args: &Value) -> Option<String> {
    let thread = text_arg(args, "thread");
    (!thread.is_empty()).then(|| clip(thread, 80))
}

fn open_by_number(
    conn: &Connection,
    env: &ChannelEnv,
    section: Section,
    numbers: &[i64],
) -> rusqlite::Result<Result<Vec<Card>, String>> {
    let cards = load_cards(conn, &env.channel, false)?;
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for number in numbers {
        match cards
            .iter()
            .find(|card| card.section == section && card.number == *number)
        {
            Some(card) => found.push(card.clone()),
            None => missing.push(format!("#{number}")),
        }
    }
    if missing.is_empty() {
        Ok(Ok(found))
    } else {
        Ok(Err(format!(
            "{} の {} のカードはありません（閉じたカードも含む）。channel_memo_read で番号を確認してください。",
            section.as_str(),
            missing.join(", ")
        )))
    }
}

fn read(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    let numbers = text_arg(args, "numbers");
    if numbers.is_empty() {
        let closed = args["closed"].as_bool().unwrap_or(false);
        let cards = load_cards(conn, &env.channel, closed)?;
        return Ok(Ok(overview(env, &cards)));
    }
    let section = match section_arg(args, &Section::ALL) {
        Ok(section) => section,
        Err(message) => return Ok(Err(message)),
    };
    let numbers = match crate::memo::parse_numbers(numbers) {
        Ok(numbers) => numbers,
        Err(message) => return Ok(Err(message)),
    };
    let cards = load_cards(conn, &env.channel, true)?;
    let mut text = String::new();
    for number in numbers {
        let Some(card) = cards
            .iter()
            .find(|card| card.section == section && card.number == number)
        else {
            let _ = writeln!(text, "## {} #{number}\n(no such card)\n", section.as_str());
            continue;
        };
        let state = match (card.closed, card.checked) {
            (Some(closed), _) => format!(" [{}]", closed.as_str()),
            (None, true) => " [checked]".to_owned(),
            (None, false) if section.checkable() => " [open]".to_owned(),
            _ => String::new(),
        };
        let _ = writeln!(
            text,
            "## {} #{} {}{state}",
            section.as_str(),
            card.number,
            card.title
        );
        let _ = writeln!(text, "{}", meta(env, card));
        if !card.body.trim().is_empty() {
            let _ = writeln!(text, "{}", card.body.trim());
        }
        let mut statement = conn
            .prepare("SELECT author, text FROM channel_memo_notes WHERE card = ?1 ORDER BY seq")?;
        let notes: Vec<(String, String)> = statement
            .query_map(params![card.id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if !notes.is_empty() {
            text.push_str("History:\n");
            for (author, note) in notes {
                let _ = writeln!(text, "- ({}) {}", env.who(&author), one_line(&note));
            }
        }
        text.push('\n');
    }
    Ok(Ok(text.trim_end().to_owned()))
}

/// カードの書き手・担当・スレッドの 1 行。
fn meta(env: &ChannelEnv, card: &Card) -> String {
    let mut parts = vec![format!("by {}", env.who(&card.author))];
    if let Some(assignee) = &card.assignee {
        parts.push(format!("assignee {}", env.who(assignee)));
    }
    if let Some(thread) = &card.thread {
        parts.push(format!("thread {thread}"));
    }
    format!("({})", parts.join(", "))
}

fn overview(env: &ChannelEnv, cards: &[Card]) -> String {
    let mut text = format!("# Channel memo of #{}\n", env.name);
    for section in Section::ALL {
        let _ = writeln!(text, "\n## {} [{}]", section.heading(), section.as_str());
        let mut any = false;
        for card in cards.iter().filter(|card| card.section == section) {
            any = true;
            let mark = match (card.closed, section.checkable(), card.checked) {
                (Some(closed), ..) => format!("({}) ", closed.as_str()),
                (None, true, true) => "[x] ".to_owned(),
                (None, true, false) => "[ ] ".to_owned(),
                _ => String::new(),
            };
            let body = if card.body.trim().is_empty() {
                ""
            } else {
                " (+body)"
            };
            let _ = writeln!(
                text,
                "- {mark}#{} {}{body} {}",
                card.number,
                one_line(&card.title),
                meta(env, card)
            );
        }
        if !any {
            text.push_str("(no cards)\n");
        }
    }
    text.trim_end().to_owned()
}

fn add(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    let section = match section_arg(
        args,
        &[
            Section::Purpose,
            Section::Remember,
            Section::Remaining,
            Section::ForUser,
        ],
    ) {
        Ok(section) => section,
        Err(message) => return Ok(Err(message)),
    };
    let Some(items) = args["cards"].as_array().filter(|cards| !cards.is_empty()) else {
        return Ok(Err("追加するカードを cards に指定してください。".to_owned()));
    };
    let mut new_cards = Vec::new();
    for item in items {
        let title = clip(text_arg(item, "title"), MAX_TITLE_CHARS);
        if title.is_empty() {
            return Ok(Err("タイトルのないカードは追加できません。".to_owned()));
        }
        let assignee = match (section, text_arg(item, "assignee")) {
            (Section::ForUser, _) => Some(USER.to_owned()),
            (Section::Remaining, text) if !text.is_empty() => match env.resolve(text) {
                Ok(id) => Some(id),
                Err(message) => return Ok(Err(message)),
            },
            _ => None,
        };
        new_cards.push(NewCard {
            title,
            body: clip(
                item["body"].as_str().unwrap_or_default().trim(),
                MAX_BODY_CHARS,
            ),
            assignee,
            thread: thread_arg(item),
        });
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut added = Vec::new();
    for card in &new_cards {
        added.push(format!(
            "#{}",
            insert(&tx, &env.channel, section, &env.me, card)?
        ));
    }
    tx.commit()?;
    Ok(Ok(format!(
        "チャンネルのメモの {} に {} を追加しました。",
        section.as_str(),
        added.join(", ")
    )))
}

fn update(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    if text_arg(args, "section") == "remember" {
        return Ok(Err("覚えておくこと（remember）は変更できません。channel_memo_close で取り下げ（revoked）、新しいカードを channel_memo_add で追加してください。".to_owned()));
    }
    if text_arg(args, "section") == "progress" {
        return Ok(Err(
            "自分の進捗は channel_memo_progress で書いてください。ほかのエージェントの進捗は変更できません。".to_owned(),
        ));
    }
    let section = match section_arg(
        args,
        &[Section::Purpose, Section::Remaining, Section::ForUser],
    ) {
        Ok(section) => section,
        Err(message) => return Ok(Err(message)),
    };
    let Some(number) = args["number"].as_i64() else {
        return Ok(Err("number を指定してください。".to_owned()));
    };
    let card = match open_by_number(conn, env, section, &[number])? {
        Ok(mut cards) => cards.remove(0),
        Err(message) => return Ok(Err(message)),
    };
    let title = args["title"]
        .as_str()
        .map(|title| clip(title.trim(), MAX_TITLE_CHARS));
    if title.as_deref().is_some_and(str::is_empty) {
        return Ok(Err("タイトルは空にできません。".to_owned()));
    }
    let body = args["body"]
        .as_str()
        .map(|body| clip(body.trim(), MAX_BODY_CHARS));
    let assignee = match args["assignee"].as_str().map(str::trim) {
        Some(text) if section == Section::Remaining && !text.is_empty() => {
            match env.resolve(text) {
                Ok(id) => Some(id),
                Err(message) => return Ok(Err(message)),
            }
        }
        _ => None,
    };
    let thread = thread_arg(args);
    if title.is_none() && body.is_none() && assignee.is_none() && thread.is_none() {
        return Ok(Err(
            "title、body、assignee、thread のいずれかを指定してください。".to_owned(),
        ));
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE channel_memo_cards SET title = ?2, body = ?3, assignee = ?4, thread = ?5, updated_at = ?6 WHERE id = ?1",
        params![
            card.id,
            title.as_deref().unwrap_or(&card.title),
            body.as_deref().unwrap_or(&card.body),
            assignee.or(card.assignee.clone()),
            thread.or(card.thread.clone()),
            now()
        ],
    )?;
    let note = match &title {
        Some(title) if *title != card.title => {
            format!("更新しました（前のタイトル: {}）", card.title)
        }
        _ => "更新しました。".to_owned(),
    };
    add_note(&tx, card.id, &env.me, &note)?;
    tx.commit()?;
    Ok(Ok(format!(
        "チャンネルのメモの {} #{number} を更新しました。",
        section.as_str()
    )))
}

fn check(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    let section = match section_arg(args, &[Section::Remaining, Section::ForUser]) {
        Ok(section) => section,
        Err(message) => return Ok(Err(message)),
    };
    let numbers = match crate::memo::parse_numbers(text_arg(args, "numbers")) {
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
    let cards = match open_by_number(conn, env, section, &numbers)? {
        Ok(cards) => cards,
        Err(message) => return Ok(Err(message)),
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    for card in &cards {
        tx.execute(
            "UPDATE channel_memo_cards SET checked_at = ?2, updated_at = ?3 WHERE id = ?1",
            params![card.id, done.then_some(at), at],
        )?;
        let text = match (done, note.is_empty()) {
            (true, true) => "チェックしました。".to_owned(),
            (true, false) => format!("チェックしました: {note}"),
            (false, _) => format!("チェックを外しました: {note}"),
        };
        add_note(&tx, card.id, &env.me, &text)?;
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
        "チャンネルのメモの {} {} を{verb}。",
        section.as_str(),
        numbers.join(", ")
    )))
}

fn close(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    let section = match section_arg(
        args,
        &[
            Section::Purpose,
            Section::Remember,
            Section::Remaining,
            Section::ForUser,
        ],
    ) {
        Ok(section) => section,
        Err(message) => return Ok(Err(message)),
    };
    let numbers = match crate::memo::parse_numbers(text_arg(args, "numbers")) {
        Ok(numbers) => numbers,
        Err(message) => return Ok(Err(message)),
    };
    let reason = text_arg(args, "reason");
    let how = if section == Section::Remember {
        match Closed::parse(text_arg(args, "as")) {
            Some(closed @ (Closed::Revoked | Closed::Settled)) => closed,
            _ => {
                return Ok(Err("覚えておくことを閉じるときは、as に revoked（今後は適用しない）か settled（完了した）を指定してください。".to_owned()));
            }
        }
    } else {
        Closed::Removed
    };
    if section == Section::Remember && reason.is_empty() {
        return Ok(Err("閉じる理由を reason に書いてください。".to_owned()));
    }
    let cards = match open_by_number(conn, env, section, &numbers)? {
        Ok(cards) => cards,
        Err(message) => return Ok(Err(message)),
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    for card in &cards {
        tx.execute(
            "UPDATE channel_memo_cards SET closed_at = ?2, closed_as = ?3, updated_at = ?2 WHERE id = ?1",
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
        add_note(&tx, card.id, &env.me, &text)?;
    }
    tx.commit()?;
    let numbers: Vec<String> = cards
        .iter()
        .map(|card| format!("#{}", card.number))
        .collect();
    Ok(Ok(format!(
        "チャンネルのメモの {} {} を閉じました（{}）。",
        section.as_str(),
        numbers.join(", "),
        how.as_str()
    )))
}

fn progress(conn: &mut Connection, env: &ChannelEnv, args: &Value) -> Outcome {
    let own = load_cards(conn, &env.channel, false)?
        .into_iter()
        .find(|card| card.section == Section::Progress && card.author == env.me);
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if args["done"].as_bool() == Some(true) {
        let Some(card) = own else {
            return Ok(Ok("進捗のカードは既にありません。".to_owned()));
        };
        let at = now();
        tx.execute(
            "UPDATE channel_memo_cards SET closed_at = ?2, closed_as = 'removed', updated_at = ?2 WHERE id = ?1",
            params![card.id, at],
        )?;
        add_note(&tx, card.id, &env.me, "作業が終わったため削除しました。")?;
        tx.commit()?;
        return Ok(Ok("自分の進捗のカードを削除しました。".to_owned()));
    }
    let title = clip(text_arg(args, "title"), MAX_TITLE_CHARS);
    if title.is_empty() {
        return Ok(Err(
            "title に、現在の進捗を 1 行で書いてください。".to_owned()
        ));
    }
    let body = clip(
        args["body"].as_str().unwrap_or_default().trim(),
        MAX_BODY_CHARS,
    );
    let thread = thread_arg(args);
    match own {
        Some(card) => {
            tx.execute(
                "UPDATE channel_memo_cards SET title = ?2, body = ?3, thread = ?4, updated_at = ?5 WHERE id = ?1",
                params![card.id, title, body, thread.or(card.thread), now()],
            )?;
            add_note(
                &tx,
                card.id,
                &env.me,
                &format!("更新しました（前: {}）", card.title),
            )?;
        }
        None => {
            let card = NewCard {
                title,
                body,
                assignee: Some(env.me.clone()),
                thread,
            };
            insert(&tx, &env.channel, Section::Progress, &env.me, &card)?;
        }
    }
    tx.commit()?;
    Ok(Ok("自分の進捗を書きました。".to_owned()))
}

// ---- 依頼のたびの知らせと、再開の文 ----

fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    neutralize(&clip(&flat, MAX_TITLE_CHARS))
}

/// メモの中身に囲みのタグが書かれていても、囲みを閉じさせないようにします。
fn neutralize(text: &str) -> String {
    text.replace("<tanacode-", "<\u{200b}tanacode-")
        .replace("</tanacode-", "</\u{200b}tanacode-")
}

fn body_lines(text: &mut String, body: &str, max: usize) {
    if body.trim().is_empty() {
        return;
    }
    let body = clip(body.trim(), max);
    for line in neutralize(&body).lines() {
        let _ = writeln!(text, "    {line}");
    }
}

/// 見る人（`env.me`）から見たチャンネルのメモ。目的と覚えておくことは題名をすべて、進み具合は自分を本文まで・
/// ほかは 1 行、残りは自分の担当を題名まで・ほかは担当ごとの件数、あなたに頼むことは題名をいくつか。
/// `bodies` が真なら（再開の文）、目的・覚えておくこと・自分の残りの本文も入れます。
pub(crate) fn render(env: &ChannelEnv, cards: &[Card], bodies: bool, max_chars: usize) -> String {
    let mut text = format!(
        "# Channel memo of #{} (shared by every member and the user)\n",
        env.name
    );
    let of = |section: Section| cards.iter().filter(move |card| card.section == section);
    for section in [Section::Purpose, Section::Remember] {
        let _ = writeln!(text, "## {}", section.heading());
        let mut any = false;
        for card in of(section) {
            any = true;
            let _ = writeln!(text, "- #{} {}", card.number, one_line(&card.title));
            if bodies {
                body_lines(&mut text, &card.body, RESUME_BODY_CHARS);
            }
        }
        if !any {
            text.push_str("(none yet)\n");
        }
    }
    let _ = writeln!(text, "## {}", Section::Progress.heading());
    let mut mine = false;
    for card in of(Section::Progress) {
        let own = card.author == env.me;
        mine |= own;
        let thread = card
            .thread
            .as_deref()
            .map(|thread| format!(" (thread {thread})"))
            .unwrap_or_default();
        let _ = writeln!(
            text,
            "- {}: {}{thread}",
            env.who(&card.author),
            one_line(&card.title)
        );
        if own {
            body_lines(&mut text, &card.body, RESUME_BODY_CHARS);
        }
    }
    if !mine {
        text.push_str("- (you have no progress card; write one with channel_memo_progress when you work here)\n");
    }
    let _ = writeln!(text, "## {}", Section::Remaining.heading());
    let open: Vec<&Card> = of(Section::Remaining)
        .filter(|card| !card.checked)
        .collect();
    let mut yours = false;
    for card in open
        .iter()
        .filter(|card| card.assignee.as_deref() == Some(env.me.as_str()))
    {
        yours = true;
        let thread = card
            .thread
            .as_deref()
            .map(|thread| format!(" (thread {thread})"))
            .unwrap_or_default();
        let _ = writeln!(
            text,
            "- [ ] #{} {} (yours){thread}",
            card.number,
            one_line(&card.title)
        );
        if bodies {
            body_lines(&mut text, &card.body, RESUME_BODY_CHARS);
        }
    }
    // ほかの人の担当は件数だけ（担当ごと）。担当の無いものも数える。
    let mut counts: Vec<(String, usize)> = Vec::new();
    for card in open
        .iter()
        .filter(|card| card.assignee.as_deref() != Some(env.me.as_str()))
    {
        let who = card
            .assignee
            .as_deref()
            .map_or_else(|| "unassigned".to_owned(), |id| env.who(id));
        match counts.iter_mut().find(|(name, _)| *name == who) {
            Some((_, count)) => *count += 1,
            None => counts.push((who, 1)),
        }
    }
    if !counts.is_empty() {
        let parts: Vec<String> = counts
            .iter()
            .map(|(who, count)| format!("{who} {count}"))
            .collect();
        let _ = writeln!(
            text,
            "- others: {} (read them with channel_memo_read)",
            parts.join(", ")
        );
    } else if !yours {
        text.push_str("(none)\n");
    }
    let _ = writeln!(text, "## {}", Section::ForUser.heading());
    let for_user: Vec<&Card> = of(Section::ForUser).filter(|card| !card.checked).collect();
    for card in for_user.iter().take(REMINDER_FOR_USER_CARDS) {
        let _ = writeln!(text, "- [ ] #{} {}", card.number, one_line(&card.title));
    }
    if for_user.len() > REMINDER_FOR_USER_CARDS {
        let _ = writeln!(
            text,
            "- ... {} more (channel_memo_read)",
            for_user.len() - REMINDER_FOR_USER_CARDS
        );
    }
    if for_user.is_empty() {
        text.push_str("(none)\n");
    }
    if text.chars().count() > max_chars {
        text = clip(&text, max_chars.saturating_sub(60));
        text.push_str("\n(cut: read the rest with channel_memo_read)");
    }
    text.trim_end().to_owned()
}

/// 会話の中で、最後に渡したチャンネルのメモ（囲みの中）。
fn last_reminder(history: &[crate::runtime::Message]) -> Option<String> {
    let open = format!("<{TAG}>");
    let close = format!("</{TAG}>");
    history.iter().rev().find_map(|message| {
        let text = message.user_text()?;
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&close)? + start;
        Some(text[start..end].trim().to_owned())
    })
}

/// 利用者の依頼に添える、チャンネルのメモの知らせ。前に渡したものから変わっていなければ `None`。
pub(crate) fn reminder(
    store: &MemoStore,
    env: &ChannelEnv,
    history: &[crate::runtime::Message],
) -> Option<String> {
    if env.hold_reminder {
        return None;
    }
    let cards = cards(store, &env.channel, false).ok()?;
    let current = render(env, &cards, false, MAX_REMINDER_CHARS);
    if last_reminder(history).as_deref() == Some(current.as_str()) {
        return None;
    }
    Some(format!("<{TAG}>\n{current}\n</{TAG}>"))
}

/// 最適化圧縮のあとの再開の文に入れる、チャンネルのメモ（本文つき）。
pub(crate) fn resume_section(store: &MemoStore, env: &ChannelEnv) -> String {
    let cards = cards(store, &env.channel, false).unwrap_or_default();
    format!(
        "<{TAG}>\n{}\n</{TAG}>",
        render(env, &cards, true, MAX_RESUME_CHARS)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(me: &str) -> ChannelEnv {
        ChannelEnv {
            channel: "c1".to_owned(),
            name: "general".to_owned(),
            me: me.to_owned(),
            members: vec![
                ("a1".to_owned(), "master".to_owned()),
                ("a2".to_owned(), "coder".to_owned()),
            ],
            user_name: "hoge".to_owned(),
            past_user_names: vec!["taro".to_owned()],
            hold_reminder: false,
        }
    }

    fn run(store: &MemoStore, me: &str, name: &str, args: Value) -> ToolResult {
        call(store, &env(me), name, &args)
    }

    #[test]
    fn 担当は_字がぴったり合う名前を先に見る() {
        let user = Ok(USER.to_owned());
        let agent = Ok("a2".to_owned());
        let mut env = env("a1");
        env.user_name = "Coder".to_owned();
        assert_eq!(env.resolve("@Coder"), user);
        assert_eq!(env.resolve("@coder"), agent);
        // どちらともぴったり合わなければ、人とみなす。
        assert_eq!(env.resolve("CODER"), user);
        assert_eq!(env.resolve("user"), user);
        assert_eq!(env.resolve("Me"), Ok("a1".to_owned()));
        env.user_name = "hoge".to_owned();
        assert_eq!(env.resolve("ＣＯＤＥＲ"), agent);
        // 前の名前も人。知らない名前は断る。
        assert_eq!(env.resolve("@taro"), user);
        assert!(env.resolve("@saburo").is_err());
        // 人が名前を変えたあとに user という名前のエージェントがいれば、そのエージェント。
        env.members[1].1 = "user".to_owned();
        assert_eq!(env.resolve("@user"), agent);
    }

    #[test]
    fn every_member_writes_and_progress_belongs_to_its_agent() {
        let store = MemoStore::memory();
        let result = run(
            &store,
            "a1",
            "channel_memo_add",
            json!({"section":"remaining","cards":[{"title":"税率を設定にする","assignee":"@coder","thread":"p9"},{"title":"README を直す"}]}),
        );
        assert!(!result.is_error, "{}", result.content);
        let result = run(
            &store,
            "a2",
            "channel_memo_check",
            json!({"section":"remaining","numbers":"1","note":"cargo test が通った"}),
        );
        assert!(!result.is_error, "{}", result.content);
        run(
            &store,
            "a2",
            "channel_memo_progress",
            json!({"title":"税率の設定を作っている","body":"src/tax.rs"}),
        );
        run(
            &store,
            "a2",
            "channel_memo_progress",
            json!({"title":"税率の設定を作り終えた"}),
        );
        let cards = cards(&store, "c1", false).unwrap();
        let progress: Vec<&Card> = cards
            .iter()
            .filter(|card| card.section == Section::Progress)
            .collect();
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].title, "税率の設定を作り終えた");
        assert_eq!(progress[0].author, "a2");
        let remaining = cards
            .iter()
            .find(|card| card.section == Section::Remaining && card.number == 1)
            .unwrap();
        assert!(remaining.checked);
        assert_eq!(remaining.assignee.as_deref(), Some("a2"));
        assert_eq!(remaining.thread.as_deref(), Some("p9"));
        // ほかの人の進み具合は書き換えられない。
        let result = run(
            &store,
            "a1",
            "channel_memo_update",
            json!({"section":"progress","number":1,"title":"x"}),
        );
        assert!(result.is_error);
    }

    #[test]
    fn remember_is_only_added_or_closed_with_a_reason() {
        let store = MemoStore::memory();
        run(
            &store,
            "a1",
            "channel_memo_add",
            json!({"section":"remember","cards":[{"title":"main には直接 push しない"}]}),
        );
        let result = run(
            &store,
            "a1",
            "channel_memo_update",
            json!({"section":"remember","number":1,"title":"x"}),
        );
        assert!(result.is_error);
        let result = run(
            &store,
            "a2",
            "channel_memo_close",
            json!({"section":"remember","numbers":"1","as":"revoked"}),
        );
        assert!(result.is_error);
        let result = run(
            &store,
            "a2",
            "channel_memo_close",
            json!({"section":"remember","numbers":"1","as":"revoked","reason":"人が取り下げた"}),
        );
        assert!(!result.is_error, "{}", result.content);
        assert!(cards(&store, "c1", false).unwrap().is_empty());
    }

    #[test]
    fn the_reminder_shows_own_cards_in_full_and_counts_the_others() {
        let store = MemoStore::memory();
        run(
            &store,
            "a1",
            "channel_memo_add",
            json!({"section":"purpose","cards":[{"title":"請求書の税率を直す"}]}),
        );
        run(
            &store,
            "a1",
            "channel_memo_add",
            json!({"section":"remaining","cards":[{"title":"自分の作業","assignee":"me"},{"title":"人の作業","assignee":"coder"},{"title":"誰でも"}]}),
        );
        run(
            &store,
            "a1",
            "channel_memo_progress",
            json!({"title":"見直し中","body":"詳しいこと"}),
        );
        run(
            &store,
            "a2",
            "channel_memo_progress",
            json!({"title":"実装中","body":"coder の詳しいこと"}),
        );
        let cards = cards(&store, "c1", false).unwrap();
        let text = render(&env("a1"), &cards, false, MAX_REMINDER_CHARS);
        assert!(text.contains("請求書の税率を直す"));
        assert!(text.contains("自分の作業 (yours)"));
        assert!(!text.contains("人の作業"));
        assert!(text.contains("@coder 1"));
        assert!(text.contains("unassigned 1"));
        assert!(text.contains("詳しいこと"));
        assert!(text.contains("@coder: 実装中"));
        assert!(!text.contains("coder の詳しいこと"));
        // 変わらなければ二度は渡さない。
        let first = reminder(&store, &env("a1"), &[]).unwrap();
        let history = vec![crate::runtime::Message::User(first)];
        assert!(reminder(&store, &env("a1"), &history).is_none());
        // マスターへの確認の依頼には、変わっていても添えない（メンバーが書いた字を、確認の印の外に並べない）。
        let asked = ChannelEnv {
            hold_reminder: true,
            ..env("a1")
        };
        assert!(reminder(&store, &asked, &[]).is_none());
    }

    #[test]
    fn the_user_edits_checks_and_restores_cards() {
        let store = MemoStore::memory();
        add_by_user(&store, "c1", Section::ForUser, "API キーを入れる").unwrap();
        let card = cards(&store, "c1", false).unwrap().remove(0);
        assert_eq!(card.assignee.as_deref(), Some(USER));
        set_checked_by_user(&store, card.id, true).unwrap();
        edit_by_user(&store, card.id, "API キーを設定に入れる", "本文").unwrap();
        set_removed_by_user(&store, card.id, true).unwrap();
        assert!(cards(&store, "c1", false).unwrap().is_empty());
        set_removed_by_user(&store, card.id, false).unwrap();
        let card = cards(&store, "c1", false).unwrap().remove(0);
        assert!(card.checked);
        assert_eq!(card.title, "API キーを設定に入れる");
        assert_eq!(notes(&store, card.id).unwrap().len(), 4);
    }

    #[test]
    fn milestones_are_reports_and_git_steps() {
        assert_eq!(
            milestone(crate::report::TOOL, &json!({"message": "済み"})),
            Some(Milestone::Report)
        );
        for command in [
            "git push -u origin feature/x",
            "cargo fmt && git -C repo -c push.negotiate=true push",
            "git merge develop",
            "gh pr create --fill",
            "make check; gh pr merge 12 --squash",
        ] {
            assert_eq!(
                milestone("run_command", &json!({"command": command})),
                Some(Milestone::Git),
                "{command}"
            );
        }
        for command in [
            "git status",
            "git merge-base HEAD develop",
            "gh pr list",
            "echo pushed",
            "git log --grep push",
        ] {
            assert_eq!(
                milestone("run_command", &json!({"command": command})),
                None,
                "{command}"
            );
        }
        assert_eq!(milestone("read_file", &json!({"path": "git push"})), None);
    }
}
