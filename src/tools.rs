//! 共通 Tool Registry。
//!
//! どの Provider のモデルにも同じツールの定義を渡し、同じ実装で実行します。
//! ファイルを扱うツールは、パスが作業フォルダ・追加フォルダの中か外かを `place` で決めます（判定の正本はそこだけ）。
//! 外も絶対パスで読めます（機微な場所とネットワークの場所は確かめる）。外に書くのは、いつも確かめます。
//! 変更とコマンドの実行は、`prepare` で中身を確かめてから Permission Engine の確認を挟み、
//! `execute` で実行します。

use crate::permission::PermissionDetail;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// 一度に読める・書き換えられるファイルの大きさ。
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// 読み取りの結果としてモデルに返す文字数の上限。
const MAX_READ_CHARS: usize = 60_000;
const DEFAULT_READ_LINES: usize = 2_000;
const MAX_LIST_ENTRIES: usize = 300;
const MAX_FIND_RESULTS: usize = 500;
const MAX_SEARCH_MATCHES: usize = 200;
const MAX_SEARCH_LINE_CHARS: usize = 300;
/// 検索で開くファイルの大きさの上限。
const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// ファイルを探す・検索するときにかける時間の上限。
const WALK_DEADLINE: Duration = Duration::from_secs(20);
const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;
const MAX_COMMAND_TIMEOUT_SECS: u64 = 600;
/// コマンドの出力（標準出力・標準エラーごと）としてモデルに返す文字数の上限。
const MAX_COMMAND_OUTPUT_CHARS: usize = 30_000;
/// コマンドの出力をためておくバイト数の上限。超えた分は読み捨てます。
const MAX_COMMAND_BUFFER_BYTES: usize = 4 * 1024 * 1024;

pub(crate) struct ToolResult {
    pub content: String,
    pub is_error: bool,
    /// ファイルを書いたときの差分。画面に出すだけで、モデルには渡しません。
    pub patch: Option<crate::diff::Patch>,
    /// 結果に添えるファイル（スクリーンショットなどの画像・PDF・PDF のページの画像。役目は `attachment::Role`）。
    /// モデルが中身を読めるよう、受け取れる接続には結果に添えます（どれを受け取れるかは Provider のアダプターが決める）。
    pub attachments: Vec<crate::attachment::Attached>,
    /// 中身に全文を出した投稿。結果を受けてモデルが次の答えを始めたら、既読を付けます（`handover`）。
    pub posts: Option<Box<crate::handover::ShownPosts>>,
}

impl ToolResult {
    pub(crate) fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            patch: None,
            attachments: Vec::new(),
            posts: None,
        }
    }

    pub(crate) fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            patch: None,
            attachments: Vec::new(),
            posts: None,
        }
    }

    /// ファイルを添えます。
    pub(crate) fn with_attachment(mut self, attached: crate::attachment::Attached) -> Self {
        self.attachments.push(attached);
        self
    }

    /// 中身に全文を出した投稿を添えます。
    pub(crate) fn with_posts(mut self, posts: Vec<crate::handover::ShownPost>) -> Self {
        self.posts = Some(Box::new(crate::handover::ShownPosts(posts)));
        self
    }

    /// 書いた差分を添えます。
    fn with_patch(mut self, patch: crate::diff::Patch) -> Self {
        self.patch = Some(patch);
        self
    }
}

/// 画面でツールの操作をまとめるときの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolKind {
    Read,
    Search,
    Edit,
    Execute,
    Delegate,
    Other,
}

/// コマンドを動かすツールの名前（引数 `command` がそのコマンド）。
pub(crate) const RUN_COMMAND: &str = "run_command";
/// ファイルを 1 つ読むツールの名前（引数 `path` がそのファイル）。
pub(crate) const READ_FILE: &str = "read_workspace_file";
/// ファイルを 1 つ書くツールの名前（引数 `path` がそのファイル）。
const WRITE_FILE: &str = "write_workspace_file";
/// ファイルを 1 つ書き換えるツールの名前（引数 `path` がそのファイル）。
const EDIT_FILE: &str = "edit_workspace_file";
/// ノートブックのセルを直すツールの名前（引数 `path` がそのファイル）。
const NOTEBOOK_EDIT: &str = crate::read_media::NOTEBOOK_EDIT;
/// ファイルを 1 つ扱うツールの一覧（引数 `path` がそのファイル。画面の一行と、スマホで開くファイルに使う）。
const FILE_TOOLS: [&str; 4] = [READ_FILE, WRITE_FILE, EDIT_FILE, NOTEBOOK_EDIT];
/// ファイルを書き換えるツール（読むだけの子に渡さない。Claude Code の Explore・Plan が持たない Edit・Write・NotebookEdit）。
pub(crate) const WRITE_TOOLS: [&str; 3] = [WRITE_FILE, EDIT_FILE, NOTEBOOK_EDIT];

pub(crate) fn kind_of(name: &str) -> ToolKind {
    match name {
        "list_workspace_files" | READ_FILE | crate::web_fetch::FETCH_TOOL => ToolKind::Read,
        "find_workspace_files" | "search_workspace" | crate::provider::WEB_SEARCH => {
            ToolKind::Search
        }
        WRITE_FILE | EDIT_FILE | NOTEBOOK_EDIT => ToolKind::Edit,
        "run_command" | crate::background::MONITOR_TOOL => ToolKind::Execute,
        DELEGATE_TOOL => ToolKind::Delegate,
        _ => ToolKind::Other,
    }
}

/// ツールのカードに出す出力の文字数の上限（モデルには全部渡っています）。Mac の画面のカードと、スマホの画面の
/// ツールの行を開いたときで同じ。
pub(crate) const MAX_CARD_OUTPUT_CHARS: usize = 6_000;

/// ツールの入力の、画面に持つ字の数の上限（tanacode の `INPUT_CHARS` と同じ）。
pub(crate) const MAX_INPUT_CHARS: usize = 3_000;

/// ツールの入力の見せ方（tanacode の `toolInputDetail` と同じ決め）。コマンドは説明を `# ` の行にしてコマンドを続け、
/// 子エージェントへの委譲は頼む中身（見出しは「プロンプト」）、ワークフローはスクリプト、ファイルを書くツールは空
/// （差分で見せる）、ほかは引数の JSON を字下げして出す。見せ方は保存せず、スマホが行を開いたときにだけ、ツールの行に
/// 持たせたもとの引数（`input_detail_of`）から作る。切らずに返し、`MAX_INPUT_CHARS` で切るのは描く側（`clip_shown`）。
pub(crate) fn input_detail(name: &str, args: &Value) -> String {
    let text = |key: &str| args[key].as_str().unwrap_or_default().to_owned();
    match name {
        "run_command" | crate::background::MONITOR_TOOL => {
            let description = text("description");
            let command = text("command");
            if description.trim().is_empty() {
                command
            } else {
                format!("# {}\n{command}", description.trim())
            }
        }
        DELEGATE_TOOL => text("task"),
        crate::workflow::RUN_TOOL if args["script"].is_string() => text("script"),
        _ if hides_input(name) => String::new(),
        _ if args.as_object().is_none_or(|args| args.is_empty()) => String::new(),
        _ => serde_json::to_string_pretty(args).unwrap_or_default(),
    }
}

/// 入力を見せないツールの表（ファイルを書く・直すツール。差分で見せる。tanacode の Edit・Write と同じ）。
/// この表のツールは、ツールの行に引数を持たず、保存もしない（書いた中身を差分と 2 回持たないため）。
const INPUT_HIDDEN_TOOLS: [&str; 3] = [WRITE_FILE, EDIT_FILE, NOTEBOOK_EDIT];

fn hides_input(name: &str) -> bool {
    INPUT_HIDDEN_TOOLS.contains(&name)
}

/// ツールの行に持たせて保存する引数の字の数の上限。見せ方（`MAX_INPUT_CHARS` 字まで出す）が作れる量に、
/// JSON の鍵や引用符の分の余裕を足す。
pub(crate) const MAX_KEPT_ARGUMENT_CHARS: usize = MAX_INPUT_CHARS + 512;

/// ツールの行に持たせ、保存するもとの引数（入力の正本）。`text` は字下げしない JSON の字（長い字の値は
/// `MAX_INPUT_CHARS` 字で切り、それでも多ければ `MAX_KEPT_ARGUMENT_CHARS` 字で切る）、`omitted` は切った字の数。
/// 入力を見せないツール（`INPUT_HIDDEN_TOOLS`）と、見せ方が空になる行（`[]`・`{}`・コマンドの無いコマンドなど）は
/// 何も持たない（スマホは山形を出さない）。行を始めるときに 1 度だけ作る。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeptArguments {
    pub text: String,
    pub omitted: usize,
}

impl KeptArguments {
    /// 呼び出しの引数から作る。
    pub(crate) fn of(name: &str, args: &Value) -> Self {
        if hides_input(name) || input_detail(name, args).trim().is_empty() {
            return Self::default();
        }
        let full = args.to_string();
        if full.chars().count() <= MAX_KEPT_ARGUMENT_CHARS {
            return Self {
                text: full,
                omitted: 0,
            };
        }
        // JSON を壊さずに切る。字の値の長さの上限を、まず `MAX_INPUT_CHARS` 字にし、全体が上限に収まるまで
        // 短くする（収まるいちばん長い上限を二分で探す）。切った数は、切った字の値のもとの字の数の差で数える
        // （JSON のエスケープの字は数えない）
        let fits = |cut: &Value| cut.to_string().chars().count() <= MAX_KEPT_ARGUMENT_CHARS;
        let cut_at = |limit: usize| {
            let mut cut = args.clone();
            let omitted = cut_strings(&mut cut, limit);
            (cut, omitted)
        };
        let (mut cut, mut omitted) = cut_at(MAX_INPUT_CHARS);
        // 字の値を空にしても収まらないなら、値は短くせず、下で項目を外す
        if !fits(&cut) && fits(&cut_at(0).0) {
            let (mut short, mut long) = (0, MAX_INPUT_CHARS);
            while short < long {
                let middle = (short + long).div_ceil(2);
                if fits(&cut_at(middle).0) {
                    short = middle;
                } else {
                    long = middle - 1;
                }
            }
            (cut, omitted) = cut_at(short);
        }
        // 字の値を空にしても収まらない（鍵や値の数が多い）ときは、後ろの項目から外す。外した項目の字の値を数える
        while !fits(&cut) {
            let Some(removed) = remove_last(&mut cut) else {
                break;
            };
            omitted += string_chars(&removed);
        }
        Self {
            text: cut.to_string(),
            omitted,
        }
    }

    /// 保存していた行から読む。前の版の行（引数を切らずに持つ・入力を見せないツールの引数を持つ）も、ここで
    /// 今の決めに直す。JSON として読めない字（字で切ったもの）は、入力を見せないツールでなければそのまま残す。
    pub(crate) fn restored(name: &str, text: &str, omitted: usize) -> Self {
        if text.is_empty() || hides_input(name) {
            return Self::default();
        }
        match serde_json::from_str::<Value>(text) {
            Ok(args) => {
                let mut kept = Self::of(name, &args);
                if !kept.text.is_empty() {
                    kept.omitted += omitted;
                }
                kept
            }
            Err(_) => {
                let kept: String = text.chars().take(MAX_KEPT_ARGUMENT_CHARS).collect();
                let cut = text.chars().count() - kept.chars().count();
                Self {
                    text: kept,
                    omitted: omitted + cut,
                }
            }
        }
    }
}

/// JSON の中の長い字の値を `MAX_INPUT_CHARS` 字で切る。
/// JSON の中の字の値を `limit` 字で切り、切った字の数（もとの字の数の差）を返す。
fn cut_strings(value: &mut Value, limit: usize) -> usize {
    match value {
        Value::String(text) => {
            let (kept, omitted) = clip_shown(text, limit);
            if omitted > 0 {
                *text = kept.to_owned();
            }
            omitted
        }
        Value::Array(items) => items.iter_mut().map(|item| cut_strings(item, limit)).sum(),
        Value::Object(fields) => fields
            .values_mut()
            .map(|field| cut_strings(field, limit))
            .sum(),
        _ => 0,
    }
}

/// 外側の並び・項目の、最後の 1 つを外して返す（どれも空なら、中の並び・項目から外す）。外せる物が無ければ `None`。
fn remove_last(value: &mut Value) -> Option<Value> {
    match value {
        Value::Array(items) => {
            if let Some(inner) = items.iter_mut().rev().find_map(remove_last) {
                return Some(inner);
            }
            items.pop()
        }
        Value::Object(fields) => {
            if let Some(inner) = fields.values_mut().rev().find_map(remove_last) {
                return Some(inner);
            }
            let key = fields.keys().next_back()?.clone();
            fields.remove(&key)
        }
        _ => None,
    }
}

/// JSON の中の字の値の、字の数の合計。
fn string_chars(value: &Value) -> usize {
    match value {
        Value::String(text) => text.chars().count(),
        Value::Array(items) => items.iter().map(string_chars).sum(),
        Value::Object(fields) => fields.values().map(string_chars).sum(),
        _ => 0,
    }
}

/// ツールの行に持たせた引数（`KeptArguments::text`）からの、入力の見せ方（`input_detail`）。
/// JSON として読めない字（字で切ったもの）は、そのまま見せる。
pub(crate) fn input_detail_of(name: &str, arguments: &str) -> String {
    match serde_json::from_str::<Value>(arguments) {
        Ok(args) => input_detail(name, &args),
        Err(_) if hides_input(name) => String::new(),
        Err(_) => arguments.to_owned(),
    }
}

/// 子エージェントへ委譲するツールの名前（入力の見出しを「プロンプト」にする。tanacode の Agent・Task と同じ）。
pub(crate) const DELEGATE_TOOL: &str = "delegate_task";

/// 画面に出す字を `max` 字までにし、残した字と省いた字の数を返す。切ったときは、描く側が改行のあとに
/// 「…（N 文字省略）」（ロケールの `chars_omitted`）を足す（tanacode と同じ。文言がロケールにあるため）。
pub(crate) fn clip_shown(text: &str, max: usize) -> (&str, usize) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (&text[..end], text[end..].chars().count()),
        None => (text, 0),
    }
}

/// ファイルのツールが、ファイルを読むか書くか（フォルダの外を読み書きしようとした一覧に数える物）。
pub(crate) fn file_access(name: &str) -> Option<crate::outside_reads::Access> {
    use crate::outside_reads::Access;
    match name {
        // `lsp` も引数のパスのファイルを読む（外を断ったら、読むツールと同じく知らせる）。
        READ_FILE | crate::lsp::TOOL => Some(Access::Read),
        WRITE_FILE | EDIT_FILE | NOTEBOOK_EDIT => Some(Access::Write),
        _ => None,
    }
}

/// ツールが読んだ・書いたファイル（引数のパスのまま。作業フォルダからの相対パスか、絶対パス）。
/// スマホの画面で、ツールの行からそのファイルを開くのに使う（tanacode のツールのカードの `filePath` に当たる）。
pub(crate) fn file_of(name: &str, args: &Value) -> Option<String> {
    if !FILE_TOOLS.contains(&name) {
        return None;
    }
    args["path"]
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
}

/// 画面の 1 行に出す、ツールの対象（パス・検索語・コマンドなど）。
pub(crate) fn summarize(name: &str, args: &Value) -> String {
    let text = |key: &str| args[key].as_str().unwrap_or_default().trim().to_owned();
    let summary = match name {
        "list_workspace_files" => {
            let path = text("path");
            if path.is_empty() {
                ".".to_owned()
            } else {
                path
            }
        }
        _ if FILE_TOOLS.contains(&name) => text("path"),
        "find_workspace_files" | "search_workspace" => text("pattern"),
        crate::web_fetch::FETCH_TOOL => text("url"),
        crate::provider::WEB_SEARCH => text("query"),
        "run_command" | crate::background::MONITOR_TOOL => {
            let description = text("description");
            if description.is_empty() {
                text("command")
            } else {
                description
            }
        }
        DELEGATE_TOOL => format!("{} / {}", text("connectionId"), text("model")),
        "post_message" => format!("#{} {}", text("channel"), text("text")),
        "add_reaction" => format!("#{} :{}:", text("channel"), text("stamp")),
        "edit_message" => format!("#{} {} {}", text("channel"), text("post"), text("text")),
        "delete_message" => format!("#{} {}", text("channel"), text("post")),
        "search_posts" => {
            let channel = text("channel");
            if channel.is_empty() {
                text("query")
            } else {
                format!("#{} {}", channel.trim_start_matches('#'), text("query"))
            }
        }
        "create_agent" => {
            let name = text("name");
            let persona = match text("template") {
                template if !template.is_empty() => template,
                _ => text("persona"),
            };
            match (name.is_empty(), persona.is_empty()) {
                (false, false) => format!("@{} ({persona})", name.trim_start_matches('@')),
                (false, true) => format!("@{}", name.trim_start_matches('@')),
                (true, false) => persona,
                (true, true) => String::new(),
            }
        }
        "archive_agent" => format!("@{}", text("name").trim_start_matches('@')),
        "memo_add" => {
            let titles: Vec<&str> = args["cards"]
                .as_array()
                .map(|cards| {
                    cards
                        .iter()
                        .filter_map(|card| card["title"].as_str())
                        .collect()
                })
                .unwrap_or_default();
            format!("{}: {}", text("list"), titles.join(" / "))
        }
        "memo_read" | "memo_check" | "memo_close" => {
            format!("{} #{}", text("list"), text("numbers"))
        }
        "memo_update" => format!("{} #{}", text("list"), args["number"]),
        "memo_list" => text("list"),
        "read_channel" | "list_members" => {
            format!("#{}", text("channel").trim_start_matches('#'))
        }
        "read_thread" => format!(
            "#{} {}",
            text("channel").trim_start_matches('#'),
            text("thread")
        ),
        NAME_THREAD => format!(
            "#{} {} {}",
            text("channel").trim_start_matches('#'),
            text("thread"),
            text("name")
        ),
        _ if name.starts_with("mcp__") && args.as_object().is_some_and(|args| !args.is_empty()) => {
            args.to_string()
        }
        _ => String::new(),
    };
    let first_line = summary.lines().next().unwrap_or_default();
    truncate_chars(first_line, 120)
}

