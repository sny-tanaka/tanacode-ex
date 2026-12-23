//! Claude Code の CLI の `claude plugin … --json` を動かし、その答えを読みます。
//!
//! プラグインを入れる・外す・切り替える・マーケットプレイスを扱うのは、ターミナルの Claude Code（`/plugin` と
//! `claude plugin`）で行います。tanacode-ex が CLI に頼むのは、読めなかったプラグインの
//! 知らせのための一覧（`plugin list --json`）と、言語サーバーのおすすめのカードの「入れる」（`plugin install`）だけです。
//! 入れた物の記録の正本は CLI の物（`~/.claude/plugins/installed_plugins.json` と設定の `enabledPlugins`）で、
//! tanacode-ex は自分では書きません。決まりは Claude Code の文書（plugins/cli-reference の plugin install・list と JSON
//! result format）と、言語サーバーのおすすめは plugins/code-intelligence の「LSP plugin recommendation」で確かめた形です。

use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// 一覧を読む（`plugin list --json`）ときの時間の上限（CLI を起こして入れた物を読み込む間。遅い Mac でも打ち切らない
/// 長さにした。決めた値）。
pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(120);
/// 入れるときの時間の上限（ダウンロードと依存の入れ込みがある。決めた値）。
pub(crate) const ACTION_TIMEOUT: Duration = Duration::from_secs(600);
/// 公式のマーケットプレイスの名前（おすすめで先にする。文書の「Official first」）。
pub(crate) const OFFICIAL_MARKETPLACE: &str = "claude-plugins-official";
/// Claude Code が、おすすめを閉じた回数がこの数になると、おすすめをやめる（文書の「After five ignored dialogs」）。
pub(crate) const RECOMMENDATION_IGNORED_LIMIT: u64 = 5;
/// マーケットプレイスの一覧のファイル（`~/.claude/plugins` の下）。
const KNOWN_MARKETPLACES: &str = "known_marketplaces.json";
/// マーケットプレイスの目録（マーケットプレイスのフォルダの下）。
const MARKETPLACE_FILE: &str = ".claude-plugin/marketplace.json";
/// Claude Code の CLI が中で動いていると見る環境変数。tanacode-ex は Claude Code の中ではないので、CLI に渡さない
/// （渡ると `--accept-command` が効かない。文書の「the flag has no effect inside a Claude Code session」）。
const INSIDE_CLAUDE_CODE_VARS: [&str; 2] = ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"];

/// おすすめのカードの「入れる」で入れる先（文書の「Yes, install: Claude Code installs the plugin for your user
/// account」）。
const RECOMMENDATION_SCOPE: &str = USER_SCOPE;
/// 自分（user）の置き場の `scope` の値（`--scope` と `plugin list --json` の `scope`）。
const USER_SCOPE: &str = "user";
/// どの作業フォルダでも同じ物の `scope`（自分の置き場と、管理者の置き場）。
const SHARED_SCOPES: [&str; 2] = [USER_SCOPE, "managed"];
/// CLI に組み込みの物の id の後ろ（どの作業フォルダでも同じ物）。
const BUILTIN_SUFFIX: &str = "@builtin";

/// 入れた物の 1 つ（`plugin list --json` の 1 件。知らせに使う欄だけを読む）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Installed {
    pub id: String,
    /// 画面に出す名前（組み込みの物の `displayName`。無ければ id）。
    pub display_name: Option<String>,
    /// 読めなかったわけ（`errors`）と、注（`notes`）。
    pub errors: Vec<String>,
    pub notes: Vec<String>,
    /// どの作業フォルダでも同じ物か（`scope` が `user`・`managed` か、CLI に組み込みの `@builtin`。知らせを 1 か所に
    /// まとめる）。
    pub shared: bool,
}

impl Installed {
    fn parse(value: &Value) -> Option<Self> {
        let id = value["id"].as_str()?.to_owned();
        let strings = |key: &str| -> Vec<String> {
            value[key]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            display_name: value["displayName"].as_str().map(str::to_owned),
            errors: strings("errors"),
            notes: strings("notes"),
            shared: value["scope"]
                .as_str()
                .is_some_and(|scope| SHARED_SCOPES.contains(&scope))
                || id.ends_with(BUILTIN_SUFFIX),
            id,
        })
    }

    /// 知らせることがあるか（読めなかったわけか注がある）。
    pub(crate) fn has_problem(&self) -> bool {
        !self.errors.is_empty() || !self.notes.is_empty()
    }
}

/// 一覧（入れた物）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Listing {
    pub installed: Vec<Installed>,
}

/// CLI を動かせなかった・答えが読めなかったわけ（画面がロケールの文にする。`plugin_panel::failure_text`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// 一覧の出力に JSON が無い・読めない・形が違う（JSON の読み手の言うわけ。無ければ `None`）。
    UnreadableList(Option<String>),
    /// 時間の上限（秒）までに終わらなかった。
    TimedOut(u64),
    /// 起こせなかった（OS の言うわけ）。
    NotStarted(String),
    /// 答えの行が無かった（使い方の誤り・古い CLI。stderr が空でなければ、それ）。
    NoResult(Option<String>),
}

