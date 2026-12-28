//! エージェントが確認なしに書いてよい、`.claude/` の下の成果物の置き場（設定の「権限」でユーザーが登録する。既定は空）。
//!
//! `.claude/` の下は設定や指示として読み込まれるので、書き換えは判定に回します（`delegation::sensitive_path`）。
//! 設計書や調査結果を置くフォルダだけを、作業フォルダからの相対パスで外せるようにします。書き方と照らし方の正本はここです。
//!
//! 登録したフォルダの中でも、設定や指示として読み込まれうる名前（[`is_reserved`]）は外しません。

use std::path::{Component, Path, PathBuf};

/// 登録できるのは、このフォルダの下だけ。
const PARENT: &str = ".claude";
/// Claude Code が設定・指示・動かす物として読むフォルダとファイルの名前（小文字）。どの深さにあっても登録と書き込みの対象に
/// しない。
const RESERVED: [&str; 26] = [
    "agents",
    "agent-memory",
    "agent-memory-local",
    "commands",
    "hooks",
    "output-styles",
    "plugins",
    "rules",
    "skills",
    "themes",
    "workflows",
    "worktrees",
    "monitors",
    ".claude-plugin",
    ".claude.json",
    ".lsp.json",
    ".worktreeinclude",
    "hooks.json",
    "keybindings.json",
    "launch.json",
    "loop.md",
    "marketplace.json",
    "plugin.json",
    "scheduled_tasks.json",
    "skill.md",
    "statusline.sh",
];
/// 登録するパスの長さの上限（文字）。
const MAX_CHARS: usize = 200;

/// 設定や指示として読み込まれうる名前か。
fn is_reserved(name: &str) -> bool {
    // macOS のファイルシステムが同じ名前とみなす字（`ſkills`・合字の `workﬂows` など）をそろえ、見えない字は断る。
    let name = name.to_uppercase().to_lowercase();
    let hidden = |c: char| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
            || matches!(c, '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
    };
    name.contains(hidden)
        || RESERVED.contains(&name.as_str())
        || (name.contains("settings") && name.ends_with(".json"))
        || crate::delegation::sensitive_path(Path::new(&name)).is_some()
}

/// 登録するフォルダの書き方をそろえます（`./.claude/design-briefs/` → `.claude/design-briefs`）。`.claude/` の下の普通の
/// フォルダでなければ `None`。
pub(crate) fn normalize(input: &str) -> Option<String> {
    let text = input.trim();
    let text = text.strip_prefix("./").unwrap_or(text);
    let text = text.strip_suffix('/').unwrap_or(text);
    let mut names = text.split('/');
    let parent = names.next()?;
    let rest: Vec<&str> = names.collect();
    let plain = |name: &&str| {
        !name.is_empty()
            && !matches!(*name, "." | "..")
            && name.trim() == *name
            && !name.contains(|c: char| c.is_control() || "*?[]{}\\".contains(c))
            && !is_reserved(name)
    };
    (parent.eq_ignore_ascii_case(PARENT)
        && !rest.is_empty()
        && rest.iter().all(plain)
        && text.chars().count() <= MAX_CHARS)
        .then(|| format!("{PARENT}/{}", rest.join("/")))
}

/// 書き方をそろえ、登録できない物と重なりを除いて、名前の順に並べます。
pub(crate) fn keep_valid(folders: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = folders
        .iter()
        .filter_map(|folder| normalize(folder))
        .collect();
    kept.sort_by_cached_key(|folder| (folder.to_lowercase(), folder.clone()));
    kept.dedup_by_key(|folder| folder.to_lowercase());
    kept
}

/// 作業フォルダからの相対パス `relative`（シンボリックリンクを解いた物）が、登録したフォルダの中の、設定や指示として
/// 読み込まれない物か。登録したフォルダそのものも含みます。大文字と小文字は区別しません。
pub(crate) fn covers(folders: &[String], relative: &Path) -> bool {
    let mut names = Vec::new();
    for part in relative.components() {
        match part {
            Component::Normal(name) => match name.to_str() {
                Some(name) => names.push(name.to_lowercase()),
                None => return false,
            },
            Component::CurDir => {}
            _ => return false,
        }
    }
    let path: PathBuf = names.iter().collect();
    folders.iter().any(|folder| {
        path.strip_prefix(folder.to_lowercase())
            .is_ok_and(|rest| !guarded(rest))
    })
}

