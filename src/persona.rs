//! エージェントの人格（ペルソナ）の定義。新しいエージェント（個人）を作るときのひな形です。
//!
//! リポジトリの `.tanacode/agents/*.md` と `.claude/agents/*.md` を両方読みます。同じ名前の定義があれば
//! `.tanacode/agents` のものを使います（Claude Code の定義を tanacode-ex 用に上書きできます）。
//! ファイルは Claude Code のエージェント定義と同じ形で、先頭の `---` で囲んだ行に `name:` と `description:`
//! を書き、その後の本文が人格の指示になります。`name` が無ければファイル名を使います。
//!
//! Claude Code と同じく `model:` と `tools:`（と `disallowedTools:`）も読みます。
//!
//! - `model`: `inherit` か書かなければ、アプリで選んでいるモデル。`opus`・`sonnet`・`haiku`・`fable` の別名は
//!   接続先が Claude Code のときだけ使い、ほかの接続先ではアプリのモデルにします。それ以外の値（モデルの ID）は、
//!   `.tanacode/agents` の定義ならどの接続先でも使い、`.claude/agents` の定義（Claude Code 用）なら接続先が
//!   Claude Code のときだけ使います。
//! - `tools`: 使ってよいツールの一覧（カンマ区切りか YAML の配列）。書かなければすべて使えます。Claude Code の
//!   名前（`Read`・`Edit`・`Bash` など）は tanacode-ex のツールに読み替え、tanacode-ex のツール名もそのまま
//!   書けます。MCP は `mcp__<サーバー>__<ツール>`、`mcp__<サーバー>`（そのサーバーのすべて）で書きます。
//!   読み替えられない名前（`NotebookEdit` など）は無視します。チャンネルでのやり取りのツール（投稿、スタンプ、
//!   投稿を読む、エージェントを作るなど）は tanacode-ex の土台なので、いつも使えます。
//! - `disallowedTools`: 使わせないツール。`tools` と同じ書き方で、`tools` より優先します。
//! - `effort`: エージェントのテンプレに取り込むときのエフォート。

use crate::ProviderKind;
use std::path::Path;

/// 定義を読むフォルダ。先のものほど優先します。
pub(crate) const DIRS: [&str; 2] = [".tanacode/agents", ".claude/agents"];
/// 人格の指示として読む文字数の上限。
const MAX_PROMPT_CHARS: usize = 32_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Persona {
    pub name: String,
    pub description: String,
    /// 人格の指示（定義の本文）。
    pub prompt: String,
    /// 読んだフォルダ（`DIRS` のどれか。プラグインの物は [`PLUGIN_SOURCE`]）。
    pub source: &'static str,
    /// プラグインのエージェントなら、そのプラグインの名前。
    pub plugin: Option<String>,
    /// 定義に書かれたモデル（`model:`）。
    pub model: Option<String>,
    /// 定義に書かれたエフォート（`effort:`）。エージェントのテンプレに取り込むときに使います。
    pub effort: Option<String>,
    /// 使えるツール。
    pub tools: ToolPolicy,
}

/// Claude Code の CLI が受け付けるモデルの別名。
const MODEL_ALIASES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

impl Persona {
    /// この人格が使うモデル。`current` はアプリで選んでいるモデル。
    pub(crate) fn model_for(&self, provider: ProviderKind, current: &str) -> String {
        chosen_model(
            self.model.as_deref(),
            self.source == DIRS[0],
            provider,
            current,
        )
    }
}

/// 定義に書いたモデル（`model:`）から、使うモデルを決めます（人格とスキルの正本）。`inherit` か書かなければ `current`。
/// `opus`・`sonnet`・`haiku`・`fable` の別名は接続先が Claude Code のときだけ使う。それ以外の値（モデルの ID）は、
/// `portable`（tanacode-ex 用の置き場の定義）ならどの接続先でも使い、Claude Code 用の定義なら Claude Code のときだけ。
pub(crate) fn chosen_model(
    model: Option<&str>,
    portable: bool,
    provider: ProviderKind,
    current: &str,
) -> String {
    let Some(model) = model.map(str::trim) else {
        return current.to_owned();
    };
    let claude = provider == ProviderKind::Claude;
    if model.is_empty() || model.eq_ignore_ascii_case("inherit") {
        return current.to_owned();
    }
    if MODEL_ALIASES
        .iter()
        .any(|alias| model.eq_ignore_ascii_case(alias))
    {
        return if claude {
            model.to_ascii_lowercase()
        } else {
            current.to_owned()
        };
    }
    if claude || portable {
        model.to_owned()
    } else {
        current.to_owned()
    }
}

