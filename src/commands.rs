//! 入力欄の `/コマンド`。先頭に `/` を打つと候補を出し、送るときに中身へ置き換えます。
//! tanacode は Claude Code のコマンドとスキルを出していました。tanacode-ex ではアプリの組み込み（圧縮・書き出し）と、
//! スキル（Claude Code と同じ置き場と決まり。正本は `skills.rs`）を扱います。前の形のカスタムコマンド
//! （`.claude/commands/*.md`・`.tanacode/commands`）も、スキルとして同じ決まりで読みます。中身はコマンドを送ったときだけ
//! 読むので、コンテキストは増えません。`user-invocable: false` のスキルは候補に出しません。

use crate::skills::{self, Skill};

/// 候補の数。
const MAX_SUGGESTIONS: usize = 8;

/// どこのコマンドか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// アプリの組み込み。
    Builtin(Builtin),
    /// スキル（と前の形のコマンド）。
    Skill(Box<Skill>),
    /// つないだ MCP サーバーの prompt（`/mcp__サーバー__プロンプト`。Claude Code と同じ）。
    McpPrompt(Box<crate::mcp::McpPrompt>),
}

/// アプリの組み込みのコマンド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Builtin {
    /// 最適化圧縮。
    Compact,
    /// 会話の書き出し。
    Export,
    /// 出力のスタイルを選ぶ・一覧を出す（`/output-style [名前]`。Claude Code と同じ）。
    OutputStyle,
    /// プラグインを読み直す（`/reload-plugins`。Claude Code と同じ。止まった言語サーバーも起こし直せるようにする）。
    ReloadPlugins,
}

/// 出力のスタイルの組み込みのコマンドの名前。
pub(crate) const OUTPUT_STYLE_COMMAND: &str = "output-style";
/// プラグインを読み直す組み込みのコマンドの名前（Claude Code と同じ字）。
pub(crate) const RELOAD_PLUGINS_COMMAND: &str = "reload-plugins";

/// `/` の候補の 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Command {
    pub name: String,
    /// 説明（組み込みは空で、画面の文言を使います）。
    pub description: String,
    pub source: Source,
}

/// 送るときの置き換え。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expansion {
    Builtin(Builtin),
    /// スキル（呼んだスキルと引数）。依頼と一緒に Runtime へ渡し、`use_skill` と同じ確認と許しを通し、本文を埋めて
    /// 依頼の文にする（`AgentEnv::skill_grants`）。
    Skill {
        invoked: skills::Invoked,
    },
    /// `/output-style`（後ろに打った名前。空なら一覧を出す）。
    OutputStyle(String),
    /// 使えないスキル（設定の `skillOverrides: off`。呼ぶ名前）。送らずに、画面の言葉で知らせる。
    Unavailable(String),
    /// MCP の prompt（打った名前と、後ろの文）。候補にある物と、候補に無い `/mcp__…`（まだつないでいないサーバーの物
    /// かもしれない）の両方。画面が貼り付けを後ろの文に戻してから引数を当て（`mcp::PromptCall::resolve`）、依頼と
    /// 一緒に Runtime へ渡す。Runtime は、まだつないでいなければつないでから探し、`prompts/get` で取った文を依頼の文にする。
    McpPrompt {
        command: String,
        args: String,
    },
}

/// プロジェクトのコマンドとスキルを読むフォルダ（`src/delegation.rs` の機微なパスの表もここを見ます）。
pub(crate) const PROJECT_DIRS: [&str; 4] = [
    ".tanacode/commands",
    ".claude/commands",
    ".claude/skills",
    ".tanacode/skills",
];