/// 登録したフォルダの中の位置 `rest` が、設定や指示として読み込まれうる物か、ほかの理由で確かめる物（git・秘密・CI など）か。
fn guarded(rest: &Path) -> bool {
    use crate::delegation::{SensitivePath, sensitive_path};
    // ビルドの定義は、作業フォルダのほかの場所でも確かめない。
    sensitive_path(rest).is_some_and(|kind| kind != SensitivePath::BuildDefinition)
        || rest.iter().filter_map(|name| name.to_str()).any(|name| {
            is_reserved(name)
                && sensitive_path(Path::new(name)) != Some(SensitivePath::BuildDefinition)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 登録できるのは_claude_の下の普通のフォルダだけ() {
        for (input, want) in [
            (".claude/design-briefs/", ".claude/design-briefs"),
            (" ./.claude/design-briefs ", ".claude/design-briefs"),
            (".Claude/Design/調査", ".claude/Design/調査"),
        ] {
            assert_eq!(normalize(input).as_deref(), Some(want), "{input}");
        }
        for input in [
            "",
            ".",
            ".claude",
            ".claude/",
            ".claude//",
            ".claude/.",
            ".claude/..",
            ".claude/x/../agents",
            ".claude/x//y",
            ".claude/*",
            ".claude/design-*",
            "/.claude/design-briefs",
            "~/.claude/design-briefs",
            "/Users/me/app/.claude/design-briefs",
            "../.claude/design-briefs",
            "docs",
            "app/.claude/design-briefs",
            ".git/hooks",
            ".codex/briefs",
            ".tanacode/briefs",
            ".claude/agents",
            ".claude/Skills",
            ".claude/commands/x",
            ".claude/x/hooks",
            ".claude/rules",
            ".claude/workflows",
            ".claude/worktrees",
            ".claude/settings.json",
            ".claude/x/.claude",
            ".claude/x/.git",
            ".claude/.env",
        ] {
            assert_eq!(normalize(input), None, "{input}");
        }
        assert_eq!(
            keep_valid(&[
                ".claude/b".to_owned(),
                ".claude/agents".to_owned(),
                ".claude/a/".to_owned(),
                ".claude/B".to_owned(),
            ]),
            [".claude/a", ".claude/B"]
        );
    }

    #[test]
    fn 登録した所の中だけに当て_設定や指示になる名前は外さない() {
        let folders = [".claude/design-briefs".to_owned()];
        for path in [
            ".claude/design-briefs",
            ".claude/design-briefs/要件.md",
            ".claude/design-briefs/feature/login/design.md",
            ".claude/Design-Briefs/a.json",
            ".claude/design-briefs/package.json",
        ] {
            assert!(covers(&folders, Path::new(path)), "{path}");
            assert!(!covers(&[], Path::new(path)), "{path}");
        }
        for path in [
            ".claude",
            ".claude/other/a.md",
            ".claude/design-briefs-2/a.md",
            ".claude/agents/a.md",
            ".claude/design-briefs/../agents/a.md",
            "app/.claude/design-briefs/a.md",
            "/.claude/design-briefs/a.md",
            ".claude/design-briefs/settings.json",
            ".claude/design-briefs/x/settings.local.json",
            ".claude/design-briefs/agents/a.md",
            ".claude/design-briefs/x/Skills/a/SKILL.md",
            ".claude/design-briefs/commands/a.md",
            ".claude/design-briefs/workflows/a.js",
            ".claude/design-briefs/hooks/a.sh",
            ".claude/design-briefs/hooks",
            ".claude/design-briefs/ſkills/a.md",
            ".claude/design-briefs/work\u{fb02}ows/a.js",
            ".claude/design-briefs/ski\u{200d}lls/a.md",
            ".claude/design-briefs/rules/a.md",
            ".claude/design-briefs/CLAUDE.md",
            ".claude/design-briefs/x/AGENTS.md",
            ".claude/design-briefs/.mcp.json",
            ".claude/design-briefs/.claude/a.md",
            ".claude/design-briefs/.codex/a.md",
            ".claude/design-briefs/.git/config",
            ".claude/design-briefs/pre-commit",
            ".claude/design-briefs/.env",
            ".claude/design-briefs/key.pem",
            ".claude/design-briefs/.github/workflows/a.yml",
        ] {
            assert!(!covers(&folders, Path::new(path)), "{path}");
        }
    }
}
