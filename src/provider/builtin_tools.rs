//! CLI で動く接続（Claude Code・Codex）の、組み込みの読み書き・コマンドのツール。
//!
//! 自前の読み書きを持つモデルには、本来の物を使わせます（選ぶ設定は無い）。役目の重なるこのアプリのツールは渡しません。
//! ツールを動かすのは CLI で、このアプリは**動かす前に**確認を通します。ここは、そのための読み替えだけを受け持ちます。
//!
//! - [`Offer::of`]: ツールの一覧を、組み込みに任せる物と、これまでどおり MCP で渡す物に分ける。人格の定義などで一覧に
//!   無いツールは、組み込みも使わせない。
//! - [`claude_call`]・[`codex_command`]・[`codex_changes`]: 組み込みの呼び出しを、このアプリのツールの名前と引数に
//!   読み替える。確認・画面の行・会話の写し（ほかの接続へ引き継ぐ）は、どの接続でも同じ名前で扱う。
//! - 名前の直し（[`renamed`]）: このアプリの説明の文にあるツールの名前を、モデルに見えている名前に直す。
//!
//! 組み込みに無い役目（裏で動かす・画像や PDF を見る）は、名前を変えた口（[`BACKGROUND_COMMAND`]・[`VIEW_MEDIA`]）で渡し、
//! 呼ばれたら元のツールに戻します（[`plain`]）。

use crate::{
    read_media::NOTEBOOK_EDIT,
    runtime::ToolCall,
    tools::{READ_FILE, RUN_COMMAND, WRITE_TOOLS},
};
use serde_json::{Value, json};
use std::path::Path;

const LIST: &str = "list_workspace_files";
const FIND: &str = "find_workspace_files";
const SEARCH: &str = "search_workspace";
const WRITE: &str = "write_workspace_file";
const EDIT: &str = "edit_workspace_file";

/// Claude Code の組み込みのツールと、同じ役目のこのアプリのツール。
const CLAUDE: [(&str, &str); 7] = [
    ("Read", READ_FILE),
    ("Write", WRITE),
    ("Edit", EDIT),
    ("NotebookEdit", NOTEBOOK_EDIT),
    ("Glob", FIND),
    ("Grep", SEARCH),
    ("Bash", RUN_COMMAND),
];
/// Codex のコマンドのツールの名前（モデルに見えている物）。
const CODEX_SHELL: &str = "exec_command";
/// Codex のファイルを直すツールの名前。
const CODEX_PATCH: &str = "apply_patch";

/// `run_command` の `run_in_background` だけを渡す口の名前。CLI の組み込みの裏の実行は、画面の裏の作業の一覧に出せず、
/// 終わったときに起こせないので、これまでどおりこのアプリが動かす。
pub(super) const BACKGROUND_COMMAND: &str = "run_background_command";
/// `read_workspace_file` で画像・PDF・ノートブックを見る口の名前（Codex。組み込みの画像を見るツールは、確認を通せないので
/// 切ってある）。
pub(super) const VIEW_MEDIA: &str = "view_media_file";

/// どの CLI に渡すか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cli {
    Claude,
    Codex,
}

/// CLI に使わせる組み込みのツールと、MCP で渡すツール。
pub(super) struct Offer {
    /// 使わせる組み込みのツールの名前（空なら、組み込みは使わせず、`tools` は元の一覧のまま）。
    pub builtin: Vec<&'static str>,
    /// MCP で渡すツールの定義。
    pub tools: Vec<Value>,
}

fn name_of(definition: &Value) -> &str {
    definition["function"]["name"].as_str().unwrap_or_default()
}

impl Offer {
    /// 組み込みを使わせず、このアプリのツールを全部渡す形。
    pub(super) fn all(definitions: &[Value]) -> Self {
        Self {
            builtin: Vec::new(),
            tools: definitions.to_vec(),
        }
    }

