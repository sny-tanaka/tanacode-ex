//! ウォークスルーを GitHub の PR にコメントとして載せる（tanacode の walkthrough-github.ts・walkthrough-comment.ts の移植）。
//!
//! 本文はステップから組み立て、エージェントには書かせません。ステップの順に、見出し・コミットに固定したコードへのリンク
//! （GitHub が埋め込んで見せる）・説明を並べます。リンクは手元の HEAD を指すので、HEAD が PR の最新のコミットと同じで、
//! ステップのファイルがそのコミットのとおりのときだけ載せます（代わりにプッシュや PR の作成はしません）。
//! GitHub とは `gh` で話します。

use crate::walkthrough::Walkthrough;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// GitHub のコメントの長さの上限。
const MAX_COMMENT_CHARS: usize = 65536;

/// 載せられない理由などの文言（画面の言語か英語）。`{…}` を入れ替えて使います。
pub(crate) struct Texts {
    pub no_steps: String,
    pub outside_files: String,
    pub not_repo: String,
    pub detached: String,
    pub pr_lookup_failed: String,
    pub no_open_pr: String,
    pub head_mismatch: String,
    pub missing_files: String,
    pub dirty_files: String,
    pub empty_body: String,
    pub too_long: String,
    /// `{title}`
    pub heading: String,
    /// `{count}` `{commit}`
    pub summary: String,
    pub attribution: String,
}

impl Texts {
    /// エージェントに返す英語の文言。
    pub(crate) fn english() -> Self {
        Self {
            no_steps: "The walkthrough has no steps.".to_owned(),
            outside_files: "Some steps show files outside the working folder: {files}. They are not in the PR, so this walkthrough cannot be posted. To post it, start a walkthrough without those steps.".to_owned(),
            not_repo: "The working folder is not a git repository.".to_owned(),
            detached: "Not on a branch (detached HEAD).".to_owned(),
            pr_lookup_failed: "Could not look up the GitHub PR. Check that gh is installed and logged in (gh auth status).".to_owned(),
            no_open_pr: "The branch {branch} has no open PR. Create the PR first.".to_owned(),
            head_mismatch: "The local HEAD ({local}) is not the latest commit of the PR ({remote}). Push (or pull) before posting.".to_owned(),
            missing_files: "Some files are not in the commit: {files}. Commit and push them before posting.".to_owned(),
            dirty_files: "Some files have uncommitted changes: {files}. Commit and push them before posting.".to_owned(),
            empty_body: "The comment is empty.".to_owned(),
            too_long: "The comment is too long ({count} characters; a GitHub comment can have up to {max}). Shorten the explanations.".to_owned(),
            heading: "Walkthrough: {title}".to_owned(),
            summary: "{count} steps. The code is as of commit {commit}.".to_owned(),
            attribution: "Claude wrote this explanation in a tanacode-ex walkthrough.".to_owned(),
        }
    }
}

/// 載せる先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub number: u64,
    pub url: String,
    pub sha: String,
    repo_url: String,
    /// リポジトリのルートから作業フォルダまで（ルートなら空。末尾は `/`）。
    prefix: String,
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    crate::git::read(cwd, args).ok()
}

