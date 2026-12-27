//! スキル（Claude Code の Agent Skills と、前の形のカスタムコマンド）。どの接続でも、Claude Code と同じスキルを
//! 同じ決まりで使えるようにします。
//!
//! 決まりは Claude Code の公式の文書（<https://code.claude.com/docs/en/skills>・
//! <https://code.claude.com/docs/en/plugins/loading>、2026-12-19 に読んだ）に合わせています。
//!
//! - 読む場所（[`discover`]）と、同じ名前のときの順（先の物を使う）:
//!   1. スキル（`<名前>/SKILL.md`）が、前の形のコマンド（`.claude/commands/*.md`）より先。
//!   2. 管理者（macOS は `/Library/Application Support/ClaudeCode/.claude/skills`）> 個人（`~/.claude/skills`）>
//!      プロジェクト（作業フォルダから git のいちばん上までの各 `.claude/skills`。近い物が先。`.tanacode/skills` は
//!      同じ所の `.claude/skills` より先）。worktree は worktree の頭まで見て、頭に `.claude/skills` が無ければ元の
//!      リポジトリの物を読みます。
//!   3. 下のフォルダの `.claude/skills` はぶつかったときだけ `<フォルダ>:<名前>`、追加フォルダの物はぶつかったときだけ
//!      `<フォルダの名前>:<名前>`（同じ名前の追加フォルダがあれば親のフォルダの名前から）で読みます。Claude Code は
//!      下のフォルダの物を、そのフォルダのファイルに触れたときに読みますが、ここでは初めから読みます（減らさない）。
//!   5. 設定の `skillOverrides` で見せ方を変えます（[`Visibility`]）。読んだ結果は控え（[`cached`]）、見たファイルと
//!      フォルダが変わるか、依頼の始まり（[`refresh`]。読んでから決まった時間が過ぎていたら）に読み直します。
//!   4. プラグイン（Claude Code の CLI で入れ、`enabledPlugins` で入れてある物）は `<プラグイン>:<名前>` で読み、
//!      ほかに同じ名前が無ければ素の名前でも呼べます（[`Skill::alias`]）。
//! - 前書き（[`Front`]）: `name`・`description`・`when_to_use`・`argument-hint`・`arguments`・
//!   `disable-model-invocation`・`user-invocable`・`allowed-tools`・`disallowed-tools`・`model`・`effort`・`paths`・
//!   `context`・`agent`・`hooks`。知らない項目は黙って読み飛ばし、YAML が壊れていたら前書き無しで読みます。
//! - モデルへの一覧（[`listing`]）: 名前と説明（`when_to_use` を足し、1 つ [`MAX_ENTRY_CHARS`] 字まで。設定の
//!   `skillListingMaxDescChars` で変わる）を、コンテキストの [`LISTING_BUDGET_PERCENT`]%（`skillListingBudgetFraction`、
//!   環境変数 `SLASH_COMMAND_TOOL_CHAR_BUDGET`）の字の数までで出します。あふれたら、使われていない物から説明を落とし、
//!   名前はいつも残します。`disable-model-invocation: true` の物は載せません。どの接続にも渡します（Claude Code の CLI も、
//!   スキルを読まない引数で起こし、tanacode の MCP で同じ物を渡す）。
//! - 呼ぶ: モデルは `use_skill`（[`definition`]）、人は入力欄の `/名前`（`commands.rs`）。どちらも本文を
//!   [`render`] で引数と変数で埋めて渡します。付いているファイルは、同じ `use_skill` の `file` で読みます。
//! - `allowed-tools`・`disallowed-tools` は、そのエージェントのそのターンの間だけ確認なしに通す・断る（[`TurnGrants`]。
//!   子エージェントには渡さず、親にも返さない）。`/名前` で呼んだ物も、依頼の始めに同じく確かめて足します。

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use yaml_rust::{Yaml, YamlLoader};

/// モデルがスキルを使うツールの名前。
pub(crate) const USE_SKILL: &str = "use_skill";
/// 読む SKILL.md・コマンドの本文の上限（バイト）。
const MAX_BODY_BYTES: u64 = 256 * 1024;
/// `use_skill` の `file` で読む、付いているファイルの上限（バイト）。
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// 一覧の 1 つの説明（`description` と `when_to_use` を合わせた物）の字の上限（Claude Code の
/// `skillListingMaxDescChars` の既定と同じ）。
pub(crate) const MAX_ENTRY_CHARS: usize = 1_536;
/// 一覧に使う、コンテキストの割合（Claude Code の `skillListingBudgetFraction` の既定 0.01 と同じ）。
pub(crate) const LISTING_BUDGET_PERCENT: usize = 1;
/// 一覧の字の数の上限を、コンテキストのトークンから決めるときの、1 トークンあたりの字の数（`compact::estimate_text` と同じ見方）。
const CHARS_PER_TOKEN: usize = 4;
/// 説明が無いとき、本文の最初の行から取る字の数。
const MAX_FALLBACK_DESCRIPTION_CHARS: usize = 250;
/// 本文を返すときに並べる、付いているファイルの数の上限。
const MAX_LISTED_FILES: usize = 50;
/// 付いているファイルを探す深さ（スキルのフォルダから）。
const MAX_FILE_DEPTH: usize = 4;
/// 下のフォルダの `.claude/skills` を探す深さ（作業フォルダから）。
const MAX_NESTED_DEPTH: usize = 6;
/// 下のフォルダを探して見るフォルダの数の上限（大きなリポジトリで止まらないため）。
const MAX_NESTED_VISITS: usize = 20_000;
/// スキルのフォルダとして読まない名前（Claude Code が予約している）。
const RESERVED_FOLDERS: [&str; 2] = ["synced", "anthropic-skills"];
/// スキルの本文のファイルの名前。
const SKILL_FILE: &str = "SKILL.md";

#[cfg(test)]
thread_local! {
    /// テストで `Roots::of` に使わせるプラグインのフォルダ（そのテストのスレッドだけ）。
    pub(crate) static TEST_PLUGINS: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// スキルを読む根。テストでは一時フォルダだけを渡します（本物の `~/.claude` に触らない）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Roots {
    pub workspace: PathBuf,
    /// ホーム（`~/.claude/skills`・`~/.claude/commands`・`~/.claude/settings.json`）。
    pub home: Option<PathBuf>,
    /// 追加フォルダ。
    pub added: Vec<PathBuf>,
    /// 管理者の設定のフォルダ（`.claude/skills` と `managed-settings.json` を持つ）。
    pub managed: Option<PathBuf>,
    /// Claude Code のプラグインのフォルダ（`installed_plugins.json` を持つ）。
    pub plugins: Option<PathBuf>,
}

impl Roots {
    /// アプリが使う根（ホーム・管理者・プラグインは、この Mac の物）。テストのビルドでは作業フォルダと追加フォルダだけ。
    pub(crate) fn of(workspace: &Path, added: &[PathBuf]) -> Self {
        let mut roots = Self {
            workspace: workspace.to_owned(),
            added: added.to_vec(),
            ..Self::default()
        };
        if cfg!(test) {
            #[cfg(test)]
            {
                roots.plugins = TEST_PLUGINS.with_borrow(Clone::clone);
            }
            return roots;
        }
        roots.home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        // 管理者の設定のフォルダ（その下の `.claude/skills` が管理者のスキル）。
        roots.managed = Some(PathBuf::from(crate::claude_settings::MANAGED_DIR));
        // Claude Code と同じく、`CLAUDE_CODE_PLUGIN_CACHE_DIR` があればそこ。
        roots.plugins = std::env::var_os("CLAUDE_CODE_PLUGIN_CACHE_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| roots.home.as_ref().map(|home| home.join(".claude/plugins")));
        roots
    }
}

/// どこのスキルか（同じ名前のときの順と、一覧の注に使う）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Managed,
    Personal,
    Project,
    /// 作業フォルダの下のフォルダ（作業フォルダからの場所）。
    Nested(String),
    /// 追加フォルダ。
    Added,
    /// プラグイン（プラグインの名前と、`${CLAUDE_PLUGIN_ROOT}`・`${CLAUDE_PLUGIN_DATA}` の場所と、`${user_config.KEY}` の値）。
    Plugin {
        name: String,
        root: PathBuf,
        data: PathBuf,
        options: Vec<(String, String)>,
        /// リポジトリから来たプラグインか（`plugins::Plugin::is_from_repository`）。
        from_repository: bool,
    },
}

/// 本文のファイルの形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// `<名前>/SKILL.md`（付いているファイルを持てる）。
    Skill,
    /// 前の形のコマンド（`commands/*.md`。前書きは同じ。`name`・`paths` は読まない）。
    Command,
}

/// 前書き（SKILL.md の先頭の `---` で囲んだ YAML）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Front {
    pub name: Option<String>,
    pub description: Option<String>,
    pub when_to_use: Option<String>,
    pub argument_hint: Option<String>,
    /// `$名前` で埋める引数の名前（位置の順）。
    pub arguments: Vec<String>,
    pub disable_model_invocation: bool,
    pub user_invocable: bool,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub paths: Vec<String>,
    /// `context: fork`（`agent` の型の子で本文を動かし、答えを返す。`runtime::run_forked_skill`）。
    pub fork: bool,
    pub agent: Option<String>,
    /// `shell`（本文の中のコマンドを動かすシェル。書いていなければ `None` で、ふだんのシェル）。
    pub shell: Option<SkillShell>,
    /// `hooks` を持つか（hooks はまだ動かさず、使うときに確かめる印にだけ使う）。
    pub hooks: bool,
}

/// 前書きの `shell` の値（Claude Code と同じ 2 つ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillShell {
    /// bash で動かす（利用者のシェルが bash でなくても。`runtime::injected_command_shell`）。
    Bash,
    /// PowerShell のツールがまだ無いので、本文の中のコマンドは動かさず、そう書く。
    PowerShell,
}

impl SkillShell {
    fn from_setting(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "bash" => Some(Self::Bash),
            "powershell" => Some(Self::PowerShell),
            _ => None,
        }
    }
}

/// 読んだスキルの 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Skill {
    /// 呼ぶ名前（プラグインは `<プラグイン>:<名前>`、下のフォルダは `<フォルダ>:<名前>`）。
    pub name: String,
    /// ほかとぶつからないときに使える、素の名前（プラグインのスキル）。
    pub alias: Option<String>,
    /// 一覧と `/` の候補に出す説明（`description`、無ければ本文の最初の行）。
    pub description: String,
    pub front: Front,
    /// 本文のファイル（プラグインの plugin.json に書いたコマンドなら plugin.json）。
    pub file: PathBuf,
    /// plugin.json の `commands` の `content` に書いた本文（ファイルの代わりに使う）。
    pub inline: Option<String>,
    /// `${CLAUDE_SKILL_DIR}`（SKILL.md のあるフォルダ。コマンドはそのファイルのあるフォルダ）。
    pub dir: PathBuf,
    pub scope: Scope,
    pub format: Format,
    /// 設定の `skillOverrides` で決めた見せ方（書いていなければ [`Visibility::On`]）。
    pub visibility: Visibility,
}

/// 設定の `skillOverrides` の値（Claude Code と同じ 4 つ）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Visibility {
    /// 一覧に名前と説明を載せ、`/` の候補にも出す。
    #[default]
    On,
    /// 一覧には名前だけを載せる。
    NameOnly,
    /// 一覧に載せず、モデルは使えない。`/` の候補には出す。
    UserInvocableOnly,
    /// どこにも出さず、名前で呼んでも使えない。
    Off,
}

impl Visibility {
    /// 設定の字から（知らない字は `None`）。
    fn from_setting(text: &str) -> Option<Self> {
        Some(match text {
            "on" => Self::On,
            "name-only" => Self::NameOnly,
            "user-invocable-only" => Self::UserInvocableOnly,
            "off" => Self::Off,
            _ => return None,
        })
    }
}

/// 設定の `skillOverrides` で `off` にしたスキルを、名前で呼んだときの知らせ（モデルが呼んでも、人が `/名前` で打っても
/// 同じ。Claude Code と同じく使えない）。
pub(crate) fn off_message(name: &str) -> String {
    format!(
        "The skill \"{name}\" is turned off by the skillOverrides setting, so it cannot be used."
    )
}

impl Skill {
    /// モデルが自分で使えるか（前書きの `disable-model-invocation` と、設定の `skillOverrides`）。
    pub(crate) fn model_invocable(&self) -> bool {
        !self.front.disable_model_invocation
            && matches!(self.visibility, Visibility::On | Visibility::NameOnly)
    }