    pub(super) fn of(cli: Cli, definitions: &[Value]) -> Self {
        let has = |name: &str| definitions.iter().any(|it| name_of(it) == name);
        let builtin: Vec<&'static str> = match cli {
            Cli::Claude => CLAUDE
                .into_iter()
                .filter(|(_, ours)| has(ours))
                .map(|(name, _)| name)
                .collect(),
            // Codex は読むのも探すのもコマンドで行う。コマンドを使えないエージェントには、組み込みを使わせない。
            Cli::Codex if has(RUN_COMMAND) => vec![CODEX_SHELL, CODEX_PATCH],
            Cli::Codex => Vec::new(),
        };
        if builtin.is_empty() {
            return Self::all(definitions);
        }
        let dropped = |name: &str| match cli {
            // 並べるツールは Claude Code に無く、`Glob` か `ls` で足りる。どちらも使えないときだけ渡す。
            Cli::Claude if name == LIST => has(FIND) || has(RUN_COMMAND),
            Cli::Claude => CLAUDE.iter().any(|(_, ours)| *ours == name),
            Cli::Codex => {
                // ノートブックのセルを直すツールは、Codex には無い。
                [LIST, FIND, SEARCH, READ_FILE, RUN_COMMAND].contains(&name)
                    || (WRITE_TOOLS.contains(&name) && name != NOTEBOOK_EDIT)
            }
        };
        let mut tools: Vec<Value> = definitions
            .iter()
            .filter(|definition| !dropped(name_of(definition)))
            .map(|definition| {
                let mut definition = definition.clone();
                rename_descriptions(cli, &mut definition);
                definition
            })
            .collect();
        if has(RUN_COMMAND) && has(crate::background::OUTPUT_TOOL) {
            tools.push(background_definition(cli));
        }
        if cli == Cli::Codex && has(READ_FILE) {
            tools.push(view_definition());
        }
        Self { builtin, tools }
    }
}

fn background_definition(cli: Cli) -> Value {
    json!({"type": "function", "function": {
        "name": BACKGROUND_COMMAND,
        "description": renamed(cli, &format!(
            "{} The command runs in the workspace root and must be non-interactive. May require user approval.",
            crate::background::RUN_IN_BACKGROUND
        )),
        "parameters": {"type": "object", "properties": {
            "command": {"type": "string", "description": "Shell command line."},
            "description": {"type": "string", "description": "Short explanation of what the command does, shown to the user. Optional."},
        }, "required": ["command"]},
    }})
}

fn view_definition() -> Value {
    json!({"type": "function", "function": {
        "name": VIEW_MEDIA,
        "description": "Look at a file that a shell command cannot show you: an image (PNG, JPEG, GIF, WebP) is attached as an image, a PDF returns the text of each page with the pages attached (up to 20 pages per call; use pages to choose them), and a Jupyter notebook (.ipynb) returns its cells with their outputs. Read-only. Read text files with a shell command instead.",
        "parameters": {"type": "object", "properties": {
            "path": {"type": "string", "description": "File path relative to the workspace root, or an absolute path."},
            "offset": {"type": "integer", "description": "1-based cell number to start from (notebooks). Optional."},
            "pages": {"type": "string", "description": "PDF pages to read, such as \"3\", \"1-5\" or \"10-\" (1-based). Optional; defaults to the first pages."},
        }, "required": ["path"]},
    }})
}

/// 名前を変えて渡した口の呼び出しを、元のツールの呼び出しに戻します。ほかはそのまま。
pub(super) fn plain(mut call: ToolCall) -> ToolCall {
    match call.name.as_str() {
        BACKGROUND_COMMAND => {
            call.name = RUN_COMMAND.to_owned();
            if let Some(arguments) = call.arguments.as_object_mut() {
                arguments.insert("run_in_background".to_owned(), json!(true));
            }
        }
        VIEW_MEDIA => call.name = READ_FILE.to_owned(),
        _ => {}
    }
    call
}