/// すべての Provider に渡すツールの定義（OpenAI の function 形式。Provider ごとの変換はアダプターで行う）。
/// `delegates`（ほかの使える接続）が空でなければ、子エージェントへの委譲も足します。
pub(crate) fn definitions(delegates: &[crate::settings::ConnectionProfile]) -> Vec<Value> {
    let mut tools = vec![
        function(
            "list_workspace_files",
            "List files and folders directly inside a folder. Read-only. Folders outside the workspace can be listed with an absolute path (or ~/...); sensitive places such as ~/.ssh and network locations are checked before they are read.",
            json!({"path":{"type":"string","description":"Folder path relative to the workspace root, or an absolute path; use an empty string for the root."}}),
            &["path"],
        ),
        function(
            READ_FILE,
            "Read a file. Read-only. Files outside the workspace can be read with an absolute path (or ~/...); sensitive places (~/.ssh, shell settings and history, keys, credentials, keychains, browser profiles and the like) and network locations (smb://... or \\\\host\\... forms, and network shares mounted on this Mac) are checked before they are read. Text files return up to 2000 lines; use offset and limit to read other parts of a long file. Images (PNG, JPEG, GIF, WebP) are attached to the result as an image; large images are attached as a smaller copy. PDFs return the extracted text of each page, up to 20 pages per call; use pages to choose them. The chosen pages are also attached, as a PDF or as page images. Jupyter notebooks (.ipynb) return the cells with their outputs, and image outputs are attached as images; use offset (a cell number) to read long notebooks in parts.",
            json!({
                "path":{"type":"string","description":"File path relative to the workspace root, or an absolute path."},
                "offset":{"type":"integer","description":"1-based line number to start reading from (text files), or 1-based cell number to start from (notebooks). Optional."},
                "limit":{"type":"integer","description":"Maximum number of lines to read. Text files only. Optional."},
                "pages":{"type":"string","description":"PDF pages to read, such as \"3\", \"1-5\" or \"10-\" (1-based). PDF files only. Optional; defaults to the first pages."}
            }),
            &["path"],
        ),
        function(
            "find_workspace_files",
            "Find files by glob pattern, e.g. \"**/*.rs\" or \"src/**/mod.rs\". A pattern without a slash matches file names at any depth. Skips files ignored by .gitignore. Read-only. To search outside the workspace, give an absolute path (or ~/...): results are then absolute paths, files in sensitive places such as ~/.ssh are skipped, and searching the whole home folder or a network location is checked first.",
            json!({
                "pattern":{"type":"string","description":"Glob pattern matched against paths relative to the workspace root (against absolute paths when searching outside it)."},
                "path":{"type":"string","description":"Folder to search in, relative to the workspace root or absolute. Optional; defaults to the root."}
            }),
            &["pattern"],
        ),
        function(
            "search_workspace",
            "Search file contents with a regular expression. Returns matching lines as path:line: text. Skips binary files and files ignored by .gitignore. Read-only. To search outside the workspace, give an absolute path (or ~/...): results are then absolute paths, files in sensitive places such as ~/.ssh are skipped, and searching the whole home folder or a network location is checked first.",
            json!({
                "pattern":{"type":"string","description":"Regular expression (Rust regex syntax)."},
                "path":{"type":"string","description":"File or folder to search in, relative to the workspace root or absolute. Optional; defaults to the root."},
                "glob":{"type":"string","description":"Only search files matching this glob, e.g. \"*.ts\". Optional."},
                "case_insensitive":{"type":"boolean","description":"Ignore case. Optional."}
            }),
            &["pattern"],
        ),
        function(
            WRITE_FILE,
            "Create a file or replace its whole content. Creates missing parent folders. May require user approval. A path outside the workspace (absolute or ~/...) can be written too, but every write outside is checked before it runs. A path with .. after a folder that does not exist yet is refused. Prefer edit_workspace_file to change part of an existing file.",
            json!({
                "path":{"type":"string","description":"File path relative to the workspace root, or an absolute path."},
                "content":{"type":"string","description":"Full new content of the file."}
            }),
            &["path", "content"],
        ),
        function(
            EDIT_FILE,
            "Replace an exact string in a text file. old_string must match the file exactly (including whitespace and indentation) and must be unique unless replace_all is true. Read the file first. May require user approval. A file outside the workspace (absolute path or ~/...) can be edited too, but every edit outside is checked before it runs.",
            json!({
                "path":{"type":"string","description":"File path relative to the workspace root, or an absolute path."},
                "old_string":{"type":"string","description":"Exact text to replace."},
                "new_string":{"type":"string","description":"Replacement text."},
                "replace_all":{"type":"boolean","description":"Replace every occurrence. Optional; defaults to false."}
            }),
            &["path", "old_string", "new_string"],
        ),
        crate::read_media::notebook_edit_definition(),
        function(
            "run_command",
            "Run a shell command with the workspace root as the working directory and return its exit code, stdout and stderr. Requires user approval. The command must be non-interactive. Use it to build, test, run git, and so on.",
            json!({
                "command":{"type":"string","description":"Shell command line."},
                "description":{"type":"string","description":"Short explanation of what the command does, shown to the user. Optional."},
                "timeout_seconds":{"type":"integer","description":"Timeout in seconds. Optional; defaults to 120, at most 600."},
                "run_in_background":{"type":"boolean","description":crate::background::RUN_IN_BACKGROUND}
            }),
            &["command"],
        ),
    ];
    if !delegates.is_empty() {
        let ids: Vec<&str> = delegates
            .iter()
            .map(|profile| profile.id.as_str())
            .collect();
        let names: Vec<String> = delegates
            .iter()
            .map(|profile| {
                format!(
                    "{} = {} ({})",
                    profile.id,
                    profile.name,
                    profile.kind.label()
                )
            })
            .collect();
        tools.push(function(
            DELEGATE_TOOL,
            "Delegate a task to an agent running a different configured connection and model. Requires user approval.",
            json!({
                "connectionId":{"type":"string","enum":ids,"description":format!("Configured connection for the child agent: {}.", names.join(", "))},
                "model":{"type":"string","description":"Model name to use for the child agent."},
                "task":{"type":"string","description":"Specific task to delegate."}
            }),
            &["connectionId", "model", "task"],
        ));
    }
    tools
}

/// 利用者にファイルを渡すツール（Claude Code の SendUserFile に当たる）。会話の流れにファイルのカードを出します。
/// 利用者の依頼を直接受けたエージェント（親）にだけ渡します（tanacode も子の SendUserFile は出さない）。
pub(crate) const SEND_FILE: &str = "send_file";

pub(crate) fn send_file_definition() -> Value {
    function(
        SEND_FILE,
        "Hand files to the user. They appear as a card in your conversation with the user: images are shown as pictures, and the user can open any file in the editor. Use it for results the user should look at (reports, screenshots, generated files). Paths are relative to your workspace or absolute; files outside your workspace are fine. This only shows the files; it does not copy them.",
        json!({
            "files":{"type":"array","items":{"type":"string"},"description":"Files to hand to the user, as paths relative to your workspace or absolute paths."},
            "caption":{"type":"string","description":"Optional short note shown above the files."}
        }),
        &["files"],
    )
}

/// 1 つの投稿に付けられるファイルの数。
pub(crate) const MAX_POST_FILES: usize = 10;

/// チャンネルやスレッドへ投稿するツール。利用者の依頼を直接受けたエージェント（親）にだけ渡します。
pub(crate) fn post_definition() -> Value {
    function(
        "post_message",
        "Post a message to a channel or a thread in tanacode-ex, where other agents and the user talk. This is the only way to write there: your normal reply stays in your own chat and is not posted. Write @name to mention an agent so that it receives the message and starts working on it, or @ followed by the user's name to mention the user so that they are notified (the message that reached you tells you their name). Only mentioned members receive a post. When a message reached you from a channel, it says which channel and thread to answer in. When your work produced something worth looking at (a screenshot, a video, a report), attach it to the post that reports it. Do not attach intermediate files or code changes, and do not post just to attach a file.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #, e.g. \"general\". You must be a member of it."},
            "thread":{"type":"string","description":"ID of the thread (its root post) to reply in. Optional; omit it to post at the top level of the channel."},
            "quote":{"type":"string","description":"Optional ID of an earlier post that this post answers; it is shown above your text. Use it only when it would otherwise be unclear which post you answer. The quoted post must be in the same place as your post: a top-level post when you omit thread, or a post of that thread. Quoting does not notify anyone, not even the author of the quoted post; mention them with @name to reach them."},
            "text":{"type":"string","description":"Message text. Mention members and the user with @name."},
            "images":{"type":"array","items":{"type":"string"},"description":"Optional image files to attach (PNG, JPEG, GIF or WebP, up to 4, 5 MB each), as paths relative to your workspace or absolute paths. Members you mention see the images with your post."},
            "files":{"type":"array","items":{"type":"string"},"description":format!("Optional files of any type to attach (up to {MAX_POST_FILES}), as paths relative to your workspace or absolute paths. The user can open them from the post. Files are not copied, so do not move or delete them. Members you mention get only the paths; use images for a picture they need to see.")}
        }),
        &["channel", "text"],
    )
}

/// 自分の投稿を直すツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn edit_message_definition() -> Value {
    function(
        "edit_message",
        "Edit one of your own posts in a tanacode-ex channel or thread, for example to fix a mistake. The post is marked as edited. Editing does not notify anyone again, even if you add a mention; to reach someone, post a new message instead. You can only edit your own posts.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "post":{"type":"string","description":"ID of your own post. post_message returns it."},
            "text":{"type":"string","description":"The whole new text of the post."}
        }),
        &["channel", "post", "text"],
    )
}

/// 自分の投稿を消すツール。親のエージェントにだけ渡します。
pub(crate) fn delete_message_definition() -> Value {
    function(
        "delete_message",
        "Delete one of your own posts in a tanacode-ex channel or thread. Replies in its thread stay, and the post shows as deleted. You can only delete your own posts.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "post":{"type":"string","description":"ID of your own post. post_message returns it."}
        }),
        &["channel", "post"],
    )
}

/// 投稿にスタンプを付けるツール。投稿のツールと同じく、親のエージェントにだけ渡します。
/// `stamps` は使えるスタンプ（名前、意味）。
pub(crate) fn reaction_definition(stamps: &[(String, String)]) -> Value {
    let list: Vec<String> = stamps
        .iter()
        .map(|(name, meaning)| format!("\"{name}\" ({meaning})"))
        .collect();
    function(
        "add_reaction",
        &format!(
            "React to a post in a tanacode-ex channel or thread with a stamp, like a Slack reaction. Each stamp carries a meaning. When you react to another agent's post, that agent receives the stamp's name and meaning and starts working on it, so use a stamp only when you mean it. The app itself marks the user's posts as seen when they reach you, so never add a stamp just to acknowledge a post. Available stamps: {}.",
            list.join(", ")
        ),
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "post":{"type":"string","description":"ID of the post to react to. The message that reached you from a channel gives the ID of that post, and post_message returns the ID of your own post."},
            "stamp":{"type":"string","description":"Name of the stamp, exactly as listed."},
            "remove":{"type":"boolean","description":"Set true to take back a stamp you added. Optional."}
        }),
        &["channel", "post", "stamp"],
    )
}

/// チャンネルの投稿を探すツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn search_posts_definition() -> Value {
    function(
        "search_posts",
        "Search the posts of the tanacode-ex channels you belong to, including their threads. A message that reaches you from a channel holds only the posts of its own thread, so use this to find earlier decisions or discussions elsewhere. Words separated by spaces must all appear in a post. Each result gives the channel, the post ID, the thread it belongs to, the author and the text; call read_thread to read a whole thread.",
        json!({
            "query":{"type":"string","description":"Words to look for, separated by spaces."},
            "channel":{"type":"string","description":"Channel name without the leading # to search only there. Optional; omit it to search every channel you belong to."},
            "limit":{"type":"integer","description":"Maximum number of posts to return, 1 to 50. Optional; the default is 20."}
        }),
        &["query"],
    )
}

/// チャンネル直下の最近の投稿を、新しい順に読むツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn read_channel_definition() -> Value {
    function(
        "read_channel",
        "Read the recent top-level posts of a tanacode-ex channel you belong to, newest first, with each post's ID, author, text, stamps, the number of replies in its thread and the thread's name if it has one. Use this to trace the conversation that led up to a request; call read_thread to read a thread's replies. To go further back, call again with before set to the ID of the oldest post you got.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "limit":{"type":"integer","description":"Maximum number of posts to return, 1 to 50. Optional; the default is 20."},
            "before":{"type":"string","description":"Return only posts older than the post with this ID. Optional; omit it to start from the newest post."}
        }),
        &["channel"],
    )
}

/// チャンネルのメンバーを並べるツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn list_members_definition() -> Value {
    function(
        "list_members",
        "List the members of a tanacode-ex channel you belong to: each agent's name to mention, whether it is the channel master, the persona it was made from, its own git branch if any, and whether it is working right now, plus the user's name. Use this to pick whom to mention.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."}
        }),
        &["channel"],
    )
}

/// 自分へのメンションを新しい順に並べるツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn my_mentions_definition() -> Value {
    function(
        "my_mentions",
        "List the posts that mention you in the tanacode-ex channels you belong to, newest first, with the place (channel and thread), the post and whether you have posted in that thread since. Use this to find requests you have not answered yet.",
        json!({
            "limit":{"type":"integer","description":"Maximum number of posts to return, 1 to 50. Optional; the default is 20."}
        }),
        &[],
    )
}

/// エージェントを作ってチャンネルに入れるツール。チャンネルマスターにだけ渡します。
pub(crate) fn create_agent_definition() -> Value {
    function(
        "create_agent",
        "Create a new agent in your channel, as the channel master. The agent is a separate person with its own context and joins your channel right away. When your workspace is a git repository, it always gets its own git worktree and branch made from the current commit, so it can change files without touching other agents' work; mention it with @name to give it work. Create one only when no current member can take the work; check with list_members first.",
        json!({
            "name":{"type":"string","description":"Name to mention the agent with: 1 to 32 letters, digits, hyphens or underscores, not used by another agent in the channel. Optional; omit it to use the persona's name (with -2, -3, ... if taken) or claude-N."},
            "persona":{"type":"string","description":"Name of a persona from the workspace's .tanacode/agents or .claude/agents to give the agent. Optional."},
            "template":{"type":"string","description":"Name of an agent definition registered in tanacode-ex to create the agent from (its instructions, icon, connection, model and tools). Optional; you can create several agents from the same definition to work in parallel. Do not combine with persona."}
        }),
        &[],
    )
}

/// エージェントをアーカイブするツール。チャンネルマスターにだけ渡します。
pub(crate) fn archive_agent_definition() -> Value {
    function(
        "archive_agent",
        "Archive an agent of your channel that is no longer needed, as the channel master. It leaves the channel; its posts stay, and the user can restore it later. You cannot archive yourself or an agent that is working right now.",
        json!({
            "name":{"type":"string","description":"Name of the agent to archive, without the leading @."}
        }),
        &["name"],
    )
}

/// スレッドを読むツール。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn read_thread_definition() -> Value {
    function(
        "read_thread",
        "Read every post of a thread in a tanacode-ex channel you belong to, oldest first, with the thread's name if it has one and each post's ID, author, text and stamps.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "thread":{"type":"string","description":"ID of the thread's root post, or of any reply in it."}
        }),
        &["channel", "thread"],
    )
}

/// スレッドに名前を付けるツール。
pub(crate) const NAME_THREAD: &str = "name_thread";

/// スレッドに名前を付けるツールの定義。投稿のツールと同じく、親のエージェントにだけ渡します。
pub(crate) fn name_thread_definition() -> Value {
    function(
        NAME_THREAD,
        "Give a thread in a tanacode-ex channel you belong to a name, or change or remove the name an agent gave it. The name is shown to the user and the other agents in place of the beginning of the thread's first post, in the thread's header and in the list of threads. Use it when you are asked to, or when the thread has no name and its first post does not make clear what the thread is about. Keep the name short and specific, in the language of the thread, and do not keep changing it as the work goes on. You cannot change or remove a name the user gave. read_thread and read_channel show the current name. Naming does not notify anyone.",
        json!({
            "channel":{"type":"string","description":"Channel name without the leading #. You must be a member of it."},
            "thread":{"type":"string","description":"ID of the thread's root post, or of any reply in it."},
            "name":{"type":"string","description":"The new name: one line, up to 80 characters (the rest is cut off). An empty string removes the name."}
        }),
        &["channel", "thread", "name"],
    )
}

pub(crate) fn function(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}})
}

/// 中身を確かめ終えた、実行前のツール呼び出し。
pub(crate) struct Prepared {
    action: Action,
    /// 利用者の確認が要る操作なら、その中身。読み取りだけのツールは `None`（外の機微な場所・ネットワークの場所を読む
    /// ときは `ReadOutside`）。
    pub permission: Option<PermissionDetail>,
    /// ファイルを書き換えるなら書く先、外を読むなら読む先の事実（1 段目の表と、「フォルダの外」の一覧に渡す。
    /// 中を読むときは `None`）。
    pub file: Option<crate::delegation::FileTarget>,
}

impl Prepared {
    /// 作業フォルダ・追加フォルダの外を指したなら、その先（「フォルダの外」の一覧に足す。ネットワークの場所は、
    /// 一覧がリポジトリを探しにファイルシステムを見るので除く）。
    pub(crate) fn outside_file(&self) -> Option<&Path> {
        match &self.file {
            Some(crate::delegation::FileTarget::Outside(outside)) if !outside.network => {
                Some(&outside.path)
            }
            _ => None,
        }
    }
}