    /// 人が `/名前` で使えるか（`/` の候補に出すか）。
    pub(crate) fn user_invocable(&self) -> bool {
        self.front.user_invocable && self.visibility != Visibility::Off
    }

    /// この名前で呼べるか（呼ぶ名前か、素の名前）。
    pub(crate) fn answers_to(&self, name: &str) -> bool {
        self.name == name || self.alias.as_deref() == Some(name)
    }

    /// リポジトリから来たスキルか（作業フォルダから git のいちばん上までの `.claude/skills`・`.claude/commands`・
    /// `.tanacode/…`、下のフォルダの物、リポジトリのプラグインと scope が project のプラグインの物）。本文の中のコマンドは、
    /// スキルの許しでは通さず、出どころを書いて判定に回す（`runtime::skill_text`）。
    pub(crate) fn is_from_repository(&self) -> bool {
        match &self.scope {
            Scope::Project | Scope::Nested(_) => true,
            Scope::Plugin {
                from_repository, ..
            } => *from_repository,
            Scope::Managed | Scope::Personal | Scope::Added => false,
        }
    }

    /// 使うときに、利用者に確かめるか（Claude Code と同じく、`allowed-tools`・`disallowed-tools`・`hooks` を持つ物）。
    pub(crate) fn needs_confirmation(&self) -> bool {
        !self.front.allowed_tools.is_empty()
            || !self.front.disallowed_tools.is_empty()
            || self.front.hooks
    }
}

// ---------------------------------------------------------------- 前書き

/// 前書きと本文に分けます（前書きが無ければ空と全体）。
pub(crate) fn split_front(text: &str) -> (&str, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return ("", text);
    };
    match rest.find("\n---") {
        Some(end) => {
            let body = &rest[end + 4..];
            let body = body.split_once('\n').map_or("", |(_, body)| body);
            (&rest[..end], body)
        }
        None => ("", text),
    }
}

