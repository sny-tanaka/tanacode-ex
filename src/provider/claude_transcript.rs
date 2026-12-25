//! Claude Code の会話ログ（`<設定フォルダ>/projects/*/<会話 ID>.jsonl`）を読み、tanacode-ex の会話（`Message` の列と
//! 会話の行）に写します（既存の会話の取り込み）。
//!
//! 会話ログの形を知っているのはここだけで、共通の側は `provider::ConversationSource` の入口から使います。
//! どれも重い読み取りなので、画面の糸ではなく裏で呼びます（`provider::ConversationSource::list_in_background` など）。
//!
//! 読み方は tanacode の `chat-log.ts` と同じです。
//! 1. 行を親（`parentUuid`）が先になる順に並べ直す（`parent_first`）。
//! 2. 巻き戻し（/rewind）や中断で外れた枝を落とし（`branch_cut`）、取り消された行（`retractedMessageUuids`）を外す。
//! 3. Claude Code は 1 つの応答を中身ごとに別の行に分け、同じ `message.id` を付けて書くので、続く行を 1 つの発言に
//!    まとめる（今の接続の `claude_code.rs` の `slot` と同じ考え方）。
//!
//! 写すもの: 依頼・応答・ツールの呼び出しと結果。考え（thinking）は画面の考えの行にだけ写し、モデルに渡す履歴には
//! 入れません（今の Claude Code の接続と同じ）。画像は写さず、取り込めなかったことを `ImportedRow::ImageSkipped` で
//! 中身の並びどおりの場所に残します。コマンドの記録（`/model` など）は画面の補足の行にだけ出し、依頼としてモデルに
//! 渡しません。子エージェント（sidechain）の行・メタの行・知らない種類の行は写しません。壊れた行は飛ばして数えます。
//! 結果の無いまま終わった呼び出しには、`runtime::repair_history` と同じ形の結果を足します。

use super::{FoundConversation, ImportError, ImportedConversation, ImportedRow};
use crate::aside::{Aside, AsideKind};
use crate::runtime::{Message, ProviderSession, ToolCall};
use crate::store::{Entry, ToolEntry};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// 候補の一覧に出す会話の数の上限（新しい順。tanacode の `MAX_SESSIONS` と同じ）。
pub(crate) const MAX_CANDIDATES: usize = 200;
/// 候補の一覧を作るとき、1 つの会話ログで読む先頭と末尾の大きさ（バイト。tanacode と同じ 64KB ずつ）。
pub(crate) const LIST_READ_BYTES: u64 = 64 * 1024;
/// 取り込める会話ログの大きさの上限（バイト）。超える物は読まずに断ります。
pub(crate) const MAX_TRANSCRIPT_BYTES: u64 = 50 * 1024 * 1024;
/// 写すツールの結果の字の上限（超えた分は切る。履歴が大きくなりすぎないように）。
pub(crate) const MAX_TOOL_OUTPUT_CHARS: usize = 20_000;
/// 題にする最初の発言の字の上限（tanacode と同じ 80 字）。
const TITLE_CHARS: usize = 80;

/// 題の強さ（強い物が勝つ。tanacode の `transcriptTitle` と同じ: 人が付けた名前 ＞ AI が付けた名前 ＞ 最初の発言）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TitleRank {
    FirstPrompt,
    Ai,
    Custom,
}

/// 1 行から読める題。
fn line_title(line: &Value) -> Option<(TitleRank, String)> {
    match line["type"].as_str()? {
        "custom-title" => non_empty(&line["customTitle"]).map(|title| (TitleRank::Custom, title)),
        "ai-title" => non_empty(&line["aiTitle"]).map(|title| (TitleRank::Ai, title)),
        "user" if is_main_line(line) => {
            let text = line["message"]["content"].as_str()?;
            // コマンドの記録（`/clear` など）は題にしない。
            if is_command_record(text) {
                return None;
            }
            let first = text.trim().lines().next()?.trim();
            (!first.is_empty()).then(|| {
                (
                    TitleRank::FirstPrompt,
                    first.chars().take(TITLE_CHARS).collect(),
                )
            })
        }
        _ => None,
    }
}

/// 会話ログの行から題を選びます（候補の一覧と取り込みの両方がこれを使う）。強い題が勝ち、同じ強さなら、人と AI の
/// 名前はあとの物（付け直した名前）、最初の発言は最初の物です。
fn pick_title<'a>(lines: impl IntoIterator<Item = &'a Value>) -> Option<String> {
    let mut best: Option<(TitleRank, String)> = None;
    for (rank, title) in lines.into_iter().filter_map(line_title) {
        let wins = best.as_ref().is_none_or(|(best_rank, _)| {
            rank > *best_rank || (rank == *best_rank && rank != TitleRank::FirstPrompt)
        });
        if wins {
            best = Some((rank, title));
        }
    }
    best.map(|(_, title)| title)
}

fn non_empty(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// 本筋の会話の行か（子エージェント・メタ・縮めたときの要約の行は除く）。
fn is_main_line(line: &Value) -> bool {
    let flag = |key: &str| line[key].as_bool().unwrap_or(false);
    !flag("isSidechain") && !flag("isMeta") && !flag("isCompactSummary")
}

/// CLI のコマンドの記録（`<command-name>…` の依頼の行と、`<local-command-stdout>…` の出力の行）か。
fn is_command_record(text: &str) -> bool {
    text.contains("<command-name>") || text.contains("<local-command-")
}

/// 読めたコマンドの記録。
#[derive(Debug, PartialEq)]
enum CommandRecord {
    /// コマンドを打った（`/model` と、その引数）。
    Invoked { name: String, args: String },
    /// コマンドの出力（空のこともある）。
    Output(String),
}

impl CommandRecord {
    /// 記録の印から読みます。名前も出力の印も読めなければ `None`（普通の依頼として扱う）。
    fn of(text: &str) -> Option<Self> {
        if let Some(name) = tag(text, "command-name") {
            return Some(Self::Invoked {
                name: name.to_owned(),
                args: tag(text, "command-args").unwrap_or_default().to_owned(),
            });
        }
        let outputs: Vec<&str> = ["local-command-stdout", "local-command-stderr"]
            .iter()
            .filter_map(|name| tag(text, name))
            .collect();
        (!outputs.is_empty()).then(|| {
            Self::Output(
                outputs
                    .into_iter()
                    .filter(|output| !output.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })
    }
}

/// `<name>…</name>` の中身（無ければ `None`）。
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim())
}

fn uuid_of(line: &Value) -> Option<&str> {
    line["uuid"].as_str()
}

/// 行を、親（`parentUuid`）が先になる順に並べ直します（tanacode の `parentFirst` と同じ）。Claude Code は親より先に
/// 子の行を書くことがあるためです。親がこのファイルに無い行はそのままの位置に出し、親が最後まで出てこなかった行は
/// 終わりにまとめて出します。
fn parent_first(lines: Vec<Value>) -> Vec<Value> {
    let uuids: HashSet<String> = lines
        .iter()
        .filter_map(|line| uuid_of(line).map(str::to_owned))
        .collect();
    let mut done: HashSet<String> = HashSet::new();
    // 親の uuid → 親を待っている行。待ち始めた順も持つ（終わりに出す順を決まった物にする）。
    let mut waiting: HashMap<String, Vec<Value>> = HashMap::new();
    let mut waiting_order: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let parent = line["parentUuid"].as_str().map(str::to_owned);
        match parent {
            Some(parent) if uuids.contains(&parent) && !done.contains(&parent) => {
                if !waiting.contains_key(&parent) {
                    waiting_order.push(parent.clone());
                }
                waiting.entry(parent).or_default().push(line);
            }
            _ => {
                // 出した行の子を、深さ優先で続けて出す（深い鎖でも積み上げで、呼び出しを重ねない）。
                let mut stack = vec![line];
                while let Some(line) = stack.pop() {
                    if let Some(uuid) = uuid_of(&line).map(str::to_owned) {
                        if let Some(children) = waiting.remove(&uuid) {
                            stack.extend(children.into_iter().rev());
                        }
                        done.insert(uuid);
                    }
                    out.push(line);
                }
            }
        }
    }
    for parent in waiting_order {
        if let Some(children) = waiting.remove(&parent) {
            out.extend(children);
        }
    }
    out
}