impl Prepared {
    /// 外を読む先が、人が添えたファイルの置き場なら、確かめを付け外しします（決まりは `post_file::Access`）。
    /// そのエージェントが見られる添付なら、機微な名前でも確かめを外し、置き場のほかの物（フォルダを並べる・探すのも）なら
    /// 付けます。置き場の外を読む決まりと、書く確かめは変えません。データベースを読むので、裏の糸で呼びます。
    pub(crate) fn guard_attached(&mut self, access: &crate::post_file::Access) {
        use crate::permission::ReadTool;
        use crate::post_file::Reach;
        let tool = match &self.action {
            Action::Read { .. } => ReadTool::Read,
            Action::List(_) => ReadTool::List,
            Action::Find { .. } => ReadTool::Find,
            Action::Search { .. } => ReadTool::Search,
            Action::Unopenable
            | Action::Write { .. }
            | Action::Edit { .. }
            | Action::Command { .. } => return,
        };
        let Some(crate::delegation::FileTarget::Outside(outside)) = &self.file else {
            return;
        };
        if outside.network {
            return;
        }
        match access.reach(&outside.path, tool.walks()) {
            Reach::Outside => {}
            Reach::Visible => self.permission = None,
            Reach::Guarded => {
                self.permission = Some(PermissionDetail::ReadOutside {
                    tool,
                    path: outside.path.to_string_lossy().into_owned(),
                });
            }
        }
    }

    /// ファイルを読む呼び出しなら、確かめた読む先（この Mac のファイルとして開けない先なら `None`）。
    pub(crate) fn read_path(&self) -> Option<&Path> {
        match &self.action {
            Action::Read { path, .. } => Some(path),
            _ => None,
        }
    }

    /// 結果を受け取る接続が受け取れるファイルを決めます（PDF を受け取れる接続には、ページの画像を作らない）。
    pub(crate) fn for_connection(mut self, accepts: crate::attachment::Accepts) -> Self {
        if let Action::Read { accepts: read, .. } = &mut self.action {
            *read = accepts;
        }
        self
    }

    /// 読んだ画像・PDF を添えられる、頼み 1 回の残りを決めます（`request_room`。分からなければ `None`）。
    pub(crate) fn within(mut self, left: Option<u64>) -> Self {
        if let Action::Read { room, .. } = &mut self.action {
            *room = left;
        }
        self
    }
}

enum Action {
    List(PathBuf),
    Read {
        path: PathBuf,
        display: String,
        offset: usize,
        limit: usize,
        pages: crate::read_media::Pages,
        /// 接続が受け取れるファイル（PDF を受け取れない接続には、PDF のページを画像にして添える）。
        accepts: crate::attachment::Accepts,
        /// 添えられる残り（`Prepared::within`）。
        room: Option<u64>,
    },
    Find {
        root: PathBuf,
        base: PathBuf,
        pattern: String,
        /// 外を探すなら、たどる途中で飛ばす機微な場所（中を探すときは `None`）。
        outside: Option<OutsideWalk>,
    },
    Search {
        root: PathBuf,
        base: PathBuf,
        pattern: String,
        glob: Option<String>,
        case_insensitive: bool,
        outside: Option<OutsideWalk>,
    },
    /// 確かめは通ったが、この Mac のファイルとして開けない先（`smb://` などの形）。
    Unopenable,
    Write {
        path: PathBuf,
        display: String,
        content: String,
        /// 確認を出したときの中身。実行までに変わっていたら書きません。
        before: Option<String>,
        /// 確認を出したときの置き場。書く直前に解き直し、違えば書きません。
        pinned: crate::place::Pinned,
    },
    Edit {
        path: PathBuf,
        display: String,
        before: String,
        after: String,
        occurrences: usize,
        pinned: crate::place::Pinned,
    },
    Command {
        command: String,
        timeout: Duration,
    },
}

/// ツールの入力を確かめ、実行できる形にします。入力がおかしいときは、モデルに返すエラーの文を返します。
pub(crate) fn prepare(name: &str, args: &Value, workspace: &Path) -> Result<Prepared, String> {
    let home = crate::delegation_facts::home_dir();
    prepare_in(
        name,
        args,
        crate::place::Roots {
            workspace,
            added: &[],
            home: home.as_deref(),
        },
    )
}

/// [`prepare`] と同じですが、追加フォルダ（ワークスペースの外で、読み書きしてよいフォルダ）を根に足し、`~` を
/// 展開するホームフォルダを渡せます（`roots`）。相対パスはいつもワークスペースからたどります。
/// 根の外も指せます。ふつうの外は確かめずに読み、外の機微な場所とネットワークの場所を読むのは `ReadOutside` の
/// 確かめを付け、外に書くのはいつも書き換えの確かめを付けます（`Prepared::file` が外を持ち、1 段目の表が通さない）。
pub(crate) fn prepare_in(
    name: &str,
    args: &Value,
    roots: crate::place::Roots<'_>,
) -> Result<Prepared, String> {
    use crate::permission::ReadTool;
    let workspace = roots.workspace;
    // 読むツール: 外の機微な場所・ネットワークの場所なら確かめを付け、開けない形なら確かめのあとに断る。
    let reading = |action: Action, located: &crate::place::Located, tool: ReadTool| {
        let outside = located.outside();
        let permission = outside
            .and_then(|outside| {
                crate::delegation::outside_read_place(outside, roots.home, tool.walks())
            })
            .map(|_| PermissionDetail::ReadOutside {
                tool,
                path: located.path.to_string_lossy().into_owned(),
            });
        let action = if unopenable(located) {
            Action::Unopenable
        } else {
            action
        };
        Ok(Prepared {
            action,
            permission,
            file: outside.map(|outside| crate::delegation::FileTarget::Outside(outside.clone())),
        })
    };
    // 外を探すときは、結果を絶対パスで返し、たどる途中の機微な場所を飛ばす。
    let search_base = |located: &crate::place::Located| match &located.target {
        crate::delegation::FileTarget::Root(facts) => (facts.root_dir.clone(), None),
        crate::delegation::FileTarget::Outside(outside) => {
            (PathBuf::new(), OutsideWalk::of(outside, roots.home))
        }
    };
    match name {
        "list_workspace_files" => {
            let located = crate::place::existing(roots, args["path"].as_str().unwrap_or(""))?;
            if !located.is_network() && !located.path.is_dir() {
                return Err("フォルダではありません。".to_owned());
            }
            reading(Action::List(located.path.clone()), &located, ReadTool::List)
        }
        READ_FILE => {
            let relative = required_text(args, "path")?;
            let located = crate::place::existing(roots, relative)?;
            let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
            let limit = args["limit"]
                .as_u64()
                .map(|limit| limit.max(1) as usize)
                .unwrap_or(DEFAULT_READ_LINES);
            let pages = crate::read_media::Pages::parse(args["pages"].as_str())?;
            let display = display_path(workspace, &located.path);
            reading(
                Action::Read {
                    path: located.path.clone(),
                    display,
                    offset,
                    limit,
                    pages,
                    // 決めるのは接続（Runtime が `Prepared::for_connection` で渡す）。決まるまでは、減らない側にする。
                    accepts: crate::attachment::Accepts::Images,
                    room: None,
                },
                &located,
                ReadTool::Read,
            )
        }
        NOTEBOOK_EDIT => {
            let relative = required_text(args, "path")?;
            let located = writable(crate::place::existing(roots, relative)?)?;
            let pinned = crate::place::Pinned::new(roots, &located);
            let path = located.path.clone();
            let before = read_text_file(&path)?;
            let edit = crate::read_media::edit_notebook(&before, args)?;
            let display = display_path(workspace, &path);
            // セルの前後の中身を、編集と同じ確認に見せる（書くのは編集と同じ道。差分も同じに出る）。
            let permission = PermissionDetail::Edit {
                path: display.clone(),
                old: edit.old_source,
                new: edit.new_source,
                occurrences: 1,
            };
            Ok(Prepared {
                file: Some(located.target),
                action: Action::Edit {
                    path,
                    display,
                    before,
                    after: edit.after,
                    occurrences: 1,
                    pinned,
                },
                permission: Some(permission),
            })
        }
        "find_workspace_files" => {
            let pattern = required_text(args, "pattern")?.to_owned();
            compile_glob(&pattern)?;
            let located = crate::place::existing(roots, args["path"].as_str().unwrap_or(""))?;
            let (root, outside) = search_base(&located);
            reading(
                Action::Find {
                    root,
                    base: located.path.clone(),
                    pattern,
                    outside,
                },
                &located,
                ReadTool::Find,
            )
        }
        "search_workspace" => {
            let pattern = required_text(args, "pattern")?.to_owned();
            let case_insensitive = args["case_insensitive"].as_bool().unwrap_or(false);
            compile_regex(&pattern, case_insensitive)?;
            let glob = args["glob"]
                .as_str()
                .map(str::trim)
                .filter(|glob| !glob.is_empty())
                .map(str::to_owned);
            if let Some(glob) = &glob {
                compile_glob(glob)?;
            }
            let located = crate::place::existing(roots, args["path"].as_str().unwrap_or(""))?;
            let (root, outside) = search_base(&located);
            reading(
                Action::Search {
                    root,
                    base: located.path.clone(),
                    pattern,
                    glob,
                    case_insensitive,
                    outside,
                },
                &located,
                ReadTool::Search,
            )
        }
        WRITE_FILE => {
            let relative = required_text(args, "path")?;
            let content = args["content"]
                .as_str()
                .ok_or_else(|| "content を指定してください。".to_owned())?
                .to_owned();
            if content.len() as u64 > MAX_FILE_BYTES {
                return Err("5 MB を超える内容は書き込めません。".to_owned());
            }
            let located = writable(crate::place::for_write(roots, relative)?)?;
            let pinned = crate::place::Pinned::new(roots, &located);
            let path = located.path.clone();
            if path.is_dir() {
                return Err(
                    "フォルダには書き込めません。ファイルのパスを指定してください。".to_owned(),
                );
            }
            let display = display_path(workspace, &path);
            let before = if path.exists() {
                // 読めないファイル（バイナリなど）を上書きするときも、あったことは覚えておく。
                Some(std::fs::read_to_string(&path).unwrap_or_default())
            } else {
                None
            };
            let permission = PermissionDetail::Write {
                path: display.clone(),
                content: content.clone(),
                overwrites: before.is_some(),
            };
            Ok(Prepared {
                file: Some(located.target),
                action: Action::Write {
                    path,
                    display,
                    content,
                    before,
                    pinned,
                },
                permission: Some(permission),
            })
        }
        EDIT_FILE => {
            let relative = required_text(args, "path")?;
            let old = args["old_string"].as_str().unwrap_or_default();
            let new = args["new_string"]
                .as_str()
                .ok_or_else(|| "new_string を指定してください。".to_owned())?;
            if old.is_empty() {
                return Err("old_string を指定してください。新しいファイルは write_workspace_file で作成します。".to_owned());
            }
            if old == new {
                return Err("old_string と new_string が同じです。".to_owned());
            }
            let located = writable(crate::place::existing(roots, relative)?)?;
            let pinned = crate::place::Pinned::new(roots, &located);
            let path = located.path.clone();
            let before = read_text_file(&path)?;
            let occurrences = before.matches(old).count();
            let replace_all = args["replace_all"].as_bool().unwrap_or(false);
            if occurrences == 0 {
                return Err("old_string がファイルに見つかりません。空白や改行まで、ファイルと一致させてください。".to_owned());
            }
            if occurrences > 1 && !replace_all {
                return Err(format!(
                    "old_string が {occurrences} か所にあります。前後の行を追加して 1 か所に絞るか、replace_all を true にしてください。"
                ));
            }
            let after = if replace_all {
                before.replace(old, new)
            } else {
                before.replacen(old, new, 1)
            };
            let display = display_path(workspace, &path);
            let permission = PermissionDetail::Edit {
                path: display.clone(),
                old: old.to_owned(),
                new: new.to_owned(),
                occurrences,
            };
            Ok(Prepared {
                file: Some(located.target),
                action: Action::Edit {
                    path,
                    display,
                    before,
                    after,
                    occurrences,
                    pinned,
                },
                permission: Some(permission),
            })
        }
        "run_command" => {
            let command = required_text(args, "command")?.to_owned();
            let timeout_secs = args["timeout_seconds"]
                .as_u64()
                .unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS)
                .clamp(1, MAX_COMMAND_TIMEOUT_SECS);
            // 作業フォルダにするので、ワークスペースがあることを確かめておく。
            canonical_root(workspace)?;
            let permission = PermissionDetail::Command {
                command: command.clone(),
                timeout_secs,
                background: args["run_in_background"].as_bool().unwrap_or(false),
            };
            Ok(Prepared {
                action: Action::Command {
                    command,
                    timeout: Duration::from_secs(timeout_secs),
                },
                permission: Some(permission),
                file: None,
            })
        }
        _ => Err(format!("登録されていないツールです: {name}")),
    }
}

/// CLI の組み込みのツールが動かす操作を、確認に出せる形にします（`call` は、このアプリのツールの名前と引数に読み替えた物）。
/// 動かすのは CLI なので、中身の誤り（直す文が見つからないなど）では断らず、CLI に任せます。どこを指すか（中か外か・
/// 機微な場所か）だけは、このアプリのツールと同じ決まりで確かめ、決められなければ断ります。
pub(crate) fn prepare_builtin(
    name: &str,
    args: &Value,
    roots: crate::place::Roots<'_>,
) -> Result<Prepared, String> {
    let path = || json!({ "path": args["path"].as_str().unwrap_or_default() });
    match name {
        READ_FILE => prepare_in(READ_FILE, &path(), roots),
        "find_workspace_files" | "search_workspace" => {
            // 起点は、探す形に書いてあるパスの分まで下りた所（`/etc/*` や `../*` で、起点の外を探せるため）。
            let base = if name == "find_workspace_files" {
                walk_base(
                    args["path"].as_str().unwrap_or_default(),
                    args["pattern"].as_str().unwrap_or_default(),
                )?
            } else {
                args["path"].as_str().unwrap_or_default().to_owned()
            };
            // 探す言葉の誤りは CLI に任せるので、場所だけを確かめる。
            let any = if name == "search_workspace" { "." } else { "*" };
            let mut prepared = prepare_in(name, &json!({ "path": base, "pattern": any }), roots)?;
            // 外をたどる途中の機微な場所を、CLI の組み込みは飛ばさない。フォルダを探すときは、いつも確かめる。
            if prepared.permission.is_none()
                && let Some(outside) = prepared.outside_file().filter(|path| path.is_dir())
            {
                prepared.permission = Some(PermissionDetail::ReadOutside {
                    tool: if name == "search_workspace" {
                        crate::permission::ReadTool::Search
                    } else {
                        crate::permission::ReadTool::Find
                    },
                    path: outside.to_string_lossy().into_owned(),
                });
            }
            Ok(prepared)
        }
        EDIT_FILE | NOTEBOOK_EDIT => {
            prepare_in(name, args, roots).or_else(|_| edit_by_cli(args, roots))
        }
        _ => prepare_in(name, args, roots),
    }
}

/// 名前で探す形 `pattern` を `path` から探すときに、たどり始めるフォルダ。
fn walk_base(path: &str, pattern: &str) -> Result<String, String> {
    let fixed: Vec<&str> = pattern
        .split('/')
        .take_while(|part| !part.contains(['*', '?', '[', '{', '!', '\\']))
        .collect();
    let rest = pattern.split('/').skip(fixed.len());
    if rest.into_iter().any(|part| part.contains("..")) {
        return Err(
            "検索パターンの途中の .. は使えません。path でフォルダを指定してください。".to_owned(),
        );
    }
    // 記号が 1 つも無ければ、最後はファイルの名前なので、その親からたどる。
    let folders = if fixed.len() == pattern.split('/').count() {
        &fixed[..fixed.len().saturating_sub(1)]
    } else {
        &fixed[..]
    };
    let folder = match folders {
        [""] => "/".to_owned(),
        folders => folders.join("/"),
    };
    Ok(if folder.is_empty() {
        path.to_owned()
    } else if folder.starts_with(['/', '~']) || path.is_empty() {
        folder
    } else {
        format!("{}/{folder}", path.trim_end_matches('/'))
    })
}