/// 字の値（字・数・真偽）。
fn text_of(value: &Yaml) -> Option<String> {
    let text = match value {
        Yaml::String(text) | Yaml::Real(text) => text.clone(),
        Yaml::Integer(number) => number.to_string(),
        Yaml::Boolean(flag) => flag.to_string(),
        _ => return None,
    };
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// 真偽（Claude Code と同じく `yes`・`no`・`on`・`off`・`1`・`0` も読む）。読めなければ `None`。
fn flag_of(value: &Yaml) -> Option<bool> {
    match value {
        Yaml::Boolean(flag) => Some(*flag),
        Yaml::Integer(1) => Some(true),
        Yaml::Integer(0) => Some(false),
        Yaml::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// 並び（YAML の配列か、空白かカンマで区切った字。かっこの中の空白とカンマでは区切らない）。
fn list_of(value: &Yaml) -> Vec<String> {
    match value {
        Yaml::Array(items) => items.iter().filter_map(text_of).collect(),
        other => text_of(other)
            .map(|text| split_list(&text))
            .unwrap_or_default(),
    }
}

/// `Bash(git add *), Read` のような字を、かっこの外の空白とカンマで区切ります。
fn split_list(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ',' | ' ' | '\t' | '\n' if depth == 0 => {
                if !current.trim().is_empty() {
                    items.push(current.trim().to_owned());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        items.push(current.trim().to_owned());
    }
    items
}

/// 前書きを読みます。壊れた YAML は、前書き無し（既定の値）として読みます（Claude Code と同じ）。
pub(crate) fn parse_front(front: &str) -> Front {
    let mut parsed = Front {
        user_invocable: true,
        ..Front::default()
    };
    let Some(Yaml::Hash(map)) = YamlLoader::load_from_str(front)
        .ok()
        .and_then(|docs| docs.into_iter().next())
    else {
        return parsed;
    };
    let get = |key: &str| map.get(&Yaml::String(key.to_owned()));
    parsed.name = get("name").and_then(text_of);
    parsed.description = get("description").and_then(text_of);
    parsed.when_to_use = get("when_to_use").and_then(text_of);
    parsed.argument_hint = get("argument-hint").and_then(text_of);
    parsed.arguments = get("arguments").map(list_of).unwrap_or_default();
    parsed.disable_model_invocation = get("disable-model-invocation")
        .and_then(flag_of)
        .unwrap_or(false);
    parsed.user_invocable = get("user-invocable").and_then(flag_of).unwrap_or(true);
    parsed.allowed_tools = get("allowed-tools").map(list_of).unwrap_or_default();
    parsed.disallowed_tools = get("disallowed-tools").map(list_of).unwrap_or_default();
    parsed.model = get("model").and_then(text_of);
    parsed.effort = get("effort").and_then(text_of);
    parsed.paths = get("paths").map(list_of).unwrap_or_default();
    parsed.fork = get("context")
        .and_then(text_of)
        .is_some_and(|context| context == "fork");
    parsed.agent = get("agent").and_then(text_of);
    parsed.shell = get("shell")
        .and_then(text_of)
        .and_then(|shell| SkillShell::from_setting(&shell));
    parsed.hooks = get("hooks").is_some_and(|hooks| !matches!(hooks, Yaml::Null | Yaml::BadValue));
    parsed
}

/// 呼ぶ名前に使えるか。Claude Code が断る字（空白・制御の字・見えない字・向きを変える字・私用の字・`<`・`>`）を
/// 含まない物。
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(ch, '<' | '>' | '/' | '\\')
                || matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
                || matches!(ch, '\u{e000}'..='\u{f8ff}')
        })
}

/// 本文の最初の空でない行（見出しの `#` は外す）。
fn first_line(body: &str) -> String {
    body.lines()
        .map(|line| line.trim().trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(MAX_FALLBACK_DESCRIPTION_CHARS)
        .collect()
}

fn read_limited(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BODY_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// 1 つのファイルを読みます。`fallback` は前書きに `name` が無いときの名前（コマンドは、いつもこれ）。
fn load(file: &Path, dir: &Path, fallback: &str, scope: Scope, format: Format) -> Option<Skill> {
    let text = read_limited(file)?;
    let (front_text, body) = split_front(&text);
    let mut front = parse_front(front_text);
    if format == Format::Command {
        // 前の形のコマンドは、`name` と `paths` を読まない（Claude Code と同じ）。
        front.name = None;
        front.paths.clear();
    }
    let name = front.name.clone().unwrap_or_else(|| fallback.to_owned());
    if !valid_name(&name) {
        return None;
    }
    let description = front
        .description
        .clone()
        .unwrap_or_else(|| first_line(body));
    Some(Skill {
        name,
        alias: None,
        description,
        front,
        file: file.to_owned(),
        inline: None,
        dir: dir.to_owned(),
        scope,
        format,
        visibility: Visibility::On,
    })
}

// ---------------------------------------------------------------- 読む場所

/// 並べたフォルダの中身（名前の順）。
fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

/// `dir/*/SKILL.md`。
fn skills_in(dir: &Path, scope: &Scope, found: &mut Vec<Skill>) {
    skills_in_except(dir, scope, &[], found);
}

/// `dir/*/SKILL.md`（`skip` のフォルダは読まない）。
fn skills_in_except(dir: &Path, scope: &Scope, skip: &[PathBuf], found: &mut Vec<Skill>) {
    for folder in entries(dir) {
        let Some(folder_name) = folder.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if RESERVED_FOLDERS.contains(&folder_name) || !folder.is_dir() || skip.contains(&folder) {
            continue;
        }
        if let Some(skill) = load(
            &folder.join(SKILL_FILE),
            &folder,
            folder_name,
            scope.clone(),
            Format::Skill,
        ) {
            found.push(skill);
        }
    }
}

/// `dir` の `*.md`（前の形のコマンド）。下のフォルダは `フォルダ:名前`（Claude Code と同じ）。
fn commands_in(dir: &Path, prefix: &str, scope: &Scope, found: &mut Vec<Skill>) {
    for path in entries(dir) {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.is_dir() {
            commands_in(&path, &format!("{prefix}{stem}:"), scope, found);
        } else if path.extension().is_some_and(|ext| ext == "md")
            && let Some(skill) = load(
                &path,
                dir,
                &format!("{prefix}{stem}"),
                scope.clone(),
                Format::Command,
            )
        {
            found.push(skill);
        }
    }
}

/// 作業フォルダから、git のいちばん上（worktree なら worktree の頭）までのフォルダ（近い物が先）。git の外なら
/// 作業フォルダだけ。
pub(crate) fn project_dirs(workspace: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut current = Some(workspace);
    while let Some(dir) = current {
        dirs.push(dir.to_owned());
        if dir.join(".git").exists() {
            return dirs;
        }
        current = dir.parent();
    }
    // git の外: 作業フォルダだけ。
    vec![workspace.to_owned()]
}

/// プロジェクトのスキルを置くフォルダ（作業フォルダから git のいちばん上まで。`.tanacode/skills` を同じ所の
/// `.claude/skills` より先に）。worktree の頭に `.claude/skills` が無ければ、元のリポジトリの物を足します。
fn project_skill_dirs(workspace: &Path) -> Vec<PathBuf> {
    let dirs = project_dirs(workspace);
    let mut found: Vec<PathBuf> = dirs
        .iter()
        .flat_map(|dir| [dir.join(".tanacode/skills"), dir.join(".claude/skills")])
        .collect();
    if let Some(top) = dirs.last()
        && !top.join(".claude/skills").is_dir()
        && let Some(main) = crate::runtime::main_worktree(top)
    {
        found.push(main.join(".tanacode/skills"));
        found.push(main.join(".claude/skills"));
    }
    found
}

/// プロジェクトの前の形のコマンドを置くフォルダ（`.tanacode/commands` を先に）。
fn project_command_dirs(workspace: &Path) -> Vec<PathBuf> {
    project_dirs(workspace)
        .iter()
        .flat_map(|dir| [dir.join(".tanacode/commands"), dir.join(".claude/commands")])
        .collect()
}

/// 作業フォルダの下のフォルダの `.claude/skills`（作業フォルダそのものと、git が無視するフォルダは見ない）。
fn nested_skill_dirs(workspace: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let walker = ignore::WalkBuilder::new(workspace)
        .max_depth(Some(MAX_NESTED_DEPTH))
        .hidden(true)
        .filter_entry(|entry| entry.file_type().is_some_and(|kind| kind.is_dir()))
        .build();
    for entry in walker.flatten().take(MAX_NESTED_VISITS) {
        let dir = entry.path();
        if dir == workspace {
            continue;
        }
        let skills = dir.join(".claude/skills");
        if skills.is_dir()
            && let Ok(relative) = dir.strip_prefix(workspace)
        {
            let relative = relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            found.push((relative, skills));
        }
    }
    found
}

/// 使えるスキルをすべて読みます。並びは同じ名前のときの順（先の物を使う）で、同じ名前の後の物は捨てます。
pub(crate) fn discover(roots: &Roots) -> Vec<Skill> {
    let mut skills = Vec::new();
    // 1. スキル（管理者 > 個人 > プロジェクト）。
    if let Some(managed) = &roots.managed {
        skills_in(
            &managed.join(".claude/skills"),
            &Scope::Managed,
            &mut skills,
        );
    }
    // スキルのフォルダに置いたプラグインは、素のスキルとしては読まない（プラグインとして読む）。管理者に止められた
    // ときだけ、根の SKILL.md を素のスキルとして読む（文書のとおり。スキルを止めていれば読まない）。
    let plugin_folders: Vec<PathBuf> = match crate::plugins::skills_dir_policy(roots) {
        crate::plugins::SkillsDirPolicy::Blocked { plain_skills: true } => Vec::new(),
        // プラグインの置き場が分からなければプラグインとして読めないので、素のスキルのまま読む。
        _ if roots.plugins.is_none() => Vec::new(),
        _ => crate::plugins::skills_dir_roots(roots)
            .iter()
            .flat_map(|(_, dir)| entries(dir))
            .filter(|folder| crate::plugins::is_plugin_folder(folder))
            .collect(),
    };
    if let Some(home) = &roots.home {
        skills_in_except(
            &home.join(".claude/skills"),
            &Scope::Personal,
            &plugin_folders,
            &mut skills,
        );
    }
    for dir in project_skill_dirs(&roots.workspace) {
        skills_in_except(&dir, &Scope::Project, &plugin_folders, &mut skills);
    }
    // 2. 前の形のコマンド（同じ名前ならスキルを使う）。
    if let Some(managed) = &roots.managed {
        commands_in(
            &managed.join(".claude/commands"),
            "",
            &Scope::Managed,
            &mut skills,
        );
    }
    if let Some(home) = &roots.home {
        commands_in(
            &home.join(".claude/commands"),
            "",
            &Scope::Personal,
            &mut skills,
        );
    }
    for dir in project_command_dirs(&roots.workspace) {
        commands_in(&dir, "", &Scope::Project, &mut skills);
    }
    let mut seen = HashSet::new();
    skills.retain(|skill| seen.insert(skill.name.clone()));
    // 3. 下のフォルダ（ぶつかったときだけ `<フォルダ>:<名前>`。ぶつからなければ素の名前で呼べる）。
    for (relative, dir) in nested_skill_dirs(&roots.workspace) {
        let mut nested = Vec::new();
        skills_in(&dir, &Scope::Nested(relative.clone()), &mut nested);
        for mut skill in nested {
            if seen.contains(&skill.name) {
                skill.name = format!("{relative}:{}", skill.name);
            }
            if seen.insert(skill.name.clone()) {
                skills.push(skill);
            }
        }
    }
    // 4. 追加フォルダ（ぶつかったら `<フォルダの名前>:<名前>`。同じ名前の追加フォルダが 2 つあれば、頭は親のフォルダの
    //    名前から始める。先に足したフォルダが先。Claude Code と同じ）。
    for folder in &roots.added {
        let mut added = Vec::new();
        skills_in(&folder.join(".claude/skills"), &Scope::Added, &mut added);
        commands_in(
            &folder.join(".claude/commands"),
            "",
            &Scope::Added,
            &mut added,
        );
        let prefix = added_prefix(folder, &roots.added);
        for mut skill in added {
            if seen.contains(&skill.name) {
                skill.name = format!("{prefix}:{}", skill.name);
            }
            if seen.insert(skill.name.clone()) {
                skills.push(skill);
            }
        }
    }
    // 管理者の `strictPluginOnlyCustomization` がスキルを止めていれば、利用者とプロジェクトの素のスキルとコマンド
    // （下のフォルダ・追加フォルダの物も）は読まない。管理者の物とプラグインの物は読む（Claude Code と同じ）。
    if crate::plugins::skills_locked(roots) {
        skills.retain(|skill| skill.scope == Scope::Managed);
        seen = skills.iter().map(|skill| skill.name.clone()).collect();
    }
    // 5. プラグイン（`<プラグイン>:<名前>`。素の名前は、ほかに無いときだけ）。
    let plugin_skills: Vec<Skill> = crate::plugins::skills(roots)
        .into_iter()
        .filter(|skill| seen.insert(skill.name.clone()))
        .collect();
    // 素の名前は、ほかのスキルの名前とも、ほかのプラグインの素の名前ともぶつからないときだけ使える。
    let mut bare_counts: HashMap<String, usize> = HashMap::new();
    for alias in plugin_skills.iter().filter_map(|skill| skill.alias.clone()) {
        *bare_counts.entry(alias).or_default() += 1;
    }
    for mut skill in plugin_skills {
        if skill
            .alias
            .as_ref()
            .is_some_and(|alias| seen.contains(alias) || bare_counts[alias] > 1)
        {
            skill.alias = None;
        }
        skills.push(skill);
    }
    // 6. 設定の `skillOverrides`（強い設定のファイルの値を使う）。マーケットプレイスのプラグインには効かない（Claude Code と同じ）。
    let overrides = settings_values(roots, SKILL_OVERRIDES);
    for skill in &mut skills {
        if matches!(skill.scope, Scope::Plugin { .. }) {
            continue;
        }
        if let Some(visibility) = overrides.iter().find_map(|value| {
            value
                .get(&skill.name)
                .and_then(Value::as_str)
                .and_then(Visibility::from_setting)
        }) {
            skill.visibility = visibility;
        }
    }
    skills
}

/// ファイルかフォルダの、変わったかを見る印（書いた時刻と大きさ。無ければ `None`）。
type Stamp = Option<(std::time::SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 読んだスキルの控え（読んだ根・見たファイルとフォルダの印・スキル・読んだ時刻）。
struct Cached {
    roots: Roots,
    watched: Vec<(PathBuf, Stamp)>,
    skills: std::sync::Arc<Vec<Skill>>,
    built: std::time::Instant,
}

/// 依頼の始めに、新しくできた下のフォルダのスキルを探し直す間隔。探し直しは作業フォルダを歩くので重い（フォルダ
/// 4,000 の形で 1 回約 100ms。`tests::控えの重さ` で測った）。見たファイルとフォルダの変化は、間隔に関わらず毎回
/// 確かめる（約 0.2ms）。
const NESTED_RESCAN: std::time::Duration = std::time::Duration::from_secs(30);

/// 読んだスキルの控え（根ごとに 1 つ。いくつもの作業フォルダを開くので、根の数だけ持つ）。
static CACHE: LazyLock<Mutex<Vec<Cached>>> = LazyLock::new(Default::default);
/// 控えておく根の数の上限（超えたら古い物から捨てる）。
const MAX_CACHED_ROOTS: usize = 32;

/// 読むときに見るフォルダと設定のファイル（無い物も。あとで作られたら気付くため）。
fn scanned_paths(roots: &Roots, skills: &[Skill]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for base in roots.managed.iter().chain(roots.home.iter()) {
        paths.push(base.join(".claude/skills"));
        paths.push(base.join(".claude/commands"));
    }
    paths.extend(project_skill_dirs(&roots.workspace));
    paths.extend(project_command_dirs(&roots.workspace));
    for folder in &roots.added {
        paths.push(folder.join(".claude/skills"));
        paths.push(folder.join(".claude/commands"));
    }
    // 設定（skillOverrides・enabledPlugins など）と、入れたプラグインの記録。
    if let Some(managed) = &roots.managed {
        paths.push(managed.join("managed-settings.json"));
    }
    paths.push(roots.workspace.join(".claude/settings.local.json"));
    paths.push(roots.workspace.join(".claude/settings.json"));
    if let Some(home) = &roots.home {
        paths.push(home.join(".claude/settings.json"));
    }
    if let Some(plugins) = &roots.plugins {
        paths.push(plugins.join(crate::plugins::INSTALLED_FILE));
    }
    // 読んだスキルのファイルと、そのフォルダ（付いているファイルや、下のフォルダ・プラグインのスキルが増えたら気付く）。
    for skill in skills {
        paths.push(skill.file.clone());
        paths.push(skill.dir.clone());
        if let Some(parent) = skill.dir.parent() {
            paths.push(parent.to_owned());
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// 使えるスキル（控えから）。見たファイルとフォルダのどれかが変わっていれば、読み直します。依頼の始まりには
/// [`refresh`] で古い控えを捨て、新しくできた下のフォルダも読み直します。
pub(crate) fn cached(roots: &Roots) -> std::sync::Arc<Vec<Skill>> {
    {
        let cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(found) = cache.iter().find(|cached| &cached.roots == roots)
            && found
                .watched
                .iter()
                .all(|(path, known)| &stamp(path) == known)
        {
            return found.skills.clone();
        }
    }
    // 読むのは控えの鍵を放してから（ほかの頼みを待たせない）。
    let skills = std::sync::Arc::new(discover(roots));
    let watched = scanned_paths(roots, &skills)
        .into_iter()
        .map(|path| {
            let known = stamp(&path);
            (path, known)
        })
        .collect();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.retain(|cached| &cached.roots != roots);
    if cache.len() >= MAX_CACHED_ROOTS {
        cache.remove(0);
    }
    cache.push(Cached {
        roots: roots.clone(),
        watched,
        skills: skills.clone(),
        built: std::time::Instant::now(),
    });
    skills
}

/// 依頼の始まりに呼びます。読んでから [`NESTED_RESCAN`] が過ぎた控えを捨て、次の [`cached`] で読み直します（新しく
/// できた下のフォルダのスキルも読む）。
pub(crate) fn refresh(roots: &Roots) {
    refresh_older_than(roots, NESTED_RESCAN);
}

/// 読んでから `age` が過ぎた控えを捨てます（`Duration::ZERO` なら必ず捨てる）。
fn refresh_older_than(roots: &Roots, age: std::time::Duration) {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|cached| &cached.roots != roots || cached.built.elapsed() < age);
}

/// 控えを捨てます（次の [`cached`] で読み直す）。入力欄の `/名前` で呼んだスキルが控えに無いとき（画面は今の
/// ファイルから見つけた）に、Runtime がその場で読み直すのに使います。
pub(crate) fn forget(roots: &Roots) {
    refresh_older_than(roots, std::time::Duration::ZERO);
}

/// 追加フォルダのスキルの、ぶつかったときの頭（フォルダの名前。同じ名前の追加フォルダがほかにあれば、親のフォルダの
/// 名前から始める。例: `../a/cli` と `../b/cli` なら `b/cli`）。
fn added_prefix(folder: &Path, added: &[PathBuf]) -> String {
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let own = name(folder);
    let shared = added
        .iter()
        .filter(|other| other.as_path() != folder && name(other) == own)
        .count()
        > 0;
    match folder
        .parent()
        .map(name)
        .filter(|parent| shared && !parent.is_empty())
    {
        Some(parent) => format!("{parent}/{own}"),
        None => own,
    }
}

/// 設定の、スキルの見せ方の鍵。
const SKILL_OVERRIDES: &str = "skillOverrides";
/// 設定の、一覧に使うコンテキストの割合の鍵。
const LISTING_BUDGET_FRACTION: &str = "skillListingBudgetFraction";
/// 設定の、一覧の 1 つの説明の字の上限の鍵。
const LISTING_MAX_DESC_CHARS: &str = "skillListingMaxDescChars";
/// 一覧の字の数を、決まった数にする環境変数（Claude Code と同じ）。
const LISTING_BUDGET_ENV: &str = "SLASH_COMMAND_TOOL_CHAR_BUDGET";

/// Claude Code が読む設定のファイル（強い順。管理者 > ローカル > プロジェクト > ユーザー。正本は
/// `claude_settings::loaded_files`）の、`key` の値（強い順）。
pub(crate) fn settings_values(roots: &Roots, key: &str) -> Vec<Value> {
    settings_values_scoped(roots, key)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

/// [`settings_values`] と同じ物を、書いてあった設定の段と一緒に返します（管理者の値か、ユーザーの値だけを読むかを
/// 決める所が使う）。
pub(crate) fn settings_values_scoped(
    roots: &Roots,
    key: &str,
) -> Vec<(crate::claude_settings::Scope, Value)> {
    let user = roots.home.as_ref().map(|home| home.join(".claude"));
    crate::claude_settings::loaded_files(
        &roots.workspace,
        user.as_deref(),
        roots.managed.as_deref(),
    )
    .iter()
    .filter_map(|file| {
        let text = std::fs::read_to_string(&file.path).ok()?;
        let value = serde_json::from_str::<Value>(&text).ok()?;
        Some((file.scope, value.get(key)?.clone()))
    })
    .collect()
}

/// 一覧の大きさの決め（設定の `skillListingBudgetFraction`・`skillListingMaxDescChars` と、環境変数
/// `SLASH_COMMAND_TOOL_CHAR_BUDGET`。無ければ Claude Code の既定）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ListingLimits {
    /// 一覧に使う、コンテキストの割合。
    pub fraction: f64,
    /// 一覧の字の数の決まった数（環境変数。あれば割合より先）。
    pub fixed_chars: Option<usize>,
    /// 1 つの説明の字の上限。
    pub max_entry_chars: usize,
}

impl Default for ListingLimits {
    fn default() -> Self {
        Self {
            fraction: LISTING_BUDGET_PERCENT as f64 / 100.0,
            fixed_chars: None,
            max_entry_chars: MAX_ENTRY_CHARS,
        }
    }
}

impl ListingLimits {
    /// 設定と環境変数から読みます。`env` は `SLASH_COMMAND_TOOL_CHAR_BUDGET` の値（テストでは渡す）。
    pub(crate) fn read(roots: &Roots, env: Option<&str>) -> Self {
        let mut limits = Self::default();
        if let Some(fraction) = settings_values(roots, LISTING_BUDGET_FRACTION)
            .iter()
            .find_map(Value::as_f64)
            .filter(|fraction| *fraction > 0.0 && *fraction <= 1.0)
        {
            limits.fraction = fraction;
        }
        if let Some(chars) = settings_values(roots, LISTING_MAX_DESC_CHARS)
            .iter()
            .find_map(Value::as_u64)
            .and_then(|chars| usize::try_from(chars).ok())
        {
            limits.max_entry_chars = chars;
        }
        limits.fixed_chars = env.and_then(|text| text.trim().parse().ok());
        limits
    }

    /// アプリが使う決め（環境変数はこのプロセスの物）。
    pub(crate) fn of(roots: &Roots) -> Self {
        Self::read(roots, std::env::var(LISTING_BUDGET_ENV).ok().as_deref())
    }

    /// コンテキストの大きさ（トークン）から、一覧の字の数の上限。
    pub(crate) fn budget(&self, window_tokens: usize) -> usize {
        self.fixed_chars
            .unwrap_or((window_tokens as f64 * self.fraction * CHARS_PER_TOKEN as f64) as usize)
    }
}

/// 名前（か、素の名前）で探します。
pub(crate) fn find<'a>(skills: &'a [Skill], name: &str) -> Option<&'a Skill> {
    let name = name.trim().trim_start_matches('/');
    skills
        .iter()
        .find(|skill| skill.name == name)
        .or_else(|| skills.iter().find(|skill| skill.answers_to(name)))
}

/// フォルダの名前（無ければ空）。
fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// プラグインのスキルとコマンドを読みます（`plugins.rs` の一覧から）。スキルは `skills/` と plugin.json の `skills`
/// に書いた場所（`<名前>/SKILL.md` を並べたフォルダか、SKILL.md を直に持つフォルダ）と根の SKILL.md、コマンドは
/// `commands/`（か plugin.json の `commands`。フォルダ・ファイル・対応表）。
pub(crate) fn plugin_skills(plugin: &crate::plugins::Plugin) -> Vec<Skill> {
    let root = &plugin.root;
    let scope = Scope::Plugin {
        name: plugin.name.clone(),
        root: root.clone(),
        data: plugin.data.clone(),
        options: plugin.options.clone(),
        from_repository: plugin.is_from_repository(),
    };
    let mut found = Vec::new();
    // プラグインの根の SKILL.md は、`skills/` も plugin.json の `skills` も無いときだけ、ただ 1 つのスキルとして読む
    // （名前は前書きの name、無ければフォルダの名前。文書の Standard layout）。
    if plugin.root_skill()
        && let Some(skill) = load(
            &root.join(SKILL_FILE),
            root,
            &folder_name(root),
            scope.clone(),
            Format::Skill,
        )
    {
        found.push(skill);
    }
    for dir in plugin.skill_dirs() {
        if &dir != root
            && let Some(skill) = load(
                &dir.join(SKILL_FILE),
                &dir,
                &folder_name(&dir),
                scope.clone(),
                Format::Skill,
            )
        {
            found.push(skill);
            continue;
        }
        skills_in(&dir, &scope, &mut found);
    }
    for source in plugin.commands() {
        match source {
            crate::plugins::CommandSource::Dir(dir) => commands_in(&dir, "", &scope, &mut found),
            crate::plugins::CommandSource::File(file) => {
                let stem = file
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dir = file.parent().unwrap_or(root).to_owned();
                if let Some(skill) = load(&file, &dir, &stem, scope.clone(), Format::Command) {
                    found.push(skill);
                }
            }
            crate::plugins::CommandSource::Entry(entry) => {
                if let Some(skill) = command_entry(entry, root, &scope) {
                    found.push(skill);
                }
            }
        }
    }
    // フォルダの中で見つけたスキルとコマンドも、リンクで外を指す物は読まない（plugin.json の本文の物は除く）。
    found.retain(|skill| {
        skill.inline.is_some()
            || (plugin.links_inside(&skill.file) && plugin.links_inside(&skill.dir))
    });
    let prefix = format!("{}:", plugin.name);
    for skill in &mut found {
        // 名前がすでにプラグインの頭で始まっていれば、もう付けない（Claude Code と同じ）。
        let bare = skill
            .name
            .strip_prefix(&prefix)
            .map(str::to_owned)
            .unwrap_or_else(|| skill.name.clone());
        skill.name = format!("{prefix}{bare}");
        skill.alias = Some(bare);
    }
    found
}

/// plugin.json の `commands` の対応表の 1 つを、コマンドとして読みます。`source` のファイルは前書きも読み、対応表に
/// 書いた `description`・`argumentHint`・`model`・`allowedTools` がそれより先です。
fn command_entry(entry: crate::plugins::CommandEntry, root: &Path, scope: &Scope) -> Option<Skill> {
    let manifest = root.join(crate::plugins::MANIFEST);
    let mut skill = match entry.body {
        crate::plugins::CommandBody::File(file) => {
            let dir = file.parent().unwrap_or(root).to_owned();
            load(&file, &dir, &entry.name, scope.clone(), Format::Command)?
        }
        crate::plugins::CommandBody::Inline(content) => {
            if !valid_name(&entry.name) {
                return None;
            }
            Skill {
                name: entry.name.clone(),
                alias: None,
                description: first_line(&content),
                front: Front {
                    user_invocable: true,
                    ..Front::default()
                },
                file: manifest,
                inline: Some(content),
                dir: root.to_owned(),
                scope: scope.clone(),
                format: Format::Command,
                visibility: Visibility::On,
            }
        }
    };
    if let Some(description) = entry.description {
        skill.description = description.clone();
        skill.front.description = Some(description);
    }
    if entry.argument_hint.is_some() {
        skill.front.argument_hint = entry.argument_hint;
    }
    if entry.model.is_some() {
        skill.front.model = entry.model;
    }
    if !entry.allowed_tools.is_empty() {
        skill.front.allowed_tools = entry.allowed_tools;
    }
    Some(skill)
}

// ---------------------------------------------------------------- 一覧

/// 使った回数（アプリを開いている間。一覧があふれたとき、使われていない物から説明を落とすのに使う）。
static USES: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

fn uses_of(name: &str) -> usize {
    USES.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(name)
        .copied()
        .unwrap_or(0)
}

/// 使ったことを数えます。
pub(crate) fn count_use(name: &str) {
    *USES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(name.to_owned())
        .or_default() += 1;
}

/// 一覧の 1 つの説明（`description` と `when_to_use`。`max_chars` 字まで）。
fn entry_text(skill: &Skill, max_chars: usize) -> String {
    let mut text = skill.description.clone();
    if let Some(when) = &skill.front.when_to_use {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(when);
    }
    // `paths` を持つスキルは、当てるファイルを添える（Claude Code は当たるファイルを触ってから一覧に足すが、
    // tanacode-ex はいつも載せる。当たるファイルを読み書きしたときにも知らせる）。
    if !skill.front.paths.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("(for files: {})", skill.front.paths.join(", ")));
    }
    // `<`・`>` は、一覧の中では実体参照にする（Claude Code と同じ）。
    let text = text.replace('<', "&lt;").replace('>', "&gt;");
    text.chars().take(max_chars).collect()
}

/// システムプロンプトに入れる一覧（文と、あふれて説明を落としたスキルの数）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub text: String,
    /// `text` の中で、一覧の行（スキルのファイルの字）が始まる所。前は、使い方の決まった文。
    pub rows_at: usize,
    /// 予算に収めるために説明を落としたスキルの数（`skillOverrides` の `name-only` は数えない）。
    pub dropped: usize,
}

/// システムプロンプトに入れる、モデルが使えるスキルの一覧。`budget` は字の数の上限、`max_entry_chars` は 1 つの説明の
/// 字の上限。使えるスキルが無ければ空。
pub(crate) fn listing(skills: &[Skill], budget: usize, max_entry_chars: usize) -> Listing {
    let usable: Vec<&Skill> = skills
        .iter()
        .filter(|skill| skill.model_invocable())
        .collect();
    if usable.is_empty() {
        return Listing::default();
    }
    let header = format!(
        "\nSkills: these skills hold instructions for particular tasks. When a task matches a skill's description, call {USE_SKILL} with its name (and args, if it takes any) before you start, and follow what it returns. A skill may refer to its supporting files; read them with {USE_SKILL} and file. Skills named <folder>:<name> come from that folder of the workspace; use the one whose folder holds the files you are working on.\n"
    );
    // `skillOverrides` の `name-only` は、初めから名前だけ。
    let mut described: Vec<bool> = usable
        .iter()
        .map(|skill| skill.visibility != Visibility::NameOnly)
        .collect();
    let line = |skill: &Skill, with_description: bool| -> String {
        let mut line = format!("- {}", skill.name);
        if let Some(hint) = &skill.front.argument_hint {
            line.push_str(&format!(" {hint}"));
        }
        if with_description {
            let text = entry_text(skill, max_entry_chars);
            if !text.is_empty() {
                line.push_str(&format!(": {text}"));
            }
        }
        line.push('\n');
        line
    };
    let total = |described: &[bool]| -> usize {
        header.chars().count()
            + usable
                .iter()
                .zip(described)
                .map(|(skill, with)| line(skill, *with).chars().count())
                .sum::<usize>()
    };
    // あふれたら、使われていない物から説明を落とす（名前はいつも残す）。
    let mut order: Vec<usize> = (0..usable.len())
        .filter(|index| described[*index])
        .collect();
    order.sort_by_key(|index| (uses_of(&usable[*index].name), std::cmp::Reverse(*index)));
    let mut dropped = 0;
    for index in order {
        if total(&described) <= budget {
            break;
        }
        described[index] = false;
        dropped += 1;
    }
    let rows_at = header.len();
    let rows: String = usable
        .iter()
        .zip(&described)
        .map(|(skill, with)| line(skill, *with))
        .collect();
    Listing {
        text: header + &rows,
        rows_at,
        dropped,
    }
}

// ---------------------------------------------------------------- 呼ぶ

/// `use_skill` のツールの定義。
pub(crate) fn definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": USE_SKILL,
            "description": "Load a skill listed under \"Skills\" in your instructions and get its instructions, with the arguments filled in. Call it when a task matches a skill's description, then follow what it returns. With file, read one of the skill's supporting files instead (a path relative to the skill's directory, as listed when you loaded the skill).",
            "parameters": {
                "type": "object",
                "properties": {
                    "skill": {"type": "string", "description": "The skill's name as listed (for example \"deploy\" or \"my-plugin:review\")."},
                    "args": {"type": "string", "description": "Arguments for the skill, written as the user would type them after /name."},
                    "file": {"type": "string", "description": "A supporting file to read, relative to the skill's directory. Omit to load the skill itself."}
                },
                "required": ["skill"]
            }
        }
    })
}

