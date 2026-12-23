//! Claude Code のプラグイン（入れる・外すは Claude Code の CLI に任せ、tanacode-ex は入れた物を読む）。
//! 読むのはスキル・コマンド（`skills.rs`）・エージェント（`persona.rs`）・`bin/`（`run_command` の PATH）・
//! ワークフロー（`workflow.rs`）です。MCP は読みません（決まり）。モニター（`background`）・出力のスタイル
//! （`output_styles`）・言語サーバー（`lsp`）も、[`enabled_plugins`] の一覧から読みます。hooks は、まだ動かしません。
//!
//! 決まりは Claude Code の公式の文書（<https://code.claude.com/docs/en/plugins/loading>・
//! <https://code.claude.com/docs/en/plugins/manifest-reference>・<https://code.claude.com/docs/en/plugins/components>・
//! <https://code.claude.com/docs/en/settings-reference>、2026-12-19 に読んだ）に合わせています。
//!
//! - マーケットプレイスから入れた物の記録は、プラグインのフォルダ（`~/.claude/plugins`。`CLAUDE_CODE_PLUGIN_CACHE_DIR`
//!   があればそこ）の `installed_plugins.json` です。文書が書くのは、入れた 1 つごとに `scope`・`installPath`・`version`
//!   を持つことだけなので、形の細かい所には頼らず、`installPath` を持つ物を ID（`<名前>@<マーケットプレイス>`）ごとに
//!   集めます（[`installs`]）。入れてあるかは `enabledPlugins` の `true` だけで決まります（settings-reference の
//!   「A marketplace plugin with no entry at any scope stays off」。`defaultEnabled` は、入れたときに Claude Code が
//!   `enabledPlugins` に書く値の元）。
//! - `~/.claude/skills/` と作業フォルダの `.claude/skills/` の下の、`.claude-plugin/plugin.json` を持つフォルダも
//!   プラグインです（ID は `<名前>@skills-dir`。親のフォルダと worktree の元のリポジトリは探さない）。`enabledPlugins` に
//!   書いていなければ、plugin.json の `defaultEnabled`（無ければ入れてある）で決めます。管理者の設定の
//!   `strictPluginOnlyCustomization`・`strictKnownMarketplaces`・`blockedMarketplaces` が止めていれば読まず、そのときだけ
//!   根の SKILL.md を素のスキルとして読みます（[`skills_dir_policy`]。スキルを止めていれば読まない）。
//! - `enabledPlugins` は、設定の強い順（管理者 > ローカル > プロジェクト > ユーザー）に見て、初めに書いてあった値を
//!   使います（[`enabled_setting`]）。
//! - 同じ名前のプラグインは、出どころが違えば、管理者の設定に書いた物（true でも false でも）> マーケットプレイス >
//!   スキルのフォルダ（`~/.claude/skills` > 作業フォルダ）の順で 1 つだけを使います。違うマーケットプレイスの同じ名前の
//!   物は両方読みます（文書のとおり、外れるのは片方の hooks だけ）。
//! - リポジトリから来たプラグイン（[`Plugin::is_from_repository`]）を、Claude Code はフォルダを信頼したあとにだけ
//!   読みます。tanacode-ex にはフォルダの信頼の仕組みが無いので、部品はどれも読み、動かすときに判定を通します。
//! - 部品の場所（plugin.json に書いた物も既定のフォルダも）は、プラグインのフォルダの中のすでにある物だけを読みます
//!   （[`inside`]。外へ出る物・無い物・macOS と Linux ではバックスラッシュを含む物は読まない。シンボリックリンクは、
//!   マーケットプレイスの置き場の中の物なら同じマーケットプレイスの中まで許す）。`skills` は `skills/` に足し、
//!   `commands`・`agents`・`workflows` は既定のフォルダの代わりにします。根の SKILL.md は、`skills/` も `skills` の鍵も
//!   無いときだけ、ただ 1 つのスキルとして読みます。
//! - `userConfig` の値は、ユーザーと管理者の設定の `pluginConfigs` の `<ID>.options`（無ければ `default`）です。
//!   スキル・コマンド・エージェントの本文の `${user_config.KEY}` を埋めます。`sensitive` の値は Claude Code がキーチェーンに
//!   置くので読まず、置き字（[`SENSITIVE_PLACEHOLDER`]）にします（文書のとおり、本文には入れない）。

use crate::claude_settings::Scope as SettingsScope;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 入れた物の記録のファイルの名前。
pub(crate) const INSTALLED_FILE: &str = "installed_plugins.json";
/// プラグインの定義のファイル（プラグインのフォルダからの場所）。
pub(crate) const MANIFEST: &str = ".claude-plugin/plugin.json";
/// プラグインが自分のデータを置くフォルダ（プラグインのフォルダの下の `data/<ID>/`。`${CLAUDE_PLUGIN_DATA}`）。
const DATA_DIR: &str = "data";
/// スキルのフォルダに置いたプラグインの、ID の `@` の後ろ。
pub(crate) const SKILLS_DIR_ORIGIN: &str = "skills-dir";
/// 設定の、入れてあるかの鍵。
const ENABLED_KEY: &str = "enabledPlugins";
/// 設定の、`userConfig` の答えの鍵。
const CONFIGS_KEY: &str = "pluginConfigs";
/// 本文に入れない `sensitive` の値の代わりの字（`{key}` に鍵を入れる）。
pub(crate) const SENSITIVE_PLACEHOLDER: &str = "[sensitive option {key} is not shown]";
/// 実行ファイルを置くフォルダ（`run_command` の PATH の後ろに足す）。
const BIN_DIR: &str = "bin";
/// プラグインの根の、LSP のサーバーの設定のファイル（文書の Standard layout）。
const LSP_FILE: &str = ".lsp.json";

