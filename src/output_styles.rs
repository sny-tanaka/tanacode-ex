//! 出力のスタイル。Claude Code と同じく、選んだスタイルの指示を
//! 毎回の頼みのシステムプロンプトに入れ、モデルの答え方を変えます。
//!
//! 決まりは Claude Code の公式の文書（<https://code.claude.com/docs/en/output-styles>、2026-12-19 に読んだ）に合わせて
//! います。
//!
//! - 組み込みは Proactive・Concise・Explanatory・Learning の 4 つ（Default は「選んでいない」）。文書は組み込みの指示の
//!   字を載せていないので、文書に書かれた振る舞いの説明から tanacode-ex の字を書いています（[`builtins`]）。
//! - 自分で作るスタイルは、`~/.claude/output-styles`・作業フォルダから git のいちばん上までの `.claude/output-styles`
//!   （近い物が先）・管理者の設定のフォルダの `.claude/output-styles`・プラグインの `output-styles/` の Markdown です。
//!   名前は前書きの `name`、無ければファイルの名前（プラグインの物は `<プラグイン>:<名前>`）。前書きが読めなくても、
//!   ファイルの名前で読みます。
//! - 同じ名前の順は文書に無いので、管理者 > プロジェクト > 個人 > プラグイン > 組み込みにしました。
//! - 選ぶのは設定の `outputStyle`（強い設定のファイルの値。大文字と小文字も合わせる）か、入力欄の `/output-style`
//!   （大文字と小文字を区別しない。`.claude/settings.local.json` に書く）。プラグインのスタイルの `force-for-plugin: true`
//!   は、`outputStyle` より先です（初めに読んだ物）。次の依頼から効きます。
//! - 自分で作るスタイルは、`keep-coding-instructions: true` でなければ、システムプロンプトのソフトウェア開発の指示の
//!   行を外します（組み込みは外さない）。
//! - 効くのは利用者の依頼を受ける側（親）だけで、子エージェントには効きません（文書のとおり）。どの接続にも
//!   tanacode-ex が入れます。Claude Code の CLI は `-p`（stream-json）で設定の `outputStyle` を効かせるかが公開の文書
//!   （output-styles・headless・cli-reference。2026-12-20 に読んだ）で確かめられないので、CLI の側は `--settings` で
//!   Default にして二重にしません（`provider/claude_code.rs` の `CLI_SETTINGS`）。

use crate::skills::Roots;
use serde_json::Value;
use std::path::{Path, PathBuf};
use yaml_rust::{Yaml, YamlLoader};

/// 設定の、選んだスタイルの鍵。
pub(crate) const SETTING_KEY: &str = "outputStyle";
/// 「選んでいない」スタイルの名前。
pub(crate) const DEFAULT_NAME: &str = "Default";
/// スタイルを置くフォルダ（設定のフォルダからの場所）。
const STYLE_DIR: &str = ".claude/output-styles";
/// `/output-style` で選んだ物を書く設定のファイル（作業フォルダからの場所。Claude Code と同じ）。
const LOCAL_SETTINGS: &str = ".claude/settings.local.json";
/// 指示として読む字の上限。
const MAX_PROMPT_CHARS: usize = 32_000;

/// どこのスタイルか（同じ名前の順。先の物が強い）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StyleSource {
    Managed,
    Project,
    Personal,
    Plugin,
    BuiltIn,
}

/// 出力のスタイルの 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutputStyle {
    pub name: String,
    pub description: String,
    /// システムプロンプトに入れる指示。
    pub prompt: String,
    /// システムプロンプトのソフトウェア開発の指示を残すか。
    pub keep_coding_instructions: bool,
    /// プラグインのスタイルで、入れてあれば `outputStyle` より先に使うか。
    pub force_for_plugin: bool,
    pub source: StyleSource,
}

/// 組み込みのスタイル（文書の振る舞いの説明から書いた指示。ソフトウェア開発の指示は残す）。
pub(crate) fn builtins() -> Vec<OutputStyle> {
    let style = |name: &str, description: &str, prompt: &str| OutputStyle {
        name: name.to_owned(),
        description: description.to_owned(),
        prompt: prompt.to_owned(),
        keep_coding_instructions: true,
        force_for_plugin: false,
        source: StyleSource::BuiltIn,
    };
    vec![
        style(
            "Proactive",
            "Starts work right away and makes reasonable assumptions",
            "Start working right away. Make reasonable assumptions instead of asking about routine decisions, and say which assumptions you made. Still check in with the user before actions that delete data or change shared or production systems.",
        ),
        style(
            "Concise",
            "Leads with the result and leaves out preamble, narration and recaps",
            "Lead every response with the result. Leave out preamble, narration of what you are about to do, and recaps of what you did. Keep explanations the user asked for at full length, and keep errors, security issues and destructive actions fully explained.",
        ),
        style(
            "Explanatory",
            "Adds short Insight blocks that explain the choices behind the code",
            "While you work, add short \"Insight\" blocks that explain the choices behind the code you write: why this approach, which trade-offs it makes, and what in this codebase led to it. Keep each block to two or three points, and keep doing the task itself as usual.",
        ),
        style(
            "Learning",
            "Adds Insight blocks and leaves pieces of the code for you to write",
            "While you work, add short \"Insight\" blocks that explain the choices behind the code you write. When a small, meaningful piece of the code would teach the user something (a key decision, a core function, a tricky condition), leave it for them: write the surrounding code, mark the place with a TODO(human) comment that says what to write, then stop and ask the user to write it before you continue.",
        ),
    ]
}