/// 本文を埋めるときの変数。
#[derive(Clone, Debug, Default)]
pub(crate) struct Vars {
    /// `${CLAUDE_PROJECT_DIR}`（作業フォルダ）。
    pub project_dir: PathBuf,
    /// `${CLAUDE_SESSION_ID}`（このエージェントの会話の ID。tanacode-ex が保存に使う ID で、どの接続でも同じ形）。
    pub session_id: String,
    /// `${CLAUDE_EFFORT}`（この依頼のエフォート。エージェントの設定で決めていなければ、モデルの既定に任せているので
    /// 空。接続が既定の値を知らせないため）。
    pub effort: String,
}

/// 引数を、shell と同じ引用（`'…'`・`"…"`・`\`）で区切ります。
pub(crate) fn split_args(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = args.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            (Some(_), _) => current.push(ch),
            (None, '\'' | '"') => {
                quote = Some(ch);
                in_word = true;
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    in_word = true;
                }
            }
            (None, ch) if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            (None, ch) => {
                current.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// `$` のすぐ後ろ（`after`）が引数の番号 `$N` なら、その番号。`before` は本文の `$` より前。番号でない字は `None`
/// （字のまま残す）。決まりは Claude Code 2.1.347 からの物です（2.1.356 の出力で確かめた）。
///
/// - 番号は 1 桁だけ。すぐ後ろに英数字か `_` が続く物（`$20`・`$1a`）は番号ではない。
/// - 値段の形（小数の `$1.00` と、3 桁の区切りの `$2,000`）は番号ではない。
/// - 大文字 1〜2 字だけの語のすぐ後ろ（`ID$1`・`US$1`）は番号ではない。ただしコマンドの選び肢（`-C$1`）は番号。
fn positional_index(before: &str, after: &str) -> Option<usize> {
    let word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
    let index = after.chars().next()?.to_digit(10)?;
    let rest = &after[1..];
    if rest.starts_with(word) {
        return None;
    }
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    if rest.strip_prefix('.').is_some_and(|rest| digits(rest) > 0)
        || rest.strip_prefix(',').is_some_and(|rest| digits(rest) == 3)
    {
        return None;
    }
    let head = before.trim_end_matches(|ch: char| ch.is_ascii_uppercase());
    let capitals = before.len() - head.len();
    if (1..=2).contains(&capitals) && !head.ends_with(word) {
        // 選び肢は、語の頭（行の頭・空白・引用符の後ろ）の `-` か `--` に続く物。
        let start = head.trim_end_matches('-');
        let option = (1..=2).contains(&(head.len() - start.len()))
            && (start.is_empty()
                || start
                    .ends_with(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '`')));
        if !option {
            return None;
        }
    }
    usize::try_from(index).ok()
}

