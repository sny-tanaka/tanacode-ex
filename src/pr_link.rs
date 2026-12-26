//! ステータスバーに出す、今のブランチの GitHub の PR（tanacode の `pullRequestsOf` と StatusBar の「PR #12」）。
//! `gh pr list --head ブランチ` で探します。`gh` が無い・ログインしていない・GitHub のリポジトリでないなど、
//! 調べられなければ何も出しません。

use std::path::Path;
use std::process::{Command, Stdio};

/// 同じフォルダを調べ直すまでの間（秒）。
pub(crate) const RECHECK_SECONDS: f64 = 60.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequest {
    pub number: u64,
    pub url: String,
    /// OPEN・MERGED・CLOSED。
    pub state: String,
}

/// フォルダの今のブランチと、そのブランチから作った PR（新しいものを 1 つ）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Lookup {
    pub branch: Option<String>,
    pub pr: Option<PullRequest>,
}

/// `gh pr list --json` の出力から、いちばん新しい PR を選びます。開いているものがあればそれを先にします。
pub(crate) fn pick(json: &str) -> Option<PullRequest> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let list: Vec<PullRequest> = value
        .as_array()?
        .iter()
        .filter_map(|item| {
            Some(PullRequest {
                number: item["number"].as_u64()?,
                url: item["url"].as_str()?.to_owned(),
                state: item["state"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect();
    list.iter()
        .find(|pr| pr.state == "OPEN")
        .or_else(|| list.first())
        .cloned()
}

/// git と gh で調べます（時間がかかることがあるので、画面とは別のスレッドで呼びます）。
pub(crate) fn lookup(cwd: &Path) -> Lookup {
    let branch = crate::git::read(cwd, &["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .map(|out| out.trim().to_owned())
        .filter(|out| !out.is_empty());
    let pr = branch.as_deref().and_then(|branch| {
        let mut command = Command::new("gh");
        crate::shell_path::apply(&mut command);
        let output = command
            .args([
                "pr",
                "list",
                "--head",
                branch,
                "--state",
                "all",
                "--limit",
                "20",
                "--json",
                "number,url,state",
            ])
            .current_dir(cwd)
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        pick(&String::from_utf8_lossy(&output.stdout))
    });
    Lookup { branch, pr }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 開いているprを先に選ぶ() {
        let json = r#"[
            {"number": 3, "url": "https://github.com/a/b/pull/3", "state": "CLOSED"},
            {"number": 2, "url": "https://github.com/a/b/pull/2", "state": "OPEN"}
        ]"#;
        assert_eq!(pick(json).unwrap().number, 2);
        let merged = r#"[{"number": 5, "url": "u", "state": "MERGED"}]"#;
        assert_eq!(pick(merged).unwrap().state, "MERGED");
        assert_eq!(pick("[]"), None);
        assert_eq!(pick("not json"), None);
    }

    #[test]
    fn gitでないフォルダはブランチもprも無い() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(lookup(dir.path()), Lookup::default());
    }
}