/// `plugin list --json` の出力を読みます（`--available` 付きの版の、`installed` を持つ形も読む）。
pub(crate) fn parse_listing(stdout: &str) -> Result<Listing, Failure> {
    let start = stdout
        .find(['[', '{'])
        .ok_or(Failure::UnreadableList(None))?;
    let value: Value = serde_json::from_str(stdout[start..].trim())
        .map_err(|error| Failure::UnreadableList(Some(error.to_string())))?;
    let installed = match &value {
        Value::Array(items) => items.as_slice(),
        Value::Object(_) => value["installed"].as_array().map_or(&[][..], Vec::as_slice),
        _ => return Err(Failure::UnreadableList(None)),
    };
    Ok(Listing {
        installed: installed.iter().filter_map(Installed::parse).collect(),
    })
}

/// おすすめのカードから CLI に頼む「入れる」（自分に入れる。`plugin install --scope user`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    pub plugin: String,
    /// 前の答えで見せたコマンド（`shownCommand.sha256`）を、人が許した（`--accept-command`）。
    pub accept: Option<String>,
}

impl Action {
    /// CLI の引数（`plugin` から後ろ）。答えはいつも `--json` で受ける。id は最後に `--` で区切って置く（`-` で始まる
    /// id を選び肢と読ませない。手元の CLI 2.1.356 で、`claude plugin details -- -x@m` が id として読むことを確かめた）。
    pub(crate) fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = ["plugin", "install", "--scope", RECOMMENDATION_SCOPE]
            .map(str::to_owned)
            .to_vec();
        if let Some(sha) = &self.accept {
            args.push("--accept-command".to_owned());
            args.push(sha.clone());
        }
        args.push("--json".to_owned());
        args.push("--".to_owned());
        args.push(self.plugin.clone());
        args
    }
}

/// マーケットプレイスが決めた、入れるときに動かすコマンド（動かさずに見せただけの物。`shownCommand`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShownCommand {
    pub sha256: String,
    /// 人に見せる中身（`sha256` のほかの欄を、そのまま並べる。文書は欄の名前を決めていないので、読み替えない）。
    pub details: Vec<(String, String)>,
}

/// CLI の答え（`--json` の最後の行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Outcome {
    pub ok: bool,
    pub message: String,
    /// もうその形だった（`alreadyInGoalState`。文書の「a script can treat that case as success」）。
    pub already: bool,
    pub shown: Option<ShownCommand>,
}

impl Outcome {
    /// できたとみなすか（もうその形だったときも）。
    pub(crate) fn succeeded(&self) -> bool {
        self.ok || self.already
    }
}

/// `--json` の答えを読みます。読むのは最後の行の JSON だけ（文書の「Parse only that line, because Claude Code prints any
/// command the marketplace declares ahead of it」）。答えの行が無ければ `None`（使い方の誤り。わけは stderr）。
pub(crate) fn parse_outcome(stdout: &str) -> Option<Outcome> {
    let line = stdout.lines().rev().find(|line| !line.trim().is_empty())?;
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let outcome = value["outcome"].as_str()?;
    let shown = value["shownCommand"].as_object().and_then(|shown| {
        let sha256 = shown.get("sha256")?.as_str()?.to_owned();
        let details = shown
            .iter()
            .filter(|(key, _)| key.as_str() != "sha256")
            .map(|(key, value)| {
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                (key.clone(), text)
            })
            .collect();
        Some(ShownCommand { sha256, details })
    });
    Some(Outcome {
        ok: outcome == "ok",
        message: value["message"].as_str().unwrap_or_default().to_owned(),
        already: value["alreadyInGoalState"].as_bool().unwrap_or(false),
        shown,
    })
}

/// CLI を動かした結果。
struct Ran {
    stdout: String,
    stderr: String,
    success: bool,
}

/// CLI を `folder`（project・local の入れる先を決める作業フォルダ）で動かします。stdin は渡さない（端末でないので、
/// マーケットプレイスのコマンドは動かさずに見せるだけになる。文書の「stdin or stdout isn't a TTY」）。
async fn run_cli(
    cli: &Path,
    args: &[String],
    folder: &Path,
    timeout: Duration,
) -> Result<Ran, Failure> {
    let mut command = tokio::process::Command::new(cli);
    command
        .args(args)
        .current_dir(folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for name in INSIDE_CLAUDE_CODE_VARS {
        command.env_remove(name);
    }
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| Failure::TimedOut(timeout.as_secs()))?
        .map_err(|error| Failure::NotStarted(error.to_string()))?;
    Ok(Ran {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
    })
}

/// 入れた物の一覧を、CLI に聞きます。
pub(crate) async fn list(cli: &Path, folder: &Path) -> Result<Listing, Failure> {
    let args = ["plugin", "list", "--json"].map(str::to_owned);
    let ran = run_cli(cli, &args, folder, LIST_TIMEOUT).await?;
    if !ran.success && ran.stdout.trim().is_empty() {
        return Err(Failure::NoResult(stderr_text(&ran.stderr)));
    }
    parse_listing(&ran.stdout)
}