fn gh(cwd: &Path, args: &[&str], input: Option<&str>) -> Result<String, String> {
    let mut command = Command::new("gh");
    crate::shell_path::apply(&mut command);
    let mut child = command
        .args(args)
        .current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(input.as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// ステップのファイル（重なりなし、順番どおり）。
fn step_files(walkthrough: &Walkthrough) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for step in &walkthrough.steps {
        if !files.contains(&step.path) {
            files.push(step.path.clone());
        }
    }
    files
}

/// PR の URL（https://github.com/owner/repo/pull/12）から、リポジトリの URL。
fn repo_url_of(pr_url: &str) -> Option<String> {
    let (repo, rest) = pr_url.split_once("/pull/")?;
    (repo.starts_with("http") && rest.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
        .then(|| repo.to_owned())
}

fn permalink(repo_url: &str, sha: &str, path: &str, start: usize, end: usize) -> String {
    let encoded = path
        .split('/')
        .map(|part| {
            part.bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                        (byte as char).to_string()
                    } else {
                        format!("%{byte:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    let lines = if start == end {
        format!("L{start}")
    } else {
        format!("L{start}-L{end}")
    };
    format!("{repo_url}/blob/{sha}/{encoded}#{lines}")
}

/// 載せられるか確かめます。だめなら理由。
pub(crate) fn target(
    cwd: &Path,
    walkthrough: &Walkthrough,
    texts: &Texts,
) -> Result<Target, String> {
    let list = |files: &[String]| files.join(", ");
    if walkthrough.steps.is_empty() {
        return Err(texts.no_steps.clone());
    }
    let files = step_files(walkthrough);
    let outside: Vec<String> = files
        .iter()
        .filter(|file| {
            Path::new(file).is_absolute()
                || Path::new(file)
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        })
        .cloned()
        .collect();
    if !outside.is_empty() {
        return Err(texts.outside_files.replace("{files}", &list(&outside)));
    }
    let prefix = git(cwd, &["rev-parse", "--show-prefix"])
        .ok_or_else(|| texts.not_repo.clone())?
        .trim()
        .to_owned();
    let info = crate::git::repo_info(cwd);
    let branch = info.branch.ok_or_else(|| texts.detached.clone())?;
    // プッシュ先のブランチの名前（上流があればその名前）。
    let pushed = git(cwd, &["config", "--get", &format!("branch.{branch}.merge")])
        .and_then(|merge| merge.trim().strip_prefix("refs/heads/").map(str::to_owned))
        .unwrap_or_else(|| branch.clone());
    let out = gh(
        cwd,
        &[
            "pr",
            "list",
            "--head",
            &pushed,
            "--state",
            "open",
            "--limit",
            "5",
            "--json",
            "number,headRefOid,url",
        ],
        None,
    )
    .map_err(|_| texts.pr_lookup_failed.clone())?;
    let prs: serde_json::Value =
        serde_json::from_str(&out).map_err(|_| texts.pr_lookup_failed.clone())?;
    let pr = prs
        .as_array()
        .and_then(|prs| prs.first())
        .ok_or_else(|| texts.no_open_pr.replace("{branch}", &branch))?;
    let url = pr["url"].as_str().unwrap_or_default().to_owned();
    let repo_url = repo_url_of(&url).ok_or_else(|| texts.pr_lookup_failed.clone())?;
    let head = pr["headRefOid"].as_str().unwrap_or_default();
    let sha = git(cwd, &["rev-parse", "HEAD"])
        .unwrap_or_default()
        .trim()
        .to_owned();
    if sha != head {
        return Err(texts
            .head_mismatch
            .replace("{local}", sha.get(..7).unwrap_or(&sha))
            .replace("{remote}", head.get(..7).unwrap_or(head)));
    }
    let missing: Vec<String> = files
        .iter()
        .filter(|file| git(cwd, &["cat-file", "-e", &format!("HEAD:{prefix}{file}")]).is_none())
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(texts.missing_files.replace("{files}", &list(&missing)));
    }
    let changed: Vec<String> = crate::git::status(cwd)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    let dirty: Vec<String> = files
        .iter()
        .filter(|file| changed.contains(file))
        .cloned()
        .collect();
    if !dirty.is_empty() {
        return Err(texts.dirty_files.replace("{files}", &list(&dirty)));
    }
    Ok(Target {
        number: pr["number"].as_u64().unwrap_or_default(),
        url,
        sha,
        repo_url,
        prefix,
    })
}

/// コメントの本文（一言は含めない）。
pub(crate) fn body(walkthrough: &Walkthrough, target: &Target, texts: &Texts) -> String {
    let total = walkthrough.steps.len();
    let mut parts = vec![format!(
        "## {}\n\n{}",
        texts.heading.replace("{title}", &walkthrough.title),
        texts
            .summary
            .replace("{count}", &total.to_string())
            .replace(
                "{commit}",
                &format!("`{}`", target.sha.get(..7).unwrap_or(&target.sha))
            )
    )];
    for (index, step) in walkthrough.steps.iter().enumerate() {
        // リンクは前後を空行にして 1 行だけで置く（埋め込みになる条件）。
        parts.push(format!(
            "### {}/{total} {}\n\n{}\n\n{}",
            index + 1,
            step.title,
            permalink(
                &target.repo_url,
                &target.sha,
                &format!("{}{}", target.prefix, step.path),
                step.start,
                step.end
            ),
            step.body.trim()
        ));
    }
    parts.join("\n\n")
}

/// 投稿する本文。`attribution` なら最後に一言を添えます。
pub(crate) fn final_body(body: &str, attribution: bool, texts: &Texts) -> String {
    let text = body.trim();
    if attribution {
        format!("{text}\n\n---\n_{}_", texts.attribution)
    } else {
        text.to_owned()
    }
}

/// 投稿します。直前にもう一度確かめます。書いたコメントの URL を返します。
pub(crate) fn post(
    cwd: &Path,
    walkthrough: &Walkthrough,
    text: &str,
    texts: &Texts,
) -> Result<String, String> {
    let target = target(cwd, walkthrough, texts)?;
    if text.trim().is_empty() {
        return Err(texts.empty_body.clone());
    }
    let count = text.chars().count();
    if count > MAX_COMMENT_CHARS {
        return Err(texts
            .too_long
            .replace("{count}", &count.to_string())
            .replace("{max}", &MAX_COMMENT_CHARS.to_string()));
    }
    let out = gh(
        cwd,
        &[
            "pr",
            "comment",
            &target.number.to_string(),
            "--body-file",
            "-",
        ],
        Some(text),
    )?;
    let url = out.trim().lines().last().unwrap_or_default().to_owned();
    Ok(if url.starts_with("http") {
        url
    } else {
        target.url
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walkthrough::{Mover, Step, View};

    #[test]
    fn 本文はステップの見出しとパーマリンクと説明を並べる() {
        let walkthrough = Walkthrough {
            title: "税率".to_owned(),
            steps: vec![Step {
                path: "src/税 率.rs".to_owned(),
                start: 3,
                end: 5,
                title: "読む".to_owned(),
                body: " なぜ ".to_owned(),
                view: View::File,
            }],
            open: true,
            current: 0,
            aside: None,
            visited: vec![0],
            moved_by: Mover::Agent,
            seq: 1,
            shown: None,
        };
        let target = Target {
            number: 7,
            url: "https://github.com/o/r/pull/7".to_owned(),
            sha: "0123456789abcdef".to_owned(),
            repo_url: repo_url_of("https://github.com/o/r/pull/7").unwrap(),
            prefix: "app/".to_owned(),
        };
        let texts = Texts::english();
        let body = body(&walkthrough, &target, &texts);
        assert_eq!(
            body,
            "## Walkthrough: 税率\n\n1 steps. The code is as of commit `0123456`.\n\n### 1/1 読む\n\nhttps://github.com/o/r/blob/0123456789abcdef/app/src/%E7%A8%8E%20%E7%8E%87.rs#L3-L5\n\nなぜ"
        );
        assert!(
            final_body(&body, true, &texts)
                .ends_with("---\n_Claude wrote this explanation in a tanacode-ex walkthrough._")
        );
        assert!(target_err_outside());
    }

    fn target_err_outside() -> bool {
        let walkthrough = Walkthrough {
            title: "t".to_owned(),
            steps: vec![Step {
                path: "/etc/hosts".to_owned(),
                start: 1,
                end: 1,
                title: "x".to_owned(),
                body: "y".to_owned(),
                view: View::File,
            }],
            open: true,
            current: 0,
            aside: None,
            visited: vec![],
            moved_by: Mover::Agent,
            seq: 1,
            shown: None,
        };
        target(Path::new("/tmp"), &walkthrough, &Texts::english())
            .unwrap_err()
            .contains("/etc/hosts")
    }
}