/// このアプリの決まりでは直せない編集（直す文の空白が少し違うなど）を、CLI に任せる形にします。確認には、頼まれた前後の
/// 文をそのまま見せます。まだ無いファイルへの編集（CLI は新しいファイルとして作る）も、書く先の決まりで確かめます。
fn edit_by_cli(args: &Value, roots: crate::place::Roots<'_>) -> Result<Prepared, String> {
    let located = writable(crate::place::for_write(
        roots,
        required_text(args, "path")?,
    )?)?;
    let pinned = crate::place::Pinned::new(roots, &located);
    let path = located.path.clone();
    let display = display_path(roots.workspace, &path);
    let text = |keys: [&str; 2]| {
        keys.into_iter()
            .find_map(|key| args[key].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    Ok(Prepared {
        permission: Some(PermissionDetail::Edit {
            path: display.clone(),
            old: text(["old_string", "old_source"]),
            new: text(["new_string", "new_source"]),
            occurrences: 1,
        }),
        file: Some(located.target),
        action: Action::Edit {
            path,
            display,
            after: before.clone(),
            before,
            occurrences: 1,
            pinned,
        },
    })
}

impl Prepared {
    /// CLI がこのエージェントの会話のために書き出した出力の置き場 `folders` を読むなら、確かめを外します（長い結果を CLI が
    /// ファイルに置き、続きをそこから読ませる）。
    pub(crate) fn trusting(mut self, folders: &[PathBuf]) -> Self {
        if let Action::Read { path, .. } = &self.action
            && folders
                .iter()
                .filter_map(|folder| std::fs::canonicalize(folder).ok())
                .any(|folder| path.starts_with(folder))
        {
            self.permission = None;
        }
        self
    }

    /// 書く先が、確認を出したときと同じ置き場のままか（CLI が書く直前に確かめる）。
    pub(crate) fn still_same(&self) -> Result<(), String> {
        match &self.action {
            Action::Write { pinned, .. } | Action::Edit { pinned, .. } => pinned.still_same(),
            _ => Ok(()),
        }
    }

    /// CLI が書いたあとの、ファイルの差分（書く前の中身は、確認を出したときに読んだ物）。書く操作でない・変わって
    /// いなければ `None`。
    pub(crate) fn written_patch(&self) -> Option<crate::diff::Patch> {
        let (path, before) = match &self.action {
            Action::Write { path, before, .. } => (path, before.as_deref().unwrap_or_default()),
            Action::Edit { path, before, .. } => (path, before.as_str()),
            _ => return None,
        };
        let after = std::fs::read_to_string(path).ok()?;
        (after != before).then(|| crate::diff::unified(before, &after))
    }
}

/// 確かめ終えたツールを実行します。確認が要る操作は、許可を受けてから呼びます。
pub(crate) async fn execute(prepared: Prepared, workspace: &Path) -> ToolResult {
    match prepared.action {
        Action::List(path) => list_folder(&path).await,
        Action::Read {
            path,
            display,
            offset,
            limit,
            pages,
            accepts,
            room,
        } => match read_any(&path, &display, offset, limit, pages, (accepts, room)).await {
            Ok(read) => read
                .attachments
                .into_iter()
                .fold(ToolResult::ok(read.text), ToolResult::with_attachment),
            Err(message) => ToolResult::error(message),
        },
        Action::Find {
            root,
            base,
            pattern,
            outside,
        } => blocking(move || find_files(&root, &base, &pattern, outside.as_ref())).await,
        Action::Search {
            root,
            base,
            pattern,
            glob,
            case_insensitive,
            outside,
        } => {
            blocking(move || {
                search_files(
                    &root,
                    &base,
                    &pattern,
                    glob.as_deref(),
                    case_insensitive,
                    outside.as_ref(),
                )
            })
            .await
        }
        Action::Unopenable => ToolResult::error(UNOPENABLE),
        Action::Write {
            path,
            display,
            content,
            before,
            pinned,
        } => write_file(&path, &display, &content, before.as_deref(), &pinned).await,
        Action::Edit {
            path,
            display,
            before,
            after,
            occurrences,
            pinned,
        } => edit_file(&path, &display, &before, &after, occurrences, &pinned).await,
        Action::Command { command, timeout } => run_command(&command, timeout, workspace).await,
    }
}

async fn blocking(work: impl FnOnce() -> Result<String, String> + Send + 'static) -> ToolResult {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(text)) => ToolResult::ok(text),
        Ok(Err(message)) => ToolResult::error(message),
        Err(error) => ToolResult::error(error.to_string()),
    }
}

fn required_text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("{key} を指定してください。"))
}

fn canonical_root(workspace: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(workspace).map_err(|error| format!("ワークスペースを開けません: {error}"))
}

/// 確かめのあとでも、この Mac のファイルとして開けない先（`smb://` などの形）を指したときの文。
const UNOPENABLE: &str = "この形の場所（smb:// や \\\\host\\ など）は、この Mac のファイルとして開けません。Finder で接続した後の /Volumes の下のパスを使ってください。";

/// ネットワークの形のうち、この Mac のパスでない物（絶対パスでない `smb://…`・`\\host\…`）。
fn unopenable(located: &crate::place::Located) -> bool {
    located.is_network() && !located.path.is_absolute()
}

/// 書き換える先として使えるか（この Mac のパスでないネットワークの形には書けない。確かめる前に断る）。
fn writable(located: crate::place::Located) -> Result<crate::place::Located, String> {
    if unopenable(&located) {
        return Err(UNOPENABLE.to_owned());
    }
    Ok(located)
}

/// 外を探すときに、たどる途中で飛ばす機微な場所（`delegation::outside_read_guard` の表）を見分ける物。
/// 探す起点そのものが機微な場所なら（確かめを通ってから探すので）飛ばさない。
#[derive(Clone, Debug)]
struct OutsideWalk {
    home: PathBuf,
}

impl OutsideWalk {
    /// 外を探す起点 `outside` に使う物（起点が機微な場所・ネットワークの場所か、ホームフォルダが分からず確かめを
    /// 通ってから探すなら `None`）。
    fn of(outside: &crate::delegation::OutsideFacts, home: Option<&Path>) -> Option<Self> {
        let home = home?;
        let guarded = crate::delegation::outside_read_guard(&outside.path, home).is_some();
        (!guarded && !outside.network).then(|| Self {
            home: home.to_path_buf(),
        })
    }

    fn hides(&self, path: &Path) -> bool {
        crate::delegation::outside_read_guard(path, &self.home).is_some()
    }
}

/// 外を探して、機微な場所を飛ばしたときに結果へ足す知らせ。
fn hidden_note(hidden: usize) -> String {
    format!(
        "[作業フォルダの外の機密情報を含む可能性のある場所（~/.ssh・シェルの設定・鍵など）にある {hidden} 件はスキップしました。読むときは read_workspace_file でそのパスを指定してください（確認が表示されます）]"
    )
}

/// ファイルのツールが使う根（`place::Roots`）を、根の並び（先頭がワークスペース、続いて追加フォルダ）から作ります。
fn roots_of<'a>(roots: &'a [PathBuf], home: Option<&'a Path>) -> Option<crate::place::Roots<'a>> {
    let (workspace, added) = roots.split_first()?;
    Some(crate::place::Roots {
        workspace,
        added,
        home,
    })
}

/// コマンドの読み込み元（`< file` の字）が、ファイルのツールが読める場所（`roots` の先頭がワークスペース、続いて
/// 追加フォルダ）の中のすでにあるファイルか。判定はファイルのツールと同じ（リンクをたどった先も中か見る）。シェルが
/// 置き換える字（`$`・`` ` ``・頭の `~`・`*?[`）を含む先は、実際の先が決まらないので中と見ない。
pub(crate) fn reads_inside(roots: &[PathBuf], input: &str) -> bool {
    if input.starts_with('~') || input.contains(['$', '`', '*', '?', '[']) {
        return false;
    }
    let Some(roots) = roots_of(roots, None) else {
        return false;
    };
    crate::place::existing(roots, input).is_ok_and(|located| {
        matches!(located.target, crate::delegation::FileTarget::Root(_)) && located.path.is_file()
    })
}

/// ファイルのツールが読める場所（`roots` の先頭がワークスペース、続いて追加フォルダ）の中の、すでにあるファイルを
/// 確かめて返します（判定はファイルのツールと同じ `place`。リンクをたどった先も中か見る）。`lsp` ツールが使う
/// （言語サーバーは作業フォルダのためのものなので、外のファイルは今までどおり断る）。
pub(crate) fn existing_file_in(roots: &[PathBuf], input: &str) -> Result<PathBuf, FileRefusal> {
    let other = |message: String| FileRefusal {
        message,
        outside: None,
    };
    let home = crate::delegation_facts::home_dir();
    let Some(roots) = roots_of(roots, home.as_deref()) else {
        return Err(other("ファイルのパスを指定してください。".to_owned()));
    };
    let located = crate::place::existing(roots, input).map_err(other)?;
    match located.target {
        crate::delegation::FileTarget::Root(_) if located.path.is_file() => Ok(located.path),
        crate::delegation::FileTarget::Root(_) => Err(other(format!(
            "{} はファイルではありません。",
            located.path.display()
        ))),
        crate::delegation::FileTarget::Outside(outside) => Err(FileRefusal {
            message: format!(
                "{}: 言語サーバーは、作業フォルダと追加フォルダの外のファイルを扱えません。",
                located.path.display()
            ),
            // ネットワークの場所は「フォルダの外」の一覧に載せない（一覧がファイルシステムを見に行くため）。
            outside: (!outside.network).then_some(located.path),
        }),
    }
}

/// [`existing_file_in`] が断ったわけ（モデルに返す文と、外として断ったなら指した先。画面に知らせる）。
pub(crate) struct FileRefusal {
    pub message: String,
    pub outside: Option<PathBuf>,
}

/// 追加フォルダとして足してよいかを確かめ、正規化したパスを返します。
/// 無いフォルダ、ディスクのいちばん上、ワークスペースの中（もう触れる）とワークスペースを含むフォルダは断ります。
pub(crate) fn check_added_folder(workspace: &Path, folder: &Path) -> Result<PathBuf, String> {
    let resolved =
        std::fs::canonicalize(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    if !resolved.is_dir() {
        return Err(format!("{} はフォルダではありません。", resolved.display()));
    }
    if resolved.parent().is_none() {
        return Err("ディスクのルートフォルダは追加できません。".to_owned());
    }
    if let Ok(root) = std::fs::canonicalize(workspace) {
        if resolved.starts_with(&root) {
            return Err("ワークスペースの中のフォルダは、追加しなくても使えます。".to_owned());
        }
        if root.starts_with(&resolved) {
            return Err("ワークスペースを含むフォルダは追加できません。".to_owned());
        }
    }
    Ok(resolved)
}

fn display_path(workspace: &Path, path: &Path) -> String {
    let root = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    path.strip_prefix(&root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// 通常のファイルの文字を `MAX_FILE_BYTES` まで読みます。FIFO やデバイスは、開いて待つことなく断ります（確かめてから
/// 開くまでに入れ替えられても待たないよう、待たない形で開いてから種類を見る）。
pub(crate) fn read_text_file(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| error.to_string())?;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    if !meta.is_file() {
        return Err("通常のファイルではありません。".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("5 MB を超えるファイルは扱えません。".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| NOT_TEXT.to_owned())
}

/// ファイルを、形（文字・画像・PDF・ノートブック。`read_media::Kind`）に合わせて読みます。
async fn read_any(
    path: &Path,
    display: &str,
    offset: usize,
    limit: usize,
    pages: crate::read_media::Pages,
    (accepts, room): (crate::attachment::Accepts, Option<u64>),
) -> Result<crate::read_media::Read, String> {
    use crate::read_media::{self, Kind};
    if !std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("通常のファイルではありません。".to_owned());
    }
    let (owned_path, owned_display) = (path.to_owned(), display.to_owned());
    let blocking = |work: Box<dyn FnOnce() -> Result<read_media::Read, String> + Send>| async {
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|error| error.to_string())?
    };
    let kind = Kind::of(path)?;
    let read = match kind {
        Kind::Image(media_type) => {
            blocking(Box::new(move || {
                read_media::read_image(&owned_path, &owned_display, media_type)
            }))
            .await
        }
        Kind::Pdf => {
            read_media::read_pdf(path, display, pages, accepts, read_media::renderer()).await
        }
        // ノートブックの offset は、1 から数えた、読み始めるセルの番号。
        Kind::Notebook => {
            blocking(Box::new(move || {
                read_media::read_notebook(&owned_path, &owned_display, offset)
            }))
            .await
        }
        Kind::Text => {
            blocking(Box::new(move || {
                read_lines(&owned_path, offset, limit).map(|text| read_media::Read {
                    text,
                    attachments: Vec::new(),
                })
            }))
            .await
        }
    }?;
    blocking(Box::new(move || read.within(room, kind))).await
}

/// `MAX_FILE_BYTES` を超える文字のファイルから、選んだ行だけを読みます（全部はメモリに載せず、行の総数も数えない）。
fn read_lines_of_big(path: &Path, offset: usize, limit: usize) -> Result<String, String> {
    use std::io::{BufRead, Read};
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let mut reader = std::io::BufReader::new(file);
    let mut skipped = 0;
    while skipped < offset - 1 {
        let read = reader
            .skip_until(b'\n')
            .map_err(|error| error.to_string())?;
        if read == 0 {
            return Err(format!(
                "offset がファイルの行数（{skipped} 行）を超えています。"
            ));
        }
        skipped += 1;
    }
    let mut output = String::new();
    let mut room = MAX_READ_CHARS;
    let mut last = offset - 1;
    let mut more = true;
    let mut cut_in_line = false;
    while last - (offset - 1) < limit {
        // 1 字は 4 バイトまで。改行の無い大きなファイルでも、返す字の分より多くは読まない。
        let most = room as u64 * 4 + 4;
        let mut line = Vec::new();
        reader
            .by_ref()
            .take(most)
            .read_until(b'\n', &mut line)
            .map_err(|error| error.to_string())?;
        if line.is_empty() {
            more = false;
            break;
        }
        let line = match std::str::from_utf8(&line) {
            Ok(line) => line,
            // 読む量で切った所の字だけは、欠けていてよい。
            Err(error) if error.error_len().is_none() && line.len() as u64 == most => {
                std::str::from_utf8(&line[..error.valid_up_to()]).unwrap_or_default()
            }
            Err(_) => return Err(NOT_TEXT.to_owned()),
        };
        let chars = line.chars().count();
        if chars > room {
            if output.is_empty() {
                output.extend(line.chars().take(room));
                last += 1;
                cut_in_line = true;
            }
            break;
        }
        output.push_str(line);
        room -= chars;
        last += 1;
    }
    if cut_in_line {
        output.push_str(&format!(
            "\n[{last} 行目が長いため、途中までを表示しています]"
        ));
    } else if more {
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!(
            "[{offset}〜{last} 行目を表示しています。大きなファイルのため全体の行数は数えていません。続きは offset と limit で読めます]"
        ));
    }
    Ok(output)
}

/// 文字として読めないファイルを読もうとしたときの文。
const NOT_TEXT: &str = "テキスト（UTF-8）として読み込めないファイルです。内容を確認するには、その種類に合ったコマンド（unzip・textutil など）を run_command で使ってください。";

fn read_lines(path: &Path, offset: usize, limit: usize) -> Result<String, String> {
    if std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > MAX_FILE_BYTES) {
        return read_lines_of_big(path, offset, limit);
    }
    let text = read_text_file(path)?;
    if text.is_empty() {
        return Ok("（空のファイルです）".to_owned());
    }
    let total = text.lines().count();
    if offset > total {
        return Err(format!(
            "offset がファイルの行数（{total} 行）を超えています。"
        ));
    }
    let mut output = String::new();
    let mut last = offset - 1;
    let mut cut_in_line = false;
    for (index, line) in text.split_inclusive('\n').enumerate().skip(offset - 1) {
        if index >= offset - 1 + limit {
            break;
        }
        let room = MAX_READ_CHARS.saturating_sub(output.chars().count());
        if line.chars().count() > room {
            // 1 行目から入りきらないときは、入るところまでを返す（何も返さないより役に立つ）。
            if output.is_empty() {
                output.extend(line.chars().take(room));
                last = index + 1;
                cut_in_line = true;
            }
            break;
        }
        output.push_str(line);
        last = index + 1;
    }
    if cut_in_line {
        output.push_str(&format!(
            "\n[{last} 行目が長いため、途中までを表示しています。全 {total} 行]"
        ));
    } else if offset > 1 || last < total {
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!(
            "[{offset}〜{last} 行目を表示しています。全 {total} 行。続きは offset と limit で読めます]"
        ));
    }
    Ok(output)
}

async fn list_folder(path: &Path) -> ToolResult {
    let mut entries = match tokio::fs::read_dir(path).await {
        Ok(entries) => entries,
        Err(error) => return ToolResult::error(error.to_string()),
    };
    let mut names = Vec::new();
    let mut more = false;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if names.len() >= MAX_LIST_ENTRIES {
            more = true;
            break;
        }
        let suffix = if file_type.is_dir() { "/" } else { "" };
        names.push(format!("{}{suffix}", entry.file_name().to_string_lossy()));
    }
    if names.is_empty() {
        return ToolResult::ok("このフォルダは空です。");
    }
    names.sort();
    let mut content = names.join("\n");
    if more {
        content.push_str(&format!(
            "\n[{MAX_LIST_ENTRIES} 件までを表示しています。find_workspace_files で絞り込めます]"
        ));
    }
    ToolResult::ok(content)
}

fn compile_glob(pattern: &str) -> Result<ignore::overrides::Override, String> {
    // スラッシュの無いパターンはどの階層のファイル名にも合わせる（gitignore と同じ読み方）。
    let mut builder = ignore::overrides::OverrideBuilder::new("/");
    builder
        .add(pattern)
        .map_err(|error| format!("glob のパターンが正しくありません: {error}"))?;
    builder
        .build()
        .map_err(|error| format!("glob のパターンが正しくありません: {error}"))
}

fn compile_regex(pattern: &str, case_insensitive: bool) -> Result<regex::Regex, String> {
    regex::RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|error| format!("正規表現が正しくありません: {error}"))
}