/// エージェントが使ってよいツール。既定はすべて使えます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolPolicy {
    /// 使ってよいツール（tanacode-ex の名前か MCP の書き方）。`None` ならすべて。
    allow: Option<Vec<String>>,
    deny: Vec<String>,
}

/// いつも使える、チャンネルでのやり取りのツール。
/// MCP の resources の 2 つのツール（許す側にどちらかを書けば、2 つとも使える）。
const RESOURCE_TOOLS: [&str; 2] = [
    crate::mcp::LIST_RESOURCES_TOOL,
    crate::mcp::READ_RESOURCE_TOOL,
];

const CHANNEL_TOOLS: [&str; 28] = [
    "post_message",
    "add_reaction",
    "edit_message",
    "delete_message",
    "search_posts",
    "read_channel",
    "read_thread",
    crate::tools::NAME_THREAD,
    "list_members",
    "my_mentions",
    "create_agent",
    "archive_agent",
    // 使えないと、チャンネルの確認と質問に答える人がいなくなる。
    crate::master_ask::TOOL,
    crate::master_ask::READ_TOOL,
    crate::master_ask::QUESTION_TOOL,
    "list_templates",
    "list_connections",
    "get_app_settings",
    "create_template",
    "update_template",
    "delete_template",
    "add_connection",
    "update_connection",
    "remove_connection",
    "update_app_settings",
    "configure_agent",
    "read_agent",
    "get_agent_diff",
];

impl ToolPolicy {
    /// 使ってよいツールと、使わないツールから作ります（人格の定義の `tools`・`disallowedTools` の形）。
    pub(crate) fn new(allow: Option<Vec<String>>, deny: Vec<String>) -> Self {
        let read = |names: Vec<String>| -> Vec<String> {
            names.iter().flat_map(|name| tool_names(name)).collect()
        };
        Self {
            allow: allow.map(read),
            deny: read(deny),
        }
    }

    /// `name`（tanacode-ex のツール名、MCP なら `mcp__<サーバー>__<ツール>`）を使ってよいか。
    pub(crate) fn allows(&self, name: &str) -> bool {
        // チャンネルのツールと、エージェント自身のメモはいつも使える。
        if CHANNEL_TOOLS.contains(&name)
            || crate::memo::is_memo_tool(name)
            || crate::channel_memo::is_tool(name)
        {
            return true;
        }
        let listed = |names: &[String]| names.iter().any(|pattern| matches(pattern, name));
        if listed(&self.deny) {
            return false;
        }
        // monitor はコマンドを動かすので、run_command（Bash）を使えない定義では使えない（抜け道にしない。Claude Code でも
        // Bash を断ると Monitor を持たない）。
        if name == crate::background::MONITOR_TOOL && !self.allows(crate::tools::RUN_COMMAND) {
            return false;
        }
        // 長い MCP の結果の続きを読むツールと、前もって渡していない MCP のツールを探すツールは、MCP のツールを 1 つでも
        // 許した定義では使える（MCP のツールの一部。探しても、許したツールしか出ない）。
        if (name == crate::mcp_tools::READ_OUTPUT
            || name == crate::mcp::SEARCH_TOOL
            || name == crate::mcp::LIST_RESOURCES_TOOL
            || name == crate::mcp::READ_RESOURCE_TOOL)
            && self
                .allow
                .as_deref()
                .is_some_and(|allow| allow.iter().any(|pattern| pattern.starts_with("mcp__")))
        {
            return true;
        }
        // resources の 2 つのツールは、許す側にどちらか 1 つを書けば、2 つとも使える（一覧だけ・読むだけが「渡したのに
        // 呼べない」にならないように。断る側は名前ごと）。
        if RESOURCE_TOOLS.contains(&name) && self.names_resource_tool() {
            return true;
        }
        self.allow.as_deref().is_none_or(listed)
    }