/// 本文を、引数と変数で埋めます（Claude Code の置き換えと同じ）。
///
/// - `$ARGUMENTS`（打ったままの全部）・`$ARGUMENTS[N]`・`$N`（0 から数える）・`$名前`（前書きの `arguments`）。
/// - `$N` は 1 桁だけです（10 個目からは `$ARGUMENTS[10]`）。値段（`$20`・`$1.00`）や `ID$1` は字のまま残します
///   （[`positional_index`]）。
/// - 足りない `$N`・`$ARGUMENTS[N]` はそのまま残し、足りない `$名前` は空にします。
/// - 引数の置き場所のすぐ前の `\` 1 つは逃がし（`\$1.00` は `$1.00`）。ほかの `$` の前の `\` は残し、`\\$1` は `\` を
///   2 つとも残して `$1` を埋めます。`${CLAUDE_*}` は `\` があっても埋めます。
/// - `${CLAUDE_SKILL_DIR}`・`${CLAUDE_PROJECT_DIR}`・`${CLAUDE_SESSION_ID}`・`${CLAUDE_EFFORT}`、プラグインなら
///   `${CLAUDE_PLUGIN_ROOT}`・`${CLAUDE_PLUGIN_DATA}`。
/// - 引数があるのに、どの置き場所も受け取らなければ、最後に `ARGUMENTS: <引数>` を足します。
pub(crate) fn fill(skill: &Skill, body: &str, args: &str, vars: &Vars) -> String {
    let words = split_args(args);
    let mut variables: Vec<(String, String)> = vec![
        (
            "CLAUDE_SKILL_DIR".to_owned(),
            skill.dir.display().to_string(),
        ),
        (
            "CLAUDE_PROJECT_DIR".to_owned(),
            vars.project_dir.display().to_string(),
        ),
        ("CLAUDE_SESSION_ID".to_owned(), vars.session_id.clone()),
        ("CLAUDE_EFFORT".to_owned(), vars.effort.clone()),
    ];
    if let Scope::Plugin {
        root,
        data,
        options,
        ..
    } = &skill.scope
    {
        variables.push(("CLAUDE_PLUGIN_ROOT".to_owned(), root.display().to_string()));
        variables.push(("CLAUDE_PLUGIN_DATA".to_owned(), data.display().to_string()));
        // `${user_config.KEY}`（plugin.json の `userConfig` の値。`sensitive` は置き字）。
        variables.extend(
            options
                .iter()
                .map(|(key, value)| (format!("user_config.{key}"), value.clone())),
        );
    }
    // 長い名前を先に（`$file` と `$filename` のような物で、短い方に当てない）。
    let mut names: Vec<(usize, &String)> = skill.front.arguments.iter().enumerate().collect();
    names.sort_by_key(|(_, name)| std::cmp::Reverse(name.len()));
    // `$` のすぐ後ろが引数の置き場所（数字・`ARGUMENTS`・前書きの名前）か。
    let placeholder = |after: &str| {
        after.starts_with(|ch: char| ch.is_ascii_digit())
            || after.starts_with("ARGUMENTS")
            || names.iter().any(|(_, name)| {
                after.starts_with(name.as_str())
                    && !after[name.len()..]
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            })
    };
    let mut out = String::with_capacity(body.len() + args.len());
    let mut received = false;
    let mut rest = body;
    while let Some(at) = rest.find(['$', '\\']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        // 逃がし（Claude Code の 3 つの決まり）: 引数の置き場所のすぐ前の `\` 1 つだけが逃がし、`$` そのものにする。
        // ほかの `$` の前の `\` はそのまま残し（`${CLAUDE_*}` は埋める）、`\\$1` のように 2 つ以上なら、`\` を全部
        // 残して `$1` も埋める。
        if tail.starts_with('\\') {
            let count = tail.chars().take_while(|ch| *ch == '\\').count();
            let next = &tail[count..];
            if count == 1
                && let Some(after_dollar) = next.strip_prefix('$')
                && placeholder(after_dollar)
            {
                out.push('$');
                rest = after_dollar;
            } else {
                out.push_str(&tail[..count]);
                rest = next;
            }
            continue;
        }
        let after = &tail[1..];
        // ${VAR}
        if let Some(inner) = after.strip_prefix('{')
            && let Some(end) = inner.find('}')
            && let Some((_, value)) = variables.iter().find(|(name, _)| name == &inner[..end])
        {
            out.push_str(value);
            rest = &inner[end + 1..];
            continue;
        }
        // $ARGUMENTS[N] と $ARGUMENTS
        if let Some(after_args) = after.strip_prefix("ARGUMENTS") {
            if let Some(inner) = after_args.strip_prefix('[')
                && let Some(end) = inner.find(']')
                && let Ok(index) = inner[..end].parse::<usize>()
            {
                match words.get(index) {
                    Some(word) => {
                        out.push_str(word);
                        received = true;
                    }
                    None => out.push_str(&tail[..1 + "ARGUMENTS".len() + 1 + end + 1]),
                }
                rest = &inner[end + 1..];
                continue;
            }
            out.push_str(args);
            received |= !args.is_empty();
            rest = after_args;
            continue;
        }
        // $N
        if let Some(index) = positional_index(&body[..body.len() - tail.len()], after) {
            match words.get(index) {
                Some(word) => {
                    out.push_str(word);
                    received = true;
                }
                None => out.push_str(&tail[..2]),
            }
            rest = &after[1..];
            continue;
        }
        // $名前
        let named = names.iter().find(|(_, name)| {
            after.starts_with(name.as_str())
                && !after[name.len()..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
        });
        if let Some((index, name)) = named {
            if let Some(word) = words.get(*index) {
                out.push_str(word);
                received = true;
            }
            rest = &after[name.len()..];
            continue;
        }
        out.push('$');
        rest = after;
    }
    out.push_str(rest);
    if !received && !args.trim().is_empty() {
        out.push_str(&format!("\n\nARGUMENTS: {}", args.trim()));
    }
    out
}

/// スキルのフォルダの中の、付いているファイル（スキルのフォルダからの場所。SKILL.md は除く）。
fn supporting_files(skill: &Skill) -> Vec<String> {
    if skill.format != Format::Skill {
        return Vec::new();
    }
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(&skill.dir)
        .max_depth(Some(MAX_FILE_DEPTH))
        .hidden(true)
        .build();
    for entry in walker.flatten() {
        if files.len() >= MAX_LISTED_FILES {
            break;
        }
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&skill.dir) else {
            continue;
        };
        if relative == Path::new(SKILL_FILE) {
            continue;
        }
        files.push(relative.to_string_lossy().into_owned());
    }
    files.sort();
    files
}

/// スキルを使うときに渡す文（本文を引数と変数で埋め、置き場と付いているファイルを添える）。
pub(crate) fn render(skill: &Skill, args: &str, vars: &Vars) -> Option<String> {
    let text = match &skill.inline {
        Some(content) => content.clone(),
        None => {
            let text = read_limited(&skill.file)?;
            split_front(&text).1.to_owned()
        }
    };
    let body = fill(skill, text.trim(), args, vars);
    let mut out = format!(
        "Use the skill \"{}\". Base directory for this skill: {}\n",
        skill.name,
        skill.dir.display()
    );
    let files = supporting_files(skill);
    if !files.is_empty() {
        out.push_str(&format!(
            "Supporting files (read one with {USE_SKILL} and file; run scripts with {}):\n",
            crate::tools::RUN_COMMAND
        ));
        for file in &files {
            out.push_str(&format!("- {file}\n"));
        }
    }
    out.push('\n');
    out.push_str(&body);
    Some(out)
}

// ---------------------------------------------------------------- 本文の中のコマンド（`` !`cmd` ``・` ```! `）

/// 本文の中の、渡す前に動かすコマンドの 1 つ（`text` の中の場所と、コマンド）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShellPlaceholder {
    pub start: usize,
    pub end: usize,
    pub command: String,
}

/// 動かさないときに、コマンドの代わりに入れる字（設定の `disableSkillShellExecution`。Claude Code と同じ字）。
pub(crate) const SHELL_DISABLED_TEXT: &str = "[shell command execution disabled by policy]";
/// 設定の、本文の中のコマンドを止める鍵。
const DISABLE_SHELL_KEY: &str = "disableSkillShellExecution";

/// 本文の中の、渡す前に動かすコマンド（Claude Code と同じ形）。`` !`cmd` `` は、`!` が行の頭か空白のすぐ後ろに
/// あるときだけ（`` KEY=!`cmd` `` は字のまま）。` ```! ` で始まり ` ``` ` で閉じる囲みは、中の行をまとめて 1 つの
/// コマンドにする。
pub(crate) fn shell_placeholders(text: &str) -> Vec<ShellPlaceholder> {
    let mut found = Vec::new();
    let mut offset = 0;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        if line.trim_end_matches(['\n', '\r']) == "```!" {
            let mut command = String::new();
            let mut end = offset;
            let mut closed = false;
            let mut line_break = 0;
            for body in lines.by_ref() {
                end += body.len();
                let content = body.trim_end_matches(['\n', '\r']);
                if content.trim() == "```" {
                    closed = true;
                    // 閉じる行の改行は残す（出力のあとの行を、つなげない）。
                    line_break = body.len() - content.len();
                    break;
                }
                command.push_str(body);
            }
            if closed {
                found.push(ShellPlaceholder {
                    start,
                    end: end - line_break,
                    command: command.trim_end().to_owned(),
                });
                offset = end;
            } else {
                // 閉じていない囲みは字のまま（後ろの行はもう読んだので、場所だけ進める）。
                offset = end;
            }
            continue;
        }
        let bytes = line.as_bytes();
        let mut at = 0;
        while let Some(found_at) = line[at..].find("!`") {
            let bang = at + found_at;
            let before_ok = bang == 0 || line[..bang].ends_with(char::is_whitespace);
            let after = bang + 2;
            let close = line[after..].find('`').map(|end| after + end);
            match close {
                Some(close) if before_ok && close > after && !line[after..close].contains('\n') => {
                    found.push(ShellPlaceholder {
                        start: start + bang,
                        end: start + close + 1,
                        command: line[after..close].to_owned(),
                    });
                    at = close + 1;
                }
                _ => at = after.min(bytes.len()),
            }
        }
    }
    found
}

/// 本文の中のコマンドを、`outputs`（同じ順）で置き換えます。
pub(crate) fn replace_placeholders(
    text: &str,
    placeholders: &[ShellPlaceholder],
    outputs: &[String],
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (placeholder, output) in placeholders.iter().zip(outputs) {
        out.push_str(&text[at..placeholder.start]);
        out.push_str(output);
        at = placeholder.end;
    }
    out.push_str(&text[at..]);
    out
}

/// スキルの本文の中のコマンドを動かすか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InlineShell {
    /// 動かす（権限の決まりと判定は、このあと通す）。
    Allowed,
    /// 設定の `disableSkillShellExecution` が止めている。
    Disabled,
    /// 止めると書いてあるかもしれない設定が、あるのに読めない（そのファイル）。動かさない。
    Unreadable(PathBuf),
    /// worktree の git の置き場が無い・読めない・壊れていて、元のチェックアウトの `settings.local.json` を確かめられない
    /// （その worktree の `.git`）。動かさない。
    LostCheckout(PathBuf),
}

/// 設定ファイル `path` の `disableSkillShellExecution`。ファイルが無い・空・鍵が無いなら `Ok(None)`。あるのに読めない
/// （許可が無い・JSON でない・値が真偽でない）なら `Err`。
fn read_shell_switch(path: &Path) -> Result<Option<bool>, PathBuf> {
    use std::io::ErrorKind;
    let unreadable = || path.to_owned();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(_) => return Err(unreadable()),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let settings: serde_json::Map<String, Value> =
        serde_json::from_str(&text).map_err(|_| unreadable())?;
    match settings.get(DISABLE_SHELL_KEY) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(unreadable()),
    }
}

/// 管理者の設定の `disableSkillShellExecution`。どれか 1 つでも `true` なら `true`。
fn managed_shell_switch(managed: &Path) -> Result<Option<bool>, PathBuf> {
    let mut value = None;
    let mut unreadable = None;
    for path in crate::claude_settings::managed_files(managed) {
        match read_shell_switch(&path) {
            Ok(Some(true)) => return Ok(Some(true)),
            Ok(found) => value = value.or(found),
            Err(path) => unreadable = unreadable.or(Some(path)),
        }
    }
    let drop_in = managed.join(crate::claude_settings::MANAGED_DROP_IN);
    if drop_in.is_dir() && std::fs::read_dir(&drop_in).is_err() {
        unreadable = unreadable.or(Some(drop_in));
    }
    match unreadable {
        Some(path) => Err(path),
        None => Ok(value),
    }
}