/// `text` にあるこのアプリのツールの名前を、モデルに見えている名前に直します。
pub(super) fn renamed(cli: Cli, text: &str) -> String {
    let mut out = text.to_owned();
    for phrase in [
        "run_command and run_in_background",
        "run_command with run_in_background",
    ] {
        out = out.replace(phrase, BACKGROUND_COMMAND);
    }
    let names: [(&str, &str); 8] = match cli {
        Cli::Claude => [
            (READ_FILE, "Read"),
            (WRITE, "Write"),
            (EDIT, "Edit"),
            (NOTEBOOK_EDIT, "NotebookEdit"),
            (FIND, "Glob"),
            (LIST, "Glob"),
            (SEARCH, "Grep"),
            (RUN_COMMAND, "Bash"),
        ],
        Cli::Codex => [
            (READ_FILE, VIEW_MEDIA),
            (WRITE, CODEX_PATCH),
            (EDIT, CODEX_PATCH),
            (NOTEBOOK_EDIT, NOTEBOOK_EDIT),
            (FIND, CODEX_SHELL),
            (LIST, CODEX_SHELL),
            (SEARCH, CODEX_SHELL),
            (RUN_COMMAND, CODEX_SHELL),
        ],
    };
    for (ours, theirs) in names {
        out = out.replace(ours, theirs);
    }
    out
}

fn rename_descriptions(cli: Cli, value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                match value {
                    Value::String(text) if key == "description" => *text = renamed(cli, text),
                    value => rename_descriptions(cli, value),
                }
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rename_descriptions(cli, item)),
        _ => {}
    }
}

/// 画面と会話に出すパス。作業フォルダの中なら相対パスにする（このアプリのツールと同じ見え方）。
pub(super) fn shown_path(path: &str, workspace: &Path) -> String {
    let real = std::fs::canonicalize(workspace).ok();
    let inside = std::iter::once(workspace)
        .chain(real.as_deref())
        .find_map(|root| Path::new(path).strip_prefix(root).ok())
        .filter(|inside| !inside.as_os_str().is_empty());
    match inside {
        Some(inside) => inside.to_string_lossy().into_owned(),
        None => path.to_owned(),
    }
}