/// LSP のサーバーの設定の元の 1 つ（名前からサーバーの設定への対応表。`lsp` が読む）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LspSource {
    /// 読んだファイル（plugin.json にその場で書いた物は `None`）。
    pub file: Option<PathBuf>,
    pub servers: Value,
}

/// `${CLAUDE_PLUGIN_DATA}` のフォルダの名前（Claude Code と同じく、ID の英数字・`_`・`-` 以外の字を `-` にする。
/// 例: `tools@market` は `tools-market`）。
pub(crate) fn data_folder_name(id: &str) -> String {
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

/// 入れたプラグインの 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Install {
    /// `<名前>@<マーケットプレイス>`。
    pub id: String,
    /// プラグインのファイルの場所（`${CLAUDE_PLUGIN_ROOT}`）。
    pub path: PathBuf,
    /// プロジェクトに入れた物なら、そのプロジェクト。
    pub project: Option<PathBuf>,
    /// 入れたときの scope。
    pub scope: InstallScope,
}

/// 入れた物の記録を読みます（読めなければ空）。
pub(crate) fn installs(plugins_dir: &Path) -> Vec<Install> {
    let Ok(text) = std::fs::read_to_string(plugins_dir.join(INSTALLED_FILE)) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let map = value
        .get("plugins")
        .and_then(Value::as_object)
        .or_else(|| value.as_object());
    let mut found = Vec::new();
    for (id, entry) in map.into_iter().flatten() {
        if !id.contains('@') {
            continue;
        }
        let items: Vec<&Value> = match entry {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for item in items {
            let Some(path) = item.get("installPath").and_then(Value::as_str) else {
                continue;
            };
            found.push(Install {
                id: id.clone(),
                path: PathBuf::from(path),
                project: item
                    .get("projectPath")
                    .and_then(Value::as_str)
                    .map(PathBuf::from),
                scope: InstallScope::from_value(item.get("scope").and_then(Value::as_str)),
            });
        }
    }
    found
}

/// `enabledPlugins` に `id` の値が書いてあれば、その値と、管理者の設定に書いたものか。設定の強い順（管理者 > ローカル >
/// プロジェクト > ユーザー。正本は `skills::settings_values_scoped`）に見て、初めに書いてあった値を使う。
fn enabled_setting(roots: &crate::skills::Roots, id: &str) -> Option<(bool, bool)> {
    crate::skills::settings_values_scoped(roots, ENABLED_KEY)
        .iter()
        .find_map(|(scope, plugins)| {
            plugins
                .get(id)
                .and_then(Value::as_bool)
                .map(|on| (on, *scope == SettingsScope::Managed))
        })
}

/// どこで見つけたプラグインか（同じ名前のときの順。先の物が強い）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Origin {
    /// マーケットプレイスから入れた物。
    Marketplace,
    /// `~/.claude/skills/` の下の物。
    PersonalSkills,
    /// 作業フォルダの `.claude/skills/` の下の物（リポジトリから来た物）。
    ProjectSkills,
}

/// 同じ名前のときに比べる、出どころの組（同じ組の物どうしは両方読み、違う組なら強い組だけを読む。文書の
/// Name conflicts）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OriginClass {
    /// マーケットプレイスから入れた物（違うマーケットプレイスの同じ名前の物は両方読む）。
    Marketplace,
    /// スキルのフォルダの物（`~/.claude/skills` の物だけを読む）。
    SkillsDir,
}

impl Origin {
    fn class(self) -> OriginClass {
        match self {
            Self::Marketplace => OriginClass::Marketplace,
            Self::PersonalSkills | Self::ProjectSkills => OriginClass::SkillsDir,
        }
    }
}

/// マーケットプレイスから入れたときの scope（`installed_plugins.json` の `scope`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstallScope {
    User,
    /// リポジトリの `.claude/settings.json` から入れてある物（リポジトリから来た物）。
    Project,
    Local,
    /// 書いていない・知らない値。
    Other,
}

impl InstallScope {
    fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("user") => Self::User,
            Some("project") => Self::Project,
            Some("local") => Self::Local,
            _ => Self::Other,
        }
    }
}

/// 管理者の設定が、スキルのフォルダのプラグインをどう扱うか（`strictPluginOnlyCustomization`・`strictKnownMarketplaces`・
/// `blockedMarketplaces`。文書のとおり、管理者の設定だけを見る）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillsDirPolicy {
    /// プラグインとして読む。
    Allowed,
    /// プラグインとしては読まない。`plain_skills` なら、フォルダの根の SKILL.md を素のスキルとして読む（スキルが
    /// 止める物に入っていないとき）。
    Blocked { plain_skills: bool },
}

/// 管理者の設定の、カスタマイズをプラグインだけにする鍵。
const STRICT_CUSTOMIZATION_KEY: &str = "strictPluginOnlyCustomization";
/// 管理者の設定の、使ってよいマーケットプレイスの鍵。
const KNOWN_MARKETPLACES_KEY: &str = "strictKnownMarketplaces";
/// 管理者の設定の、止めるマーケットプレイスの鍵。
const BLOCKED_MARKETPLACES_KEY: &str = "blockedMarketplaces";
/// `strictPluginOnlyCustomization` の、スキルを止める値。
const SKILLS_KIND: &str = "skills";
/// `strictPluginOnlyCustomization` に書ける名前（ほかの名前は Claude Code と同じく無視する）。
const CUSTOMIZATION_KINDS: [&str; 4] = [SKILLS_KIND, "agents", "hooks", "mcp"];