/// 入れる事を CLI に頼みます。答えの行が無ければ（古い CLI・使い方の誤り）、stderr をわけとして返します。
pub(crate) async fn act(cli: &Path, folder: &Path, action: &Action) -> Result<Outcome, Failure> {
    let ran = run_cli(cli, &action.args(), folder, ACTION_TIMEOUT).await?;
    parse_outcome(&ran.stdout).ok_or_else(|| Failure::NoResult(stderr_text(&ran.stderr)))
}

fn stderr_text(stderr: &str) -> Option<String> {
    Some(stderr.trim().to_owned()).filter(|text| !text.is_empty())
}

// ---- 言語サーバーのおすすめ（LSP plugin recommendation） ----

/// マーケットプレイスにある、言語サーバーを持つプラグイン（目録の `lspServers`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LspOffer {
    /// `name@marketplace`。
    pub id: String,
    pub marketplace: String,
    pub description: Option<String>,
    /// 受け持つ拡張子（`.rs` の形）と、サーバーの本体のコマンド（どれか 1 つが PATH にあれば勧める）。
    pub extensions: Vec<String>,
    pub commands: Vec<String>,
}

/// 足したマーケットプレイスの目録から、言語サーバーを持つプラグインを集めます（`plugins_dir` は `~/.claude/plugins`）。
/// 読めない目録は飛ばす。
pub(crate) fn lsp_offers(plugins_dir: &Path) -> Vec<LspOffer> {
    let Ok(text) = std::fs::read_to_string(plugins_dir.join(KNOWN_MARKETPLACES)) else {
        return Vec::new();
    };
    let Ok(Value::Object(known)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let mut offers = Vec::new();
    for (marketplace, entry) in &known {
        let Some(location) = entry["installLocation"].as_str() else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(Path::new(location).join(MARKETPLACE_FILE)) else {
            continue;
        };
        let Ok(catalog) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        for plugin in catalog["plugins"].as_array().into_iter().flatten() {
            let (Some(name), Some(servers)) =
                (plugin["name"].as_str(), plugin["lspServers"].as_object())
            else {
                continue;
            };
            let mut extensions = Vec::new();
            let mut commands = Vec::new();
            for server in servers.values() {
                if let Some(command) = server["command"].as_str() {
                    commands.push(command.to_owned());
                }
                if let Some(map) = server["extensionToLanguage"].as_object() {
                    extensions.extend(map.keys().cloned());
                }
            }
            if extensions.is_empty() || commands.is_empty() {
                continue;
            }
            offers.push(LspOffer {
                id: format!("{name}@{marketplace}"),
                marketplace: marketplace.clone(),
                description: plugin["description"].as_str().map(str::to_owned),
                extensions,
                commands,
            });
        }
    }
    offers
}

/// おすすめを止める決め（tanacode-ex の設定と、Claude Code の `~/.claude.json` の両方を見る）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecommendationOff {
    /// 全部出さない。
    pub all: bool,
    /// このプラグインは出さない（`name@marketplace`）。
    pub never: Vec<String>,
}

impl RecommendationOff {
    /// Claude Code の `~/.claude.json` の決め（`lspRecommendationDisabled`・`lspRecommendationIgnoredCount`・
    /// `lspRecommendationNeverPlugins`。文書の「Turn recommendations back on」）を読みます。tanacode-ex は書かない。
    pub(crate) fn from_claude_json(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let ignored = value["lspRecommendationIgnoredCount"].as_u64().unwrap_or(0);
        Self {
            all: value["lspRecommendationDisabled"]
                .as_bool()
                .unwrap_or(false)
                || ignored >= RECOMMENDATION_IGNORED_LIMIT,
            never: value["lspRecommendationNeverPlugins"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// 2 つの決めを合わせます（どちらかが止めていれば止める）。
    pub(crate) fn merged(mut self, other: Self) -> Self {
        self.all |= other.all;
        for id in other.never {
            if !self.never.contains(&id) {
                self.never.push(id);
            }
        }
        self
    }
}

/// `path` の拡張子を受け持つ、まだ入れていないプラグインの候補（公式のマーケットプレイスの物が先。文書の「Official
/// first」）。本体が PATH にあるかは、呼ぶ側が候補の順に確かめる。
pub(crate) fn candidates<'a>(
    offers: &'a [LspOffer],
    path: &Path,
    installed: &[String],
    off: &RecommendationOff,
) -> Vec<&'a LspOffer> {
    if off.all {
        return Vec::new();
    }
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return Vec::new();
    };
    let extension = format!(".{extension}");
    let mut found: Vec<&LspOffer> = offers
        .iter()
        .filter(|offer| offer.extensions.contains(&extension))
        .filter(|offer| !installed.contains(&offer.id) && !off.never.contains(&offer.id))
        .collect();
    found.sort_by_key(|offer| offer.marketplace != OFFICIAL_MARKETPLACE);
    found
}

#[cfg(test)]
mod tests;