/// `.claude/settings.local.json` の置き場（強い順）。Claude Code と同じく、git のいちばん上（worktree なら元の
/// チェックアウト）の物が先で、作業フォルダに残っている物が次。git の外・いちばん上がホーム・Windows・いちばん上か
/// その `.git`・`.claude` がほかの利用者の物・worktree の元が分からないなら、作業フォルダの物だけ。worktree の git の
/// 置き場が無い・読めない・壊れているなら、その `.git` を `Err` で返す。
fn local_settings_files(roots: &Roots) -> Result<Vec<PathBuf>, PathBuf> {
    use crate::runtime::{MainWorktree, is_own_checkout};
    const LOCAL: &str = ".claude/settings.local.json";
    let here = roots.workspace.join(LOCAL);
    let dirs = project_dirs(&roots.workspace);
    let Some(top) = dirs.last() else {
        return Ok(vec![here]);
    };
    let root = match crate::runtime::trace_main_worktree(top).map_err(|_| top.join(".git"))? {
        MainWorktree::Itself => top.clone(),
        MainWorktree::Found(main) => main,
        MainWorktree::Unknown => return Ok(vec![here]),
    };
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let is_home = roots
        .home
        .as_deref()
        .is_some_and(|home| real(home) == real(&root));
    if cfg!(windows) || is_home || real(&root) == real(&roots.workspace) || !is_own_checkout(&root)
    {
        return Ok(vec![here]);
    }
    Ok(vec![root.join(LOCAL), here])
}

/// このスキルの本文の中のコマンドを動かすか（設定の `disableSkillShellExecution`。管理者のスキルには効かない）。
/// `user_dir` は利用者の設定のフォルダ（`claude_settings::Roots::user_dir` で選んだ物）。
///
/// - 管理者の `true` は、ほかの設定の `false` で戻せない。
/// - 利用者の `true` は、`settings.local.json` の `false` でだけ戻せる。プロジェクトの `settings.json` の `false`
///   （リポジトリから来る物）では戻せない（Claude Code 2.1.353 から）。
/// - 管理者・利用者・`settings.local.json` のどれかが、あるのに読めなければ、書いてあった `true` を見落とさないよう
///   動かさない（Claude Code は読めないファイルを飛ばして動かす。tanacode-ex の決め）。worktree の git の
///   置き場が無い・読めない・壊れているときも、元の `settings.local.json` を確かめられないので同じ。プロジェクトの `settings.json` は
///   リポジトリの物なので、読めなければ Claude Code と同じく書いていないものとして扱う。
pub(crate) fn inline_shell(roots: &Roots, user_dir: Option<&Path>, skill: &Skill) -> InlineShell {
    if skill.scope == Scope::Managed {
        return InlineShell::Allowed;
    }
    match shell_switch(roots, user_dir) {
        Ok(true) => InlineShell::Disabled,
        Ok(false) => InlineShell::Allowed,
        Err(unknown) => unknown,
    }
}

/// 設定を合わせた `disableSkillShellExecution`（決まりは [`inline_shell`]）。確かめられない設定があれば、その訳。
fn shell_switch(roots: &Roots, user_dir: Option<&Path>) -> Result<bool, InlineShell> {
    let read = |path: &Path| read_shell_switch(path).map_err(InlineShell::Unreadable);
    let managed = match &roots.managed {
        Some(managed) => managed_shell_switch(managed).map_err(InlineShell::Unreadable)?,
        None => None,
    };
    if managed == Some(true) {
        return Ok(true);
    }
    let user = match user_dir {
        Some(dir) => read(&dir.join("settings.json"))?,
        None => None,
    };
    let mut local = None;
    for path in local_settings_files(roots).map_err(InlineShell::LostCheckout)? {
        local = read(&path)?;
        if local.is_some() {
            break;
        }
    }
    if let Some(value) = managed.or(local) {
        return Ok(value);
    }
    let project = read_shell_switch(&roots.workspace.join(".claude/settings.json"));
    Ok(user == Some(true) || project == Ok(Some(true)))
}

/// 終わりのコード 1 を、ふつうの結果（見つからなかった・違いがあった）として読むコマンド（Claude Code の Bash と同じ）。
const BENIGN_EXIT_ONE: [&str; 8] = ["grep", "rg", "egrep", "fgrep", "find", "diff", "test", "["];
/// 終わりのコード 1 を、ふつうの結果として読む git のサブコマンド。
const BENIGN_GIT_EXIT_ONE: [&str; 2] = ["diff", "grep"];

/// コマンドの終わりのコードが、失敗か（0 以外。検索と比べるコマンドの 1 は除く。Claude Code と同じ）。
pub(crate) fn shell_failed(command: &str, code: Option<i32>) -> bool {
    match code {
        Some(0) => false,
        Some(1) => {
            let last = command
                .rsplit(['|', ';', '&', '\n'])
                .next()
                .unwrap_or(command);
            let mut words = strip_wrappers(last.trim()).split_whitespace();
            let first = words.next().unwrap_or_default();
            let first = first.rsplit('/').next().unwrap_or(first);
            !(BENIGN_EXIT_ONE.contains(&first)
                || (first == "git"
                    && words
                        .next()
                        .is_some_and(|sub| BENIGN_GIT_EXIT_ONE.contains(&sub))))
        }
        _ => true,
    }
}

// ---------------------------------------------------------------- 当てるファイル（`paths`）

/// スキルの `paths` が、作業フォルダ（`workspace`）の中のファイル `path` に当たるか（形は path-specific rules と同じ
/// gitignore の書き方。作業フォルダからの場所で当てる）。`paths` の無いスキルは当たらない。
pub(crate) fn paths_match(skill: &Skill, workspace: &Path, path: &Path) -> bool {
    if skill.front.paths.is_empty() {
        return false;
    }
    // 作業フォルダとパスの両方を整えてから当てる（`..`・`.` と、`/var` と `/private/var` のようなリンクの違い）。
    // まだ無いファイル（書く前）も、あるいちばん近い上のフォルダのリンクをたどってから、残りをつなぐ。
    let normalize = |path: &Path| {
        let lexical = crate::outside_reads::lexical(path);
        let mut base = lexical.as_path();
        let mut rest = Vec::new();
        loop {
            if let Ok(real) = base.canonicalize() {
                return rest.iter().rev().fold(real, |path, part| path.join(part));
            }
            match (base.parent(), base.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_owned());
                    base = parent;
                }
                _ => return lexical.clone(),
            }
        }
    };
    let workspace = &normalize(workspace);
    let path = normalize(path);
    let Ok(relative) = path.strip_prefix(workspace) else {
        return false;
    };
    let mut builder = ignore::gitignore::GitignoreBuilder::new(workspace);
    for pattern in &skill.front.paths {
        let _ = builder.add_line(None, pattern);
    }
    let Ok(matcher) = builder.build() else {
        return false;
    };
    matcher
        .matched_path_or_any_parents(relative, false)
        .is_ignore()
}

/// 付いているファイルを読みます（スキルのフォルダの外は読まない）。
pub(crate) fn read_supporting_file(skill: &Skill, file: &str) -> Result<String, String> {
    let base = skill
        .dir
        .canonicalize()
        .map_err(|error| format!("{}: {error}", skill.dir.display()))?;
    let path = base
        .join(file)
        .canonicalize()
        .map_err(|error| format!("{file}: {error}"))?;
    if !path.starts_with(&base) || skill.format != Format::Skill {
        return Err(format!(
            "{file} is not inside the skill's directory ({}).",
            base.display()
        ));
    }
    let meta = std::fs::metadata(&path).map_err(|error| format!("{file}: {error}"))?;
    if !meta.is_file() {
        return Err(format!("{file} is not a file."));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{file} is larger than {} KB. Read it with run_command if you need it.",
            MAX_FILE_BYTES / 1024
        ));
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("{file}: {error}"))?;
    String::from_utf8(bytes).map_err(|_| {
        format!("{file} is not a text file. If it is a script, run it with run_command.")
    })
}

// ---------------------------------------------------------------- 圧縮のあと

/// 圧縮のあとに添え直す、1 つのスキルの本文のトークンの上限（Claude Code と同じ 5,000）。
pub(crate) const MAX_CARRIED_TOKENS: usize = 5_000;
/// 圧縮のあとに添え直す、スキルの本文の合わせたトークンの上限（Claude Code と同じ 25,000）。
pub(crate) const MAX_CARRIED_TOTAL_TOKENS: usize = 25_000;

/// `text` の頭から、トークンの見積もり（`compact::estimate_text`）が `limit` に収まる所まで。
fn head_within(text: &str, limit: usize) -> &str {
    // `estimate_text` と同じ数え方（英数字は 4 字で 1、ほかは 1 字で 1）を、頭から足していく。
    let (mut ascii, mut other, mut end) = (0usize, 0usize, 0usize);
    for (at, ch) in text.char_indices() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
        if ascii.div_ceil(4) + other > limit {
            break;
        }
        end = at + ch.len_utf8();
    }
    &text[..end]
}