/// 管理者の `strictPluginOnlyCustomization` が何かを止めているなら、スキルも止めているか（`true` は全部、並びは
/// 知っている名前だけを数える。知らない名前だけなら止めていない）。止めていなければ `None`。
fn customization_lock(roots: &crate::skills::Roots) -> Option<bool> {
    match managed_value(roots, STRICT_CUSTOMIZATION_KEY)? {
        Value::Bool(true) => Some(true),
        Value::Array(kinds) => {
            let known: Vec<&str> = kinds
                .iter()
                .filter_map(Value::as_str)
                .filter(|kind| CUSTOMIZATION_KINDS.contains(kind))
                .collect();
            (!known.is_empty()).then(|| known.contains(&SKILLS_KIND))
        }
        _ => None,
    }
}

/// 管理者の `strictPluginOnlyCustomization` がスキルを止めているか（止めていれば、利用者とプロジェクトの素のスキルと
/// コマンド・追加フォルダの物も読まない。管理者のスキルとスキルのフォルダ以外のプラグインは読む。Claude Code と同じ）。
pub(crate) fn skills_locked(roots: &crate::skills::Roots) -> bool {
    customization_lock(roots) == Some(true)
}

/// 管理者の設定の `key` の値（無ければ `None`）。
fn managed_value(roots: &crate::skills::Roots, key: &str) -> Option<Value> {
    crate::skills::settings_values_scoped(roots, key)
        .into_iter()
        .find(|(scope, _)| *scope == SettingsScope::Managed)
        .map(|(_, value)| value)
}

/// 並びに `{ "source": "skills-dir" }` があるか。
fn lists_skills_dir(value: &Value) -> bool {
    value.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("source").and_then(Value::as_str) == Some(SKILLS_DIR_ORIGIN))
    })
}

/// スキルのフォルダのプラグインを、管理者の設定が止めているか。
pub(crate) fn skills_dir_policy(roots: &crate::skills::Roots) -> SkillsDirPolicy {
    // 何か 1 つでも止めていれば、プラグインごと読まない。スキルを止めていれば、根の SKILL.md も読まない。
    if let Some(skills_locked) = customization_lock(roots) {
        return SkillsDirPolicy::Blocked {
            plain_skills: !skills_locked,
        };
    }
    let unknown = managed_value(roots, KNOWN_MARKETPLACES_KEY)
        .is_some_and(|known| known.is_array() && !lists_skills_dir(&known));
    let blocked = managed_value(roots, BLOCKED_MARKETPLACES_KEY)
        .is_some_and(|value| lists_skills_dir(&value));
    if unknown || blocked {
        SkillsDirPolicy::Blocked { plain_skills: true }
    } else {
        SkillsDirPolicy::Allowed
    }
}

/// スキルのフォルダのうち、プラグインを探す所（`~/.claude/skills` と、作業フォルダそのものの `.claude/skills`。親のフォルダと
/// worktree の元のリポジトリは探さない。文書のとおり）。
pub(crate) fn skills_dir_roots(roots: &crate::skills::Roots) -> Vec<(Origin, PathBuf)> {
    roots
        .home
        .iter()
        .map(|home| (Origin::PersonalSkills, home.join(".claude/skills")))
        .chain(std::iter::once((
            Origin::ProjectSkills,
            roots.workspace.join(".claude/skills"),
        )))
        .collect()
}

/// フォルダが、スキルのフォルダに置いたプラグインか（`.claude-plugin/plugin.json` を持つ）。
pub(crate) fn is_plugin_folder(folder: &Path) -> bool {
    folder.join(MANIFEST).is_file()
}

/// 入れてあるプラグイン（部品を読む元）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plugin {
    /// `<名前>@<マーケットプレイス>`（スキルのフォルダの物は `<名前>@skills-dir`）。
    pub id: String,
    /// 部品の頭に付ける名前（plugin.json の `name`、無ければ ID の `@` の前）。
    pub name: String,
    /// どこで見つけたか。
    pub origin: Origin,
    /// `${CLAUDE_PLUGIN_ROOT}`。
    pub root: PathBuf,
    /// 中のシンボリックリンクが指してよい所（ふつうはプラグインのフォルダ。マーケットプレイスの置き場の中の物は、同じ
    /// マーケットプレイスの中。文書の例外）。
    link_root: PathBuf,
    /// マーケットプレイスから入れたときの scope（スキルのフォルダの物は [`InstallScope::Other`]）。
    pub install_scope: InstallScope,
    /// `${CLAUDE_PLUGIN_DATA}`。
    pub data: PathBuf,
    /// `${user_config.KEY}` の値（鍵と、本文に入れる字）。
    pub options: Vec<(String, String)>,
    manifest: Value,
}

/// plugin.json を読みます（無い・読めなければ空の物）。
fn manifest_of(root: &Path) -> Value {
    std::fs::read_to_string(root.join(MANIFEST))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

/// プラグインの名前（plugin.json の `name`、無ければ ID の `@` の前）。
fn name_of(manifest: &Value, id: &str) -> String {
    manifest
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| id.split('@').next().unwrap_or_default().to_owned())
}