/// フォルダの中のファイルを、.gitignore に従って順にたどります。`outside`（外を探すとき）があれば、機微な場所の
/// ファイルとフォルダを飛ばし、飛ばした数を `hidden` に数えます。
fn walk(
    base: &Path,
    outside: Option<&OutsideWalk>,
    hidden: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> impl Iterator<Item = PathBuf> {
    let outside = outside.cloned();
    let skipped = hidden.clone();
    ignore::WalkBuilder::new(base)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(move |entry| {
            if entry.file_name() == ".git" {
                return false;
            }
            let hides = outside
                .as_ref()
                .is_some_and(|outside| outside.hides(entry.path()));
            if hides {
                skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            !hides
        })
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .map(|entry| entry.into_path())
}

/// たどる途中で飛ばした数（`walk` が数えた物）を、結果に添える知らせにします。
fn push_hidden_note(output: &mut String, hidden: &std::sync::atomic::AtomicUsize) {
    let hidden = hidden.load(std::sync::atomic::Ordering::Relaxed);
    if hidden > 0 {
        output.push('\n');
        output.push_str(&hidden_note(hidden));
    }
}

fn glob_matches(glob: &ignore::overrides::Override, relative: &Path) -> bool {
    // OverrideBuilder は「根からのパス」に合わせるので、根を付けて渡す。
    glob.matched(Path::new("/").join(relative), false)
        .is_whitelist()
}

/// `root` は結果のパスを短くする根（外を探すときは空にして、絶対パスで返す）。
fn find_files(
    root: &Path,
    base: &Path,
    pattern: &str,
    outside: Option<&OutsideWalk>,
) -> Result<String, String> {
    let glob = compile_glob(pattern)?;
    let started = Instant::now();
    let mut found = Vec::new();
    let mut note = None;
    let hidden = std::sync::Arc::default();
    for path in walk(base, outside, &hidden) {
        if started.elapsed() > WALK_DEADLINE {
            note = Some("[時間がかかるため、途中で打ち切りました。path で範囲を絞ってください]");
            break;
        }
        let relative = path.strip_prefix(root).unwrap_or(&path);
        if !glob_matches(&glob, relative) {
            continue;
        }
        if found.len() >= MAX_FIND_RESULTS {
            note = Some(
                "[件数が多いため、途中までを表示しています。パターンか path で絞ってください]",
            );
            break;
        }
        found.push(relative.to_string_lossy().into_owned());
    }
    let mut output = if found.is_empty() && note.is_none() {
        "一致するファイルはありません。".to_owned()
    } else {
        found.join("\n")
    };
    if let Some(note) = note {
        output.push('\n');
        output.push_str(note);
    }
    push_hidden_note(&mut output, &hidden);
    Ok(output)
}

fn search_files(
    root: &Path,
    base: &Path,
    pattern: &str,
    glob: Option<&str>,
    case_insensitive: bool,
    outside: Option<&OutsideWalk>,
) -> Result<String, String> {
    let regex = compile_regex(pattern, case_insensitive)?;
    let glob = glob.map(compile_glob).transpose()?;
    let started = Instant::now();
    let mut matches = Vec::new();
    let mut note = None;
    let hidden = std::sync::Arc::default();
    'files: for path in walk(base, outside, &hidden) {
        if started.elapsed() > WALK_DEADLINE {
            note = Some(
                "[時間がかかるため、途中で打ち切りました。path か glob で範囲を絞ってください]",
            );
            break;
        }
        let relative = path.strip_prefix(root).unwrap_or(&path);
        if let Some(glob) = &glob
            && !glob_matches(glob, relative)
        {
            continue;
        }
        let small = std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_SEARCH_FILE_BYTES);
        if !small {
            continue;
        }
        // UTF-8 として読めないファイル（バイナリ）は飛ばす。
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if text.contains('\0') {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            if matches.len() >= MAX_SEARCH_MATCHES {
                note = Some(
                    "[件数が多いため、途中までを表示しています。パターン・path・glob で絞ってください]",
                );
                break 'files;
            }
            matches.push(format!(
                "{}:{}: {}",
                relative.display(),
                index + 1,
                truncate_chars(line.trim_end(), MAX_SEARCH_LINE_CHARS)
            ));
        }
    }
    let mut output = if matches.is_empty() && note.is_none() {
        "一致する行はありません。".to_owned()
    } else {
        matches.join("\n")
    };
    if let Some(note) = note {
        output.push('\n');
        output.push_str(note);
    }
    push_hidden_note(&mut output, &hidden);
    Ok(output)
}

/// 書く直前に置き場を解き直して照らし（`Pinned::still_same`）、最後の部品をシンボリックリンクとしてたどらずに
/// （`O_NOFOLLOW`）書きます。`path` は `place` が解いた先なので、最後の部品はリンクでない（中のリンクのファイルに
/// 書くときも、リンクの指す先のファイルに書く）。リンクに替えられていれば開けずに断る。
/// `write_pinned` で開けなかったときの文。照らしたあとに最後の部品がリンクに替えられた（`O_NOFOLLOW` で
/// ELOOP）なら、置き場が変わったときと同じ文（`place::MOVED`）にする。
fn pinned_open_error(error: std::io::Error) -> String {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return crate::place::MOVED.to_owned();
    }
    error.to_string()
}

async fn write_pinned(
    path: &Path,
    content: &str,
    pinned: &crate::place::Pinned,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    pinned.still_same()?;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(path).await.map_err(pinned_open_error)?;
    file.write_all(content.as_bytes())
        .await
        .map_err(|error| error.to_string())?;
    file.flush().await.map_err(|error| error.to_string())
}

async fn write_file(
    path: &Path,
    display: &str,
    content: &str,
    before: Option<&str>,
    pinned: &crate::place::Pinned,
) -> ToolResult {
    // 確認を待っている間にほかで書き換えられていたら、上書きしない。
    let current = match tokio::fs::metadata(path).await {
        Ok(_) => Some(tokio::fs::read_to_string(path).await.unwrap_or_default()),
        Err(_) => None,
    };
    if current.as_deref() != before {
        return ToolResult::error(
            "確認の後にファイルが変更されました。読み直してから、もう一度書き込んでください。",
        );
    }
    // フォルダを作る前にも照らす（外を指すリンクの先にフォルダを作らない）。
    if let Err(message) = pinned.still_same() {
        return ToolResult::error(message);
    }
    if let Some(parent) = path.parent()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        return ToolResult::error(error.to_string());
    }
    match write_pinned(path, content, pinned).await {
        Ok(()) => ToolResult::ok(format!(
            "{display} を{}（{} 行）。",
            if before.is_some() {
                "上書きしました"
            } else {
                "作成しました"
            },
            content.lines().count()
        ))
        .with_patch(crate::diff::unified(before.unwrap_or_default(), content)),
        Err(message) => ToolResult::error(message),
    }
}

async fn edit_file(
    path: &Path,
    display: &str,
    before: &str,
    after: &str,
    occurrences: usize,
    pinned: &crate::place::Pinned,
) -> ToolResult {
    match tokio::fs::read_to_string(path).await {
        Ok(current) if current == before => {}
        _ => {
            return ToolResult::error(
                "確認の後にファイルが変更されました。読み直してから、もう一度編集してください。",
            );
        }
    }
    match write_pinned(path, after, pinned).await {
        Ok(()) => ToolResult::ok(format!("{display} を編集しました（{occurrences} か所）。"))
            .with_patch(crate::diff::unified(before, after)),
        Err(message) => ToolResult::error(message),
    }
}

/// 止めるとき・時間切れのときに、シェルや CLI から起動した子プロセスごと止めるための見張り。
/// 正常に終わったときは `disarm` で外し、裏で動かしたプロセス（`&`）は止めません。
/// 止めるときは、まず SIGTERM で後片付けの暇を渡し、少し待っても残っていれば SIGKILL で止めます。
/// 見張っているプロセスグループは控えておき、アプリを閉じるときに `stop_all_groups` でまとめて止めます。
pub(crate) struct ProcessGroupGuard {
    #[cfg(unix)]
    pgid: Option<i32>,
}

/// SIGTERM のあと、SIGKILL を送るまで待つ時間。
#[cfg(unix)]
pub(crate) const TERM_GRACE: Duration = Duration::from_secs(1);
/// SIGTERM のあと、グループが空になったかを見る間隔。
#[cfg(unix)]
const GONE_POLL: Duration = Duration::from_millis(50);

/// グループが空になるまで、`until` まで待ちます。空になったら真。
#[cfg(unix)]
fn wait_gone(pgid: i32, until: std::time::Instant) -> bool {
    loop {
        // 合図 0 は、まだあるかを確かめるだけ。
        if !signal_group(pgid, 0) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(GONE_POLL);
    }
}

/// 見張っているプロセスグループ（番号と、次の起動で照らすための記録）。アプリを閉じるときに止め、
/// 落ちたときに次の起動で止められるよう、変わるたびにデータ領域に書いておく（`leftover`）。
/// 起動の時刻を読めなかったグループは、記録を持たない（書かず、次の起動で止めない）。
#[cfg(unix)]
static LIVE_GROUPS: std::sync::Mutex<Vec<(i32, Option<crate::leftover::Group>)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(unix)]
fn live_groups() -> std::sync::MutexGuard<'static, Vec<(i32, Option<crate::leftover::Group>)>> {
    LIVE_GROUPS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 見張りの一覧をデータ領域に書きます（記録のあるものだけ）。
#[cfg(unix)]
fn save_groups(groups: &[(i32, Option<crate::leftover::Group>)]) {
    let record: Vec<_> = groups
        .iter()
        .filter_map(|(_, group)| group.clone())
        .collect();
    crate::leftover::save(&record);
}

/// 見張りに足します。
#[cfg(unix)]
fn watch_group(pgid: i32, program: String) {
    let record = crate::leftover::start_time(pgid).map(|started| crate::leftover::Group {
        pgid,
        started,
        program,
    });
    let mut groups = live_groups();
    groups.push((pgid, record));
    save_groups(&groups);
}

/// 見張りに入っているか（テストが、閉じるときの `stop_all_groups` で止まることを確かめる）。
#[cfg(all(unix, test))]
pub(crate) fn watched(pgid: i32) -> bool {
    live_groups().iter().any(|(live, _)| *live == pgid)
}

/// 見張りから外します。
#[cfg(unix)]
fn unwatch_group(pgid: i32) {
    let mut groups = live_groups();
    groups.retain(|(live, _)| *live != pgid);
    save_groups(&groups);
}

/// プロセスグループに合図を送ります。もう無ければ偽を返します。
#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) -> bool {
    // SAFETY: killpg は引数の値を読むだけ。自分で作ったプロセスグループの番号を渡している。
    unsafe { libc::killpg(pgid, signal) == 0 }
}

impl ProcessGroupGuard {
    /// `program` は起動したプログラム（次の起動で、残ったプロセスが同じものかを確かめるため）。
    pub(crate) fn new(child: &tokio::process::Child, program: &std::ffi::OsStr) -> Self {
        #[cfg(unix)]
        {
            let pgid = child.id().and_then(|id| i32::try_from(id).ok());
            if let Some(pgid) = pgid {
                watch_group(pgid, program.to_string_lossy().into_owned());
            }
            Self { pgid }
        }
        #[cfg(not(unix))]
        {
            let _ = (child, program);
            Self {}
        }
    }

    /// グループを止め、空になるまで待ちます。後片付けの長い物（ローカルのサーバー）のために、強く止めるまでの長さを
    /// `grace` で決めます。待つ間は糸を止めるので、裏の糸で呼びます。頭のプロセスは、呼ぶ側が同時に引き取ります。
    pub(crate) fn stop(&mut self, grace: Duration) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            if signal_group(pgid, libc::SIGTERM)
                && !wait_gone(pgid, std::time::Instant::now() + grace)
            {
                signal_group(pgid, libc::SIGKILL);
                // 終わりきるまで待つ。終われないプロセスがあっても戻れるよう、上限を付ける。
                wait_gone(pgid, std::time::Instant::now() + TERM_GRACE);
            }
            // 止まりきるまで見張りに残す（その前にアプリを閉じても、`stop_all_groups` が止める）。
            self.pgid = None;
            unwatch_group(pgid);
        }
        #[cfg(not(unix))]
        let _ = grace;
    }

    /// 見張りを外します（うまく終わったとき。裏で動かしたプロセスは止めない）。
    pub(crate) fn disarm(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            unwatch_group(pgid);
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            if signal_group(pgid, libc::SIGTERM) {
                // 待つ間に止めている処理を止めないよう、別の糸で待ってから残りを止める。
                // 止まりきるまでは見張りの一覧に残し、その前にアプリが終わるなら `stop_all_groups` が待って止める
                // （アップデートで起動し直したアプリが同じ会話を再開するとき、古い CLI が残っていないように）。
                // 止まったら（グループが空になったら）SIGKILL は送らない（空いた番号が、ほかのグループに使い回されて
                // いることがある）。
                std::thread::spawn(move || {
                    if !wait_gone(pgid, std::time::Instant::now() + TERM_GRACE) {
                        signal_group(pgid, libc::SIGKILL);
                    }
                    unwatch_group(pgid);
                });
            } else {
                unwatch_group(pgid);
            }
        }
    }
}

/// 見張っているプロセスグループを、すべて止めます（アプリを閉じるとき）。SIGTERM を送り、
/// 少し待っても残っているものだけ SIGKILL で止めます。閉じたあとに子プロセスが残らないよう、終わるまで待ちます。
pub(crate) fn stop_all_groups() {
    #[cfg(unix)]
    {
        let groups = {
            let mut live = live_groups();
            let groups = std::mem::take(&mut *live);
            save_groups(&live);
            groups
        };
        stop_groups(groups.into_iter().map(|(pgid, _)| pgid).collect());
    }
}

/// プロセスグループを止めます。SIGTERM を送り、少し待っても残っているものだけ SIGKILL で止めます。
pub(crate) fn stop_groups(groups: Vec<i32>) {
    #[cfg(unix)]
    {
        let mut alive: Vec<i32> = groups
            .into_iter()
            .filter(|pgid| signal_group(*pgid, libc::SIGTERM))
            .collect();
        // どのグループも同時に待つ（待つのは全部でいちばん長くて `TERM_GRACE`）。空になったグループには SIGKILL を
        // 送らない（空いた番号が、ほかのグループに使い回されていることがある）。
        let until = std::time::Instant::now() + TERM_GRACE;
        while !alive.is_empty() && std::time::Instant::now() < until {
            std::thread::sleep(GONE_POLL);
            // 合図 0 は、まだあるかを確かめるだけ。
            alive.retain(|pgid| signal_group(*pgid, 0));
        }
        for pgid in alive {
            signal_group(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = groups;
}

/// ユーザーのログインシェルで `command` を動かすもの（MCP サーバーなど、設定で PATH を渡せるもの向け）。
pub(crate) fn shell_command(command: &str) -> tokio::process::Command {
    #[cfg(unix)]
    {
        shell_command_in(&user_shell(), command, &[])
    }
    #[cfg(not(unix))]
    {
        shell_command_with_path(command, &[])
    }
}

/// コマンドを動かす、利用者のシェル（絶対パス）。`SHELL` が絶対パスならそれ、ほかは `/bin/sh`。
#[cfg(unix)]
pub(crate) fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| Path::new(shell).is_absolute())
        .unwrap_or_else(|| "/bin/sh".to_owned())
}

/// シェルの名前（`SHELL` のファイルの名前）。
#[cfg(unix)]
pub(crate) fn shell_name(shell: &str) -> &str {
    Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

/// 前置きの文で PATH に足せるシェル（POSIX の書き方のもの）。fish は fish の書き方で足す。
pub(crate) const POSIX_SHELLS: [&str; 6] = ["sh", "bash", "zsh", "ksh", "dash", "ash"];

/// 前置きの文で PATH に足せるシェルか（足せないシェルは、起こす前の環境の PATH に足す）。
fn prefixable_shell(shell: &str) -> bool {
    shell == "fish" || POSIX_SHELLS.contains(&shell)
}

/// `command` の前に、PATH の後ろへ `extra` を足す文を付けます（ログインシェルが利用者の PATH を作ったあとに足すので、
/// プラグインの `bin/` がシステムのコマンドを隠さない。Claude Code と同じ順）。`shell` はシェルの名前。書き方を知らない
/// シェル（csh・tcsh・nu など）には付けない（起こす前の環境の PATH に足す。`shell_command_with_path`）。
pub(crate) fn with_path_suffix(command: &str, extra: &[PathBuf], shell: &str) -> String {
    if extra.is_empty() || !prefixable_shell(shell) {
        return command.to_owned();
    }
    if shell == "fish" {
        let quoted: Vec<String> = extra
            .iter()
            .map(|dir| {
                let text = dir.display().to_string();
                format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
            })
            .collect();
        return format!("set -gx PATH $PATH {}; {command}", quoted.join(" "));
    }
    let quoted: Vec<String> = extra
        .iter()
        .map(|dir| format!("'{}'", dir.display().to_string().replace('\'', "'\\''")))
        .collect();
    format!(
        "PATH=\"$PATH\":{}; export PATH; {command}",
        quoted.join(":")
    )
}

/// `command` の前に、ユーザーの PATH を先頭に置く文を付けます。環境変数で渡すだけでは、macOS の `/etc/zprofile` が
/// システムのフォルダーを先頭に並べ替え、`python3` などがターミナルと違うものになるためです。
#[cfg(unix)]
fn with_user_path(command: &str, user_path: Option<&std::ffi::OsStr>, shell: &str) -> String {
    let Some(path) = user_path.and_then(std::ffi::OsStr::to_str) else {
        return command.to_owned();
    };
    if shell == "fish" {
        let quoted: Vec<String> = path
            .split(':')
            .map(|dir| format!("'{}'", dir.replace('\\', "\\\\").replace('\'', "\\'")))
            .collect();
        return format!("set -gx PATH {} $PATH; {command}", quoted.join(" "));
    }
    if !prefixable_shell(shell) {
        return command.to_owned();
    }
    format!(
        "PATH='{}':\"$PATH\"; export PATH; {command}",
        path.replace('\'', "'\\''")
    )
}

/// `run_command` のコマンドを動かすもの。ユーザーの PATH をターミナルと同じ順で使い、後ろにプラグインの `bin/`
/// （`extra`）を加えます。
pub(crate) fn shell_command_with_path(command: &str, extra: &[PathBuf]) -> tokio::process::Command {
    #[cfg(unix)]
    {
        let shell = user_shell();
        let command = with_user_path(command, crate::shell_path::user_path(), shell_name(&shell));
        shell_command_in(&shell, &command, extra)
    }
    #[cfg(not(unix))]
    {
        let mut process = tokio::process::Command::new("cmd");
        process.arg("/C").arg(command);
        if !extra.is_empty() {
            let mut path = std::env::var_os("PATH").unwrap_or_default();
            for dir in extra {
                path.push(";");
                path.push(dir);
            }
            process.env("PATH", path);
        }
        process
    }
}

/// シェル `shell`（絶対パス）で `command` を動かすもの。Finder から起動したアプリの PATH は最小限なので、
/// ユーザーのシェルの PATH を環境変数で渡します。テストはシェルを指定して呼びます。
#[cfg(unix)]
pub(crate) fn shell_command_in(
    shell: &str,
    command: &str,
    extra: &[PathBuf],
) -> tokio::process::Command {
    {
        let name = shell_name(shell);
        let mut process = tokio::process::Command::new(shell);
        if matches!(name, "zsh" | "bash" | "fish" | "ksh") {
            process.arg("-l");
        }
        process
            .arg("-c")
            .arg(with_path_suffix(command, extra, name));
        let user_path = crate::shell_path::user_path();
        if let Some(path) = user_path {
            crate::shell_path::pass_path(process.as_std_mut(), path);
        }
        // 前置きで足せないシェルは、ログインシェルとして起こさないので（`-l` は決まったシェルだけ）、起こす前の環境の
        // PATH の後ろに足しておけば使える。
        if !extra.is_empty() && !prefixable_shell(name) {
            let mut path = user_path
                .map(std::ffi::OsStr::to_owned)
                .or_else(|| std::env::var_os("PATH"))
                .unwrap_or_default();
            for dir in extra {
                path.push(":");
                path.push(dir);
            }
            crate::shell_path::pass_path(process.as_std_mut(), &path);
        }
        process.process_group(0);
        process
    }
}

/// `run_command` の PATH の後ろに足すフォルダ（作業フォルダで入れてあるプラグインの `bin/`）。
pub(crate) fn plugin_bin_dirs(workspace: &Path) -> Vec<PathBuf> {
    crate::plugins::bin_dirs(&crate::skills::Roots::of(workspace, &[]))
}

async fn drain(
    reader: Option<impl tokio::io::AsyncRead + Unpin>,
    buffer: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) {
    use tokio::io::AsyncReadExt;
    let Some(mut reader) = reader else {
        return;
    };
    let mut chunk = [0_u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut buffer = buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let room = MAX_COMMAND_BUFFER_BYTES.saturating_sub(buffer.len());
                buffer.extend_from_slice(&chunk[..read.min(room)]);
            }
        }
    }
}