/// 会話の行の種類（uuid と parentUuid でつながる行。tanacode の `transcript-line.ts` の `CONVERSATION_TYPES` と同じ）。
const CONVERSATION_TYPES: [&str; 4] = ["user", "assistant", "system", "attachment"];

/// 本筋の会話の行（uuid でつながる行。子エージェントの行は除く）か。
fn is_conversation(line: &Value) -> bool {
    line["type"]
        .as_str()
        .is_some_and(|kind| CONVERSATION_TYPES.contains(&kind))
        && uuid_of(line).is_some()
        && !line["isSidechain"].as_bool().unwrap_or(false)
}

/// 利用者の依頼の行か（結果の行・メタ・要約の行は除く）。
fn is_prompt(line: &Value) -> bool {
    let flag = |key: &str| line[key].as_bool().unwrap_or(false);
    let content = &line["message"]["content"];
    line["type"] == "user"
        && !flag("isMeta")
        && !flag("isCompactSummary")
        && (content.is_string()
            || content
                .as_array()
                .is_some_and(|blocks| !blocks.iter().any(|block| block["type"] == "tool_result")))
}

/// 巻き戻し（/rewind）と中断で外れた枝の始まり（tanacode の `branchCut` と同じ）。依頼の親が直前の行ではなく、
/// 間に依頼か応答があれば枝分かれとみなし、`kept` をそこで切る位置を返します。最初の依頼を中断したときは次の依頼の親が
/// 無い（null）ので、会話の始まりからの枝分かれとみなします。親が見つからない依頼は切りません。
/// `positions` は、`kept` の中の会話の行の uuid → 位置の表です（後ろから探さずに引くため）。
fn branch_cut(kept: &[Value], positions: &HashMap<String, usize>, line: &Value) -> Option<usize> {
    if !is_prompt(line) {
        return None;
    }
    let after_parent = match &line["parentUuid"] {
        Value::Null if line.get("parentUuid").is_some() => 0,
        Value::String(parent) => positions.get(parent)? + 1,
        _ => return None,
    };
    // 親より後の会話の行（uuid の無い行は会話でないので、切る位置を決めない）。
    let first = kept[after_parent..].iter().position(is_conversation)? + after_parent;
    kept[first..]
        .iter()
        .any(|line| {
            is_conversation(line) && matches!(line["type"].as_str(), Some("user" | "assistant"))
        })
        .then_some(first)
}