    /// 許す側に、resources の 2 つのツールのどちらかを名前で書いたか。
    fn names_resource_tool(&self) -> bool {
        self.allow.as_deref().is_some_and(|allow| {
            allow
                .iter()
                .any(|pattern| RESOURCE_TOOLS.contains(&pattern.as_str()))
        })
    }

    /// MCP のツール（サーバーとツールの元の名前）を使ってよいか。モデルに見せる名前は縮めたり印を付けたりするので、
    /// 定義の `mcp__<サーバー>__<ツール>` は、縮める前の元の名前で当てます。
    pub(crate) fn allows_mcp(&self, server: &str, tool: &str) -> bool {
        self.allows(&format!("mcp__{server}__{tool}"))
    }

    /// MCP サーバーの resources（一覧と読む）を使ってよいか。サーバー単位で決めます（ツールの名前を組み立てて当てない）。
    /// 断る側にそのサーバー全体（`mcp__<サーバー>`・`mcp__<サーバー>__*`）があれば使わず、許す側を書いた定義では、
    /// サーバー全体を許したときか、resources のツール（`ListMcpResourcesTool`・`ReadMcpResourceTool` のどちらか）を
    /// 名前で許したときだけ使えます（ツールを 1 つだけ許した定義では、resources は使わない）。ツールそのものを
    /// 断ったかは `allows` が見ます。
    pub(crate) fn allows_mcp_resources(&self, server: &str) -> bool {
        let whole = |pattern: &String| names_whole_server(pattern, server);
        !self.deny.iter().any(whole)
            && (self.names_resource_tool()
                || self
                    .allow
                    .as_deref()
                    .is_none_or(|allow| allow.iter().any(whole)))
    }

    /// `disallowedTools` にこの名前（Claude Code の名前も書ける）を書いた定義と同じ決め（読むだけの子と、テストで使う）。
    pub(crate) fn denying(names: &[&str]) -> Self {
        Self::new(None, names.iter().map(|name| (*name).to_owned()).collect())
    }

    /// すべて使えるか。
    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.allow.is_none() && self.deny.is_empty()
    }
}

/// 定義に書かれた 1 つの名前を、tanacode-ex のツール名（か MCP の書き方）に読み替えます（スキルの
/// `allowed-tools` も、この表を使う）。
pub(crate) fn tool_names(name: &str) -> Vec<String> {
    let name = name.trim();
    // `Bash(git:*)` のような引数の指定は読まず、ツールそのものとして扱う。
    let name = name.split_once('(').map_or(name, |(head, _)| head).trim();
    let mapped: &[&str] = match name {
        "Read" => &["read_workspace_file"],
        "LS" => &["list_workspace_files"],
        "Glob" => &["find_workspace_files"],
        "Grep" => &["search_workspace"],
        "Write" => &["write_workspace_file"],
        "Edit" | "MultiEdit" => &["edit_workspace_file"],
        "Bash" => &["run_command"],
        "Monitor" => &[crate::background::MONITOR_TOOL],
        "Task" | "Agent" => &[crate::tools::DELEGATE_TOOL],
        "AskUserQuestion" => &["ask_user_question"],
        "SendUserFile" => &[crate::tools::SEND_FILE],
        "WebFetch" => &[crate::web_fetch::FETCH_TOOL],
        "NotebookEdit" => &[crate::read_media::NOTEBOOK_EDIT],
        "WebSearch" => &[crate::provider::WEB_SEARCH],
        "Skill" => &[crate::skills::USE_SKILL],
        "LSP" => &[crate::lsp::TOOL],
        "ListMcpResourcesTool" => &[crate::mcp::LIST_RESOURCES_TOOL],
        "ReadMcpResourceTool" => &[crate::mcp::READ_RESOURCE_TOOL],
        _ => &[],
    };
    if !mapped.is_empty() {
        return mapped.iter().map(|name| (*name).to_owned()).collect();
    }
    if name.is_empty() || name.chars().next().is_some_and(char::is_uppercase) {
        return Vec::new();
    }
    vec![name.to_owned()]
}

/// `pattern`（ツール名、`mcp__<サーバー>`、`mcp__<サーバー>__*`）が `name` に当たるか（スキルの `allowed-tools` も使う）。
pub(crate) fn tool_matches(pattern: &str, name: &str) -> bool {
    matches(pattern, name)
}