/// コマンドの終わり方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommandEnd {
    /// 終わった（終わりのコード。シグナルで終わったら `None`）。
    Exited(Option<i32>),
    /// 終わりを待てなかった。
    WaitFailed(String),
    /// 時間の上限で止めた。
    TimedOut,
}

/// 動かしたコマンドの結果（出力は上限で切った物）。
#[derive(Clone, Debug)]
pub(crate) struct Captured {
    pub end: CommandEnd,
    pub stdout: String,
    /// `merge_stderr` で動かしたときは空（stdout にまぜた）。
    pub stderr: String,
}

/// コマンドを作業フォルダで動かし、終わり方と出力を返します（`run_command` と、スキルの本文の中のコマンドが使う）。
/// `merge_stderr` なら、stderr を stdout にまぜる（スキルの本文の中のコマンド。Claude Code と同じ）。
pub(crate) async fn capture_command(
    command: &str,
    timeout: Duration,
    workspace: &Path,
    merge_stderr: bool,
) -> Result<Captured, String> {
    capture_command_with(command, timeout, workspace, merge_stderr, None).await
}

/// 動かすシェル（[`capture_command_with`] に渡す。渡さなければ利用者のログインシェル）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShellChoice<'a> {
    /// シェルの絶対パス。
    pub path: &'a str,
    /// 足す環境変数（テストで `HISTFILE=/dev/null` など）。
    pub env: &'a [(&'a str, &'a str)],
}

/// [`capture_command`] の中身。`shell` を渡せば、そのシェルで動かす（テストが利用者の `$SHELL -l` を通らないため）。
pub(crate) async fn capture_command_with(
    command: &str,
    timeout: Duration,
    workspace: &Path,
    merge_stderr: bool,
    shell: Option<ShellChoice<'_>>,
) -> Result<Captured, String> {
    let extra = plugin_bin_dirs(workspace);
    #[cfg(unix)]
    let mut process = match shell {
        Some(shell) => {
            let mut process = shell_command_in(shell.path, command, &extra);
            process.envs(shell.env.iter().copied());
            process
        }
        None => shell_command_with_path(command, &extra),
    };
    #[cfg(not(unix))]
    let mut process = {
        let _ = shell;
        shell_command_with_path(command, &extra)
    };
    process
        .current_dir(workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = process
        .spawn()
        .map_err(|error| format!("コマンドを起動できません: {error}"))?;
    let mut guard = ProcessGroupGuard::new(&child, process.as_std().get_program());
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr = if merge_stderr {
        stdout.clone()
    } else {
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()))
    };
    let readers = tokio::spawn({
        let out = drain(child.stdout.take(), stdout.clone());
        let err = drain(child.stderr.take(), stderr.clone());
        async move {
            tokio::join!(out, err);
        }
    });
    let status = tokio::time::timeout(timeout, child.wait()).await;
    let text = |buffer: &std::sync::Mutex<Vec<u8>>| {
        let buffer = buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        truncate_middle(
            String::from_utf8_lossy(&buffer).trim_end(),
            MAX_COMMAND_OUTPUT_CHARS,
        )
    };
    let end = match status {
        Ok(Ok(status)) => {
            // シェルは終わった。裏で動かしたプロセスが出力を握っていても待ち続けない。
            guard.disarm();
            let _ = tokio::time::timeout(Duration::from_millis(500), readers).await;
            CommandEnd::Exited(status.code())
        }
        Ok(Err(error)) => {
            readers.abort();
            CommandEnd::WaitFailed(error.to_string())
        }
        Err(_) => {
            drop(guard);
            let _ = tokio::time::timeout(Duration::from_millis(500), readers).await;
            CommandEnd::TimedOut
        }
    };
    Ok(Captured {
        end,
        stdout: text(&stdout),
        stderr: if merge_stderr {
            String::new()
        } else {
            text(&stderr)
        },
    })
}

async fn run_command(command: &str, timeout: Duration, workspace: &Path) -> ToolResult {
    let captured = match capture_command(command, timeout, workspace, false).await {
        Ok(captured) => captured,
        Err(error) => return ToolResult::error(error),
    };
    let (heading, is_error) = match &captured.end {
        CommandEnd::Exited(Some(code)) => (format!("終了コード: {code}"), *code != 0),
        CommandEnd::Exited(None) => ("シグナルで終了しました。".to_owned(), true),
        CommandEnd::WaitFailed(error) => {
            (format!("コマンドの終了を待てませんでした: {error}"), true)
        }
        CommandEnd::TimedOut => (
            format!(
                "{} 秒以内に終了しなかったため、停止しました。",
                timeout.as_secs()
            ),
            true,
        ),
    };
    let mut content = heading;
    let Captured { stdout, stderr, .. } = captured;
    if !stdout.is_empty() {
        content.push_str("\n--- stdout ---\n");
        content.push_str(&stdout);
    }
    if !stderr.is_empty() {
        content.push_str("\n--- stderr ---\n");
        content.push_str(&stderr);
    }
    ToolResult {
        content,
        is_error,
        patch: None,
        attachments: Vec::new(),
        posts: None,
    }
}

/// CLI が動かしたコマンドの結果の文（[`run_command`] と同じ見え方。標準出力と標準エラーは、CLI が 1 つにまとめる）。
pub(crate) fn command_output(code: Option<i64>, output: &str) -> String {
    let heading = match code {
        Some(code) => format!("終了コード: {code}"),
        None => "シグナルで終了しました。".to_owned(),
    };
    let output = truncate_middle(output.trim_end(), MAX_COMMAND_OUTPUT_CHARS);
    if output.is_empty() {
        heading
    } else {
        format!("{heading}\n--- output ---\n{output}")
    }
}

pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// 長い出力の真ん中を省きます。始めと終わりのどちらにも手がかり（エラーなど）が出やすいため。
fn truncate_middle(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_owned();
    }
    let half = max / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(total - half).collect();
    format!("{head}\n[… {} 文字を省略 …]\n{tail}", total - half * 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderKind;
    use std::fs;

    /// 強く止めたプロセスが終わりきる前に戻ると、次に起動する物がポートを使えないことがある。
    #[cfg(unix)]
    #[tokio::test]
    async fn 合図を無視するグループは_強く止めて空になってから戻る() {
        use tokio::io::AsyncBufReadExt;
        let mut child = tokio::process::Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' TERM; i=0; while [ $i -lt 20 ]; do sleep 60 & i=$((i+1)); done; echo ready; wait",
            ])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = i32::try_from(child.id().unwrap()).unwrap();
        let mut guard = ProcessGroupGuard::new(&child, "/bin/sh".as_ref());
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
        guard.stop(Duration::from_millis(100));
        // 戻った直後に、間を空けずに見る。
        assert!(!signal_group(pgid, 0));
        child.wait().await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ユーザーの_path_はログインシェルが並べ替えた後も先頭になる() {
        let path = std::ffi::OsStr::new("/it's/bin:/usr/bin");
        // `/bin/sh` を使い、ユーザーのシェルの設定を読まない。
        let command = with_user_path("echo \"$PATH\"", Some(path), "sh");
        let command = with_path_suffix(&command, &[PathBuf::from("/plugin/bin")], "sh");
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &command])
            .env("PATH", "/bin")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "/it's/bin:/usr/bin:/bin:/plugin/bin"
        );
        assert_eq!(
            with_user_path("ls", Some(path), "fish"),
            "set -gx PATH '/it\\'s/bin' '/usr/bin' $PATH; ls"
        );
        assert_eq!(with_user_path("ls", Some(path), "nu"), "ls");
        assert_eq!(with_user_path("ls", None, "zsh"), "ls");
    }

    /// 作業フォルダ・追加フォルダ・偽のホームを根にする（本物のホームに触らない）。
    fn roots<'a>(
        workspace: &'a Path,
        added: &'a [PathBuf],
        home: &'a Path,
    ) -> crate::place::Roots<'a> {
        crate::place::Roots {
            workspace,
            added,
            home: Some(home),
        }
    }

    fn is_outside(prepared: &Prepared) -> bool {
        matches!(
            prepared.file,
            Some(crate::delegation::FileTarget::Outside(_))
        )
    }

    #[test]
    fn 追加フォルダの中は絶対パスで読み書きでき_追加しなければ外になる() {
        let dir = workspace();
        let home = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        fs::write(extra.path().join("note.txt"), "外のメモ\n").unwrap();
        let added = vec![check_added_folder(dir.path(), extra.path()).unwrap()];
        let note = added[0].join("note.txt");
        let read = json!({"path": note.to_string_lossy()});
        // 追加しなければ外（ふつうの外は確かめずに読む）、追加すれば中。
        let outside = prepare_in(
            "read_workspace_file",
            &read,
            roots(dir.path(), &[], home.path()),
        )
        .unwrap();
        assert!(is_outside(&outside) && outside.permission.is_none());
        let inside = prepare_in(
            "read_workspace_file",
            &read,
            roots(dir.path(), &added, home.path()),
        )
        .unwrap();
        assert!(inside.file.is_none() && inside.permission.is_none());
        let write = json!({"path": added[0].join("new.txt").to_string_lossy(), "content": "x"});
        let written = prepare_in(
            "write_workspace_file",
            &write,
            roots(dir.path(), &added, home.path()),
        )
        .unwrap();
        assert!(matches!(
            written.file,
            Some(crate::delegation::FileTarget::Root(
                crate::delegation::FileFacts {
                    root: crate::delegation::FileRoot::Added,
                    ..
                }
            ))
        ));
        assert!(is_outside(
            &prepare_in(
                "write_workspace_file",
                &write,
                roots(dir.path(), &[], home.path())
            )
            .unwrap()
        ));
        let search = json!({"pattern": "メモ", "path": added[0].to_string_lossy()});
        assert!(
            prepare_in(
                "search_workspace",
                &search,
                roots(dir.path(), &added, home.path())
            )
            .is_ok()
        );
        // ワークスペースの中・ディスクのいちばん上・無いフォルダは足せない。
        assert!(check_added_folder(dir.path(), &dir.path().join("src")).is_err());
        assert!(check_added_folder(dir.path(), Path::new("/")).is_err());
        assert!(check_added_folder(dir.path(), &extra.path().join("missing")).is_err());
    }

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("一時フォルダを作れません");
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        fs::write(dir.path().join("README.md"), "# 見出し\n本文\n").unwrap();
        fs::write(
            dir.path().join("src/main.rs"),
            "fn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/nested/lib.rs"),
            "pub fn hello() {}\npub fn world() {}\n",
        )
        .unwrap();
        dir
    }

    async fn run(name: &str, args: Value, root: &Path) -> ToolResult {
        match prepare(name, &args, root) {
            Ok(prepared) => execute(prepared, root).await,
            Err(message) => ToolResult::error(message),
        }
    }

    #[test]
    fn すべてのツールに種類がある() {
        let ollama = crate::settings::ConnectionProfile {
            id: "ollama".to_owned(),
            name: "Ollama".to_owned(),
            kind: ProviderKind::Ollama,
            base_url: String::new(),
            claude_dir: String::new(),
            color: crate::settings::ProfileColor::default(),
            remote_control: false,
            cli_mcp: false,
            server: Default::default(),
        };
        for tool in definitions(&[ollama]) {
            let name = tool["function"]["name"].as_str().unwrap();
            assert_ne!(kind_of(name), ToolKind::Other, "{name}");
            assert_eq!(tool["function"]["parameters"]["type"], "object", "{name}");
        }
        assert!(
            !definitions(&[])
                .iter()
                .any(|tool| tool["function"]["name"] == DELEGATE_TOOL)
        );
    }

    #[tokio::test]
    async fn 一覧は名前順でフォルダに印を付ける() {
        let dir = workspace();
        let result = run("list_workspace_files", json!({"path": ""}), dir.path()).await;
        assert!(!result.is_error);
        assert_eq!(result.content, "README.md\nsrc/");
    }

    #[tokio::test]
    async fn 画像と_pdf_は結果に添え_pdf_とノートブックは中身を字で返す() {
        let dir = workspace();
        let png = b"\x89PNG\r\n\x1a\nxx";
        std::fs::write(dir.path().join("shot.png"), png).unwrap();
        let image = run(
            "read_workspace_file",
            json!({"path":"shot.png"}),
            dir.path(),
        )
        .await;
        assert!(!image.is_error, "{}", image.content);
        assert!(image.content.contains("image/png"), "{}", image.content);
        assert_eq!(
            image.attachments,
            vec![crate::attachment::Attached::new(
                dir.path().join("shot.png").canonicalize().unwrap(),
                crate::attachment::Role::Image
            )]
        );

        std::fs::write(
            dir.path().join("doc.pdf"),
            crate::read_media::tests::sample_pdf(2),
        )
        .unwrap();
        let pdf = run(
            "read_workspace_file",
            json!({"path":"doc.pdf","pages":"2"}),
            dir.path(),
        )
        .await;
        assert!(!pdf.is_error, "{}", pdf.content);
        assert!(
            pdf.content.contains("--- Page 2 ---\nPage 2"),
            "{}",
            pdf.content
        );
        // 接続を決めていないときは、どの接続にも渡せる側（ページの画像）。テストでは内蔵ブラウザが無いので、
        // ページの画像を作れなかったことを書く（黙らない）。
        assert!(pdf.attachments.is_empty());
        assert!(
            pdf.content.contains("in-app browser is not ready"),
            "{}",
            pdf.content
        );
        let bad = run(
            "read_workspace_file",
            json!({"path":"doc.pdf","pages":"0"}),
            dir.path(),
        )
        .await;
        assert!(bad.is_error);

        std::fs::write(
            dir.path().join("a.ipynb"),
            r#"{"cells":[{"cell_type":"code","id":"c1","metadata":{},"execution_count":null,"outputs":[],"source":"1 + 1"}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
        )
        .unwrap();
        let notebook = run("read_workspace_file", json!({"path":"a.ipynb"}), dir.path()).await;
        assert!(!notebook.is_error, "{}", notebook.content);
        assert!(
            notebook.content.contains("### Cell 1 [code] id=c1\n1 + 1"),
            "{}",
            notebook.content
        );
        assert!(notebook.attachments.is_empty());
    }

    #[tokio::test]
    async fn ノートブックのセルは編集と同じ確認と差分で直す() {
        let dir = workspace();
        let path = dir.path().join("a.ipynb");
        std::fs::write(
            &path,
            r#"{"cells":[{"cell_type":"code","id":"c1","metadata":{},"execution_count":null,"outputs":[],"source":"1 + 1"}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
        )
        .unwrap();
        let args = json!({"path":"a.ipynb","cell_id":"c1","new_source":"2 + 2"});
        let prepared = prepare(NOTEBOOK_EDIT, &args, dir.path()).unwrap();
        assert_eq!(
            prepared.permission,
            Some(PermissionDetail::Edit {
                path: "a.ipynb".to_owned(),
                old: "1 + 1".to_owned(),
                new: "2 + 2".to_owned(),
                occurrences: 1,
            })
        );
        let result = execute(prepared, dir.path()).await;
        assert!(!result.is_error, "{}", result.content);
        assert!(result.patch.is_some());
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["cells"][0]["source"], json!(["2 + 2"]));
        assert_eq!(kind_of(NOTEBOOK_EDIT), ToolKind::Edit);
        assert_eq!(
            file_access(NOTEBOOK_EDIT),
            Some(crate::outside_reads::Access::Write)
        );
    }

    #[test]
    fn 大きな文字のファイルも_選んだ行だけを読める() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        let line = "あ".repeat(99);
        let lines = MAX_FILE_BYTES as usize / (line.len() + 1) + 10;
        std::fs::write(&path, format!("{line}\n").repeat(lines)).unwrap();
        let read = read_lines(&path, lines, 5).unwrap();
        assert_eq!(read, format!("{line}\n"));
        let read = read_lines(&path, 3, 2).unwrap();
        assert!(read.starts_with(&format!("{line}\n{line}\n[3〜4 行目")));
        // 返す字の上限で止まり、続きを読める行の番号を出す
        let read = read_lines(&path, 1, usize::MAX / 2).unwrap();
        assert!(read.contains(&format!("[1〜{} 行目", MAX_READ_CHARS / 100)));
        assert!(read_lines(&path, lines + 2, 1).is_err());
        // 改行の無い大きなファイルは途中まで。文字でない物はわけを返す
        std::fs::write(&path, "鬱".repeat(MAX_FILE_BYTES as usize / 2)).unwrap();
        let read = read_lines(&path, 1, 1).unwrap();
        assert_eq!(read.matches('鬱').count(), MAX_READ_CHARS);
        std::fs::write(&path, vec![0xff; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(read_lines(&path, 1, 1), Err(NOT_TEXT.to_owned()));
    }

    #[tokio::test]
    async fn 読み取りは行の範囲を指定できる() {
        let dir = workspace();
        let all = run(
            "read_workspace_file",
            json!({"path": "src/main.rs"}),
            dir.path(),
        )
        .await;
        assert_eq!(all.content, "fn main() {\n    println!(\"hello\");\n}\n");
        let part = run(
            "read_workspace_file",
            json!({"path": "src/main.rs", "offset": 2, "limit": 1}),
            dir.path(),
        )
        .await;
        assert!(part.content.starts_with("    println!(\"hello\");\n"));
        assert!(part.content.contains("2〜2 行目"));
        assert!(part.content.contains("全 3 行"));
        let beyond = run(
            "read_workspace_file",
            json!({"path": "src/main.rs", "offset": 9}),
            dir.path(),
        )
        .await;
        assert!(beyond.is_error);
    }

    #[tokio::test]
    async fn ワークスペースの中を指す絶対パスは読める() {
        let dir = workspace();
        let root = fs::canonicalize(dir.path()).unwrap();
        let absolute = root.join("README.md");
        let result = run(
            "read_workspace_file",
            json!({"path": absolute.to_string_lossy()}),
            dir.path(),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
    }

    /// 作業フォルダ `work`・外の `outside`（`notes.txt`・`proj/.env`）・偽のホーム `home`（`.ssh/id_ed25519`・
    /// `.zshrc`・`.claude/plugins/…`）を持つ一時フォルダ。どれも一時フォルダの中で、本物のホームには触らない。
    struct Outside {
        _temp: tempfile::TempDir,
        root: PathBuf,
        work: PathBuf,
        home: PathBuf,
    }

    impl Outside {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let work = root.join("work");
            let home = root.join("home");
            for dir in [
                work.join("src"),
                root.join("outside/proj"),
                home.join(".ssh"),
                home.join(".claude/plugins/marketplaces/market/tool/scripts"),
            ] {
                fs::create_dir_all(dir).unwrap();
            }
            fs::write(work.join("src/a.rs"), "fn a() {}\n").unwrap();
            fs::write(root.join("outside/notes.txt"), "外のメモ TOKEN\n").unwrap();
            fs::write(root.join("outside/proj/.env"), "TOKEN=secret\n").unwrap();
            fs::write(root.join("outside/proj/main.rs"), "// TOKEN\n").unwrap();
            fs::write(home.join(".ssh/id_ed25519"), "鍵").unwrap();
            fs::write(home.join(".zshrc"), "export A=1\n").unwrap();
            Self {
                _temp: temp,
                root,
                work,
                home,
            }
        }

        fn prepare(&self, name: &str, args: Value) -> Result<Prepared, String> {
            prepare_in(name, &args, roots(&self.work, &[], &self.home))
        }

        fn path(&self, relative: &str) -> String {
            self.root.join(relative).to_string_lossy().into_owned()
        }
    }

    #[test]
    fn 作業フォルダは字の形の絶対パスでも中とし_中のリンクが外を指せば外の先を持つ() {
        let temp = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        // 字の形（macOS の一時フォルダは /var の下で、たどると /private/var）を作業フォルダにする
        let work = temp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("a.txt"), "中").unwrap();
        let outside = temp.path().join("etc");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("hosts"), "外").unwrap();
        std::os::unix::fs::symlink(&outside, work.join("link")).unwrap();
        let read = |path: PathBuf| {
            prepare_in(
                READ_FILE,
                &json!({ "path": path.to_string_lossy() }),
                roots(&work, &[], home.path()),
            )
            .expect("読める")
        };
        // 字の形でも、たどった形でも、中のファイルは中
        assert!(read(work.join("a.txt")).file.is_none());
        assert!(
            read(work.canonicalize().unwrap().join("a.txt"))
                .file
                .is_none()
        );
        // 中のリンクが外を指すときは、どちらの形でも外で、たどった先を持つ（ふつうの外なので確かめは無い）
        let real_hosts = outside.canonicalize().unwrap().join("hosts");
        for path in [
            work.join("link/hosts"),
            work.canonicalize().unwrap().join("link/hosts"),
        ] {
            let prepared = read(path);
            assert_eq!(prepared.outside_file(), Some(real_hosts.as_path()));
            assert!(prepared.permission.is_none());
        }
    }

    #[test]
    fn 切れたリンクは読む側も書く側も断り_中身の誤りはパスを見る前に断る() {
        let place = Outside::new();
        std::os::unix::fs::symlink(place.root.join("missing"), place.work.join("broken")).unwrap();
        for name in [READ_FILE, WRITE_FILE] {
            assert!(
                place
                    .prepare(name, json!({ "path": "broken/x.txt", "content": "x" }))
                    .is_err(),
                "{name}"
            );
        }
        let outside = place.path("outside/notes.txt");
        let big = "x".repeat(MAX_FILE_BYTES as usize + 1);
        for (name, args) in [
            (WRITE_FILE, json!({ "path": outside, "content": big })),
            (
                EDIT_FILE,
                json!({ "path": outside, "old_string": "", "new_string": "y" }),
            ),
            (
                EDIT_FILE,
                json!({ "path": outside, "old_string": "y", "new_string": "y" }),
            ),
        ] {
            assert!(place.prepare(name, args).is_err());
        }
    }

    #[tokio::test]
    async fn 外は確かめずに読み_探せる() {
        let place = Outside::new();
        // 絶対パス・`..`・`~` のどれでも外を読める。
        for path in [
            place.path("outside/notes.txt"),
            "../outside/notes.txt".to_owned(),
            "src/../../outside/notes.txt".to_owned(),
        ] {
            let prepared = place
                .prepare(READ_FILE, json!({ "path": path }))
                .expect("読める");
            assert!(prepared.permission.is_none(), "{path}");
            assert_eq!(
                prepared.outside_file(),
                Some(place.root.join("outside/notes.txt").as_path())
            );
            let result = execute(prepared, &place.work).await;
            assert!(result.content.contains("外のメモ"), "{}", result.content);
        }
        // 外を一覧・探す・検索するのも確かめない。結果は絶対パスで、機微なファイル（`.env`）は飛ばして知らせる。
        let list = place
            .prepare(
                "list_workspace_files",
                json!({ "path": place.path("outside") }),
            )
            .unwrap();
        assert!(list.permission.is_none());
        assert!(
            execute(list, &place.work)
                .await
                .content
                .contains("notes.txt")
        );
        let find = place
            .prepare(
                "find_workspace_files",
                json!({ "pattern": "*", "path": place.path("outside") }),
            )
            .unwrap();
        assert!(find.permission.is_none());
        let found = execute(find, &place.work).await.content;
        assert!(found.contains(&place.path("outside/notes.txt")), "{found}");
        assert!(
            !found.lines().any(|line| line.ends_with(".env"))
                && found.contains("1 件はスキップしました"),
            "{found}"
        );
        let search = place
            .prepare(
                "search_workspace",
                json!({ "pattern": "TOKEN", "path": place.path("outside") }),
            )
            .unwrap();
        assert!(search.permission.is_none());
        let hits = execute(search, &place.work).await.content;
        assert!(
            hits.contains("notes.txt:1:") && hits.contains("main.rs:1:"),
            "{hits}"
        );
        assert!(!hits.contains("secret"), "{hits}");
    }

    #[test]
    fn 外の機微な場所とネットワークの場所は読むのも確かめる() {
        use crate::permission::ReadTool;
        let place = Outside::new();
        let read_outside = |prepared: &Prepared| match &prepared.permission {
            Some(PermissionDetail::ReadOutside { tool, path }) => Some((*tool, path.clone())),
            _ => None,
        };
        // ホームの下の表（鍵・シェルの設定）と、どこにあっても秘密の物（`.env`）。
        for (path, real) in [
            (
                "~/.ssh/id_ed25519".to_owned(),
                place.home.join(".ssh/id_ed25519"),
            ),
            ("~/.zshrc".to_owned(), place.home.join(".zshrc")),
            (
                place.path("outside/proj/.env"),
                place.root.join("outside/proj/.env"),
            ),
        ] {
            let prepared = place.prepare(READ_FILE, json!({ "path": path })).unwrap();
            assert_eq!(
                read_outside(&prepared),
                Some((ReadTool::Read, real.to_string_lossy().into_owned())),
                "{path}"
            );
        }
        // 機微な場所のフォルダを並べる・ホームフォルダごと探すのも確かめる。
        let list = place
            .prepare("list_workspace_files", json!({ "path": "~/.ssh" }))
            .unwrap();
        assert_eq!(
            read_outside(&list).map(|(tool, _)| tool),
            Some(ReadTool::List)
        );
        let search = place
            .prepare("search_workspace", json!({ "pattern": "x", "path": "~" }))
            .unwrap();
        assert_eq!(
            read_outside(&search).map(|(tool, _)| tool),
            Some(ReadTool::Search)
        );
        // ホームフォルダを並べるだけ（名前だけ）は確かめない。
        let home = place
            .prepare("list_workspace_files", json!({ "path": "~" }))
            .unwrap();
        assert!(home.permission.is_none());
        // ネットワークの場所は、ファイルシステムに触らずに確かめる。
        for path in [
            "\\\\fileserver\\share\\a.txt",
            "smb://fileserver/share/a.txt",
        ] {
            let prepared = place.prepare(READ_FILE, json!({ "path": path })).unwrap();
            assert_eq!(
                read_outside(&prepared),
                Some((ReadTool::Read, path.to_owned())),
                "{path}"
            );
            // 一覧には載せない（ファイルシステムを見に行くため）。
            assert!(prepared.outside_file().is_none());
        }
        // この Mac のパスでないネットワークの形には、書けない（確かめる前に断る）。
        assert!(
            place
                .prepare(
                    WRITE_FILE,
                    json!({ "path": "smb://fileserver/share/a.txt", "content": "x" })
                )
                .is_err()
        );
    }

    #[tokio::test]
    async fn 確かめのあとでもこの_mac_のパスでない場所は開けないと返す() {
        let place = Outside::new();
        let prepared = place
            .prepare(READ_FILE, json!({ "path": "smb://fileserver/share/a.txt" }))
            .unwrap();
        let result = execute(prepared, &place.work).await;
        assert!(result.is_error && result.content.contains("開けません"));
    }

    #[cfg(unix)]
    #[test]
    fn 外に書くのは書き換えの確かめを付け_外の先を持つ() {
        let place = Outside::new();
        std::os::unix::fs::symlink(place.root.join("outside"), place.work.join("link")).unwrap();
        std::os::unix::fs::symlink(
            place.root.join("outside/missing.txt"),
            place.work.join("dangling"),
        )
        .unwrap();
        // 絶対パス・`..`・中から外を指すリンク・`~` の下（マーケットプレイスのプラグインの置き場も）。
        for (path, real) in [
            (
                place.path("outside/new.txt"),
                place.root.join("outside/new.txt"),
            ),
            (
                "../outside/new.txt".to_owned(),
                place.root.join("outside/new.txt"),
            ),
            (
                "link/new.txt".to_owned(),
                place.root.join("outside/new.txt"),
            ),
            (
                "~/.claude/plugins/marketplaces/market/tool/scripts/run.sh".to_owned(),
                place
                    .home
                    .join(".claude/plugins/marketplaces/market/tool/scripts/run.sh"),
            ),
        ] {
            let prepared = place
                .prepare(WRITE_FILE, json!({ "path": path, "content": "x" }))
                .unwrap();
            assert!(
                matches!(prepared.permission, Some(PermissionDetail::Write { .. })),
                "{path}"
            );
            assert_eq!(prepared.outside_file(), Some(real.as_path()), "{path}");
        }
        // 外のファイルの編集も同じ。
        let edit = place
            .prepare(
                EDIT_FILE,
                json!({ "path": place.path("outside/notes.txt"), "old_string": "外", "new_string": "そと" }),
            )
            .unwrap();
        assert!(matches!(
            edit.permission,
            Some(PermissionDetail::Edit { .. })
        ));
        assert!(edit.outside_file().is_some());
        // 切れたリンクを通って書く先は分からないので、確かめる前に断る。
        assert!(
            place
                .prepare(WRITE_FILE, json!({ "path": "dangling", "content": "x" }))
                .is_err()
        );
        // 確かめただけでは、まだ書かない。
        assert!(!place.root.join("outside/new.txt").exists());
    }

    /// 判定を待つ間に、作業フォルダの中の `src` を外を指すリンクに入れ替えます。
    #[cfg(unix)]
    fn swap_src_for_outside_link(place: &Outside) {
        fs::rename(place.work.join("src"), place.work.join("old_src")).unwrap();
        std::os::unix::fs::symlink(place.root.join("outside"), place.work.join("src")).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn 最後の部品がリンクに替わって開けないときも置き場が変わったと返す() {
        // 照らしたあと開くまでの間に最後の部品がリンクに替わると、O_NOFOLLOW の open は ELOOP になる。
        assert_eq!(
            pinned_open_error(std::io::Error::from_raw_os_error(libc::ELOOP)),
            crate::place::MOVED
        );
        // 実際に、リンクを O_NOFOLLOW で開くと同じ文になる。
        let place = Outside::new();
        let target = place.root.join("outside").join("real.txt");
        std::fs::write(&target, "x").unwrap();
        let link = place.work.join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut options = tokio::fs::OpenOptions::new();
        options
            .write(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW);
        let error = options.open(&link).await.unwrap_err();
        assert_eq!(pinned_open_error(error), crate::place::MOVED);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
        // ほかの失敗は、そのままの文。
        let other = pinned_open_error(std::io::Error::from_raw_os_error(libc::EACCES));
        assert_ne!(other, crate::place::MOVED);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn 判定のあとに途中のフォルダをリンクに替えると書かずに断る() {
        // 新しいファイルを書く。
        let place = Outside::new();
        let write = place
            .prepare(WRITE_FILE, json!({ "path": "src/new.txt", "content": "x" }))
            .unwrap();
        swap_src_for_outside_link(&place);
        let result = execute(write, &place.work).await;
        assert!(result.is_error && result.content.contains("場所が変わりました"));
        assert!(!place.root.join("outside/new.txt").exists());

        // 中のファイルを編集する（外に同じ名前・同じ中身のファイルを置いても書かない）。
        let place = Outside::new();
        let edit = place
            .prepare(
                EDIT_FILE,
                json!({ "path": "src/a.rs", "old_string": "a", "new_string": "b" }),
            )
            .unwrap();
        fs::write(place.root.join("outside/a.rs"), "fn a() {}\n").unwrap();
        swap_src_for_outside_link(&place);
        let result = execute(edit, &place.work).await;
        assert!(result.is_error && result.content.contains("場所が変わりました"));
        assert_eq!(
            fs::read_to_string(place.root.join("outside/a.rs")).unwrap(),
            "fn a() {}\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn 中のリンクが中のファイルを指すなら_その先に書ける() {
        let place = Outside::new();
        std::os::unix::fs::symlink(place.work.join("src/a.rs"), place.work.join("alias.rs"))
            .unwrap();
        let edit = place
            .prepare(
                EDIT_FILE,
                json!({ "path": "alias.rs", "old_string": "a()", "new_string": "b()" }),
            )
            .unwrap();
        let result = execute(edit, &place.work).await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            fs::read_to_string(place.work.join("src/a.rs")).unwrap(),
            "fn b() {}\n"
        );
        // リンクはリンクのまま。
        assert!(
            fs::symlink_metadata(place.work.join("alias.rs"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[tokio::test]
    async fn 書き込みは無いフォルダも作り確認の中身を持つ() {
        let dir = workspace();
        let args = json!({"path": "docs/guide/intro.md", "content": "一行目\n二行目\n"});
        let prepared = prepare("write_workspace_file", &args, dir.path()).unwrap();
        match prepared.permission.as_ref().unwrap() {
            PermissionDetail::Write {
                path,
                content,
                overwrites,
            } => {
                assert_eq!(path, "docs/guide/intro.md");
                assert_eq!(content, "一行目\n二行目\n");
                assert!(!overwrites);
            }
            other => panic!("書き込みの確認ではありません: {other:?}"),
        }
        // 確かめただけでは、まだ書かない。
        assert!(!dir.path().join("docs").exists());
        let result = execute(prepared, dir.path()).await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            fs::read_to_string(dir.path().join("docs/guide/intro.md")).unwrap(),
            "一行目\n二行目\n"
        );

        let again = prepare("write_workspace_file", &args, dir.path()).unwrap();
        assert!(matches!(
            again.permission,
            Some(PermissionDetail::Write {
                overwrites: true,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn 書き込みはフォルダを断る() {
        let dir = workspace();
        for path in ["src", "", "."] {
            let result = run(
                "write_workspace_file",
                json!({"path": path, "content": "x"}),
                dir.path(),
            )
            .await;
            assert!(result.is_error, "{path}");
        }
    }

    #[tokio::test]
    async fn 編集は一致した一か所だけを置き換える() {
        let dir = workspace();
        let result = run(
            "edit_workspace_file",
            json!({"path": "src/main.rs", "old_string": "\"hello\"", "new_string": "\"こんにちは\""}),
            dir.path(),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            fs::read_to_string(dir.path().join("src/main.rs")).unwrap(),
            "fn main() {\n    println!(\"こんにちは\");\n}\n"
        );
    }

    #[tokio::test]
    async fn 編集は見つからないときと複数あるときに断る() {
        let dir = workspace();
        let missing = run(
            "edit_workspace_file",
            json!({"path": "src/main.rs", "old_string": "nothing", "new_string": "x"}),
            dir.path(),
        )
        .await;
        assert!(missing.is_error);
        let many = run(
            "edit_workspace_file",
            json!({"path": "src/nested/lib.rs", "old_string": "pub fn", "new_string": "fn"}),
            dir.path(),
        )
        .await;
        assert!(many.is_error);
        assert!(many.content.contains("2 か所"));
        let all = run(
            "edit_workspace_file",
            json!({"path": "src/nested/lib.rs", "old_string": "pub fn", "new_string": "fn", "replace_all": true}),
            dir.path(),
        )
        .await;
        assert!(!all.is_error);
        assert_eq!(
            fs::read_to_string(dir.path().join("src/nested/lib.rs")).unwrap(),
            "fn hello() {}\nfn world() {}\n"
        );
    }

    #[tokio::test]
    async fn 確認のあとに変わったファイルは書き換えない() {
        let dir = workspace();
        let edit = prepare(
            "edit_workspace_file",
            &json!({"path": "README.md", "old_string": "本文", "new_string": "新しい本文"}),
            dir.path(),
        )
        .unwrap();
        let write = prepare(
            "write_workspace_file",
            &json!({"path": "README.md", "content": "全部書き換え"}),
            dir.path(),
        )
        .unwrap();
        fs::write(
            dir.path().join("README.md"),
            "# 見出し\n本文\n人が足した行\n",
        )
        .unwrap();
        assert!(execute(edit, dir.path()).await.is_error);
        assert!(execute(write, dir.path()).await.is_error);
        assert_eq!(
            fs::read_to_string(dir.path().join("README.md")).unwrap(),
            "# 見出し\n本文\n人が足した行\n"
        );
    }

    #[tokio::test]
    async fn ファイルを探すときはパターンと無視の設定に従う() {
        let dir = workspace();
        fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("target/built.rs"), "").unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/config.rs"), "").unwrap();

        let by_name = run(
            "find_workspace_files",
            json!({"pattern": "*.rs"}),
            dir.path(),
        )
        .await;
        assert_eq!(by_name.content, "src/main.rs\nsrc/nested/lib.rs");
        let by_path = run(
            "find_workspace_files",
            json!({"pattern": "src/*.rs"}),
            dir.path(),
        )
        .await;
        assert_eq!(by_path.content, "src/main.rs");
        let deep = run(
            "find_workspace_files",
            json!({"pattern": "src/**/*.rs"}),
            dir.path(),
        )
        .await;
        assert_eq!(deep.content, "src/main.rs\nsrc/nested/lib.rs");
        let scoped = run(
            "find_workspace_files",
            json!({"pattern": "*.rs", "path": "src/nested"}),
            dir.path(),
        )
        .await;
        assert_eq!(scoped.content, "src/nested/lib.rs");
        let none = run(
            "find_workspace_files",
            json!({"pattern": "*.py"}),
            dir.path(),
        )
        .await;
        assert!(!none.is_error);
        assert_eq!(none.content, "一致するファイルはありません。");
    }

    #[tokio::test]
    async fn 検索は行番号を付けて返す() {
        let dir = workspace();
        let result = run(
            "search_workspace",
            json!({"pattern": r"fn \w+\("}),
            dir.path(),
        )
        .await;
        assert_eq!(
            result.content,
            "src/main.rs:1: fn main() {\nsrc/nested/lib.rs:1: pub fn hello() {}\nsrc/nested/lib.rs:2: pub fn world() {}"
        );
        let filtered = run(
            "search_workspace",
            json!({"pattern": "HELLO", "case_insensitive": true, "glob": "lib.rs"}),
            dir.path(),
        )
        .await;
        assert_eq!(filtered.content, "src/nested/lib.rs:1: pub fn hello() {}");
        let invalid = run("search_workspace", json!({"pattern": "("}), dir.path()).await;
        assert!(invalid.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn コマンドはワークスペースで動き終了コードと出力を返す() {
        let dir = workspace();
        let ok = run(
            "run_command",
            json!({"command": "ls src && echo 警告 1>&2"}),
            dir.path(),
        )
        .await;
        assert!(!ok.is_error, "{}", ok.content);
        assert!(ok.content.starts_with("終了コード: 0"));
        assert!(ok.content.contains("--- stdout ---\nmain.rs\nnested"));
        assert!(ok.content.contains("--- stderr ---\n警告"));
        let failed = run("run_command", json!({"command": "exit 3"}), dir.path()).await;
        assert!(failed.is_error);
        assert_eq!(failed.content, "終了コード: 3");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn コマンドは時間切れで子プロセスごと止める() {
        let dir = workspace();
        let started = Instant::now();
        let result = run(
            "run_command",
            json!({"command": "echo 始め; sleep 30; echo 終わり", "timeout_seconds": 1}),
            dir.path(),
        )
        .await;
        assert!(result.is_error);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(result.content.contains("1 秒以内に終了しなかった"));
        assert!(result.content.contains("始め"));
        assert!(!result.content.contains("終わり"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn コマンドは裏で動かしたプロセスを待ち続けない() {
        let dir = workspace();
        let started = Instant::now();
        let result = run(
            "run_command",
            json!({"command": "sleep 30 & echo 済み"}),
            dir.path(),
        )
        .await;
        assert!(!result.is_error, "{}", result.content);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(result.content.contains("済み"));
    }

    #[test]
    fn コマンドの確認は時間の上限を丸める() {
        let dir = workspace();
        let prepared = prepare(
            "run_command",
            &json!({"command": "cargo test", "timeout_seconds": 99999}),
            dir.path(),
        )
        .unwrap();
        assert!(matches!(
            prepared.permission,
            Some(PermissionDetail::Command {
                timeout_secs: 600,
                ..
            })
        ));
        assert!(prepare("run_command", &json!({"command": "  "}), dir.path()).is_err());
        assert!(prepare("unknown_tool", &json!({}), dir.path()).is_err());
    }

    #[test]
    fn 長い出力は真ん中を省く() {
        let text: String = "あ".repeat(50) + &"い".repeat(50);
        let cut = truncate_middle(&text, 20);
        assert!(cut.starts_with(&"あ".repeat(10)));
        assert!(cut.ends_with(&"い".repeat(10)));
        assert!(cut.contains("80 文字を省略"));
        assert_eq!(truncate_middle("短い", 20), "短い");
        assert_eq!(truncate_chars("abcdef", 4), "abc…");
    }

    #[test]
    fn ツールの入力は_tanacode_と同じ形で見せる() {
        assert_eq!(
            input_detail(
                "run_command",
                &json!({"description": " 試す ", "command": "cargo test\n--all"})
            ),
            "# 試す\ncargo test\n--all"
        );
        assert_eq!(input_detail("run_command", &json!({"command": "ls"})), "ls");
        assert_eq!(
            input_detail(
                DELEGATE_TOOL,
                &json!({"connectionId": "c", "model": "m", "task": "直して"})
            ),
            "直して"
        );
        // ファイルを書くツールは差分で見せる
        assert_eq!(
            input_detail(EDIT_FILE, &json!({"path": "a.rs", "old": "x", "new": "y"})),
            ""
        );
        assert_eq!(
            input_detail(READ_FILE, &json!({"path": "a.rs"})),
            "{\n  \"path\": \"a.rs\"\n}"
        );
        assert_eq!(input_detail("memo_list", &json!({})), "");
        // ワークフローは、スクリプトが字ならそのまま（tanacode の Workflow と同じ）。字でなければ JSON
        assert_eq!(
            input_detail(
                crate::workflow::RUN_TOOL,
                &json!({"script": "export const meta = {}\nawait agent('x')"})
            ),
            "export const meta = {}\nawait agent('x')"
        );
        assert_eq!(
            input_detail(crate::workflow::RUN_TOOL, &json!({"name": "review"})),
            "{\n  \"name\": \"review\"\n}"
        );
        // 見せ方は切らない（切るのは描く側）
        let long = input_detail("search_workspace", &json!({"pattern": "x".repeat(5_000)}));
        assert!(long.contains(&"x".repeat(5_000)));
    }

    #[test]
    fn 行に持たせた引数の字から入力を見せる() {
        assert_eq!(
            input_detail_of("run_command", r#"{"description":"試す","command":"ls"}"#),
            "# 試す\nls"
        );
        assert_eq!(input_detail_of(EDIT_FILE, r#"{"path":"a.rs"}"#), "");
        // JSON として読めない字はそのまま（書くツールは見せない）
        assert_eq!(input_detail_of("web_search", "猫"), "猫");
        assert_eq!(input_detail_of(WRITE_FILE, "壊れた"), "");
    }

    #[test]
    fn 見せ方が空になる行と書くツールは引数を持たない() {
        let kept = |name: &str, args: Value| KeptArguments::of(name, &args);
        // ファイルを書く・直すツールは、大きな中身を書いても行に持たない
        let content = "x".repeat(100_000);
        assert_eq!(
            kept(WRITE_FILE, json!({ "path": "a.txt", "content": content })),
            KeptArguments::default()
        );
        assert_eq!(
            kept(
                EDIT_FILE,
                json!({ "path": "a.txt", "old": content, "new": "y" })
            ),
            KeptArguments::default()
        );
        // 見せ方が空になる行（[]・{ }・コマンドの無いコマンド・頼む中身の無い委譲）も持たない（山形を出さない）
        for (name, args) in [
            ("search_workspace", json!([])),
            ("search_workspace", json!({})),
            ("run_command", json!({ "description": " " })),
            (DELEGATE_TOOL, json!({ "connectionId": "c", "model": "m" })),
        ] {
            assert_eq!(
                kept(name, args.clone()),
                KeptArguments::default(),
                "{name} {args}"
            );
        }
        assert_eq!(
            kept("run_command", json!({ "command": "ls" })),
            KeptArguments {
                text: r#"{"command":"ls"}"#.to_owned(),
                omitted: 0
            }
        );
    }

    #[test]
    fn 長い引数は上限で切り_切った字の数を持つ() {
        let command = "y".repeat(10_000);
        let kept = KeptArguments::of("run_command", &json!({ "command": command }));
        assert!(kept.text.chars().count() <= MAX_KEPT_ARGUMENT_CHARS);
        // 字の値で切るので JSON のまま読め、見せ方を作れる
        assert_eq!(
            input_detail_of("run_command", &kept.text),
            "y".repeat(MAX_INPUT_CHARS)
        );
        assert_eq!(kept.omitted, 10_000 - MAX_INPUT_CHARS);
        // 短い値がたくさんあっても、JSON を壊さずに後ろの項目から外して上限に収める（外した値の字を数える）
        let many: serde_json::Map<String, Value> = (0..2_000)
            .map(|n| (format!("k{n:04}"), json!("v")))
            .collect();
        let kept = KeptArguments::of("search_workspace", &Value::Object(many));
        assert!(kept.text.chars().count() <= MAX_KEPT_ARGUMENT_CHARS);
        let left = serde_json::from_str::<Value>(&kept.text).unwrap();
        let left = left.as_object().unwrap().len();
        assert!(left > 0 && left < 2_000);
        assert_eq!(kept.omitted, 2_000 - left);
    }

    #[test]
    fn 字の値を切っても上限を超えるときは_値を短くして_json_を壊さずに収める() {
        // コマンド 3,000 字と説明 500 字: 3,000 字で切っても全体が上限を超えるので、値を短くする
        let args =
            json!({ "command": "c".repeat(MAX_INPUT_CHARS), "description": "d".repeat(500) });
        let kept = KeptArguments::of("run_command", &args);
        assert!(kept.text.chars().count() <= MAX_KEPT_ARGUMENT_CHARS);
        let back: Value = serde_json::from_str(&kept.text).expect("JSON のまま");
        let command = back["command"].as_str().unwrap().chars().count();
        let description = back["description"].as_str().unwrap().chars().count();
        // 切った数は、字の値のもとの字の数の差
        assert_eq!(
            kept.omitted,
            (MAX_INPUT_CHARS - command) + (500 - description)
        );
        assert!(command > 0);
        // 見せ方は、生の JSON でなく、コマンドの形で出る
        assert!(input_detail_of("run_command", &kept.text).starts_with("# d"));
    }

    #[test]
    fn 切った数は_エスケープの字でなく_もとの字の数で数える() {
        // 引用符と改行は JSON では 2 字になるが、切った数はもとの字で数える
        let command = "\"\n".repeat(5_000);
        let kept = KeptArguments::of("run_command", &json!({ "command": command }));
        assert!(kept.text.chars().count() <= MAX_KEPT_ARGUMENT_CHARS);
        let back: Value = serde_json::from_str(&kept.text).unwrap();
        let left = back["command"].as_str().unwrap().chars().count();
        assert_eq!(kept.omitted, 10_000 - left);
        assert!(left > 0);
    }

    #[test]
    fn 前の版で保存した引数も壊れずに今の決めで読む() {
        // 書くツールの引数は捨てる
        assert_eq!(
            KeptArguments::restored(WRITE_FILE, r#"{"path":"a","content":"x"}"#, 0),
            KeptArguments::default()
        );
        // 切らずに保存した長い引数は、読むときに切る
        let long = json!({ "command": "z".repeat(5_000) }).to_string();
        let kept = KeptArguments::restored("run_command", &long, 0);
        assert!(kept.text.chars().count() <= MAX_KEPT_ARGUMENT_CHARS);
        assert_eq!(kept.omitted, 5_000 - MAX_INPUT_CHARS);
        // 前に切った数は足す。読めない字は、そのまま（上限まで）
        assert_eq!(
            KeptArguments::restored("run_command", r#"{"command":"ls"}"#, 7).omitted,
            7
        );
        assert_eq!(
            KeptArguments::restored("web_search", "猫", 0),
            KeptArguments {
                text: "猫".to_owned(),
                omitted: 0
            }
        );
        assert_eq!(
            KeptArguments::restored("run_command", "", 3),
            KeptArguments::default()
        );
    }

    #[test]
    fn 画面に出す字は上限で切り_省いた字の数を返す() {
        assert_eq!(clip_shown("abc", 5), ("abc", 0));
        assert_eq!(clip_shown("abc", 3), ("abc", 0));
        assert_eq!(clip_shown("あいうえお", 2), ("あい", 3));
        assert_eq!(clip_shown("", 0), ("", 0));
    }

    #[test]
    fn ファイルを読み書きするツールだけが扱ったファイルを持つ() {
        let long = format!("{}/a.rs", "d".repeat(200));
        // 画面の一行（120 字で切る）と違い、長いパスも切らない
        assert_eq!(
            file_of(
                "edit_workspace_file",
                &json!({ "path": format!(" {long} ") })
            ),
            Some(long)
        );
        assert_eq!(
            file_of("read_workspace_file", &json!({"path": "/tmp/a.txt"})),
            Some("/tmp/a.txt".to_owned())
        );
        assert_eq!(
            file_of("write_workspace_file", &json!({"path": "b.txt"})),
            Some("b.txt".to_owned())
        );
        assert_eq!(file_of("read_workspace_file", &json!({"path": "  "})), None);
        assert_eq!(
            file_of("list_workspace_files", &json!({"path": "src"})),
            None
        );
        assert_eq!(file_of("run_command", &json!({"command": "ls"})), None);
    }

    #[test]
    fn 名前で探す形は_書いてあるフォルダまで下りた所を場所とみなす() {
        for (path, pattern, base) in [
            ("", "**/*.rs", ""),
            ("src", "*.rs", "src"),
            ("", "/etc/*", "/etc"),
            ("src", "../../x/*", "src/../../x"),
            ("", "a/b.txt", "a"),
            ("src", "~/x/*", "~/x"),
            ("", "/*", "/"),
        ] {
            assert_eq!(walk_base(path, pattern).as_deref(), Ok(base), "{pattern}");
        }
        // 記号のあとの `..` は、どこへ出るか決められない。
        assert!(walk_base("", "a/*/../../b").is_err());
    }

    #[test]
    fn cli_の組み込みの操作は_このアプリの決まりで直せなくても場所と中身を確かめる() {
        let base = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(base.path()).unwrap();
        let (work, outside) = (base.join("work"), base.join("outside"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(work.join("a.txt"), "one\n").unwrap();
        let roots = crate::place::Roots {
            workspace: &work,
            added: &[],
            home: None,
        };
        let detail = |name: &str, args: Value| {
            prepare_builtin(name, &args, roots).map(|prepared| prepared.permission)
        };
        // 直す文が見つからない編集も、頼まれた前後の文を見せる形になる。
        assert!(matches!(
            detail(EDIT_FILE, json!({"path": "a.txt", "old_string": "zzz", "new_string": "yyy"})),
            Ok(Some(PermissionDetail::Edit { path, old, new, .. }))
                if path == "a.txt" && old == "zzz" && new == "yyy"
        ));
        // 外のフォルダを探すのは、いつも確かめる。中は確かめない。
        let pattern = format!("{}/*", outside.display());
        assert!(matches!(
            detail("find_workspace_files", json!({"pattern": pattern})),
            Ok(Some(PermissionDetail::ReadOutside { .. }))
        ));
        assert!(matches!(
            detail("search_workspace", json!({"path": outside, "pattern": "("})),
            Ok(Some(PermissionDetail::ReadOutside { .. }))
        ));
        assert!(matches!(
            detail("find_workspace_files", json!({"pattern": "**/*.txt"})),
            Ok(None)
        ));
    }

    #[test]
    fn 画面の一行はツールの対象を出す() {
        assert_eq!(
            summarize("read_workspace_file", &json!({"path": "src/a.rs"})),
            "src/a.rs"
        );
        assert_eq!(summarize("list_workspace_files", &json!({"path": ""})), ".");
        assert_eq!(
            summarize("run_command", &json!({"command": "cargo test\n--all"})),
            "cargo test"
        );
        assert_eq!(
            summarize(
                "run_command",
                &json!({"command": "cargo test", "description": "テストを流す"})
            ),
            "テストを流す"
        );
    }
}