/// CLI の今の場所（`cwd`）からの相対パスを、作業フォルダから指せる形にします。
fn from_cwd(path: &str, cwd: Option<&Path>, workspace: &Path) -> String {
    let relative = !path.is_empty() && !path.starts_with(['/', '~']);
    match cwd.filter(|cwd| relative && !same_folder(cwd, workspace)) {
        Some(cwd) => shown_path(&cwd.join(path).to_string_lossy(), workspace),
        None => shown_path(path, workspace),
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).is_ok_and(|a| std::fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// 作業フォルダでない所で動かすコマンド。どこで動くかが、確認のカードにも 1 段目の表にも見える形にする。
pub(super) fn command_at(command: &str, cwd: Option<&Path>, workspace: &Path) -> String {
    match cwd.filter(|cwd| !same_folder(cwd, workspace)) {
        Some(cwd) => format!(
            "cd {} && {command}",
            super::cli::shell_quote(&cwd.to_string_lossy())
        ),
        None => command.to_owned(),
    }
}

/// 値のある欄だけを持つ引数。
fn arguments<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(
        fields
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    )
}

/// Claude Code の組み込みのツールの呼び出しを読み替えます。組み込みでなければ `None`。
pub(super) fn claude_call(
    (id, name, input): (&str, &str, &Value),
    cwd: Option<&Path>,
    workspace: &Path,
) -> Option<ToolCall> {
    let (_, ours) = CLAUDE.into_iter().find(|(known, _)| *known == name)?;
    let path = |key: &str| match input[key].as_str() {
        Some(path) => json!(from_cwd(path, cwd, workspace)),
        // 探すツールの場所を省くと、CLI の今の場所から探す。
        None => cwd
            .filter(|cwd| !same_folder(cwd, workspace))
            .map_or(Value::Null, |cwd| {
                json!(shown_path(&cwd.to_string_lossy(), workspace))
            }),
    };
    let copy = |key: &str| input[key].clone();
    let arguments = match ours {
        READ_FILE => arguments([
            ("path", path("file_path")),
            ("offset", copy("offset")),
            ("limit", copy("limit")),
            ("pages", copy("pages")),
        ]),
        WRITE => arguments([("path", path("file_path")), ("content", copy("content"))]),
        EDIT => arguments([
            ("path", path("file_path")),
            ("old_string", copy("old_string")),
            ("new_string", copy("new_string")),
            (
                "replace_all",
                match input["replace_all"].as_bool() {
                    Some(true) => json!(true),
                    _ => Value::Null,
                },
            ),
        ]),
        NOTEBOOK_EDIT => arguments([
            ("path", path("notebook_path")),
            ("cell_id", copy("cell_id")),
            ("cell_type", copy("cell_type")),
            ("edit_mode", copy("edit_mode")),
            ("new_source", copy("new_source")),
        ]),
        FIND => arguments([("pattern", copy("pattern")), ("path", path("path"))]),
        SEARCH => arguments([
            ("pattern", copy("pattern")),
            ("path", path("path")),
            ("glob", copy("glob")),
            ("case_insensitive", copy("-i")),
        ]),
        _ => arguments([
            (
                "command",
                json!(command_at(
                    input["command"].as_str().unwrap_or_default(),
                    cwd,
                    workspace
                )),
            ),
            ("description", copy("description")),
            (
                "timeout_seconds",
                input["timeout"]
                    .as_u64()
                    .map_or(Value::Null, |ms| json!(ms.div_ceil(1000))),
            ),
            ("run_in_background", copy("run_in_background")),
        ]),
    };
    Some(ToolCall {
        id: id.to_owned(),
        name: ours.to_owned(),
        arguments,
        metadata: None,
    })
}

/// Claude Code の組み込みのツールの結果（PostToolUse の `tool_response`）を、画面の行に出す文にします。
pub(super) fn claude_output(response: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().trim_end().to_owned();
    if let Some(output) = response.as_str() {
        return output.to_owned();
    }
    // Bash。
    if response["stdout"].is_string() || response["stderr"].is_string() {
        let parts = [text(&response["stdout"]), text(&response["stderr"])];
        let parts: Vec<String> = parts.into_iter().filter(|it| !it.is_empty()).collect();
        return parts.join("\n");
    }
    // Read。
    if let Some(content) = response["file"]["content"].as_str() {
        return content.to_owned();
    }
    // Grep（中身を出す形）と、Grep・Glob（名前だけの形）。
    if let Some(content) = response["content"].as_str()
        && response["filePath"].is_null()
    {
        return content.to_owned();
    }
    response["filenames"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Codex がコマンドを動かすときの、シェルとオプションの前置き。
const SHELLS: [&str; 6] = [
    "/bin/zsh",
    "/bin/bash",
    "/bin/sh",
    "/usr/bin/zsh",
    "/usr/bin/bash",
    "/usr/bin/sh",
];

/// Codex のコマンドの確認（`item/commandExecution/requestApproval`）を読み替えます。`command` はシェルの語の並びを
/// つないだ文なので、決まったシェルで動かすだけの形（`/bin/zsh -lc '…'`）なら中身を取り出し、ほかはそのまま見せます。
pub(super) fn codex_command(
    id: &str,
    (command, cwd): (&str, Option<&Path>),
    workspace: &Path,
) -> ToolCall {
    let script = match shell_words(command).as_deref() {
        Some([shell, flag, script])
            if SHELLS.contains(&shell.as_str()) && ["-lc", "-c"].contains(&flag.as_str()) =>
        {
            script.clone()
        }
        _ => command.to_owned(),
    };
    ToolCall {
        id: id.to_owned(),
        name: RUN_COMMAND.to_owned(),
        arguments: json!({ "command": command_at(&script, cwd, workspace) }),
        metadata: None,
    }
}

/// シェルの引用を解いて語に分けます（Codex は `shlex` の形でつなぐ）。閉じていない引用があれば `None`。
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.get_or_insert_default().push(chars.next()?),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Some(words)
}

/// Codex のパッチの変更（`fileChange` の項目の `changes`）を、ファイルごとの操作に読み替えます。1 つのパッチで何個も
/// 直すので、2 つ目からの ID には番号を付けます。読めない変更が 1 つでもあれば `None`（通さない）。
pub(super) fn codex_changes(id: &str, changes: &Value, workspace: &Path) -> Option<Vec<ToolCall>> {
    let mut found: Vec<(&str, Value)> = Vec::new();
    for change in changes.as_array()? {
        let path = change["path"].as_str().filter(|path| !path.is_empty())?;
        let diff = change["diff"].as_str().unwrap_or_default();
        let shown = shown_path(path, workspace);
        let remove = |path: &str| {
            (
                RUN_COMMAND,
                json!({ "command": format!("rm {}", super::cli::shell_quote(path)) }),
            )
        };
        match change["kind"]["type"].as_str()? {
            "add" => found.push((WRITE, json!({ "path": shown, "content": diff }))),
            "delete" => found.push(remove(&shown)),
            "update" => {
                let (old, new) = hunks(diff);
                match change["kind"]["move_path"].as_str() {
                    Some(to) => {
                        let before = std::fs::read_to_string(workspace.join(path)).ok()?;
                        let content = if diff.trim().is_empty() {
                            before
                        } else {
                            patched(&before, diff).unwrap_or_else(|| diff.to_owned())
                        };
                        let to = shown_path(to, workspace);
                        found.push((WRITE, json!({ "path": to, "content": content })));
                        found.push(remove(&shown));
                    }
                    None => found.push((
                        EDIT,
                        json!({ "path": shown, "old_string": old, "new_string": new }),
                    )),
                }
            }
            _ => return None,
        }
    }
    (!found.is_empty()).then(|| {
        found
            .into_iter()
            .enumerate()
            .map(|(index, (name, arguments))| ToolCall {
                id: if index == 0 {
                    id.to_owned()
                } else {
                    format!("{id}#{}", index + 1)
                },
                name: name.to_owned(),
                arguments,
                metadata: None,
            })
            .collect()
    })
}

/// 差分の、直す前と直したあとの文（離れた所は `…` の行で分ける）。
fn hunks(diff: &str) -> (String, String) {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for line in diff.lines() {
        if line.starts_with("@@") {
            if !old.is_empty() || !new.is_empty() {
                old.push("…");
                new.push("…");
            }
            continue;
        }
        match (line.get(..1), line.get(1..)) {
            (Some("-"), Some(rest)) => old.push(rest),
            (Some("+"), Some(rest)) => new.push(rest),
            (Some(" "), Some(rest)) => {
                old.push(rest);
                new.push(rest);
            }
            _ => {}
        }
    }
    (old.join("\n"), new.join("\n"))
}

/// `before` に差分を当てた文。前後の行が合わなければ `None`。
fn patched(before: &str, diff: &str) -> Option<String> {
    let lines: Vec<&str> = before.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut at = 0;
    for line in diff.lines() {
        if let Some(header) = line.strip_prefix("@@ -") {
            let start: usize = header.split([',', ' ']).next()?.parse().ok()?;
            let start = start.saturating_sub(1);
            out.push_str(&lines.get(at..start.max(at))?.concat());
            at = start.max(at);
            continue;
        }
        let rest = line.get(1..).unwrap_or_default();
        match line.get(..1) {
            Some(" ") | Some("-") => {
                let known = lines.get(at)?;
                if known.trim_end_matches('\n') != rest {
                    return None;
                }
                if line.starts_with(' ') {
                    out.push_str(known);
                }
                at += 1;
            }
            Some("+") => {
                out.push_str(rest);
                out.push('\n');
            }
            _ => {}
        }
    }
    out.push_str(&lines.get(at..)?.concat());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background::OUTPUT_TOOL;

    fn definitions(names: &[&str]) -> Vec<Value> {
        names
            .iter()
            .map(|name| {
                json!({"type": "function", "function": {
                    "name": name, "description": format!("{name} の説明。run_command も見る。"),
                    "parameters": {"type": "object", "properties": {}},
                }})
            })
            .collect()
    }

    const ALL: [&str; 10] = [
        LIST,
        READ_FILE,
        FIND,
        SEARCH,
        WRITE,
        EDIT,
        NOTEBOOK_EDIT,
        RUN_COMMAND,
        OUTPUT_TOOL,
        "post_message",
    ];

    fn names(offer: &Offer) -> Vec<&str> {
        offer.tools.iter().map(name_of).collect()
    }

    #[test]
    fn 重なるツールは渡さず_組み込みに無い役目だけを渡す() {
        let claude = Offer::of(Cli::Claude, &definitions(&ALL));
        assert_eq!(
            claude.builtin,
            [
                "Read",
                "Write",
                "Edit",
                "NotebookEdit",
                "Glob",
                "Grep",
                "Bash"
            ]
        );
        assert_eq!(
            names(&claude),
            [OUTPUT_TOOL, "post_message", BACKGROUND_COMMAND]
        );
        // 説明の文も、見えている名前にする。
        let description = &claude.tools[1]["function"]["description"];
        assert_eq!(description, "post_message の説明。Bash も見る。");

        let codex = Offer::of(Cli::Codex, &definitions(&ALL));
        assert_eq!(codex.builtin, [CODEX_SHELL, CODEX_PATCH]);
        assert_eq!(
            names(&codex),
            [
                NOTEBOOK_EDIT,
                OUTPUT_TOOL,
                "post_message",
                BACKGROUND_COMMAND,
                VIEW_MEDIA
            ]
        );
    }

    #[test]
    fn 人格の定義などで一覧に無いツールは_組み込みも使わせない() {
        let reader = definitions(&[LIST, READ_FILE, SEARCH]);
        let claude = Offer::of(Cli::Claude, &reader);
        assert_eq!(claude.builtin, ["Read", "Grep"]);
        // 並べる組み込みが無いので、並べるツールは渡す。
        assert_eq!(names(&claude), [LIST]);
        // Codex はコマンドで読むので、コマンドを使えないエージェントには、これまでどおりのツールを渡す。
        let codex = Offer::of(Cli::Codex, &reader);
        assert!(codex.builtin.is_empty());
        assert_eq!(codex.tools, reader);
        let none = Offer::of(Cli::Claude, &definitions(&["memo_add"]));
        assert!(none.builtin.is_empty());
    }

    #[test]
    fn 名前を変えた口は元のツールに戻す() {
        let call = |name: &str| ToolCall {
            id: "c".to_owned(),
            name: name.to_owned(),
            arguments: json!({"command": "npm run dev"}),
            metadata: None,
        };
        let background = plain(call(BACKGROUND_COMMAND));
        assert_eq!(background.name, RUN_COMMAND);
        assert_eq!(background.arguments["run_in_background"], true);
        assert_eq!(plain(call(VIEW_MEDIA)).name, READ_FILE);
        assert_eq!(plain(call("post_message")).name, "post_message");
    }

    #[test]
    fn claude_の呼び出しを_このアプリのツールに読み替える() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        let call = |name: &str, input: Value, cwd: &Path| {
            claude_call(("t", name, &input), Some(cwd), root).map(|it| (it.name, it.arguments))
        };
        let inside = root.join("src/a.rs").to_string_lossy().into_owned();
        assert_eq!(
            call("Read", json!({"file_path": inside, "offset": 3}), root),
            Some((
                READ_FILE.to_owned(),
                json!({"path": "src/a.rs", "offset": 3})
            ))
        );
        // 外のパスは、そのまま見せる。
        assert_eq!(
            call(
                "Edit",
                json!({"file_path": "/etc/hosts", "old_string": "a", "new_string": "b", "replace_all": false}),
                root
            ),
            Some((
                EDIT.to_owned(),
                json!({"path": "/etc/hosts", "old_string": "a", "new_string": "b"})
            ))
        );
        assert_eq!(
            call("Bash", json!({"command": "ls", "timeout": 1500}), root),
            Some((
                RUN_COMMAND.to_owned(),
                json!({"command": "ls", "timeout_seconds": 2})
            ))
        );
        // CLI の今の場所が作業フォルダでなければ、どこで動くかを見せる。
        let sub = root.join("sub");
        let (_, moved) = call("Bash", json!({"command": "ls ../x"}), &sub).unwrap();
        assert_eq!(
            moved["command"],
            format!("cd '{}' && ls ../x", sub.display())
        );
        let (_, search) = call("Grep", json!({"pattern": "x", "-i": true}), &sub).unwrap();
        assert_eq!(
            search,
            json!({"pattern": "x", "path": "sub", "case_insensitive": true})
        );
        let (_, relative) = call("Read", json!({"file_path": "a.rs"}), &sub).unwrap();
        assert_eq!(relative["path"], "sub/a.rs");
        assert_eq!(call("WebFetch", json!({}), root), None);
    }

    #[test]
    fn claude_の結果を_行に出す文にする() {
        let out = |response: Value| claude_output(&response);
        assert_eq!(out(json!({"stdout": "a\n", "stderr": "b\n"})), "a\nb");
        assert_eq!(out(json!({"type": "text", "file": {"content": "x"}})), "x");
        assert_eq!(out(json!({"filenames": ["a", "b"]})), "a\nb");
        assert_eq!(
            out(json!({"mode": "content", "content": "a:1:x", "filenames": []})),
            "a:1:x"
        );
        // 書いた中身は差分で見せるので、文には出さない。
        assert_eq!(out(json!({"filePath": "a", "content": "全文"})), "");
        assert_eq!(out(json!("そのままの文")), "そのままの文");
    }

    #[test]
    fn codex_のコマンドは_決まったシェルの前置きだけを外す() {
        let root = Path::new("/work/project");
        let shown = |command: &str, cwd: &str| {
            let call = codex_command("c", (command, Some(Path::new(cwd))), root);
            assert_eq!(call.name, RUN_COMMAND);
            call.arguments["command"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            shown("/bin/zsh -lc 'rg -n foo src'", "/work/project"),
            "rg -n foo src"
        );
        assert_eq!(
            shown(r#"/bin/bash -lc "echo 'a' \"b\"""#, "/work/project"),
            r#"echo 'a' "b""#
        );
        // 別の場所のシェル・余分なオプション・語が足りない物は、そのまま見せる（表では通らない）。
        for command in [
            "/work/project/zsh -lc 'ls'",
            "/bin/zsh -lc ls extra",
            "/bin/zsh -c",
            "python3 -c 'print(1)'",
        ] {
            assert_eq!(shown(command, "/work/project"), command);
        }
        assert_eq!(
            shown("/bin/zsh -lc ls", "/etc"),
            "cd '/etc' && ls",
            "作業フォルダの外で動くと分かる"
        );
    }

    #[test]
    fn codex_のパッチを_ファイルごとの操作に読み替える() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("old.txt"), "one\ntwo\nthree\n").unwrap();
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();
        let diff = "@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n@@ -3 +3,2 @@\n three\n+four\n";
        let changes = json!([
            {"path": path("new.txt"), "kind": {"type": "add"}, "diff": "hello\n"},
            {"path": path("old.txt"), "kind": {"type": "update", "move_path": null}, "diff": diff},
            {"path": path("old.txt"), "kind": {"type": "update", "move_path": path("b/moved.txt")}, "diff": diff},
            {"path": path("it's.txt"), "kind": {"type": "delete"}, "diff": "x"},
        ]);
        let calls = codex_changes("p", &changes, root).unwrap();
        let shown: Vec<(&str, &str, Value)> = calls
            .iter()
            .map(|call| (call.id.as_str(), call.name.as_str(), call.arguments.clone()))
            .collect();
        assert_eq!(
            shown,
            [
                ("p", WRITE, json!({"path": "new.txt", "content": "hello\n"})),
                (
                    "p#2",
                    EDIT,
                    json!({"path": "old.txt", "old_string": "one\ntwo\n…\nthree", "new_string": "one\nTWO\n…\nthree\nfour"})
                ),
                (
                    "p#3",
                    WRITE,
                    json!({"path": "b/moved.txt", "content": "one\nTWO\nthree\nfour\n"})
                ),
                ("p#4", RUN_COMMAND, json!({"command": "rm 'old.txt'"})),
                ("p#5", RUN_COMMAND, json!({"command": "rm 'it'\\''s.txt'"})),
            ]
        );
        // 読めない変更が混ざっていたら、全部を通さない。
        let unknown = json!([changes[0], {"path": "x", "kind": {"type": "symlink"}}]);
        assert!(codex_changes("p", &unknown, root).is_none());
        assert!(codex_changes("p", &json!([]), root).is_none());
    }
}