/// 真偽（`yes`・`no`・`on`・`off`・`1`・`0` も読む）。
fn flag(value: &Yaml) -> Option<bool> {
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

/// 1 つのファイルを読みます（前書きが読めなければ、ファイルの名前と既定の値で読む）。`prefix` はプラグインの頭。
fn load(path: &Path, source: StyleSource, prefix: Option<&str>) -> Option<OutputStyle> {
    if path.extension().is_none_or(|ext| ext != "md") {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let (front, body) = crate::skills::split_front(&text);
    let map = YamlLoader::load_from_str(front)
        .ok()
        .and_then(|docs| docs.into_iter().next())
        .and_then(|doc| doc.into_hash());
    let get = |key: &str| map.as_ref()?.get(&Yaml::String(key.to_owned())).cloned();
    let text_of = |key: &str| {
        get(key)
            .and_then(|value| value.as_str().map(str::to_owned))
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let name = text_of("name").unwrap_or(stem);
    let name = match prefix {
        Some(prefix) => format!("{prefix}:{name}"),
        None => name,
    };
    Some(OutputStyle {
        name,
        description: text_of("description").unwrap_or_default(),
        prompt: body.trim().chars().take(MAX_PROMPT_CHARS).collect(),
        keep_coding_instructions: get("keep-coding-instructions")
            .as_ref()
            .and_then(flag)
            .unwrap_or(false),
        force_for_plugin: source == StyleSource::Plugin
            && get("force-for-plugin")
                .as_ref()
                .and_then(flag)
                .unwrap_or(false),
        source,
    })
}

/// フォルダの中のスタイル（名前の順）。
fn in_dir(dir: &Path, source: StyleSource, found: &mut Vec<OutputStyle>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    found.extend(
        paths
            .iter()
            .filter(|path| path.is_file())
            .filter_map(|path| load(path, source, None)),
    );
}

/// 使えるスタイルをすべて、同じ名前のときの順に読みます（同じ名前の後の物は捨てる）。
pub(crate) fn discover(roots: &Roots) -> Vec<OutputStyle> {
    let mut styles = Vec::new();
    if let Some(managed) = &roots.managed {
        in_dir(&managed.join(STYLE_DIR), StyleSource::Managed, &mut styles);
    }
    for dir in crate::skills::project_dirs(&roots.workspace) {
        in_dir(&dir.join(STYLE_DIR), StyleSource::Project, &mut styles);
    }
    if let Some(home) = &roots.home {
        in_dir(&home.join(STYLE_DIR), StyleSource::Personal, &mut styles);
    }
    for plugin in crate::plugins::enabled_plugins(roots) {
        styles.extend(
            plugin
                .output_style_files()
                .iter()
                .filter_map(|path| load(path, StyleSource::Plugin, Some(&plugin.name))),
        );
    }
    styles.extend(builtins());
    let mut seen = std::collections::HashSet::new();
    styles.retain(|style| seen.insert(style.name.clone()));
    styles
}

/// 設定の `outputStyle` の値（強い設定のファイルの値）。
pub(crate) fn chosen_name(roots: &Roots) -> Option<String> {
    crate::skills::settings_values(roots, SETTING_KEY)
        .iter()
        .find_map(|value| value.as_str().map(str::to_owned))
}

/// 管理者の設定の `outputStyle`（あれば。ほかのどの決めより先）。
pub(crate) fn managed_name(roots: &Roots) -> Option<String> {
    crate::skills::settings_values_scoped(roots, SETTING_KEY)
        .into_iter()
        .find(|(scope, _)| *scope == crate::claude_settings::Scope::Managed)
        .and_then(|(_, value)| value.as_str().map(str::to_owned))
}

/// 今使うスタイル（管理者の設定の `outputStyle` の物、無ければプラグインの `force-for-plugin` の物、無ければ設定の
/// `outputStyle` の物）。Default か、知らない名前なら `None`。
pub(crate) fn active(roots: &Roots) -> Option<OutputStyle> {
    let styles = discover(roots);
    if let Some(name) = managed_name(roots) {
        return styles.into_iter().find(|style| style.name == name);
    }
    if let Some(forced) = styles.iter().find(|style| style.force_for_plugin) {
        return Some(forced.clone());
    }
    let name = chosen_name(roots)?;
    styles.into_iter().find(|style| style.name == name)
}

/// 名前でスタイルを探します（`/output-style` と同じく、大文字と小文字を区別しない）。Default は [`DEFAULT_NAME`]。
pub(crate) fn find_ignoring_case<'a>(
    styles: &'a [OutputStyle],
    name: &str,
) -> Option<&'a OutputStyle> {
    let name = name.trim();
    styles.iter().find(|style| style.name == name).or_else(|| {
        styles
            .iter()
            .find(|style| style.name.eq_ignore_ascii_case(name))
    })
}

/// システムプロンプトに入れる、スタイルの指示。
pub(crate) fn prompt_section(style: &OutputStyle) -> String {
    format!(
        "\n# Output style: {}\nFollow this output style in every response:\n\n{}\n",
        style.name, style.prompt
    )
}

/// `/output-style` で選んだスタイルを、作業フォルダの `.claude/settings.local.json` の `outputStyle` に書きます
/// （ほかの設定はそのまま残す）。
pub(crate) fn save_choice(workspace: &Path, name: &str) -> Result<(), String> {
    let path = workspace.join(LOCAL_SETTINGS);
    let mut settings: Value = match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Value::Object(Default::default())
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let Some(object) = settings.as_object_mut() else {
        return Err(format!("{}: not a JSON object", path.display()));
    };
    object.insert(SETTING_KEY.to_owned(), Value::String(name.to_owned()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(&settings).map_err(|error| error.to_string())?;
    std::fs::write(&path, format!("{text}\n"))
        .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests;