/// `pattern` が、サーバー全体（`mcp__<server>`・`mcp__<server>__*`）を指すか。
fn names_whole_server(pattern: &str, server: &str) -> bool {
    pattern
        .strip_suffix("__*")
        .unwrap_or(pattern)
        .strip_prefix("mcp__")
        == Some(server)
}

fn matches(pattern: &str, name: &str) -> bool {
    if pattern == name {
        return true;
    }
    let server = pattern.strip_suffix("__*").unwrap_or(pattern);
    server.starts_with("mcp__")
        && server.matches("__").count() == 1
        && name
            .strip_prefix(server)
            .is_some_and(|rest| rest.starts_with("__"))
}

/// `workspace` の人格の定義をすべて読みます。並びは名前の順。
pub(crate) fn load(workspace: &Path) -> Vec<Persona> {
    let mut personas: Vec<Persona> = Vec::new();
    for dir in DIRS {
        let Ok(entries) = std::fs::read_dir(workspace.join(dir)) else {
            continue;
        };
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md") && path.is_file())
            .collect();
        paths.sort();
        for path in paths {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some(persona) = parse(&text, &stem, dir) else {
                continue;
            };
            // 先に読んだ（優先する）フォルダに同じ名前があれば、そちらを使う。
            if !personas.iter().any(|known| known.name == persona.name) {
                personas.push(persona);
            }
        }
    }
    // 入れてある Claude Code のプラグインのエージェント（いちばん弱い。名前は `<プラグイン>:<名前>`）。
    for persona in plugin_personas(&crate::skills::Roots::of(workspace, &[]), workspace) {
        if !personas.iter().any(|known| known.name == persona.name) {
            personas.push(persona);
        }
    }
    personas.sort_by(|a, b| a.name.cmp(&b.name));
    personas
}

/// プラグインのエージェントの印（`Persona::source`）。モデルの別名の扱いは `.claude/agents` と同じ（Claude Code 用）。
pub(crate) const PLUGIN_SOURCE: &str = "plugin";
/// プラグインのエージェントの `name` の長さの上限（超えたらファイルの名前を使う。Claude Code と同じ）。
const MAX_PLUGIN_AGENT_NAME_CHARS: usize = 256;

/// 入れてあるプラグインのエージェント（Claude Code と同じく、`agents/` の下のフォルダの名前を `:` でつなぎ、前書きの
/// `name` はファイルの名前の代わりにする。本文の `${CLAUDE_PLUGIN_ROOT}`・`${CLAUDE_PLUGIN_DATA}`・
/// `${CLAUDE_PROJECT_DIR}`・`${user_config.KEY}` を埋める。前書きの `permissionMode`・`hooks`・`mcpServers`・
/// `initialPrompt` は、もともと読まない）。
pub(crate) fn plugin_personas(roots: &crate::skills::Roots, workspace: &Path) -> Vec<Persona> {
    let mut found = Vec::new();
    for plugin in crate::plugins::enabled_plugins(roots) {
        let mut variables = plugin.variables();
        variables.push((
            "CLAUDE_PROJECT_DIR".to_owned(),
            workspace.display().to_string(),
        ));
        for (path, segments) in plugin.agent_files() {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some(mut persona) = parse_unchecked(&text, &stem, PLUGIN_SOURCE) else {
                continue;
            };
            if persona.name.chars().count() > MAX_PLUGIN_AGENT_NAME_CHARS
                || !crate::skills::valid_name(&persona.name)
            {
                persona.name = stem.clone();
            }
            if persona.description.is_empty() {
                persona.description = format!("Agent from {} plugin", plugin.name);
            }
            let mut parts = vec![plugin.name.clone()];
            parts.extend(segments);
            parts.push(persona.name.clone());
            persona.name = parts.join(":");
            persona.plugin = Some(plugin.name.clone());
            persona.prompt = crate::plugins::substitute(&persona.prompt, &variables);
            found.push(persona);
        }
    }
    found
}

impl Persona {
    /// この人格から作るエージェントの名前のもと（`@` でメンションできる字だけ。プラグインの `:` は `-` にする）。
    pub(crate) fn agent_name_base(&self) -> String {
        self.name.replace(':', "-")
    }
}

/// 名前で 1 つ探します。
pub(crate) fn find(workspace: &Path, name: &str) -> Option<Persona> {
    load(workspace)
        .into_iter()
        .find(|persona| persona.name == name)
}