/// この行が取り消した行の uuid（tanacode の `retractedUuidsOf` と同じ）。
fn retracted_uuids(line: &Value) -> HashSet<&str> {
    let carries = matches!(line["type"].as_str(), Some("user" | "assistant"))
        || (line["type"] == "system" && line["subtype"] == "model_refusal_fallback");
    if !carries {
        return HashSet::new();
    }
    line["retractedMessageUuids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|uuid| !uuid.is_empty())
        .collect()
}

/// 並べ直した行から、外れた枝と取り消された行を落とします（tanacode の `chatEventsOf` の読み方と同じ）。
fn main_branch(lines: Vec<Value>) -> Vec<Value> {
    let mut kept: Vec<Value> = Vec::with_capacity(lines.len());
    // 残した会話の行の uuid → `kept` の中の位置。
    let mut positions: HashMap<String, usize> = HashMap::new();
    for line in lines {
        let conversation = is_conversation(&line);
        if conversation && let Some(cut) = branch_cut(&kept, &positions, &line) {
            kept.truncate(cut);
            positions.retain(|_, at| *at < cut);
        }
        if conversation {
            let retracted: HashSet<String> = retracted_uuids(&line)
                .into_iter()
                .map(str::to_owned)
                .collect();
            if retracted.iter().any(|uuid| positions.contains_key(uuid)) {
                kept.retain(|kept| uuid_of(kept).is_none_or(|uuid| !retracted.contains(uuid)));
                // 位置がずれたので、表を作り直す（取り消しはまれ）。
                positions = kept
                    .iter()
                    .enumerate()
                    .filter(|(_, kept)| is_conversation(kept))
                    .filter_map(|(at, kept)| uuid_of(kept).map(|uuid| (uuid.to_owned(), at)))
                    .collect();
            }
        }
        if conversation && let Some(uuid) = uuid_of(&line) {
            positions.insert(uuid.to_owned(), kept.len());
        }
        kept.push(line);
    }
    kept
}

/// 同じ uuid の行は、最初の 1 行だけを残します（Claude Code が同じ行を書き直すことがあるため。uuid の無い行は残す）。
fn unique_lines(lines: Vec<Value>) -> Vec<Value> {
    let mut seen: HashSet<String> = HashSet::new();
    lines
        .into_iter()
        .filter(|line| uuid_of(line).is_none_or(|uuid| seen.insert(uuid.to_owned())))
        .collect()
}

/// ファイルの先頭と末尾（`LIST_READ_BYTES` ずつ）を読み、行に分けます。切れ目で途切れた行（先頭の最後の行と、
/// 末尾の最初の行）ははっきり捨てます（途中から始まる字が、たまたま別の行として読めてしまわないように）。
fn head_and_tail(path: &Path) -> std::io::Result<Vec<Value>> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut read = |from: u64, len: u64| -> std::io::Result<String> {
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::with_capacity(len as usize);
        (&mut file).take(len).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut text = read(0, LIST_READ_BYTES.min(size))?;
    if size > LIST_READ_BYTES {
        // 先頭の最後の行は途中で切れている（改行で終わっていなければ捨てる）。
        if !text.ends_with('\n') {
            text.truncate(text.rfind('\n').map_or(0, |at| at + 1));
        }
        // 末尾は 1 バイト前から読み、最初の改行までを捨てる（ちょうど行の頭から始まるなら、前の改行だけを捨てる）。
        let from = size.saturating_sub(LIST_READ_BYTES).max(LIST_READ_BYTES);
        let tail = read(from - 1, size - from + 1)?;
        if let Some(at) = tail.find('\n') {
            text.push_str(&tail[at + 1..]);
        }
    }
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// tanacode-ex が自分で動かした会話か（tanacode-ex の MCP サーバーのツール `mcp__tanacode__…` を呼んでいる）。
/// 控えた会話 ID（DB 版 45 の `claude_sessions`）より前の会話を外すための手がかりです。ツールを 1 度も呼ばなかった
/// 古い会話は見分けられず、候補に残ります（受け入れる）。tanacode のサーバーは `tanacode-…` の名前なので重なりません。
fn ran_by_tanacode_ex(lines: &[Value]) -> bool {
    let prefix = format!("mcp__{}__", super::mcp_server::SERVER_NAME);
    lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .filter_map(|line| line["message"]["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["name"].as_str())
        .any(|name| name.starts_with(&prefix))
}

/// `config_dir` の会話ログから、取り込める会話の候補を新しい順に（最大 `MAX_CANDIDATES` 件）返します。
/// `known`（もう取り込んだ会話 ID）・空のファイル・作業フォルダの分からない会話・題の無い会話は外します。
/// リンクはたどって確かめ、ふつうのファイルだけを候補にします（FIFO などは開かない）。
/// 読めないフォルダやファイルは飛ばします（候補に出ないだけ）。
pub(crate) fn list(config_dir: &Path, known: &HashSet<String>) -> Vec<FoundConversation> {
    let Ok(projects) = std::fs::read_dir(config_dir.join("projects")) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf, String)> = projects
        .flatten()
        .filter_map(|project| std::fs::read_dir(project.path()).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_owned();
            let meta = std::fs::metadata(&path).ok()?;
            if !meta.is_file() || meta.len() == 0 || known.contains(&id) {
                return None;
            }
            Some((meta.modified().ok()?, path, id))
        })
        .collect();
    // 新しい順。同じ時刻なら ID の順（並びを決まった物にする）。
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    let mut found = Vec::new();
    for (modified, path, id) in files {
        if found.len() >= MAX_CANDIDATES {
            break;
        }
        let Ok(lines) = head_and_tail(&path) else {
            continue;
        };
        if ran_by_tanacode_ex(&lines) {
            continue;
        }
        let cwd = lines.iter().find_map(|line| non_empty(&line["cwd"]));
        let (Some(cwd), Some(title)) = (cwd, pick_title(&lines)) else {
            continue;
        };
        found.push(FoundConversation {
            id,
            cwd: PathBuf::from(cwd),
            title,
            updated_at: modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
            path,
        });
    }
    found
}

/// 会話ログ `path` を読み、会話に写します。大きすぎるファイル・ふつうのファイルでない物は断り、作業フォルダが
/// 分からない・無い会話も断ります（取り込まない）。壊れた行は飛ばして `skipped` に数え、知らない種類の行は黙って
/// 飛ばします。
pub(crate) fn read(path: &Path) -> Result<ImportedConversation, ImportError> {
    let unreadable = |error: std::io::Error| ImportError::Unreadable(error.to_string());
    let meta = std::fs::metadata(path).map_err(unreadable)?;
    if !meta.is_file() {
        return Err(ImportError::Unreadable(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > MAX_TRANSCRIPT_BYTES {
        return Err(ImportError::TooLarge(meta.len()));
    }
    // 確かめたあとに大きくなっても、上限を 1 バイト超えたところで読むのをやめて断る。
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(unreadable)?
        .take(MAX_TRANSCRIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(ImportError::TooLarge(bytes.len() as u64));
    }
    let text = String::from_utf8_lossy(&bytes);
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_owned();
    let mut skipped = 0;
    let mut lines = Vec::new();
    for raw in text.lines().filter(|raw| !raw.trim().is_empty()) {
        match serde_json::from_str::<Value>(raw) {
            Ok(line) if line.is_object() => lines.push(line),
            _ => skipped += 1,
        }
    }
    let cwd = lines
        .iter()
        .find_map(|line| non_empty(&line["cwd"]))
        .map(PathBuf::from)
        .ok_or(ImportError::NoFolder)?;
    if !cwd.is_dir() {
        return Err(ImportError::MissingFolder(cwd));
    }
    let title = pick_title(&lines);
    let mut writer = Writer::default();
    for line in main_branch(parent_first(unique_lines(lines))) {
        if !is_main_line(&line) {
            continue;
        }
        match line["type"].as_str() {
            Some("user") => writer.user(&line["message"]["content"]),
            Some("assistant") => writer.assistant(&line),
            // 題・作業中の知らせ・要約など、会話の中身でない行は写さない。
            _ => {}
        }
    }
    writer.finish();
    let history_len = writer.history.len();
    Ok(ImportedConversation {
        session: ProviderSession {
            kind: crate::ProviderKind::Claude,
            id,
            workspace: cwd.clone(),
            history_len,
            wrap_up_left: false,
        },
        cwd,
        title,
        history: writer.history,
        rows: writer.rows,
        skipped,
        model: writer.model,
    })
}

/// 書き足している途中のモデルの発言（同じ `message.id` の行を 1 つにまとめるため）。
struct OpenMessage {
    /// 会話ログの `message.id`（無ければ、その行だけの発言）。
    id: Option<String>,
    /// 履歴の中の位置。
    at: usize,
    /// 画面の応答の行と、ツールの行の位置（続けて書き足すため）。
    text_row: Option<usize>,
    tools_row: Option<usize>,
}

/// 会話ログの行を、順に `Message` の列と会話の行に書いていくもの。
#[derive(Default)]
struct Writer {
    history: Vec<Message>,
    rows: Vec<ImportedRow>,
    /// ツールの呼び出しの ID → 名前（結果の行に名前を付けるため）。
    names: HashMap<String, String>,
    open: Option<OpenMessage>,
    /// 読んだモデルの行の数（`message.id` の無い行の鍵に使う）。
    lines_seen: usize,
    /// 最後の応答のモデル。
    model: Option<String>,
}

impl Writer {
    fn user(&mut self, content: &Value) {
        let blocks: Vec<Value> = match content {
            Value::String(text) => vec![serde_json::json!({ "type": "text", "text": text })],
            Value::Array(blocks) => blocks.clone(),
            _ => return,
        };
        // コマンドの記録は、依頼としてモデルに渡さず、画面の補足の行にだけ出す。
        let texts: Vec<&str> = blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect();
        // 名前も出力も読めない（印が崩れた）ときは、黙って消さず、普通の依頼として写す（tanacode と同じ）。
        let records: Vec<CommandRecord> = texts
            .iter()
            .filter(|text| is_command_record(text))
            .filter_map(|text| CommandRecord::of(text))
            .collect();
        if !records.is_empty() {
            for record in records {
                self.command_record(record);
            }
            return;
        }
        // 依頼（文か画像のある行）が来たら、モデルの発言は終わり。結果だけの行は、発言の途中に挟まることがある。
        if blocks
            .iter()
            .any(|block| matches!(block["type"].as_str(), Some("text" | "image")))
        {
            self.open = None;
        }
        // 画像と文は中身の並びどおりに出す（画像の前後で画面の依頼の行を分ける）。履歴は 1 つの依頼にまとめる。
        let mut whole = String::new();
        let mut segment = String::new();
        for block in &blocks {
            match block["type"].as_str() {
                Some("text") => {
                    if let Some(part) = block["text"]
                        .as_str()
                        .filter(|part| !part.trim().is_empty())
                    {
                        for text in [&mut whole, &mut segment] {
                            if !text.is_empty() {
                                text.push_str("\n\n");
                            }
                            text.push_str(part);
                        }
                    }
                }
                Some("tool_result") => self.tool_result(block),
                Some("image") => {
                    self.flush_user(&mut segment);
                    self.rows.push(ImportedRow::ImageSkipped);
                }
                _ => {}
            }
        }
        self.flush_user(&mut segment);
        if !whole.is_empty() {
            self.history.push(Message::User(whole));
        }
    }

    fn flush_user(&mut self, segment: &mut String) {
        if !segment.is_empty() {
            self.rows
                .push(ImportedRow::Entry(Entry::User(std::mem::take(segment))));
        }
    }

    /// コマンドの記録を補足の行にします。出力の行は、直前のコマンドの行に書き足します。
    fn command_record(&mut self, record: CommandRecord) {
        let output = match record {
            CommandRecord::Invoked { name, args } => {
                self.rows.push(ImportedRow::Entry(Entry::Aside(Aside::new(
                    AsideKind::Command,
                    &name,
                    &args,
                ))));
                return;
            }
            CommandRecord::Output(output) => output,
        };
        // 出力が空のコマンド（`/clear` など）は、行を増やさない。
        if output.is_empty() {
            return;
        }
        if let Some(ImportedRow::Entry(Entry::Aside(aside))) = self.rows.last_mut()
            && aside.kind == AsideKind::Command
        {
            let detail = if aside.detail.is_empty() {
                output
            } else {
                format!("{}\n{output}", aside.detail)
            };
            *aside = Aside::new(AsideKind::Command, &aside.name.clone(), &detail);
            return;
        }
        self.rows.push(ImportedRow::Entry(Entry::Aside(Aside::new(
            AsideKind::Command,
            "local-command-stdout",
            &output,
        ))));
    }

    /// いまの行を書き足すモデルの発言の位置。同じ `message.id` の発言が開いていて、その後ろに結果しか無ければ、
    /// そこに書き足します（並行の呼び出しの結果が、続きの行より先に書かれることがあるため）。無ければ新しく足します。
    fn slot(&mut self, id: Option<&str>) -> usize {
        if let Some(open) = &self.open
            && id.is_some()
            && open.id.as_deref() == id
            && matches!(self.history.get(open.at), Some(Message::Assistant { .. }))
            && self.history[open.at + 1..]
                .iter()
                .all(|message| matches!(message, Message::Tool { .. }))
        {
            return open.at;
        }
        self.history.push(Message::Assistant {
            content: String::new(),
            calls: Vec::new(),
        });
        let at = self.history.len() - 1;
        self.open = Some(OpenMessage {
            id: id.map(str::to_owned),
            at,
            text_row: None,
            tools_row: None,
        });
        at
    }

    fn assistant(&mut self, line: &Value) {
        let message = &line["message"];
        let blocks: Vec<Value> = match &message["content"] {
            Value::String(text) => vec![serde_json::json!({ "type": "text", "text": text })],
            Value::Array(blocks) => blocks.clone(),
            _ => return,
        };
        // CLI が失敗を知らせるために作った文（未ログインなど）は、モデルの発言ではない（今の接続と同じ）。
        // 画面にだけ警告の補足として残す。
        if line["isApiErrorMessage"] == true || message["model"] == "<synthetic>" {
            let text: Vec<&str> = blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .collect();
            let text = text.join("\n\n");
            if !text.trim().is_empty() {
                self.rows.push(ImportedRow::Entry(Entry::Aside(Aside::new(
                    AsideKind::Warning,
                    &text,
                    &text,
                ))));
            }
            return;
        }
        let model = message["model"].as_str().filter(|model| !model.is_empty());
        if let Some(model) = model {
            self.model = Some(model.to_owned());
        }
        let label = model.map_or_else(
            || crate::ProviderKind::Claude.label().to_owned(),
            |model| crate::runtime::agent_label(crate::ProviderKind::Claude, model),
        );
        // `message.id` の無い行は、その行の中身だけを 1 つの発言にする（行ごとに違う鍵。会話ログの ID とは重ならない）。
        self.lines_seen += 1;
        let key = message["id"]
            .as_str()
            .map_or_else(|| format!("\0line {}", self.lines_seen), str::to_owned);
        let id = Some(key.as_str());
        for block in &blocks {
            match block["type"].as_str() {
                Some("text") => {
                    let Some(part) = block["text"]
                        .as_str()
                        .filter(|part| !part.trim().is_empty())
                    else {
                        continue;
                    };
                    let at = self.slot(id);
                    if let Message::Assistant { content, .. } = &mut self.history[at] {
                        if !content.is_empty() {
                            content.push_str("\n\n");
                        }
                        content.push_str(part);
                    }
                    self.write_text_row(&label, part);
                }
                // 考えは画面の考えの行にだけ（モデルに渡す履歴には入れない）。
                Some("thinking") => {
                    if let Some(thinking) = non_empty(&block["thinking"]) {
                        self.rows
                            .push(ImportedRow::Entry(Entry::Thinking(thinking)));
                    }
                }
                Some("tool_use") => {
                    let (Some(call_id), Some(name)) =
                        (block["id"].as_str(), block["name"].as_str())
                    else {
                        continue;
                    };
                    let at = self.slot(id);
                    let call = ToolCall {
                        id: call_id.to_owned(),
                        name: name.to_owned(),
                        arguments: block["input"].clone(),
                        metadata: None,
                    };
                    if let Message::Assistant { calls, .. } = &mut self.history[at] {
                        if calls.iter().any(|known| known.id == call.id) {
                            continue;
                        }
                        calls.push(call.clone());
                    }
                    self.names.insert(call.id.clone(), call.name.clone());
                    self.write_tool_row(&call);
                }
                Some("image") => self.rows.push(ImportedRow::ImageSkipped),
                _ => {}
            }
        }
    }

    /// 開いている発言の応答の行に書き足します（それが最後の行でなければ、新しい行にする）。
    fn write_text_row(&mut self, label: &str, part: &str) {
        let last = self.rows.len().checked_sub(1);
        if let Some(open) = &self.open
            && open.text_row.is_some()
            && open.text_row == last
            && let Some(ImportedRow::Entry(Entry::Assistant { text, .. })) = self.rows.last_mut()
        {
            text.push_str("\n\n");
            text.push_str(part);
            return;
        }
        self.rows.push(ImportedRow::Entry(Entry::Assistant {
            label: label.to_owned(),
            text: part.to_owned(),
        }));
        if let Some(open) = &mut self.open {
            open.text_row = Some(self.rows.len() - 1);
        }
    }

    /// 開いている発言のツールの行に、呼び出しを書き足します（それが最後の行でなければ、新しい行にする）。
    fn write_tool_row(&mut self, call: &ToolCall) {
        let entry = ToolEntry {
            id: call.id.clone(),
            name: call.name.clone(),
            summary: summary(&call.arguments),
            ok: None,
            output: String::new(),
            patch: None,
            file: None,
            arguments: crate::tools::KeptArguments::of(&call.name, &call.arguments),
            // CLI の会話ログには、判定役の答えは残らない。
            judged: Vec::new(),
        };
        let last = self.rows.len().checked_sub(1);
        if let Some(open) = &self.open
            && open.tools_row.is_some()
            && open.tools_row == last
            && let Some(ImportedRow::Entry(Entry::Tools(tools))) = self.rows.last_mut()
        {
            tools.push(entry);
            return;
        }
        self.rows
            .push(ImportedRow::Entry(Entry::Tools(vec![entry])));
        if let Some(open) = &mut self.open {
            open.tools_row = Some(self.rows.len() - 1);
        }
    }

    fn tool_result(&mut self, block: &Value) {
        let Some(id) = block["tool_use_id"].as_str() else {
            return;
        };
        let is_error = block["is_error"].as_bool().unwrap_or(false);
        let output = match &block["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => {
                let mut text = String::new();
                for part in parts {
                    match part["type"].as_str() {
                        Some("text") => {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(part["text"].as_str().unwrap_or_default());
                        }
                        Some("image") => self.rows.push(ImportedRow::ImageSkipped),
                        _ => {}
                    }
                }
                text
            }
            _ => String::new(),
        };
        let output = cut_output(&output);
        let name = self.names.get(id).cloned().unwrap_or_default();
        // 画面のツールの行に、成否と結果を書き込む（呼び出しの行が無ければ、結果だけは履歴に残す）。
        self.set_tool_row(id, !is_error, &output);
        self.history.push(Message::Tool {
            id: id.to_owned(),
            name,
            content: output,
            is_error,
            attachments: Vec::new(),
        });
    }

    fn set_tool_row(&mut self, id: &str, ok: bool, output: &str) {
        for row in self.rows.iter_mut().rev() {
            if let ImportedRow::Entry(Entry::Tools(tools)) = row
                && let Some(tool) = tools.iter_mut().find(|tool| tool.id == id)
            {
                tool.ok = Some(ok);
                tool.output = output.to_owned();
                return;
            }
        }
    }

    /// 写し終えた履歴を、続きを送れる形に整えます（`runtime::repair_history` と同じ）。結果の無いまま終わった
    /// 呼び出しには失敗の結果を足し、画面のツールの行も失敗にします。
    fn finish(&mut self) {
        let added = crate::runtime::add_missing_results(&mut self.history);
        for id in &added {
            self.set_tool_row(id, false, crate::runtime::NOT_EXECUTED_RESULT);
        }
        if !self.history.is_empty() {
            crate::runtime::repair_history(&mut self.history, crate::runtime::INTERRUPTED_NOTE);
        }
    }
}

/// ツールの結果を `MAX_TOOL_OUTPUT_CHARS` で切ります。切ったときは、元の字の数をモデルにも分かるように書き足します。
fn cut_output(output: &str) -> String {
    let total = output.chars().count();
    if total <= MAX_TOOL_OUTPUT_CHARS {
        return output.to_owned();
    }
    format!(
        "{}\n[Imported output truncated: showing {MAX_TOOL_OUTPUT_CHARS} of {total} characters.]",
        crate::tools::truncate_chars(output, MAX_TOOL_OUTPUT_CHARS)
    )
}

/// ツールの行の 1 行の説明（Claude Code のツールの入力のうち、対象を表す鍵の最初の物）。
fn summary(input: &Value) -> String {
    [
        "file_path",
        "path",
        "command",
        "pattern",
        "url",
        "query",
        "description",
    ]
    .iter()
    .find_map(|key| non_empty(&input[*key]))
    .map(|text| text.lines().next().unwrap_or_default().to_owned())
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 一時フォルダの設定フォルダに、会話ログを置きます（本物の `~/.claude` は読まない）。
    fn write_transcript(config: &Path, project: &str, id: &str, lines: &[Value]) -> PathBuf {
        let dir = config.join("projects").join(project);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(&path, text.join("\n")).unwrap();
        path
    }

    fn user(cwd: &Path, content: Value) -> Value {
        json!({ "type": "user", "cwd": cwd, "sessionId": "s", "message": { "role": "user", "content": content } })
    }

    fn assistant(content: Value) -> Value {
        json!({ "type": "assistant", "message": { "role": "assistant", "content": content } })
    }

    #[test]
    fn 会話を依頼・応答・ツールの行に写し_考えは考えの行_画像は取り込めない印_子の行は写さない() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let path = write_transcript(
            &dir.path().join("config"),
            "-work",
            "abc",
            &[
                user(&work, json!("README を直して")),
                assistant(json!([
                    { "type": "thinking", "thinking": "まず読む" },
                    { "type": "text", "text": "読みます。" },
                    { "type": "tool_use", "id": "t1", "name": "Read", "input": { "file_path": "/w/README.md" } },
                ])),
                user(
                    &work,
                    json!([
                        { "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "# 見出し" }, { "type": "image", "source": {} }] },
                    ]),
                ),
                // 子エージェントの行とメタの行は写さない
                json!({ "type": "user", "isSidechain": true, "message": { "content": "子への依頼" } }),
                json!({ "type": "user", "isMeta": true, "message": { "content": "メタ" } }),
                // 知らない種類の行は黙って飛ばす（壊れた行には数えない）
                json!({ "type": "from_later_version", "x": 1 }),
                assistant(json!([{ "type": "text", "text": "直しました。" }])),
            ],
        );
        let imported = read(&path).unwrap();
        assert_eq!(imported.skipped, 0);
        assert_eq!(imported.cwd, work);
        assert_eq!(imported.title.as_deref(), Some("README を直して"));
        // モデルに渡す履歴: 依頼・呼び出し・結果・応答（考えは入れない）
        assert_eq!(
            imported.history,
            vec![
                Message::User("README を直して".to_owned()),
                Message::Assistant {
                    content: "読みます。".to_owned(),
                    calls: vec![ToolCall {
                        id: "t1".to_owned(),
                        name: "Read".to_owned(),
                        arguments: json!({ "file_path": "/w/README.md" }),
                        metadata: None,
                    }],
                },
                Message::Tool {
                    id: "t1".to_owned(),
                    name: "Read".to_owned(),
                    content: "# 見出し".to_owned(),
                    is_error: false,
                    attachments: Vec::new(),
                },
                Message::Assistant {
                    content: "直しました。".to_owned(),
                    calls: Vec::new(),
                },
            ]
        );
        // 続きの手がかりは、会話 ID・作業フォルダ・履歴の件数
        assert_eq!(imported.session.id, "abc");
        assert_eq!(imported.session.kind, crate::ProviderKind::Claude);
        assert_eq!(imported.session.workspace, work);
        assert_eq!(imported.session.history_len, 4);
        // 画面の行: 依頼・考え・応答・ツール（成否と結果）・画像の印・応答
        let kinds: Vec<&str> = imported
            .rows
            .iter()
            .map(|row| match row {
                ImportedRow::Entry(Entry::User(_)) => "user",
                ImportedRow::Entry(Entry::Thinking(_)) => "thinking",
                ImportedRow::Entry(Entry::Assistant { .. }) => "assistant",
                ImportedRow::Entry(Entry::Tools(_)) => "tools",
                ImportedRow::ImageSkipped => "image",
                ImportedRow::Entry(_) => "other",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "user",
                "thinking",
                "assistant",
                "tools",
                "image",
                "assistant"
            ]
        );
        let ImportedRow::Entry(Entry::Tools(tools)) = &imported.rows[3] else {
            panic!("ツールの行");
        };
        assert_eq!(tools[0].summary, "/w/README.md");
        assert_eq!(tools[0].ok, Some(true));
        assert_eq!(tools[0].output, "# 見出し");
    }

    #[test]
    fn 壊れた行は飛ばして数え_作業フォルダが無い・消えた会話と大きすぎる会話は断る() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        // 壊れた行（途中で切れた JSON・JSON でない行・配列の行）は飛ばして数える
        let path = config.join("projects/-work/broken.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n{{\"type\":\"user\",\n not json\n[1,2]\n{}\n",
                user(&work, json!("始め")),
                assistant(json!("終わり"))
            ),
        )
        .unwrap();
        let imported = read(&path).unwrap();
        assert_eq!(imported.skipped, 3);
        assert_eq!(imported.history.len(), 2);
        // 作業フォルダが分からない会話は断る
        let no_cwd = write_transcript(
            &config,
            "-x",
            "nocwd",
            &[json!({ "type": "user", "message": { "content": "a" } })],
        );
        assert_eq!(read(&no_cwd).err(), Some(ImportError::NoFolder));
        // 作業フォルダが消えた会話は断る
        let gone = dir.path().join("gone");
        let moved = write_transcript(&config, "-gone", "moved", &[user(&gone, json!("a"))]);
        assert_eq!(read(&moved).err(), Some(ImportError::MissingFolder(gone)));
        // 上限を超える大きさの会話は、読まずに断る
        let big = config.join("projects/-work/big.jsonl");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(MAX_TRANSCRIPT_BYTES + 1).unwrap();
        assert_eq!(
            read(&big).err(),
            Some(ImportError::TooLarge(MAX_TRANSCRIPT_BYTES + 1))
        );
        // 無いファイル
        assert!(matches!(
            read(&config.join("none.jsonl")),
            Err(ImportError::Unreadable(_))
        ));
    }

    #[test]
    fn 候補は新しい順で_取り込み済み・空・作業フォルダや題の無い会話を外し_題は人_ai_最初の発言の順()
     {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let set_time = |path: &Path, secs: u64| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .unwrap();
        };
        let old = write_transcript(
            &config,
            "-a",
            "old",
            &[user(&work, json!("古い依頼\n2 行目"))],
        );
        set_time(&old, 1_000);
        let named = write_transcript(
            &config,
            "-b",
            "named",
            &[
                user(&work, json!("最初の発言")),
                json!({ "type": "ai-title", "aiTitle": "AI の名前" }),
                json!({ "type": "custom-title", "customTitle": "人の名前" }),
                json!({ "type": "ai-title", "aiTitle": "あとの AI の名前" }),
            ],
        );
        set_time(&named, 3_000);
        let ai = write_transcript(
            &config,
            "-b",
            "ai",
            &[
                user(&work, json!("<command-name>/clear</command-name>")),
                json!({ "type": "ai-title", "aiTitle": "AI だけ" }),
            ],
        );
        set_time(&ai, 2_000);
        // 外す物: 取り込み済み・空のファイル・作業フォルダの無い会話・題の無い会話・jsonl でないファイル
        let known = write_transcript(&config, "-a", "known", &[user(&work, json!("済み"))]);
        set_time(&known, 4_000);
        std::fs::write(config.join("projects/-a/empty.jsonl"), "").unwrap();
        write_transcript(
            &config,
            "-a",
            "nocwd",
            &[json!({ "type": "user", "message": { "content": "a" } })],
        );
        write_transcript(
            &config,
            "-a",
            "notitle",
            &[user(&work, json!([{ "type": "text", "text": "配列だけ" }]))],
        );
        std::fs::write(config.join("projects/-a/notes.txt"), "x").unwrap();
        let found = list(&config, &HashSet::from(["known".to_owned()]));
        let summary: Vec<(&str, &str, u64)> = found
            .iter()
            .map(|found| (found.id.as_str(), found.title.as_str(), found.updated_at))
            .collect();
        assert_eq!(
            summary,
            [
                ("named", "人の名前", 3_000),
                ("ai", "AI だけ", 2_000),
                ("old", "古い依頼", 1_000),
            ]
        );
        assert!(found.iter().all(|found| found.cwd == work));
        assert_eq!(found[0].path, named);
        // 設定フォルダに projects が無ければ空
        assert!(list(&dir.path().join("none"), &HashSet::new()).is_empty());
    }

    #[test]
    fn 取り込みの元は_claude_code_の接続だけで_裏の糸でも同じに読める() {
        use super::super::ConversationSource;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let path = write_transcript(&config, "-w", "s1", &[user(&work, json!("依頼"))]);
        // 取り込めるのは Claude Code の接続で、設定フォルダが決まっているときだけ
        assert_eq!(
            ConversationSource::of(crate::ProviderKind::OpenAI, Some(config.clone())),
            None
        );
        assert_eq!(
            ConversationSource::of(crate::ProviderKind::Claude, None),
            None
        );
        let source = ConversationSource::of(crate::ProviderKind::Claude, Some(config)).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let found = runtime.block_on(source.list_in_background(HashSet::new()));
        assert_eq!(found, source.list(&HashSet::new()));
        assert_eq!(found[0].id, "s1");
        let imported = runtime.block_on(source.read_in_background(path.clone()));
        assert_eq!(imported, source.read(&path));
        // 応答の無いまま終わった依頼には、中断の知らせの発言が足される（続きを送れる形）
        assert_eq!(
            imported.unwrap().history,
            vec![
                Message::User("依頼".to_owned()),
                Message::Assistant {
                    content: crate::runtime::INTERRUPTED_NOTE.to_owned(),
                    calls: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn 候補は大きな会話ログでも先頭と末尾だけを読み_上限の件数まで() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        // 先頭に作業フォルダと最初の発言、真ん中に大きな行、末尾に人の名前（先頭と末尾だけで題が分かる）
        let filler = assistant(json!("あ".repeat(100_000)));
        let path = write_transcript(
            &config,
            "-big",
            "big",
            &[
                user(&work, json!("最初")),
                filler.clone(),
                filler,
                json!({ "type": "custom-title", "customTitle": "末尾の名前" }),
            ],
        );
        assert!(std::fs::metadata(&path).unwrap().len() > LIST_READ_BYTES * 2);
        let found = list(&config, &HashSet::new());
        assert_eq!(found[0].title, "末尾の名前");
        // 上限を超える数の会話ログがあっても、上限の件数まで
        for index in 0..MAX_CANDIDATES + 5 {
            write_transcript(
                &config,
                "-many",
                &format!("m{index}"),
                &[user(&work, json!("a"))],
            );
        }
        assert_eq!(list(&config, &HashSet::new()).len(), MAX_CANDIDATES);
    }

    /// 行に uuid と親（`parentUuid`）を付けます。
    fn linked(mut line: Value, uuid: &str, parent: Option<&str>) -> Value {
        line["uuid"] = json!(uuid);
        line["parentUuid"] = json!(parent);
        line
    }

    fn work_dir(dir: &Path) -> PathBuf {
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        work
    }

    #[test]
    fn 同じ_message_id_に分かれた行は1つの発言にまとめ_並行の呼び出しの結果をそれぞれに対応させる()
    {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        // 本物の Claude Code と同じく、1 つの応答を中身ごとの行に分け、同じ message.id を付ける
        let part = |id: &str, block: Value| json!({ "type": "assistant", "message": { "id": id, "model": "claude-opus-5-5", "role": "assistant", "content": [block] } });
        let call = |id: &str, file: &str| json!({ "type": "tool_use", "id": id, "name": "Read", "input": { "file_path": file } });
        let result = |id: &str, text: &str| {
            user(
                &work,
                json!([{ "type": "tool_result", "tool_use_id": id, "content": text }]),
            )
        };
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "split",
            &[
                user(&work, json!("2 つ読んで")),
                part("m1", json!({ "type": "text", "text": "読みます。" })),
                part("m1", call("t1", "/w/a.md")),
                part("m1", call("t2", "/w/b.md")),
                // 結果は呼び出しと逆の順で届く
                result("t2", "B の中身"),
                result("t1", "A の中身"),
                // 結果が、同じ発言の続きの行より先に書かれる形
                part("m2", call("t3", "/w/c.md")),
                result("t3", "C の中身"),
                part("m2", call("t4", "/w/d.md")),
                result("t4", "D の中身"),
                part("m3", json!({ "type": "text", "text": "読み終えました。" })),
            ],
        );
        let imported = read(&path).unwrap();
        let read_call = |id: &str, file: &str| ToolCall {
            id: id.to_owned(),
            name: "Read".to_owned(),
            arguments: json!({ "file_path": file }),
            metadata: None,
        };
        let tool = |id: &str, text: &str| Message::Tool {
            id: id.to_owned(),
            name: "Read".to_owned(),
            content: text.to_owned(),
            is_error: false,
            attachments: Vec::new(),
        };
        assert_eq!(
            imported.history,
            vec![
                Message::User("2 つ読んで".to_owned()),
                Message::Assistant {
                    content: "読みます。".to_owned(),
                    calls: vec![read_call("t1", "/w/a.md"), read_call("t2", "/w/b.md")],
                },
                tool("t2", "B の中身"),
                tool("t1", "A の中身"),
                Message::Assistant {
                    content: String::new(),
                    calls: vec![read_call("t3", "/w/c.md"), read_call("t4", "/w/d.md")],
                },
                tool("t3", "C の中身"),
                tool("t4", "D の中身"),
                Message::Assistant {
                    content: "読み終えました。".to_owned(),
                    calls: Vec::new(),
                },
            ]
        );
        // 画面: 依頼・応答・ツール（t1 と t2 で 1 行）・ツール（t3 と t4 で 1 行）・応答
        let ImportedRow::Entry(Entry::Assistant { label, .. }) = &imported.rows[1] else {
            panic!("応答の行");
        };
        assert_eq!(
            label,
            &crate::runtime::agent_label(crate::ProviderKind::Claude, "claude-opus-5-5")
        );
        let tools: Vec<Vec<(&str, &str, Option<bool>)>> = imported
            .rows
            .iter()
            .filter_map(|row| match row {
                ImportedRow::Entry(Entry::Tools(tools)) => Some(
                    tools
                        .iter()
                        .map(|tool| (tool.id.as_str(), tool.output.as_str(), tool.ok))
                        .collect(),
                ),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [
                vec![
                    ("t1", "A の中身", Some(true)),
                    ("t2", "B の中身", Some(true))
                ],
                vec![
                    ("t3", "C の中身", Some(true)),
                    ("t4", "D の中身", Some(true))
                ],
            ]
        );
        assert_eq!(imported.rows.len(), 5);
        assert_eq!(imported.session.history_len, imported.history.len());
    }

    #[test]
    fn 巻き戻しと中断で外れた枝を落とし_取り消された行を外し_親より先に書かれた行を並べ直す() {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "tree",
            &[
                // 最初の依頼を中断した（次の依頼の親も null）
                linked(user(&work, json!("中断した依頼")), "z", None),
                linked(user(&work, json!("依頼 1")), "a", None),
                linked(assistant(json!("応答 1")), "b", Some("a")),
                linked(user(&work, json!("古い依頼")), "c", Some("b")),
                linked(assistant(json!("古い応答")), "d", Some("c")),
                // 巻き戻して b から続けた（c と d は外れた枝）
                linked(user(&work, json!("巻き戻した依頼")), "e", Some("b")),
                linked(assistant(json!("取り消される応答")), "f", Some("e")),
                {
                    let mut line = linked(assistant(json!("やり直した応答")), "g", Some("f"));
                    line["retractedMessageUuids"] = json!(["f"]);
                    line
                },
                // 子の行が親の行より先に書かれた
                linked(assistant(json!("後の応答")), "i", Some("h")),
                linked(user(&work, json!("次の依頼")), "h", Some("g")),
            ],
        );
        let imported = read(&path).unwrap();
        let said: Vec<(&str, &str)> = imported
            .history
            .iter()
            .map(|message| match message {
                Message::User(text) => ("user", text.as_str()),
                Message::Assistant { content, .. } => ("assistant", content.as_str()),
                _ => ("other", ""),
            })
            .collect();
        assert_eq!(
            said,
            [
                ("user", "依頼 1"),
                ("assistant", "応答 1"),
                ("user", "巻き戻した依頼"),
                ("assistant", "やり直した応答"),
                ("user", "次の依頼"),
                ("assistant", "後の応答"),
            ]
        );
        // 画面の行も同じ枝だけ
        assert_eq!(imported.rows.len(), 6);
        // 題は最初の発言（中断した依頼も含めて、書かれた中の最初）
        assert_eq!(imported.title.as_deref(), Some("中断した依頼"));
    }

    #[test]
    fn 親が_attachment_の行の巻き戻しも枝を落とし_同じ_uuid_の行は1度だけ読む() {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let attachment = json!({ "type": "attachment", "attachment": { "type": "todo" } });
        let answer = linked(assistant(json!("応答 1")), "b", Some("a"));
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "attachment",
            &[
                linked(user(&work, json!("依頼 1")), "a", None),
                answer.clone(),
                // 依頼の親が attachment の行（本物の会話ログでよくある形）
                linked(attachment, "att", Some("b")),
                linked(user(&work, json!("古い依頼")), "c", Some("att")),
                linked(assistant(json!("古い応答")), "d", Some("c")),
                // 同じ attachment の行から巻き戻した
                linked(user(&work, json!("巻き戻した依頼")), "e", Some("att")),
                // 同じ uuid の行が書き直されても、1 度だけ読む
                answer,
                linked(assistant(json!("新しい応答")), "f", Some("e")),
            ],
        );
        let imported = read(&path).unwrap();
        let said: Vec<&str> = imported
            .history
            .iter()
            .map(|message| match message {
                Message::User(text) => text.as_str(),
                Message::Assistant { content, .. } => content.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(said, ["依頼 1", "応答 1", "巻き戻した依頼", "新しい応答"]);
    }

    #[test]
    fn 名前も出力も読めないコマンドの記録は普通の依頼として写す() {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let broken = "<command-name>/model（閉じの印が無い）";
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "broken-command",
            &[user(&work, json!(broken)), assistant(json!("はい"))],
        );
        let imported = read(&path).unwrap();
        assert_eq!(imported.history[0], Message::User(broken.to_owned()));
        assert_eq!(
            imported.rows[0],
            ImportedRow::Entry(Entry::User(broken.to_owned()))
        );
        // 出力の印が空のとき（`/clear` など）は、記録として読み、行は増やさない
        assert_eq!(
            CommandRecord::of("<local-command-stdout></local-command-stdout>"),
            Some(CommandRecord::Output(String::new()))
        );
    }

    #[test]
    fn コマンドの記録は依頼にせず画面の補足の行にだけ出す() {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "command",
            &[
                user(
                    &work,
                    json!(
                        "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>"
                    ),
                ),
                user(
                    &work,
                    json!("<local-command-stdout>Set model to opus</local-command-stdout>"),
                ),
                user(&work, json!("本当の依頼")),
                assistant(json!("はい")),
            ],
        );
        let imported = read(&path).unwrap();
        assert_eq!(
            imported.history,
            vec![
                Message::User("本当の依頼".to_owned()),
                Message::Assistant {
                    content: "はい".to_owned(),
                    calls: Vec::new(),
                },
            ]
        );
        assert_eq!(imported.title.as_deref(), Some("本当の依頼"));
        let ImportedRow::Entry(Entry::Aside(aside)) = &imported.rows[0] else {
            panic!("補足の行");
        };
        assert_eq!(aside.kind, AsideKind::Command);
        assert_eq!(aside.name, "/model");
        assert_eq!(aside.detail, "opus\nSet model to opus");
        assert_eq!(imported.rows.len(), 3);
    }

    #[test]
    fn 画像と文は中身の並びどおりに出し_履歴は1つの依頼にまとめる() {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "image",
            &[
                user(
                    &work,
                    json!([
                        { "type": "text", "text": "これを見て" },
                        { "type": "image", "source": {} },
                        { "type": "text", "text": "これも" },
                    ]),
                ),
                assistant(json!("見ました")),
            ],
        );
        let imported = read(&path).unwrap();
        assert_eq!(
            imported.rows[..3],
            [
                ImportedRow::Entry(Entry::User("これを見て".to_owned())),
                ImportedRow::ImageSkipped,
                ImportedRow::Entry(Entry::User("これも".to_owned())),
            ]
        );
        assert_eq!(
            imported.history[0],
            Message::User("これを見て\n\nこれも".to_owned())
        );
    }

    #[test]
    fn 結果の無い呼び出しは失敗の結果で埋め_長い結果は切ったことを残し_cli_の失敗の文は警告にする()
    {
        let dir = tempfile::tempdir().unwrap();
        let work = work_dir(dir.path());
        let long = "x".repeat(MAX_TOOL_OUTPUT_CHARS + 10);
        let path = write_transcript(
            &dir.path().join("config"),
            "-w",
            "repair",
            &[
                user(&work, json!("始め")),
                assistant(
                    json!([{ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "sleep 100" } }]),
                ),
                // 結果の前に止めて、別の依頼をした
                user(&work, json!("止めて別の依頼")),
                assistant(
                    json!([{ "type": "tool_use", "id": "t2", "name": "Bash", "input": { "command": "cat big" } }]),
                ),
                user(
                    &work,
                    json!([{ "type": "tool_result", "tool_use_id": "t2", "content": long }]),
                ),
                json!({ "type": "assistant", "isApiErrorMessage": true, "message": { "model": "<synthetic>", "content": [{ "type": "text", "text": "API Error: 500" }] } }),
            ],
        );
        let imported = read(&path).unwrap();
        // t1 の直後に失敗の結果が入り、最後は中断の知らせの発言で終わる（CLI の失敗の文は履歴に入れない）
        assert_eq!(
            imported.history[2],
            Message::Tool {
                id: "t1".to_owned(),
                name: "Bash".to_owned(),
                content: crate::runtime::NOT_EXECUTED_RESULT.to_owned(),
                is_error: true,
                attachments: Vec::new(),
            }
        );
        assert_eq!(
            imported.history[3],
            Message::User("止めて別の依頼".to_owned())
        );
        let Message::Tool { content, .. } = &imported.history[5] else {
            panic!("t2 の結果");
        };
        assert_eq!(
            content.chars().filter(|c| *c == 'x').count(),
            MAX_TOOL_OUTPUT_CHARS - 1
        );
        assert!(content.contains(&format!("of {} characters", MAX_TOOL_OUTPUT_CHARS + 10)));
        assert_eq!(
            imported.history.last(),
            Some(&Message::Assistant {
                content: crate::runtime::INTERRUPTED_NOTE.to_owned(),
                calls: Vec::new(),
            })
        );
        assert_eq!(imported.history.len(), 7);
        assert_eq!(imported.session.history_len, 7);
        // 画面: t1 は失敗、CLI の失敗の文は警告の補足
        let t1 = imported.rows.iter().find_map(|row| match row {
            ImportedRow::Entry(Entry::Tools(tools)) => tools.iter().find(|tool| tool.id == "t1"),
            _ => None,
        });
        assert_eq!(t1.and_then(|tool| tool.ok), Some(false));
        assert!(imported.rows.iter().any(|row| matches!(
            row,
            ImportedRow::Entry(Entry::Aside(aside)) if aside.kind == AsideKind::Warning
        )));
    }

    #[test]
    fn 候補と取り込みはふつうのファイルだけで_リンクはたどる() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = work_dir(dir.path());
        // 名前が .jsonl のフォルダは候補にせず、取り込みも断る
        let folder = config.join("projects/-d/folder.jsonl");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(list(&config, &HashSet::new()).is_empty());
        assert!(matches!(read(&folder), Err(ImportError::Unreadable(_))));
        // リンクは先のファイルを見る
        #[cfg(unix)]
        {
            let target = write_transcript(
                &dir.path().join("elsewhere"),
                "-x",
                "real",
                &[user(&work, json!("リンクの先"))],
            );
            std::os::unix::fs::symlink(&target, config.join("projects/-d/link.jsonl")).unwrap();
            let found = list(&config, &HashSet::new());
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].title, "リンクの先");
        }
    }

    #[test]
    fn 候補の末尾は途中から始まる最初の行を捨てる() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let work = work_dir(dir.path());
        // 末尾を読み始める位置が、ちょうど別の行として読める字の頭に来る形
        let fake = json!({ "type": "custom-title", "customTitle": "偽の名前" }).to_string();
        let mut text = format!("{}\n", user(&work, json!("本当の題")));
        text.push_str(&"x".repeat(70_000));
        text.push_str(&fake);
        text.push('\n');
        text.push_str(&"y".repeat(LIST_READ_BYTES as usize - fake.len() - 1));
        let path = config.join("projects/-t/tail.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
        // 末尾の読み始めが偽の行の頭であることを確かめておく
        let size = text.len() as u64;
        let from = (size - LIST_READ_BYTES).max(LIST_READ_BYTES) as usize;
        assert!(text[from..].starts_with(&fake));
        let found = list(&config, &HashSet::new());
        assert_eq!(found[0].title, "本当の題");
    }
}