/// JSON の値を、本文に入れる字にします（並びはカンマと空白でつなぐ）。
fn option_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(option_text)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        _ => None,
    }
}

/// `userConfig` の値（鍵と字）。ユーザーと管理者の設定の `pluginConfigs` だけを読み（プロジェクトとローカルの物は、
/// 写したリポジトリが値を入れられないよう読まない。Claude Code と同じ）、無ければ `default`。`sensitive` は置き字。
fn options_of(roots: &crate::skills::Roots, id: &str, manifest: &Value) -> Vec<(String, String)> {
    let Some(declared) = manifest.get("userConfig").and_then(Value::as_object) else {
        return Vec::new();
    };
    let saved: Vec<Value> = crate::skills::settings_values_scoped(roots, CONFIGS_KEY)
        .into_iter()
        .filter(|(scope, _)| matches!(scope, SettingsScope::Managed | SettingsScope::User))
        .filter_map(|(_, configs)| configs.get(id)?.get("options").cloned())
        .collect();
    let mut options = Vec::new();
    for (key, field) in declared {
        if field.get("sensitive").and_then(Value::as_bool) == Some(true) {
            options.push((key.clone(), SENSITIVE_PLACEHOLDER.replace("{key}", key)));
            continue;
        }
        let value = saved
            .iter()
            .find_map(|options| options.get(key))
            .or_else(|| field.get("default"))
            .and_then(option_text);
        if let Some(value) = value {
            options.push((key.clone(), value));
        }
    }
    options
}

/// スキルのフォルダに置いたプラグイン（`.claude-plugin/plugin.json` を持つフォルダ）。
fn skills_dir_plugins(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_plugin_folder(path))
        .collect();
    found.sort();
    found
}

/// マーケットプレイスの置き場（プラグインのフォルダの下の `cache/<マーケットプレイス>/` と `marketplaces/<マーケットプレイス>/`）。
const MARKETPLACE_FOLDERS: [&str; 2] = ["cache", "marketplaces"];
/// 加えたマーケットプレイスの記録（名前ごとの `installLocation`。ローカルのマーケットプレイスはその場の場所）。
const KNOWN_MARKETPLACES_FILE: &str = "known_marketplaces.json";