/// 定義の 1 ファイルを読みます。名前に使えない字を含むもの（`@` でメンションできないもの）は読みません。
fn parse(text: &str, stem: &str, source: &'static str) -> Option<Persona> {
    parse_unchecked(text, stem, source).filter(|persona| crate::channel::valid_name(&persona.name))
}

/// 定義の 1 ファイルを読みます（名前の字は確かめない。プラグインのエージェントは頭を付けてから確かめる）。
fn parse_unchecked(text: &str, stem: &str, source: &'static str) -> Option<Persona> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (front, body) = match text.strip_prefix("---") {
        Some(rest) if rest.starts_with('\n') || rest.starts_with("\r\n") => {
            let rest = rest.trim_start_matches(['\r', '\n']);
            match rest.find("\n---") {
                Some(end) => {
                    let after = &rest[end + 4..];
                    let after = after.split_once('\n').map(|(_, body)| body).unwrap_or("");
                    (&rest[..end], after)
                }
                None => ("", text),
            }
        }
        _ => ("", text),
    };
    let field = |key: &str| {
        front.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == key).then(|| unquote(value.trim()).to_owned())
        })
    };
    // カンマ区切り（`Read, Edit`）、`[Read, Edit]`、続く行の `- Read` のどれでも読む。
    let list = |key: &str| -> Option<Vec<String>> {
        let mut lines = front.lines();
        let value = lines.by_ref().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == key).then(|| value.trim())
        })?;
        let value = value
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(value);
        let mut names: Vec<String> = value
            .split(',')
            .map(|name| unquote(name.trim()).to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        if value.is_empty() {
            names = lines
                .map_while(|line| line.trim_start().strip_prefix("- "))
                .map(|name| unquote(name.trim()).to_owned())
                .filter(|name| !name.is_empty())
                .collect();
        }
        (!names.is_empty()).then_some(names)
    };
    let name = field("name")
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| stem.to_owned());
    Some(Persona {
        name,
        description: field("description").unwrap_or_default(),
        prompt: body.trim().chars().take(MAX_PROMPT_CHARS).collect(),
        source,
        plugin: None,
        model: field("model").filter(|model| !model.is_empty()),
        effort: field("effort").filter(|effort| !effort.is_empty()),
        tools: ToolPolicy::new(list("tools"), list("disallowedTools").unwrap_or_default()),
    })
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_は_bash_を使える定義でだけ使え_monitor_の名前でも書ける() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect();
        let monitor = crate::background::MONITOR_TOOL;
        assert!(ToolPolicy::new(None, Vec::new()).allows(monitor));
        // Bash を断った定義では、monitor でコマンドを動かせない（抜け道にしない）。
        assert!(!ToolPolicy::new(None, names(&["Bash"])).allows(monitor));
        assert!(!ToolPolicy::new(Some(names(&["Monitor"])), Vec::new()).allows(monitor));
        assert!(ToolPolicy::new(Some(names(&["Bash", "Monitor"])), Vec::new()).allows(monitor));
        assert!(!ToolPolicy::new(Some(names(&["Bash"])), Vec::new()).allows(monitor));
        assert!(!ToolPolicy::new(None, names(&["Monitor"])).allows(monitor));
    }

    #[test]
    fn mcp_の_resources_はサーバー単位で決め_ツールの名前とぶつからない() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect();
        let open = ToolPolicy::new(None, Vec::new());
        assert!(open.allows_mcp_resources("docs"));
        // サーバー全体を許した定義（2 つの書き方）では使え、ほかのサーバーは使わない。
        for pattern in ["mcp__docs", "mcp__docs__*"] {
            let whole = ToolPolicy::new(Some(names(&[pattern])), Vec::new());
            assert!(whole.allows_mcp_resources("docs"), "{pattern}");
            assert!(!whole.allows_mcp_resources("other"), "{pattern}");
            assert!(!whole.allows_mcp_resources("doc"), "{pattern}");
        }
        // ツールを 1 つだけ許した定義では使わない。`resources/read` という名前のツールを許しても当たらない。
        let one_tool = ToolPolicy::new(Some(names(&["mcp__docs__search"])), Vec::new());
        assert!(!one_tool.allows_mcp_resources("docs"));
        let same_name = ToolPolicy::new(Some(names(&["mcp__docs__mcp_read_resource"])), Vec::new());
        assert!(!same_name.allows_mcp_resources("docs"));
        // Claude Code の名前で 2 つのどちらかを許した定義では、どのサーバーも使え、2 つとも使える。
        for name in ["ReadMcpResourceTool", "ListMcpResourcesTool"] {
            let by_name = ToolPolicy::new(Some(names(&[name])), Vec::new());
            assert!(by_name.allows_mcp_resources("docs"), "{name}");
            assert!(by_name.allows(crate::mcp::READ_RESOURCE_TOOL), "{name}");
            assert!(by_name.allows(crate::mcp::LIST_RESOURCES_TOOL), "{name}");
            // 片方を断れば、断った方だけ使わない。
            let one_denied =
                ToolPolicy::new(Some(names(&[name])), names(&["ListMcpResourcesTool"]));
            assert!(
                !one_denied.allows(crate::mcp::LIST_RESOURCES_TOOL),
                "{name}"
            );
            assert!(one_denied.allows(crate::mcp::READ_RESOURCE_TOOL), "{name}");
        }
        // サーバー全体を断れば使わず、そのサーバーのツールを 1 つ断っただけなら使う。
        let deny_server = ToolPolicy::new(None, names(&["mcp__docs"]));
        assert!(!deny_server.allows_mcp_resources("docs"));
        assert!(deny_server.allows_mcp_resources("other"));
        let deny_tool = ToolPolicy::new(None, names(&["mcp__docs__search"]));
        assert!(deny_tool.allows_mcp_resources("docs"));
    }

    #[test]
    fn mcp_のツールは縮めた名前でなく元の名前で定義に当て_許した定義では続きを読める() {
        let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect();
        let (server, tool) = ("google_workspace", "spreadsheets_values_batch_update");
        // モデルに見せる名前は縮めてある（`mcp::unique_name`）が、定義は元の名前で書く。
        let shown = "mcp__google_works__spreadsheets_values_batch_upd";
        let allow = ToolPolicy::new(
            Some(names(&[
                "mcp__google_workspace__spreadsheets_values_batch_update",
            ])),
            Vec::new(),
        );
        assert!(allow.allows_mcp(server, tool), "許す側は元の名前で当たる");
        assert!(
            !allow.allows(shown),
            "縮めた名前では当たらない（だから元の名前で見る）"
        );
        assert!(!allow.allows_mcp(server, "delete_sheet"));
        // MCP のツールを許した定義では、長い結果の続きを読むツールも使える。
        assert!(allow.allows(crate::mcp_tools::READ_OUTPUT));
        assert!(allow.allows(crate::mcp::SEARCH_TOOL));
        assert!(allow.allows(crate::mcp::LIST_RESOURCES_TOOL));
        assert!(allow.allows(crate::mcp::READ_RESOURCE_TOOL));
        let no_mcp = ToolPolicy::new(Some(names(&["Read"])), Vec::new());
        assert!(!no_mcp.allows(crate::mcp_tools::READ_OUTPUT));
        // 断る側も元の名前で当たる（サーバーごと・ツールだけ）。
        let deny_server = ToolPolicy::new(None, names(&["mcp__google_workspace"]));
        assert!(!deny_server.allows_mcp(server, tool));
        let deny_tool = ToolPolicy::new(
            None,
            names(&["mcp__google_workspace__spreadsheets_values_batch_update"]),
        );
        assert!(!deny_tool.allows_mcp(server, tool));
        assert!(deny_tool.allows_mcp(server, "read_sheet"));
        // 断った定義では、続きを読むツールを足さない。
        let denied_read = ToolPolicy::new(
            Some(names(&["mcp__google_workspace"])),
            names(&[crate::mcp_tools::READ_OUTPUT]),
        );
        assert!(!denied_read.allows(crate::mcp_tools::READ_OUTPUT));
    }

    fn write(dir: &Path, folder: &str, file: &str, text: &str) {
        let folder = dir.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(file), text).unwrap();
    }

    #[test]
    fn 両方のフォルダを読み_同じ名前は_tanacode_を使う() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".claude/agents",
            "react.md",
            "---\nname: react-engineer\ndescription: \"React を書く\"\ntools: Read, Edit\n---\nあなたは React のエンジニアです。\n",
        );
        write(
            dir.path(),
            ".claude/agents",
            "reviewer.md",
            "---\nname: review-master\ndescription: レビューする\n---\n\n厳しくレビューします。\n",
        );
        write(
            dir.path(),
            ".tanacode/agents",
            "react-engineer.md",
            "---\ndescription: tanacode 用の React 担当\n---\nテストも書きます。\n",
        );
        write(
            dir.path(),
            ".tanacode/agents",
            "db-architect.md",
            "本文だけ\n",
        );
        write(dir.path(), ".tanacode/agents", "bad name.md", "x");
        write(dir.path(), ".tanacode/agents", "notes.txt", "x");
        let personas = load(dir.path());
        let names: Vec<_> = personas
            .iter()
            .map(|persona| (persona.name.as_str(), persona.source))
            .collect();
        assert_eq!(
            names,
            [
                ("db-architect", ".tanacode/agents"),
                ("react-engineer", ".tanacode/agents"),
                ("review-master", ".claude/agents"),
            ]
        );
        assert_eq!(personas[0].prompt, "本文だけ");
        assert_eq!(personas[1].description, "tanacode 用の React 担当");
        assert_eq!(personas[1].prompt, "テストも書きます。");
        assert_eq!(personas[2].description, "レビューする");
        assert_eq!(personas[2].prompt, "厳しくレビューします。");
        assert_eq!(
            find(dir.path(), "review-master").map(|persona| persona.source),
            Some(".claude/agents")
        );
        assert!(load(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn モデルと使えるツールを_claude_code_の書き方で読む() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            ".claude/agents",
            "reviewer.md",
            "---\nname: reviewer\nmodel: sonnet\ntools: Read, Grep, Glob, Bash(git diff:*), WebFetch, mcp__github\n---\n読むだけ\n",
        );
        write(
            dir.path(),
            ".claude/agents",
            "pinned.md",
            "---\nname: pinned\nmodel: claude-opus-4-1\ntools: [Read, Edit]\ndisallowedTools: Edit\n---\nx\n",
        );
        write(
            dir.path(),
            ".tanacode/agents",
            "local.md",
            "---\nname: local\nmodel: qwen3-coder\ntools:\n  - read_workspace_file\n  - mcp__db__query\n---\nx\n",
        );
        write(
            dir.path(),
            ".tanacode/agents",
            "free.md",
            "---\nname: free\nmodel: inherit\n---\nx\n",
        );
        let find = |name| find(dir.path(), name).unwrap();

        let reviewer = find("reviewer");
        assert_eq!(
            reviewer.model_for(ProviderKind::Claude, "default"),
            "sonnet"
        );
        assert_eq!(reviewer.model_for(ProviderKind::Ollama, "qwen3"), "qwen3");
        for allowed in [
            "read_workspace_file",
            "search_workspace",
            "find_workspace_files",
            "run_command",
            "mcp__github__create_issue",
            "post_message",
            "answer_member_permission",
            "read_member_permission",
            "answer_member_question",
            "add_reaction",
        ] {
            assert!(reviewer.tools.allows(allowed), "{allowed}");
        }
        for denied in [
            "edit_workspace_file",
            "write_workspace_file",
            crate::tools::DELEGATE_TOOL,
            "mcp__githubx__x",
            "mcp__db__query",
        ] {
            assert!(!reviewer.tools.allows(denied), "{denied}");
        }

        let pinned = find("pinned");
        assert_eq!(
            pinned.model_for(ProviderKind::Claude, "default"),
            "claude-opus-4-1"
        );
        assert_eq!(pinned.model_for(ProviderKind::OpenAI, "gpt-5"), "gpt-5");
        assert!(pinned.tools.allows("read_workspace_file"));
        assert!(!pinned.tools.allows("edit_workspace_file"));

        let local = find("local");
        assert_eq!(
            local.model_for(ProviderKind::Ollama, "llama"),
            "qwen3-coder"
        );
        assert!(local.tools.allows("mcp__db__query"));
        assert!(!local.tools.allows("mcp__db__drop"));
        assert!(!local.tools.allows("run_command"));

        let free = find("free");
        assert_eq!(free.model_for(ProviderKind::Claude, "opus"), "opus");
        assert!(free.tools.is_open());
        assert!(free.tools.allows("run_command"));
    }
}