/// 使えるコマンドの一覧。スキル（`skills::discover` の順）、組み込み、MCP の prompts（`prompts`。つないだサーバーの物）の
/// 順で、同じ名前は先のものを使います（Claude Code と同じく、利用者のスキルが組み込みより先）。
pub(crate) fn list(roots: &skills::Roots, prompts: &[crate::mcp::McpPrompt]) -> Vec<Command> {
    // 前書きで人が呼べる物（`skillOverrides: off` の物も、打ったときに「使えない」と知らせるため持つ。候補には出さない）。
    let mut list: Vec<Command> = skills::discover(roots)
        .into_iter()
        .filter(|skill: &Skill| skill.front.user_invocable)
        .map(|skill| Command {
            name: skill.name.clone(),
            description: skill.description.clone(),
            source: Source::Skill(Box::new(skill)),
        })
        .collect();
    list.push(Command {
        name: "compact".to_owned(),
        description: String::new(),
        source: Source::Builtin(Builtin::Compact),
    });
    list.push(Command {
        name: "export".to_owned(),
        description: String::new(),
        source: Source::Builtin(Builtin::Export),
    });
    list.push(Command {
        name: OUTPUT_STYLE_COMMAND.to_owned(),
        description: String::new(),
        source: Source::Builtin(Builtin::OutputStyle),
    });
    list.push(Command {
        name: RELOAD_PLUGINS_COMMAND.to_owned(),
        description: String::new(),
        source: Source::Builtin(Builtin::ReloadPlugins),
    });
    list.extend(prompts.iter().map(|prompt| Command {
        name: prompt.command.clone(),
        description: prompt.description.clone(),
        source: Source::McpPrompt(Box::new(prompt.clone())),
    }));
    let mut seen = std::collections::HashSet::new();
    list.retain(|command| seen.insert(command.name.clone()));
    list
}

/// 入力が `/…` だけ（先頭の 1 語を打っているところ）なら、打った文字。
pub(crate) fn partial(text: &str) -> Option<&str> {
    let query = text.strip_prefix('/')?;
    (!query.contains(char::is_whitespace)).then_some(query)
}

/// 打った文字に合うコマンド。名前がそのものを先に、次に前方一致、名前の途中の順（Slack と同じく、打ち切った名前も候補に残す）。
pub(crate) fn suggestions<'a>(list: &'a [Command], query: &str) -> Vec<&'a Command> {
    let query = query.to_lowercase();
    let mut ranked: Vec<(usize, &Command)> = list
        .iter()
        .filter(
            |command| !matches!(&command.source, Source::Skill(skill) if !skill.user_invocable()),
        )
        .filter_map(|command| {
            let name = command.name.to_lowercase();
            if name == query {
                Some((0, command))
            } else if name.starts_with(&query) {
                Some((1, command))
            } else {
                name.contains(&query).then_some((2, command))
            }
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, command)| command)
        .collect()
}