/// 加えたマーケットプレイスの置き場（`known_marketplaces.json` の `installLocation`）。
fn marketplace_locations(plugins_dir: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(plugins_dir.join(KNOWN_MARKETPLACES_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .map(|markets| {
            markets
                .values()
                .filter_map(|market| market.get("installLocation")?.as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

/// プラグインの中のシンボリックリンクが指してよい所。マーケットプレイスの中のプラグインなら、そのマーケットプレイスの
/// 根（同じマーケットプレイスの中のプラグインどうしのリンクは許す。文書の例外）、ほかはプラグインのフォルダ。根は、
/// ローカルのマーケットプレイスからその場で読む物なら `known_marketplaces.json` の `installLocation`、写した物なら
/// `cache/<マーケットプレイス>/`。
fn link_root_of(plugins_dir: &Path, root: &Path) -> PathBuf {
    let holds = |location: &Path| {
        root != location
            && (root.starts_with(location)
                || location
                    .canonicalize()
                    .ok()
                    .zip(root.canonicalize().ok())
                    .is_some_and(|(location, root)| root.starts_with(location)))
    };
    if let Some(location) = marketplace_locations(plugins_dir)
        .into_iter()
        .find(|location| holds(location))
    {
        return location;
    }
    for folder in MARKETPLACE_FOLDERS {
        let base = plugins_dir.join(folder);
        if let Ok(rest) = root.strip_prefix(&base)
            && let Some(market) = rest.components().next()
            && rest.components().count() > 1
        {
            return base.join(market.as_os_str());
        }
    }
    root.to_owned()
}

/// 入れてあるプラグインを、使う順に返します。同じ名前は、出どころの組が違えば強い組の物だけを読み（管理者の設定に
/// 書いた物 > マーケットプレイス > スキルのフォルダ）、同じ組のマーケットプレイスの物どうしは両方読みます（hooks を
/// 持つのは先の 1 つだけ）。スキルのフォルダの物どうしは `~/.claude/skills` の物だけ（文書のとおり）。
/// プロジェクトに入れた物は、そのプロジェクトでだけ。プラグインのフォルダが分からなければ（テストのビルドの既定）、空です。
pub(crate) fn enabled_plugins(roots: &crate::skills::Roots) -> Vec<Plugin> {
    let Some(plugins_dir) = &roots.plugins else {
        return Vec::new();
    };
    let mut candidates: Vec<(Origin, InstallScope, String, PathBuf)> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for install in installs(plugins_dir) {
        if install
            .project
            .as_ref()
            .is_some_and(|project| !roots.workspace.starts_with(project))
        {
            continue;
        }
        if seen_ids.insert(install.id.clone()) {
            candidates.push((Origin::Marketplace, install.scope, install.id, install.path));
        }
    }
    let skill_folders = match skills_dir_policy(roots) {
        SkillsDirPolicy::Allowed => skills_dir_roots(roots),
        SkillsDirPolicy::Blocked { .. } => Vec::new(),
    };
    for (origin, dir) in skill_folders {
        for root in skills_dir_plugins(&dir) {
            let name = name_of(&manifest_of(&root), "");
            let id = format!("{name}@{SKILLS_DIR_ORIGIN}");
            if !name.is_empty() && seen_ids.insert(id.clone()) {
                candidates.push((origin, InstallScope::Other, id, root));
            }
        }
    }
    // 入れてあるか（と、管理者の設定に書いたか）を決め、同じ名前は強い物を 1 つだけ使う。
    let mut decided: Vec<(bool, Origin, bool, Plugin)> = Vec::new();
    for (origin, install_scope, id, root) in candidates {
        let manifest = manifest_of(&root);
        let name = name_of(&manifest, &id);
        if !crate::skills::valid_name(&name) || name.contains(':') {
            continue;
        }
        let setting = enabled_setting(roots, &id);
        let on = match (setting, origin) {
            (Some((on, _)), _) => on,
            (None, Origin::Marketplace) => false,
            (None, _) => manifest
                .get("defaultEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let managed = setting.is_some_and(|(_, managed)| managed);
        if !on && !managed {
            continue;
        }
        let data = plugins_dir.join(DATA_DIR).join(data_folder_name(&id));
        let options = options_of(roots, &id, &manifest);
        let link_root = match origin {
            Origin::Marketplace => link_root_of(plugins_dir, &root),
            _ => root.clone(),
        };
        decided.push((
            !managed,
            origin,
            on,
            Plugin {
                id,
                name,
                origin,
                root,
                link_root,
                install_scope,
                data,
                options,
                manifest,
            },
        ));
    }
    decided.sort_by_key(|(not_managed, origin, ..)| (*not_managed, *origin));
    // 名前ごとに、いちばん強い物の出どころの組を持つ。スキルのフォルダの組は 1 つだけ。
    let mut holders: std::collections::HashMap<String, (OriginClass, usize)> =
        std::collections::HashMap::new();
    decided
        .into_iter()
        .filter(|(_, origin, _, plugin)| {
            let class = origin.class();
            let holder = holders.entry(plugin.name.clone()).or_insert((class, 0));
            if holder.0 != class {
                return false;
            }
            holder.1 += 1;
            class == OriginClass::Marketplace || holder.1 == 1
        })
        .filter(|(_, _, on, _)| *on)
        .map(|(.., plugin)| plugin)
        .collect()
}

/// 部品の場所が、プラグインのフォルダ（`root`）の中のすでにある物なら、その場所（Claude Code と同じく、外へ出る物・
/// 無い物・macOS と Linux ではバックスラッシュを含む物は読まない）。シンボリックリンクの先は `link_root` の中まで
/// 許す（マーケットプレイスの中のプラグインどうしのリンク。文書の例外）。
fn inside(root: &Path, link_root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = relative.trim();
    if cfg!(not(windows)) && relative.contains('\\') {
        return None;
    }
    let relative = Path::new(relative);
    if relative.is_absolute() {
        return None;
    }
    let joined = crate::outside_reads::lexical(&root.join(relative));
    if !joined.starts_with(crate::outside_reads::lexical(root)) {
        return None;
    }
    let real_root = link_root.canonicalize().ok()?;
    let real = joined.canonicalize().ok()?;
    real.starts_with(&real_root).then_some(joined)
}

impl Plugin {
    /// リポジトリから来た物か（作業フォルダの `.claude/skills` の物と、マーケットプレイスから scope が project で
    /// 入れた物。リポジトリの `.claude/settings.json` で入る）。部品はどれも読み、動かすときに判定を通す
    /// （スキルの `` !`cmd` `` は出どころを書いて判定に回し、言語サーバーは初めて起こすときに 1 回判定する。
    /// `bin/` のコマンドとワークフローは、ほかのコマンド・ワークフローと同じく動かすたびに判定を通る）。
    pub(crate) fn is_from_repository(&self) -> bool {
        self.origin == Origin::ProjectSkills || self.install_scope == InstallScope::Project
    }

    /// 部品の場所を確かめます（[`inside`]）。
    fn inside(&self, relative: &str) -> Option<PathBuf> {
        inside(&self.root, &self.link_root, relative)
    }

    /// plugin.json の、場所の並びの項目（字か、字の並び）を、プラグインの中の場所にします（外と無い物は除く）。
    /// 項目が無ければ `None`。
    fn paths(&self, key: &str) -> Option<Vec<PathBuf>> {
        let value = self.manifest.get(key)?;
        let items: Vec<&str> = match value {
            Value::String(text) => vec![text.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => return None,
        };
        Some(
            items
                .into_iter()
                .filter_map(|item| self.inside(item))
                .collect(),
        )
    }

    /// 既定のフォルダ（中にあるフォルダだけ）。
    fn default_dir(&self, folder: &str) -> Vec<PathBuf> {
        self.inside(folder)
            .filter(|dir| dir.is_dir())
            .into_iter()
            .collect()
    }

    /// スキルを探すフォルダ（`skills/` と、plugin.json の `skills` に書いた場所。同じフォルダは 1 度だけ）。
    pub(crate) fn skill_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for dir in self
            .default_dir("skills")
            .into_iter()
            .chain(self.paths("skills").unwrap_or_default())
        {
            let same = |known: &PathBuf| {
                known == &dir
                    || known
                        .canonicalize()
                        .ok()
                        .is_some_and(|real| dir.canonicalize().ok() == Some(real))
            };
            if !dirs.iter().any(same) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// 根の SKILL.md を、このプラグインのただ 1 つのスキルとして読むか（`skills/` も plugin.json の `skills` も無いとき
    /// だけ。文書の Standard layout）。
    pub(crate) fn root_skill(&self) -> bool {
        self.manifest.get("skills").is_none() && self.default_dir("skills").is_empty()
    }

    /// コマンドの元（plugin.json の `commands` があればそれだけ、無ければ `commands/`）。
    pub(crate) fn commands(&self) -> Vec<CommandSource> {
        match self.manifest.get("commands") {
            Some(Value::Object(map)) => map
                .iter()
                .filter_map(|(name, entry)| self.command_entry(name, entry))
                .collect(),
            Some(_) => self
                .paths("commands")
                .unwrap_or_default()
                .into_iter()
                .map(|path| {
                    if path.is_dir() {
                        CommandSource::Dir(path)
                    } else {
                        CommandSource::File(path)
                    }
                })
                .collect(),
            None => self
                .default_dir("commands")
                .into_iter()
                .map(CommandSource::Dir)
                .collect(),
        }
    }

    /// plugin.json の `commands` の対応表の 1 つ（`source` か `content` の、どちらか 1 つだけを持つ物）。
    fn command_entry(&self, name: &str, entry: &Value) -> Option<CommandSource> {
        let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
        let body = match (text("source"), text("content")) {
            (Some(source), None) => CommandBody::File(self.inside(&source)?),
            (None, Some(content)) => CommandBody::Inline(content),
            _ => return None,
        };
        Some(CommandSource::Entry(CommandEntry {
            name: name.to_owned(),
            body,
            description: text("description"),
            argument_hint: text("argumentHint"),
            model: text("model"),
            allowed_tools: entry
                .get("allowedTools")
                .and_then(Value::as_array)
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        }))
    }

    /// エージェントの定義のファイルと、頭の後ろの名前（下のフォルダの名前を `:` でつなぐ。前書きの `name` があれば
    /// ファイルの名前の代わり）。plugin.json の `agents` に書いたファイルは、下のフォルダの名前を付けない。
    pub(crate) fn agent_files(&self) -> Vec<(PathBuf, Vec<String>)> {
        if let Some(files) = self.paths("agents") {
            return files
                .into_iter()
                .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
                .map(|path| (path, Vec::new()))
                .collect();
        }
        let mut found = Vec::new();
        for dir in self.default_dir("agents") {
            agent_files_in(&dir, &[], &mut found);
        }
        // 中のシンボリックリンクで外を指すファイルは読まない。
        found.retain(|(path, _)| self.links_inside(path));
        found
    }

    /// 見つけたファイル・フォルダが、リンクをたどっても指してよい所の中か（既定のフォルダの中で見つけた物にも当てる）。
    pub(crate) fn links_inside(&self, path: &Path) -> bool {
        let (Ok(real), Ok(base)) = (path.canonicalize(), self.link_root.canonicalize()) else {
            return false;
        };
        real.starts_with(base)
    }

    /// ワークフローの元（plugin.json の `workflows` があればそれだけ、無ければ `workflows/`）。フォルダかファイル。
    /// リポジトリから来たプラグインの物も読む（動かすときは、ほかのワークフローと同じく判定を通る）。
    /// フォルダはその中のファイル（リンクで外を指す物は除く）に開いて返します。
    pub(crate) fn workflow_paths(&self) -> Vec<PathBuf> {
        self.files_of("workflows", "workflows")
    }

    /// 出力のスタイルのファイル（plugin.json の `outputStyles` があればそれだけ、無ければ `output-styles/`。フォルダは
    /// その中のファイルに開く。字の指示なので、リポジトリから来たプラグインの物も読む）。
    pub(crate) fn output_style_files(&self) -> Vec<PathBuf> {
        self.files_of("outputStyles", "output-styles")
    }

    /// plugin.json の `key`（無ければ既定のフォルダ `folder`）の場所を、ファイルに開いて返します（リンクで外を指す物は
    /// 除く）。
    fn files_of(&self, key: &str, folder: &str) -> Vec<PathBuf> {
        let places = self.paths(key).unwrap_or_else(|| self.default_dir(folder));
        let mut files = Vec::new();
        for place in places {
            if place.is_file() {
                files.push(place);
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&place) else {
                continue;
            };
            let mut found: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file() && self.links_inside(path))
                .collect();
            found.sort();
            files.extend(found);
        }
        files
    }

    /// LSP のサーバーの設定の元（名前からサーバーの設定への対応表）を、読む順に返します。根の `.lsp.json` が先で、続いて
    /// plugin.json の `lspServers`（ファイルの場所・その場の対応表・それらの並び）を書いた順に（文書の lspServers。
    /// 後の同じ名前が勝つのは `lsp` が受け持つ）。読めないファイル・外を指す場所は除く。リポジトリから来たプラグインの
    /// 物も読む（サーバーのコマンドを動かすので、作業フォルダで初めて起こすときに 1 回判定に回す。`lsp::StartGate`）。
    pub(crate) fn lsp_sources(&self) -> Vec<LspSource> {
        let read = |path: PathBuf| -> Option<LspSource> {
            let text = std::fs::read_to_string(&path).ok()?;
            let value: Value = serde_json::from_str(&text).ok()?;
            Some(LspSource {
                file: Some(path),
                servers: value,
            })
        };
        let mut sources: Vec<LspSource> = self
            .inside(LSP_FILE)
            .filter(|path| path.is_file() && self.links_inside(path))
            .and_then(read)
            .into_iter()
            .collect();
        let declared: Vec<Value> = match self.manifest.get("lspServers") {
            Some(Value::Array(items)) => items.clone(),
            Some(value) => vec![value.clone()],
            None => Vec::new(),
        };
        for item in declared {
            match item {
                Value::String(path) => {
                    if let Some(source) = self
                        .inside(&path)
                        .filter(|path| path.is_file() && self.links_inside(path))
                        .and_then(read)
                    {
                        sources.push(source);
                    }
                }
                servers @ Value::Object(_) => sources.push(LspSource {
                    file: None,
                    servers,
                }),
                _ => {}
            }
        }
        sources
    }

    /// monitor（plugin.json の `experimental.monitors`、無ければ前の書き方の `monitors`、どちらも無ければ
    /// `monitors/monitors.json`。ファイルの場所か、その場の並び）。1 つずつ確かめ、読めない物は外します（必ずの項目が
    /// 無い・知らない項目がある・`when` が読めない・名前が重なる・`${user_config.*}` を使う。最後のは Claude Code と同じく
    /// 動かさない）。リポジトリから来たプラグインの物も読む（動かすときは run_command と同じく判定を通る）。
    pub(crate) fn monitors(&self) -> Vec<MonitorSpec> {
        let read = |path: PathBuf| -> Option<Vec<Value>> {
            let text = std::fs::read_to_string(&path).ok()?;
            serde_json::from_str::<Value>(&text)
                .ok()?
                .as_array()
                .cloned()
        };
        let file = |relative: &str| {
            self.inside(relative)
                .filter(|path| path.is_file() && self.links_inside(path))
                .and_then(read)
                .unwrap_or_default()
        };
        let declared = self
            .manifest
            .get("experimental")
            .and_then(|experimental| experimental.get(MONITORS_KEY))
            .or_else(|| self.manifest.get(MONITORS_KEY));
        let items = match declared {
            Some(Value::Array(items)) => items.clone(),
            Some(Value::String(path)) => file(path),
            Some(_) => Vec::new(),
            None => file(MONITORS_FILE),
        };
        let variables = self.variables();
        let mut found: Vec<MonitorSpec> = Vec::new();
        for item in &items {
            let Some(mut spec) = monitor_of(item, &self.name, &self.id, &variables) else {
                continue;
            };
            spec.from_repository = self.is_from_repository();
            spec.root = self.root.clone();
            if found.iter().any(|other| other.name == spec.name) {
                continue;
            }
            found.push(spec);
        }
        found
    }

    /// `bin/`（あれば）。リポジトリから来たプラグインの物も足す（そこのコマンドを動かすのは、ほかのコマンドと同じく
    /// 判定を通る）。
    pub(crate) fn bin_dir(&self) -> Option<PathBuf> {
        self.default_dir(BIN_DIR).into_iter().next()
    }

    /// 本文の `${CLAUDE_PLUGIN_ROOT}`・`${CLAUDE_PLUGIN_DATA}`・`${user_config.KEY}` を埋める組（`${` と `}` の中の名前と値）。
    pub(crate) fn variables(&self) -> Vec<(String, String)> {
        let mut variables = vec![
            (
                "CLAUDE_PLUGIN_ROOT".to_owned(),
                self.root.display().to_string(),
            ),
            (
                "CLAUDE_PLUGIN_DATA".to_owned(),
                self.data.display().to_string(),
            ),
        ];
        variables.extend(
            self.options
                .iter()
                .map(|(key, value)| (format!("user_config.{key}"), value.clone())),
        );
        variables
    }
}

/// plugin.json の monitor の鍵（`experimental` の中と、前の書き方の上の段）。
const MONITORS_KEY: &str = "monitors";
/// monitor の既定のファイル。
const MONITORS_FILE: &str = "monitors/monitors.json";
/// monitor の 1 つに書いてよい項目（文書の strict object）。
const MONITOR_FIELDS: [&str; 4] = ["name", "command", "description", "when"];
/// `when` の値（既定。セッションの始まりに始める）。
const MONITOR_ALWAYS: &str = "always";
/// `when` の、そのスキルを初めて使ったときに始める書き方の頭。
const MONITOR_ON_SKILL: &str = "on-skill-invoke:";
/// monitor のコマンドで使えない置き字の頭（文書のとおり、シェルが読み直すので埋めない）。
const USER_CONFIG_PREFIX: &str = "${user_config.";

/// monitor をいつ始めるか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MonitorWhen {
    /// エージェントの依頼の始まり（この起動の間に 1 回）。
    Always,
    /// そのスキル（名前）を初めて使ったとき。
    OnSkill(String),
}

/// プラグインの monitor の 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MonitorSpec {
    /// 重ねて始めないための鍵（`<プラグインの ID>/<名前>`）。
    pub key: String,
    /// プラグインの名前（スキルの頭の名前）。
    pub plugin: String,
    pub name: String,
    /// `${CLAUDE_PLUGIN_ROOT}` などを埋めたコマンド。
    pub command: String,
    pub description: String,
    pub when: MonitorWhen,
    /// リポジトリから来たプラグインの物か（判定に出どころを書く。`Plugin::is_from_repository`）。
    pub from_repository: bool,
    /// プラグインの根（スキルの出どころ `skills::Scope::Plugin` の `root` と比べ、そのプラグインのスキルに限る）。
    pub root: PathBuf,
}

impl MonitorSpec {
    /// スキル `skill`（`/名前` か `use_skill` で使った物）を使ったときに始める物か。当たるのは、このプラグイン自身の
    /// スキル（出どころの型 `Scope::Plugin` の根が同じ）で、名前が `<プラグイン>:<when の名前>` の物だけ。別のプラグイン
    /// や利用者・リポジトリの同じ名前のスキルでは始めない。
    pub(crate) fn starts_on_skill(&self, skill: &crate::skills::Skill) -> bool {
        let MonitorWhen::OnSkill(name) = &self.when else {
            return false;
        };
        let own = matches!(
            &skill.scope,
            crate::skills::Scope::Plugin { root, .. } if *root == self.root
        );
        own && skill
            .name
            .strip_prefix(&self.plugin)
            .and_then(|rest| rest.strip_prefix(':'))
            == Some(name.as_str())
    }
}

/// monitor の 1 つを読みます（読めなければ `None`）。
fn monitor_of(
    item: &Value,
    plugin: &str,
    id: &str,
    variables: &[(String, String)],
) -> Option<MonitorSpec> {
    let object = item.as_object()?;
    if object
        .keys()
        .any(|key| !MONITOR_FIELDS.contains(&key.as_str()))
    {
        return None;
    }
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let name = text("name")?;
    let command = text("command")?;
    let description = text("description")?;
    if command.contains(USER_CONFIG_PREFIX) {
        return None;
    }
    let when = match object.get("when") {
        None => MonitorWhen::Always,
        Some(Value::String(when)) if when == MONITOR_ALWAYS => MonitorWhen::Always,
        Some(Value::String(when)) => {
            let skill = when.strip_prefix(MONITOR_ON_SKILL)?.trim();
            if skill.is_empty() {
                return None;
            }
            MonitorWhen::OnSkill(skill.to_owned())
        }
        Some(_) => return None,
    };
    Some(MonitorSpec {
        key: format!("{id}/{name}"),
        plugin: plugin.to_owned(),
        name: name.to_owned(),
        command: substitute(command, variables),
        description: description.to_owned(),
        when,
        from_repository: false,
        root: PathBuf::new(),
    })
}

/// 入れてあるプラグインの monitor（プラグインの順）。
pub(crate) fn monitors(roots: &crate::skills::Roots) -> Vec<MonitorSpec> {
    enabled_plugins(roots)
        .iter()
        .flat_map(Plugin::monitors)
        .collect()
}

/// 深さの上限（エージェントの下のフォルダ）。
const MAX_AGENT_DEPTH: usize = 6;

fn agent_files_in(dir: &Path, segments: &[String], found: &mut Vec<(PathBuf, Vec<String>)>) {
    if segments.len() > MAX_AGENT_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.is_dir() {
            let mut deeper = segments.to_vec();
            deeper.push(stem.to_owned());
            agent_files_in(&path, &deeper, found);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            found.push((path.clone(), segments.to_vec()));
        }
    }
}

/// プラグインのコマンドの元。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommandSource {
    /// `*.md` を並べたフォルダ（下のフォルダは `フォルダ:名前`）。
    Dir(PathBuf),
    /// 1 つの `*.md`（名前はファイルの名前）。
    File(PathBuf),
    /// plugin.json の対応表の 1 つ。
    Entry(CommandEntry),
}

/// plugin.json の `commands` の対応表の 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandEntry {
    pub name: String,
    pub body: CommandBody,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    pub model: Option<String>,
    pub allowed_tools: Vec<String>,
}

/// 対応表のコマンドの本文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommandBody {
    /// `source` のファイル（前書きも読む）。
    File(PathBuf),
    /// `content` の字（前書きは無い）。
    Inline(String),
}

/// 入れてあるプラグインの、スキルとコマンド。
pub(crate) fn skills(roots: &crate::skills::Roots) -> Vec<crate::skills::Skill> {
    enabled_plugins(roots)
        .iter()
        .flat_map(crate::skills::plugin_skills)
        .collect()
}

/// 入れてあるプラグインの `bin/`（`run_command` の PATH の後ろに足す。プラグインの順）。
pub(crate) fn bin_dirs(roots: &crate::skills::Roots) -> Vec<PathBuf> {
    enabled_plugins(roots)
        .iter()
        .filter_map(Plugin::bin_dir)
        .collect()
}

/// リポジトリから来たプラグインの `bin/`（1 段目の表が、そこにある名前のコマンドを「よく知るコマンド」として通さない
/// ため。PATH の後ろに足すので、手元に無い名前ならそのプラグインの物が動く）。
pub(crate) fn repository_bin_dirs(roots: &crate::skills::Roots) -> Vec<PathBuf> {
    enabled_plugins(roots)
        .iter()
        .filter(|plugin| plugin.is_from_repository())
        .filter_map(Plugin::bin_dir)
        .collect()
}

/// 入れてあるプラグインのワークフローの元（プラグインの名前と、フォルダかファイル）。
pub(crate) fn workflow_sources(roots: &crate::skills::Roots) -> Vec<(String, PathBuf)> {
    enabled_plugins(roots)
        .iter()
        .flat_map(|plugin| {
            plugin
                .workflow_paths()
                .into_iter()
                .map(|path| (plugin.name.clone(), path))
        })
        .collect()
}

/// 本文の `${名前}` を、`variables` の値で埋めます（知らない名前はそのまま残す）。エージェントの本文に使う。
pub(crate) fn substitute(text: &str, variables: &[(String, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        match after.find('}').and_then(|end| {
            variables
                .iter()
                .find(|(name, _)| name == &after[..end])
                .map(|(_, value)| (end, value))
        }) {
            Some((end, value)) => {
                out.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