/// 会話を消す前の履歴で使ったスキル（`use_skill` で本文を読んだ物。付いているファイルは除く）の本文を、再開の文に
/// 添える節にします。新しく使った物を先に、1 つ [`MAX_CARRIED_TOKENS`]・合わせて [`MAX_CARRIED_TOTAL_TOKENS`] まで
/// （Claude Code と同じ）。同じスキルは新しい物だけ。使っていなければ空。
pub(crate) fn carried_over(history: &[crate::runtime::Message]) -> String {
    use crate::runtime::Message;
    // `use_skill` の呼び出しの id と、`file` を付けたか。
    let mut calls: HashMap<&str, (&str, bool)> = HashMap::new();
    for message in history {
        if let Message::Assistant { calls: made, .. } = message {
            for call in made.iter().filter(|call| call.name == USE_SKILL) {
                let file = call.arguments["file"]
                    .as_str()
                    .is_some_and(|file| !file.trim().is_empty());
                let skill = call.arguments["skill"].as_str().unwrap_or_default();
                calls.insert(call.id.as_str(), (skill, file));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut used = Vec::new();
    for message in history.iter().rev() {
        let found = match message {
            // モデルが `use_skill` で読んだ物。
            Message::Tool {
                id,
                name,
                content,
                is_error: false,
                ..
            } if name == USE_SKILL => match calls.get(id.as_str()).copied() {
                Some((skill, false)) => Some((skill, content.as_str())),
                _ => None,
            },
            // 人が入力欄の `/名前` で呼んだ物（会話の記録の型 `Message::Skill` で見分ける。字では見分けない）。
            Message::Skill { name, prompt } => Some((name.as_str(), prompt.as_str())),
            _ => None,
        };
        if let Some((skill, content)) = found
            && seen.insert(skill)
        {
            used.push((skill, content));
        }
    }
    if used.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "\n\n## Skills you used before the reset\nThese skills were loaded in the previous conversation. Keep following them where they still apply; call use_skill again to reload one in full.\n",
    );
    let mut left = MAX_CARRIED_TOTAL_TOKENS;
    for (skill, content) in used {
        if left == 0 {
            break;
        }
        let kept = head_within(content, MAX_CARRIED_TOKENS.min(left));
        left = left.saturating_sub(crate::compact::estimate_text(kept));
        text.push_str(&format!("\n### {skill}\n{kept}\n"));
        if kept.len() < content.len() {
            text.push_str("[cut: call use_skill to read the rest]\n");
        }
    }
    text
}

// ---------------------------------------------------------------- そのターンの許し

/// `allowed-tools`・`disallowed-tools` の 1 つ（Claude Code の権限の書き方のうち、今読める物）。
#[derive(Clone, Debug, PartialEq, Eq)]
enum Rule {
    /// ツールそのもの（tanacode-ex の名前か、`mcp__<サーバー>`・`mcp__<サーバー>__<ツール>`）。
    Tool(String),
    /// `Bash(…)` のコマンド（`*` はどの字の並びにも当たる。前の形の `…:*` は頭が当たればよい）。
    Command(String),
    /// `WebFetch(domain:…)` のホスト。
    WebDomain(String),
}

/// 1 つの書き方を読みます。読めない書き方（`Read(./src/**)` のようなファイルの決まりなど）は、何も
/// 許さない（確認はふだんどおり出る）。
fn rules_of(entry: &str, skill: &Skill, vars: &Vars) -> Vec<Rule> {
    let entry = entry.trim();
    let (head, inner) = match entry.split_once('(') {
        Some((head, rest)) => (head.trim(), rest.strip_suffix(')').map(str::trim)),
        None => (entry, None),
    };
    match inner {
        None => crate::persona::tool_names(head)
            .into_iter()
            .map(Rule::Tool)
            .collect(),
        Some(pattern) if head == "Bash" => {
            // `${CLAUDE_SKILL_DIR}`・`${CLAUDE_PROJECT_DIR}`、プラグインなら `${CLAUDE_PLUGIN_ROOT}`・
            // `${CLAUDE_PLUGIN_DATA}` は、Bash の決まりの中でも埋める（Claude Code と同じ）。
            let mut pattern = pattern
                .replace("${CLAUDE_SKILL_DIR}", &skill.dir.display().to_string())
                .replace(
                    "${CLAUDE_PROJECT_DIR}",
                    &vars.project_dir.display().to_string(),
                );
            if let Scope::Plugin { root, data, .. } = &skill.scope {
                pattern = pattern
                    .replace("${CLAUDE_PLUGIN_ROOT}", &root.display().to_string())
                    .replace("${CLAUDE_PLUGIN_DATA}", &data.display().to_string());
            }
            vec![Rule::Command(pattern)]
        }
        Some(pattern) if head == "WebFetch" => pattern
            .strip_prefix("domain:")
            .map(|host| vec![Rule::WebDomain(host.trim().to_ascii_lowercase())])
            .unwrap_or_default(),
        Some(_) => Vec::new(),
    }
}

/// `*` だけを使う形（`*` はどの字の並びにも当たる）で、`text` 全体が `pattern` に当たるか。
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    for (index, part) in parts.iter().enumerate() {
        if index == 0 {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
        } else if index == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// 書き出し先・読み込み元にしても確かめない先（ファイルが後ろに無い。Claude Code と同じ）。
const UNCHECKED_TARGETS: [&str; 3] = ["/dev/null", "/dev/stdout", "/dev/stderr"];
/// 当てる前に外す前置き（Claude Code と同じ。どれも後ろの引数をコマンドとして動かす）。
const WRAPPERS: [&str; 8] = [
    "timeout", "time", "nice", "nohup", "stdbuf", "command", "builtin", "noglob",
];

/// ヒアドキュメント（`<<WORD` の次の行から `WORD` の行まで）の中身を外します（中身はコマンドではない）。
/// `<<WORD` の字はその行に残します。
fn strip_heredocs(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut lines = command.split_inclusive('\n');
    // 算術（`$((…))`・`((…))`）の深さ。中の `<<` は左へずらす演算で、ヒアドキュメントではない。
    let mut arithmetic = 0usize;
    while let Some(line) = lines.next() {
        out.push_str(line);
        // 引用の外の `<<`（`<<<` のヒアストリングは除く）の後ろの言葉が、終わりの印。
        let mut delimiters = Vec::new();
        let mut quote: Option<char> = None;
        let chars: Vec<char> = line.chars().collect();
        let mut at = 0;
        while at < chars.len() {
            let ch = chars[at];
            match (quote, ch) {
                (Some(open), _) if ch == open => quote = None,
                (Some(_), _) => {}
                (None, '\'' | '"') => quote = Some(ch),
                (None, '(') if chars.get(at + 1) == Some(&'(') => {
                    arithmetic += 1;
                    at += 2;
                    continue;
                }
                (None, ')') if arithmetic > 0 && chars.get(at + 1) == Some(&')') => {
                    arithmetic -= 1;
                    at += 2;
                    continue;
                }
                (None, '<') if arithmetic > 0 => {}
                (None, '<')
                    if chars.get(at + 1) == Some(&'<') && chars.get(at + 2) != Some(&'<') =>
                {
                    let mut rest = at + 2;
                    let tabs = chars.get(rest) == Some(&'-');
                    if tabs {
                        rest += 1;
                    }
                    while chars
                        .get(rest)
                        .is_some_and(|ch| ch.is_whitespace() && *ch != '\n')
                    {
                        rest += 1;
                    }
                    let word: String = chars[rest..]
                        .iter()
                        .take_while(|ch| {
                            !ch.is_whitespace() && !matches!(ch, ';' | '&' | '|' | '<' | '>')
                        })
                        .filter(|ch| !matches!(ch, '\'' | '"' | '\\'))
                        .collect();
                    if !word.is_empty() {
                        delimiters.push((word, tabs));
                    }
                    at = rest;
                    continue;
                }
                (None, '<') if chars.get(at + 1) == Some(&'<') => at += 2,
                _ => {}
            }
            at += 1;
        }
        // 中身を飛ばす（終わりの印の行も飛ばす）。
        for (word, tabs) in delimiters {
            for body in lines.by_ref() {
                let body = body.trim_end_matches(['\n', '\r']);
                let body = if tabs {
                    body.trim_start_matches('\t')
                } else {
                    body
                };
                if body == word {
                    break;
                }
            }
        }
    }
    out
}

/// 読んだコマンド（区切ったコマンドと、確かめの要る書き出し先・読み込み元）。
struct Parsed {
    parts: Vec<String>,
    /// `> file`・`>> file`・`2> file`・`&> file`・`<> file` のように、ファイルに書く先がある（[`UNCHECKED_TARGETS`] と、
    /// `2>&1` のようなファイル記述子の形は除く）。先の無い読み込み（`cat <`）もここに入れる（読めない物）。
    writes: bool,
    /// `< file` の読み込み元（[`UNCHECKED_TARGETS`] と、ヒアドキュメント・ヒアストリングは除く）。作業フォルダの中なら
    /// スキルの許しで通す（Claude Code と同じ）。
    reads: Vec<String>,
}

/// 作業フォルダを変えるコマンド（後ろの読み込み元の相対パスが、作業フォルダからと言えなくなる）。
const CHANGES_DIRECTORY: [&str; 3] = ["cd", "pushd", "popd"];

impl Parsed {
    /// 読み込み元が、どれも作業フォルダか追加フォルダ（`roots`。先頭が作業フォルダ）の中のすでにあるファイルか。
    /// 作業フォルダを変えるコマンドがあれば、相対パスの先が決まらないので中と見ない。
    fn reads_inside(&self, roots: &[PathBuf]) -> bool {
        if self.reads.is_empty() {
            return true;
        }
        let moves = self.parts.iter().any(|part| {
            part.split_whitespace()
                .next()
                .is_some_and(|word| CHANGES_DIRECTORY.contains(&word))
        });
        !moves
            && self
                .reads
                .iter()
                .all(|path| crate::tools::reads_inside(roots, path))
    }
}

/// 書き出し先・読み込み元の言葉（`at` から、空白と区切りの前まで）を読み、次の位置を返します。
fn redirect_target(chars: &[char], mut at: usize) -> (String, usize) {
    while chars.get(at).is_some_and(|ch| *ch == ' ' || *ch == '\t') {
        at += 1;
    }
    let mut word = String::new();
    let mut quote: Option<char> = None;
    while let Some(&ch) = chars.get(at) {
        match (quote, ch) {
            (Some(open), _) if ch == open => quote = None,
            (Some(_), _) => word.push(ch),
            (None, '\'' | '"') => quote = Some(ch),
            (None, ch)
                if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '<' | '>' | '(' | ')') =>
            {
                break;
            }
            (None, ch) => word.push(ch),
        }
        at += 1;
    }
    (word, at)
}

/// 複合コマンドを、Claude Code と同じ区切り（`&&`・`||`・`;`・`|`・`|&`・`&`・改行）で、引用の外だけで分けます。
/// `2>&1`・`>&2`・`&>` のような書き出しの `&` では区切りません。ヒアドキュメントの中身は外します。中にコマンドの
/// 置き換え（`$(…)`・`` `…` ``）・かっこ・閉じていない引用があるか、`&&`・`||` の後ろが空なら、読めない物として
/// `None`（許しの決まりでは通さない）。
fn parse_command(command: &str) -> Option<Parsed> {
    let text = strip_heredocs(command);
    let chars: Vec<char> = text.chars().collect();
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut dangling = false;
    let mut writes = false;
    let mut reads = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let ch = chars[at];
        let next = chars.get(at + 1).copied();
        match (quote, ch) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (Some('"'), '"') => quote = None,
            (Some('"'), '\\') => {
                current.push(ch);
                if let Some(next) = next {
                    current.push(next);
                }
                at += 2;
                continue;
            }
            // 二重引用の中のコマンドの置き換えも、読めない物にする。
            (Some('"'), '`') => return None,
            (Some('"'), '$') if next == Some('(') => return None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            (None, '\\') => {
                current.push(ch);
                if let Some(next) = next {
                    current.push(next);
                }
                at += 2;
                continue;
            }
            (None, '`' | '(' | ')') => return None,
            (None, '$') if next == Some('(') => return None,
            // 書き出しと読み込み（`>`・`>>`・`>|`・`<`・`<<`・`<<<`・`>&N`・`<&N`）。
            // 書き出しの部分（演算子と先）は、当てるコマンドの字から外す（`git status 2>&1` は `git status`）。
            (None, '>' | '<') => {
                // 前のファイル記述子の数（`2>` の `2`）も外す。
                let digits = current
                    .chars()
                    .rev()
                    .take_while(char::is_ascii_digit)
                    .count();
                let fd_start = current.len() - digits;
                if digits > 0 && current[..fd_start].ends_with(char::is_whitespace) {
                    current.truncate(fd_start);
                }
                at += 1;
                let mut heredoc = false;
                // `>` を含む形（`>`・`>>`・`<>`）は書く。`<` だけなら読む。
                let mut writing = ch == '>';
                while let Some(&more) = chars.get(at) {
                    if more == '>' || more == '<' || more == '|' {
                        heredoc |= ch == '<' && more == '<';
                        writing |= more == '>';
                        at += 1;
                    } else {
                        break;
                    }
                }
                // ファイル記述子の形（`2>&1`・`>&2`・`<&3`・`>&-`）は書く先が無い。
                if chars.get(at) == Some(&'&')
                    && chars
                        .get(at + 1)
                        .is_some_and(|ch| ch.is_ascii_digit() || *ch == '-')
                {
                    at += 2;
                    while chars.get(at).is_some_and(char::is_ascii_digit) {
                        at += 1;
                    }
                    continue;
                }
                let (target, after) = redirect_target(&chars, at);
                at = after;
                // ヒアドキュメント・ヒアストリングの言葉は書く先・読む先ではない。
                if !heredoc && !UNCHECKED_TARGETS.contains(&target.as_str()) {
                    if writing || target.is_empty() {
                        writes = true;
                    } else {
                        reads.push(target);
                    }
                }
                dangling = false;
                continue;
            }
            // `&>`・`&>>`（標準出力とエラーの両方をファイルへ）。
            (None, '&') if next == Some('>') => {
                at += 1;
                continue;
            }
            (None, '&' | '|' | ';' | '\n') => {
                // `&&`・`||` は後ろが空なら読めない。`|&` は 2 字の区切り。
                let (double, chain) = match (ch, next) {
                    ('&', Some('&')) | ('|', Some('|')) => (true, true),
                    ('|', Some('&')) => (true, false),
                    _ => (false, false),
                };
                at += if double { 2 } else { 1 };
                parts.push(std::mem::take(&mut current));
                dangling = chain;
                continue;
            }
            _ => {}
        }
        current.push(ch);
        if !ch.is_whitespace() {
            dangling = false;
        }
        at += 1;
    }
    if quote.is_some() || dangling {
        return None;
    }
    parts.push(current);
    Some(Parsed {
        parts: parts
            .iter()
            .map(|part| strip_wrappers(part.trim()).to_owned())
            .filter(|part| !part.is_empty())
            .collect(),
        writes,
        reads,
    })
}

/// 前置き（[`WRAPPERS`]）を外したコマンド（`timeout 30 npm test` は `npm test`）。前置きの後ろの、`-` で始まる
/// 引数と、`timeout` の時間・`nice -n` の数は飛ばします。`command -v`（探すだけ）は外しません。
fn strip_wrappers(command: &str) -> &str {
    let mut rest = command.trim_start();
    loop {
        let (word, after) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(word, after)| (word, after.trim_start()));
        if !WRAPPERS.contains(&word) || after.is_empty() {
            return rest;
        }
        if word == "command" && after.starts_with("-v") {
            return rest;
        }
        let mut next = after;
        // 前置きの引数（`-n 10`・`-oL`・`-s KILL`・`30s` など）。
        loop {
            let (arg, tail) = next
                .split_once(char::is_whitespace)
                .map_or((next, ""), |(arg, tail)| (arg, tail.trim_start()));
            let takes_value = matches!(
                (word, arg),
                ("nice", "-n")
                    | ("timeout", "-s" | "-k" | "--signal" | "--kill-after")
                    | ("stdbuf", "-i" | "-o" | "-e")
            );
            let duration =
                word == "timeout" && arg.chars().next().is_some_and(|ch| ch.is_ascii_digit());
            if arg.starts_with('-') || duration {
                next = tail;
                if takes_value {
                    next = next
                        .split_once(char::is_whitespace)
                        .map_or("", |(_, tail)| tail.trim_start());
                }
                if duration {
                    break;
                }
                continue;
            }
            break;
        }
        rest = next;
    }
}