/// 送る文が `/名前 引数` なら、置き換えます。知らない名前や読めないファイルは `None`（そのまま送ります）。
/// プラグインのスキルは、ほかとぶつからなければ素の名前でも呼べます。
pub(crate) fn expand(text: &str, list: &[Command], vars: &skills::Vars) -> Option<Expansion> {
    let rest = text.trim_start().strip_prefix('/')?;
    let (name, args) = match rest.find(char::is_whitespace) {
        Some(at) => (&rest[..at], rest[at..].trim()),
        None => (rest, ""),
    };
    let Some(command) = list
        .iter()
        .find(|command| command.name == name)
        .or_else(|| {
            list.iter().find(
                |command| matches!(&command.source, Source::Skill(skill) if skill.answers_to(name)),
            )
        })
    else {
        // まだつないでいない MCP サーバーの prompt かもしれない。ただの文としてモデルに送らず、Runtime がつないでから
        // 打つ名前で探す（無ければ、そう知らせる）。
        return name
            .starts_with(crate::mcp::PROMPT_COMMAND_PREFIX)
            .then(|| Expansion::McpPrompt {
                command: name.to_owned(),
                args: args.to_owned(),
            });
    };
    match &command.source {
        Source::Builtin(Builtin::OutputStyle) => Some(Expansion::OutputStyle(args.to_owned())),
        Source::Builtin(builtin) => Some(Expansion::Builtin(*builtin)),
        // 設定の `skillOverrides: off` は、打っても使えない（Claude Code と同じ）。送らずに知らせる。
        Source::Skill(skill) if !skill.user_invocable() => {
            Some(Expansion::Unavailable(skill.name.clone()))
        }
        Source::McpPrompt(prompt) => Some(Expansion::McpPrompt {
            command: prompt.command.clone(),
            args: args.to_owned(),
        }),
        Source::Skill(skill) => {
            // 読めないファイルは、そのまま送る（今までどおり）。
            // 使った回数は、Runtime が本文を作るときに数える。
            skills::render(skill, args, vars)?;
            Some(Expansion::Skill {
                invoked: skills::Invoked::new(skill.name.clone(), Some(args.to_owned())),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let commands = dir.path().join(".claude/commands");
        std::fs::create_dir_all(commands.join("git")).unwrap();
        std::fs::write(
            commands.join("review.md"),
            "---\ndescription: 差分を見てもらう\n---\n$ARGUMENTS の差分を見て。\n",
        )
        .unwrap();
        std::fs::write(commands.join("git/pr.md"), "# PR を作る\nPR を作って。\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".tanacode/commands")).unwrap();
        std::fs::write(
            dir.path().join(".tanacode/commands/review.md"),
            "こちらを使う: $0 と $1\n",
        )
        .unwrap();
        let skill = dir.path().join(".claude/skills/deploy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: deploy\ndescription: \"出す\"\n---\n手順に沿って出す。\n",
        )
        .unwrap();
        let hidden = dir.path().join(".claude/skills/background");
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(
            hidden.join("SKILL.md"),
            "---\ndescription: モデルだけが使う\nuser-invocable: false\n---\n裏の知識。\n",
        )
        .unwrap();
        dir
    }

    fn roots(dir: &tempfile::TempDir) -> skills::Roots {
        skills::Roots::of(dir.path(), &[])
    }

    #[test]
    fn スキルとコマンドと組み込みを並べ_人が呼べない物は出さない() {
        let dir = workspace();
        let list = list(&roots(&dir), &[]);
        let names: Vec<_> = list.iter().map(|command| command.name.as_str()).collect();
        // スキルが前の形のコマンドより先。`.tanacode/commands` は `.claude/commands` より先。
        assert_eq!(
            names,
            [
                "deploy",
                "review",
                "git:pr",
                "compact",
                "export",
                "output-style",
                "reload-plugins"
            ]
        );
        // `/reload-plugins` は組み込みのコマンド。
        assert_eq!(
            expand("/reload-plugins", &list, &skills::Vars::default()),
            Some(Expansion::Builtin(Builtin::ReloadPlugins))
        );
        // `/output-style` は後ろに打った名前を渡す。
        assert_eq!(
            expand("/output-style concise", &list, &skills::Vars::default()),
            Some(Expansion::OutputStyle("concise".to_owned()))
        );
        assert_eq!(list[0].description, "出す");
        assert_eq!(list[2].description, "PR を作る");
        let found: Vec<_> = suggestions(&list, "e")
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(
            found,
            [
                "export",
                "deploy",
                "review",
                "output-style",
                "reload-plugins"
            ]
        );
        let found: Vec<_> = suggestions(&list, "review")
            .iter()
            .map(|command| command.name.as_str())
            .collect();
        assert_eq!(found, ["review"], "打ち切った名前も候補に残す");
        assert_eq!(partial("/rev"), Some("rev"));
        assert_eq!(partial("/review a"), None);
        assert_eq!(partial("見て /a"), None);
    }

    #[test]
    fn mcp_の_prompt_は_mcp_サーバー_名前の形で候補に出し_引数を当てて送る() {
        let dir = workspace();
        let prompt = crate::mcp::McpPrompt {
            server: "github".to_owned(),
            name: "pr_review".to_owned(),
            command: crate::mcp::prompt_command("github", "pr_review"),
            description: "PR を見る".to_owned(),
            arguments: vec![crate::mcp::PromptArgument {
                name: "pr".to_owned(),
                description: String::new(),
                required: true,
            }],
        };
        let list = list(&roots(&dir), std::slice::from_ref(&prompt));
        let found = suggestions(&list, "mcp__git");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "mcp__github__pr_review");
        let vars = skills::Vars::default();
        assert_eq!(
            expand("/mcp__github__pr_review 456 急ぎ", &list, &vars),
            Some(Expansion::McpPrompt {
                command: "mcp__github__pr_review".to_owned(),
                args: "456 急ぎ".to_owned(),
            })
        );
        // 候補に無い `/mcp__…` も、ただの文にせず prompt として渡す（まだつないでいないサーバーの物かもしれない）。
        assert_eq!(
            expand("/mcp__slack__summary today", &list, &vars),
            Some(Expansion::McpPrompt {
                command: "mcp__slack__summary".to_owned(),
                args: "today".to_owned(),
            })
        );
        // 同じ名前のスキルがあれば、スキルが先（同じ名前は先の物）。
        let skill = dir.path().join(".claude/skills/mcp__github__pr_review");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: s\n---\nx\n").unwrap();
        let list = super::list(&roots(&dir), std::slice::from_ref(&prompt));
        assert!(matches!(
            expand("/mcp__github__pr_review 1", &list, &vars),
            Some(Expansion::Skill { .. })
        ));
    }

    #[test]
    fn 送るときに中身へ置き換える() {
        let dir = workspace();
        let list = list(&roots(&dir), &[]);
        let vars = skills::Vars::default();
        // 本文は Runtime が、返した名前と引数で埋める（同じ `skills::render`）。
        let prompt = |text: &str| match expand(text, &list, &vars) {
            Some(Expansion::Skill { invoked }) => {
                let skill = list
                    .iter()
                    .find_map(|command| match &command.source {
                        Source::Skill(skill) if skill.name == invoked.name => Some(skill),
                        _ => None,
                    })
                    .unwrap();
                skills::render(skill, invoked.args.as_deref().unwrap(), &vars).unwrap()
            }
            other => panic!("{other:?}"),
        };
        // 呼んだスキルの名前も返す（Runtime が確かめと許しに使う）。
        assert!(matches!(
            expand("/deploy", &list, &vars),
            Some(Expansion::Skill { invoked, .. }) if invoked.name == "deploy"
        ));
        // `$0`・`$1` は 0 から数える（Claude Code と同じ）。
        assert!(prompt("/review main dev").ends_with("こちらを使う: main と dev"));
        // どの置き場所も受け取らなければ、最後に添える。
        assert!(prompt("/git:pr 急ぎ").ends_with("# PR を作る\nPR を作って。\n\nARGUMENTS: 急ぎ"));
        let skill = prompt("/deploy");
        assert!(
            skill.starts_with("Use the skill \"deploy\"") && skill.ends_with("手順に沿って出す。")
        );
        assert_eq!(
            expand("/compact", &list, &vars),
            Some(Expansion::Builtin(Builtin::Compact))
        );
        // 人が呼べないスキル・知らない名前・ふつうの文は置き換えない。
        assert_eq!(expand("/background", &list, &vars), None);
        // 設定の `skillOverrides: off` のスキルは、候補に出さず、打ったら「使えない」と知らせる（送らない）。
        let skill = dir.path().join(".claude/skills/gone");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\ndescription: 切った\n---\nx\n").unwrap();
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            r#"{"skillOverrides": {"gone": "off"}}"#,
        )
        .unwrap();
        let list = super::list(&roots(&dir), &[]);
        assert!(suggestions(&list, "gone").is_empty());
        assert_eq!(
            expand("/gone", &list, &vars),
            Some(Expansion::Unavailable("gone".to_owned()))
        );
        assert_eq!(expand("/unknown", &list, &vars), None);
        assert_eq!(expand("ふつうの文", &list, &vars), None);
    }
}