/// 断りの決まりに当てる、コマンドの中のすべてのコマンド（区切り・コマンドの置き換え・かっこの中・`for` などの本体も
/// 含める。ヒアドキュメントの中身は含めない。前置きは外す。読めない書き方でも、分けられる所までは分ける）。
fn all_subcommands(command: &str) -> Vec<String> {
    const KEYWORDS: [&str; 10] = [
        "do", "then", "else", "elif", "if", "while", "until", "!", "time", "{",
    ];
    let text = strip_heredocs(command);
    // `2>&1`・`&>` の `&` では区切らない。
    let text = text
        .replace(">&", ">")
        .replace("<&", "<")
        .replace("&>", ">");
    let loose: String = text
        .chars()
        .map(|ch| match ch {
            '`' | '(' | ')' | '{' | '}' | '&' | '|' | ';' | '\n' => ';',
            other => other,
        })
        .collect();
    let loose = loose.replace('$', " ");
    loose
        .split(';')
        .map(|part| {
            let mut part = part.trim();
            // `do git clean -f` のような、組み立ての言葉の後ろのコマンド。
            while let Some(rest) = KEYWORDS.iter().find_map(|word| {
                part.strip_prefix(word)
                    .filter(|rest| rest.starts_with(char::is_whitespace))
            }) {
                part = rest.trim_start();
            }
            strip_wrappers(part.trim_matches(|ch| ch == '"' || ch == '\''))
                .trim()
                .to_owned()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

/// コマンドが `Bash(…)` の形に当たるか（1 つのコマンドに当てる）。
fn command_matches(pattern: &str, command: &str) -> bool {
    let command = command.trim();
    // 前の形の `prefix:*`（頭が当たればよい）。
    if let Some(prefix) = pattern.strip_suffix(":*") {
        return command == prefix || command.starts_with(&format!("{prefix} "));
    }
    glob(pattern, command)
}

/// 確認の中身が、ツールの名前とその引数でどれに当たるか。
fn tool_of(detail: &crate::permission::PermissionDetail) -> Option<(String, Option<String>)> {
    use crate::permission::PermissionDetail;
    Some(match detail {
        PermissionDetail::Command { command, .. } => {
            (crate::tools::RUN_COMMAND.to_owned(), Some(command.clone()))
        }
        PermissionDetail::Write { .. } => ("write_workspace_file".to_owned(), None),
        PermissionDetail::Edit { .. } => ("edit_workspace_file".to_owned(), None),
        PermissionDetail::McpTool { server, tool, .. } => (format!("mcp__{server}__{tool}"), None),
        // resource を読むのはツールとは別の種類（Claude Code の ReadMcpResourceTool と同じく、読むツールの名前で当てる）。
        PermissionDetail::McpResource { .. } => (crate::mcp::READ_RESOURCE_TOOL.to_owned(), None),
        PermissionDetail::WebFetch { host, .. } => {
            (crate::web_fetch::FETCH_TOOL.to_owned(), Some(host.clone()))
        }
        _ => return None,
    })
}

/// 決まりの並びを、許しと断りのどちらとして当てるか。
#[derive(Clone, Copy)]
enum Matching<'a> {
    /// 許し。読み込み元（`< file`）は、この根（先頭が作業フォルダ、続いて追加フォルダ）の中なら通す。
    Allowing {
        read_roots: &'a [PathBuf],
    },
    Denying,
}

/// 決まりの並びが、呼び出しに当たるか。コマンドは、許しなら区切った全部のコマンドがどれかの決まりに当たるとき
/// だけ（読めないコマンドと、書き出し先・作業フォルダの外の読み込み元があるコマンドは当てない。ふだんの確かめで
/// 見る）、断りなら中のどれか 1 つのコマンドが当たれば（Claude Code と同じ）。
fn rules_match<'a>(
    rules: impl Iterator<Item = &'a Rule> + Clone,
    name: &str,
    argument: Option<&str>,
    matching: Matching<'_>,
) -> bool {
    let allowing = matches!(matching, Matching::Allowing { .. });
    // 許しでは、書き出し先と作業フォルダの外の読み込み元のあるコマンドを、ツールそのものの決まり（`Bash`）でも
    // 通さない。
    if let Matching::Allowing { read_roots } = matching
        && name == crate::tools::RUN_COMMAND
        && argument.is_some_and(|command| {
            parse_command(command)
                .is_none_or(|parsed| parsed.writes || !parsed.reads_inside(read_roots))
        })
    {
        return false;
    }
    let mut tools = rules.clone().filter_map(|rule| match rule {
        Rule::Tool(pattern) => Some(pattern),
        _ => None,
    });
    if tools.any(|pattern| crate::persona::tool_matches(pattern, name)) {
        return true;
    }
    if name == crate::web_fetch::FETCH_TOOL {
        return rules.clone().any(|rule| {
            matches!(rule, Rule::WebDomain(host)
                if argument.is_some_and(|known| known.eq_ignore_ascii_case(host)))
        });
    }
    if name != crate::tools::RUN_COMMAND {
        return false;
    }
    let Some(command) = argument else {
        return false;
    };
    let patterns: Vec<&str> = rules
        .filter_map(|rule| match rule {
            Rule::Command(pattern) => Some(pattern.as_str()),
            _ => None,
        })
        .collect();
    if patterns.is_empty() {
        return false;
    }
    let hit = |part: &str| {
        patterns
            .iter()
            .any(|pattern| command_matches(pattern, part))
    };
    if allowing {
        parse_command(command).is_some_and(|parsed| {
            !parsed.parts.is_empty() && parsed.parts.iter().all(|part| hit(part))
        })
    } else {
        hit(command) || all_subcommands(command).iter().any(|part| hit(part))
    }
}

/// そのターン（利用者の 1 つの依頼）の間だけの、スキルの `allowed-tools`・`disallowed-tools`。`AgentEnv` は依頼ごとに
/// 作るので、次に利用者が送ると消えます（Claude Code と同じ）。
#[derive(Debug, Default)]
pub(crate) struct TurnGrants {
    inner: Mutex<Grants>,
    /// この依頼に、確かめられない設定として画面に知らせたファイル（同じファイルは 1 度だけ。子エージェントとも
    /// 分け合う）。
    warned: std::sync::Arc<Mutex<HashSet<PathBuf>>>,
}

#[derive(Debug, Default)]
struct Grants {
    allow: Vec<Rule>,
    deny: Vec<(Rule, String)>,
    /// 利用者が入力欄の `/名前` で呼んだスキル（依頼の始めに Runtime が確かめ、許しを足す）。
    invoked: Option<Invoked>,
    /// 許しで読み込み元（`< file`）を通す根（先頭が作業フォルダ、続いて追加フォルダ。スキルを足すときに受け取る）。
    read_roots: Vec<PathBuf>,
    /// このターンに、`paths` が当たるファイルで知らせたスキル（同じスキルは 1 度だけ知らせる）。
    noticed: HashSet<String>,
}

/// 利用者が入力欄の `/名前` で呼んだスキル（呼ぶ名前と、名前の後ろに打った引数）。本文は Runtime が依頼の始めに
/// 引数と変数で埋め、`` !`cmd` `` を動かして依頼の文にする（会話の ID などの変数と、確認を通すため）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Invoked {
    pub name: String,
    /// 名前の後ろに打った引数。`None` は前の版の受け箱から戻した依頼で、画面が埋めた本文がもう依頼の文に入っている
    /// （Runtime は本文を作らず、依頼の文をそのまま使う。確かめと許しは同じく通す）。
    pub args: Option<String>,
    /// この呼び出しの番号（確認を待って始め直しても、受け箱に保存して戻しても同じ値）。本文の中のコマンドの 1 回だけの
    /// 許しを、この呼び出しに結ぶ（`permission::SkillCall::Invoked`。許しそのものは保存しない）。
    pub call: u64,
}

/// [`Invoked::call`] の次の番号。起動した時刻（マイクロ秒）から数え始め、前に起動したときに振って受け箱に保存した
/// 番号とぶつからないようにする。
fn next_invoked_call() -> u64 {
    static NEXT: std::sync::OnceLock<std::sync::atomic::AtomicU64> = std::sync::OnceLock::new();
    NEXT.get_or_init(|| {
        let start = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX / 2))
            .unwrap_or(1);
        std::sync::atomic::AtomicU64::new(start)
    })
    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Invoked {
    /// 新しい呼び出し（番号を振る）。
    pub(crate) fn new(name: impl Into<String>, args: Option<String>) -> Self {
        Self {
            name: name.into(),
            args,
            call: next_invoked_call(),
        }
    }

    /// 本文の中のコマンドの 1 回だけの許しを結ぶ先。
    pub(crate) fn skill_call(&self) -> crate::permission::SkillCall {
        crate::permission::SkillCall::Invoked(self.call)
    }
}

impl TurnGrants {
    /// 利用者が `/名前` でスキルを呼んだ依頼の許し（依頼の始めに確かめる物を持つ）。
    pub(crate) fn invoking(invoked: Option<Invoked>) -> Self {
        Self {
            inner: Mutex::new(Grants {
                invoked,
                ..Grants::default()
            }),
            ..Self::default()
        }
    }

    /// 子エージェントの物。許しは渡さず、画面に知らせたファイルの覚えだけを分け合います。
    pub(crate) fn for_child(&self) -> Self {
        Self {
            warned: self.warned.clone(),
            ..Self::default()
        }
    }

    /// 確かめられない設定のファイル `path` を、この依頼でまだ画面に知らせていなければ真（知らせた印を付ける）。
    pub(crate) fn warn_once(&self, path: &Path) -> bool {
        self.warned
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_owned())
    }

    /// `/名前` で呼んだスキルを受け取ります（1 回だけ）。
    /// `paths` が当たるファイルで、このスキルをこのターンにまだ知らせていなければ真（知らせた印を付ける）。
    pub(crate) fn notice_once(&self, name: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .noticed
            .insert(name.to_owned())
    }

    pub(crate) fn take_invoked(&self) -> Option<Invoked> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .invoked
            .take()
    }

    /// 使ったスキルの許しと断りを足します。`read_roots` は、許しで読み込み元を通す根（先頭が作業フォルダ、続いて
    /// 追加フォルダ）。
    pub(crate) fn add(&self, skill: &Skill, vars: &Vars, read_roots: &[PathBuf]) {
        let mut grants = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        grants.read_roots = read_roots.to_vec();
        for entry in &skill.front.allowed_tools {
            grants.allow.extend(rules_of(entry, skill, vars));
        }
        for entry in &skill.front.disallowed_tools {
            for rule in rules_of(entry, skill, vars) {
                grants.deny.push((rule, skill.name.clone()));
            }
        }
    }

    /// 確認の中身を、確認なしに通すか（使ったスキルの `allowed-tools` に当たるか）。
    pub(crate) fn allows(&self, detail: &crate::permission::PermissionDetail) -> bool {
        let Some((name, argument)) = tool_of(detail) else {
            return false;
        };
        let grants = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        rules_match(
            grants.allow.iter(),
            &name,
            argument.as_deref(),
            Matching::Allowing {
                read_roots: &grants.read_roots,
            },
        )
    }

    /// ツールの呼び出しを断るか（使ったスキルの `disallowed-tools` に当たれば、そのスキルの名前）。
    pub(crate) fn denies(&self, name: &str, arguments: &Value) -> Option<String> {
        let argument = if name == crate::tools::RUN_COMMAND {
            arguments["command"].as_str().map(str::to_owned)
        } else if name == crate::web_fetch::FETCH_TOOL {
            arguments["url"]
                .as_str()
                .and_then(|url| reqwest::Url::parse(url).ok())
                .and_then(|url| url.host_str().map(str::to_owned))
        } else {
            None
        };
        let grants = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        grants
            .deny
            .iter()
            .find(|(rule, _)| {
                rules_match(
                    std::iter::once(rule),
                    name,
                    argument.as_deref(),
                    Matching::Denying,
                )
            })
            .map(|(_, skill)| skill.clone())
    }
}

#[cfg(test)]
mod tests;
