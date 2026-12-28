//! ほかのエージェントの様子を読むツール（tanacode の read_session・get_session_diff を移したもの）。
//! 同じチャンネルにいるエージェントだけを読めます。読むだけで、何も変えません。
//! 長い返事は真ん中を省き、結果の全体も上限で切るので、読む側のコンテキストを食いつぶしません。

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) const READ_AGENT: &str = "read_agent";
pub(crate) const AGENT_DIFF: &str = "get_agent_diff";
pub(crate) const TOOLS: [&str; 2] = [READ_AGENT, AGENT_DIFF];

/// 読む依頼の数（既定と上限）。
pub(crate) const DEFAULT_TURNS: usize = 3;
const MAX_TURNS: usize = 20;
/// 返事 1 つの字数（既定と上限）。
pub(crate) const DEFAULT_RESPONSE_CHARS: usize = 4_000;
const MAX_RESPONSE_CHARS: usize = 60_000;
/// 結果全体の上限（字）。
pub(crate) const MAX_RESULT_CHARS: usize = 60_000;

pub(crate) fn definitions() -> Vec<Value> {
    vec![
        crate::tools::function(
            READ_AGENT,
            "Read another agent's state and recent conversation. You can read only agents that share a channel with you. Returns its state (working, waiting for permission, waiting for an answer, idle), its folder and branch, and the latest `turns` requests with its responses (default 3). Each request is marked as from the user or as a mention. Long responses are cut in the middle; the last response of each request is kept up to max_response_chars. Use it to see what a teammate is doing or has reported, instead of asking it again.",
            json!({
                "agent":{"type":"string","description":"Name of the agent, with or without the leading @."},
                "turns":{"type":"integer","description":"Number of requests to read, counting back from the latest, 1 to 20. Optional; the default is 3."},
                "max_response_chars":{"type":"integer","description":"Maximum characters of each response, up to 60000. Optional; the default is 4000."}
            }),
            &["agent"],
        ),
        crate::tools::function(
            AGENT_DIFF,
            "Return the changes in another agent's folder (on its branch: from the merge base with its base branch to the working tree, including uncommitted and untracked files) as a file list and a unified diff. When the channel has several working folders, the result covers each of them. You can read only agents that share a channel with you. With path, only that file or folder.",
            json!({
                "agent":{"type":"string","description":"Name of the agent, with or without the leading @."},
                "path":{"type":"string","description":"Path relative to the agent's folder (a file or a folder), or an absolute path inside one of its other working folders. Optional."}
            }),
            &["agent"],
        ),
    ]
}

/// `turns` と `max_response_chars` を読みます。
pub(crate) fn limits(args: &Value) -> (usize, usize) {
    let turns = args["turns"]
        .as_u64()
        .map_or(DEFAULT_TURNS, |turns| (turns as usize).clamp(1, MAX_TURNS));
    let chars = args["max_response_chars"]
        .as_u64()
        .map_or(DEFAULT_RESPONSE_CHARS, |chars| {
            (chars as usize).clamp(200, MAX_RESPONSE_CHARS)
        });
    (turns, chars)
}

/// 長い文の真ん中を省きます。
pub(crate) fn cut_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let head = max * 2 / 3;
    let tail = max - head;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}\n…（{} 文字を省略しました）…\n{end}", count - max)
}

/// 結果の全体を上限で切ります（後ろを残します。新しいものほど後ろにあるため）。
pub(crate) fn cap(text: String) -> String {
    let count = text.chars().count();
    if count <= MAX_RESULT_CHARS {
        return text;
    }
    let kept: String = text.chars().skip(count - MAX_RESULT_CHARS).collect();
    format!(
        "…（前の {} 文字を省略しました）…\n{kept}",
        count - MAX_RESULT_CHARS
    )
}

/// 会話の 1 つの依頼と、その返事。
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Turn {
    /// だれからの依頼か（利用者・メンションの見出し）。
    pub from: String,
    pub request: String,
    pub responses: Vec<String>,
    /// 使ったツールの数。
    pub tools: usize,
}

/// 読んだ依頼を文にします。返事は最後のものを `max` 字まで、それより前は短く。
pub(crate) fn render_turns(turns: &[Turn], max: usize) -> String {
    let mut text = String::new();
    for (index, turn) in turns.iter().enumerate() {
        text.push_str(&format!(
            "\n## 依頼 {}（{}）\n{}\n",
            index + 1,
            turn.from,
            cut_middle(turn.request.trim(), max)
        ));
        if turn.tools > 0 {
            text.push_str(&format!("（ツールを {} 回使用）\n", turn.tools));
        }
        let last = turn.responses.len().saturating_sub(1);
        for (at, response) in turn.responses.iter().enumerate() {
            let limit = if at == last { max } else { max.min(600) };
            text.push_str(&format!(
                "\n### 返信\n{}\n",
                cut_middle(response.trim(), limit)
            ));
        }
        if turn.responses.is_empty() {
            text.push_str("\n（返信はまだありません）\n");
        }
    }
    text
}

/// エージェントの作業フォルダ `main` と、2 つ目以降の作業フォルダ `others` の変更。`path` は `main` からの相対パスか、`others` の
/// 中の絶対パスで、あればそこだけを返します。
pub(crate) fn diff_all(
    main: &Path,
    others: &[PathBuf],
    path: Option<&str>,
) -> Result<String, String> {
    if let Some(path) = path {
        let inside =
            |folder: &PathBuf| Some((folder.clone(), Path::new(path).strip_prefix(folder).ok()?));
        return match others.iter().find_map(inside) {
            Some((folder, rest)) if rest.as_os_str().is_empty() => diff(&folder, None),
            Some((folder, rest)) => diff(&folder, Some(&rest.to_string_lossy())),
            None => diff(main, Some(path)),
        };
    }
    // 1 つ目と同じ worktree の中のフォルダは、1 つ目の変更に含まれる。
    let mut others = others
        .iter()
        .filter(|folder| !folder.starts_with(main))
        .peekable();
    if others.peek().is_none() {
        return diff(main, None);
    }
    let folders = std::iter::once(main).chain(others.map(PathBuf::as_path));
    let part = |folder: &Path| {
        let text = diff(folder, None).unwrap_or_else(|error| error);
        format!("# フォルダ: {}\n{}", folder.display(), text.trim_end())
    };
    Ok(cap(folders.map(part).collect::<Vec<_>>().join("\n\n")))
}

/// フォルダの変更（ブランチの基点から作業中のファイルまで）。`path` があればそこだけ。
pub(crate) fn diff(cwd: &Path, path: Option<&str>) -> Result<String, String> {
    if let Some(path) = path
        && (path.starts_with('/') || path.split('/').any(|part| part == ".."))
    {
        return Err("path はエージェントのフォルダからの相対パスで指定してください。".to_owned());
    }
    if crate::git::read(cwd, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err("このエージェントのフォルダは git リポジトリではありません。".to_owned());
    }
    let info = crate::git::repo_info(cwd);
    let base = if info.empty {
        // まだコミットが無ければ、空の木と比べる。
        (EMPTY_TREE.to_owned(), "最初のコミットの前".to_owned())
    } else {
        crate::git::branch_base(cwd, &info)
            .map(|base| (base.merge_base, base.reference))
            .unwrap_or_else(|| ("HEAD".to_owned(), "HEAD".to_owned()))
    };
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", base.0.as_str()];
    let mut names = vec!["diff", "--name-status", base.0.as_str()];
    if let Some(path) = path {
        args.extend(["--", path]);
        names.extend(["--", path]);
    }
    let files = crate::git::read(cwd, &names)?;
    let patch = crate::git::read(cwd, &args)?;
    let mut untracked_args = vec!["ls-files", "--others", "--exclude-standard"];
    if let Some(path) = path {
        untracked_args.extend(["--", path]);
    }
    let untracked = crate::git::read(cwd, &untracked_args).unwrap_or_default();
    let mut text = format!("基点: {}（{}）\n", base.1, short(&base.0));
    if files.trim().is_empty() && untracked.trim().is_empty() {
        text.push_str("変更はありません。\n");
        return Ok(text);
    }
    text.push_str("\n変更したファイル:\n");
    text.push_str(files.trim_end());
    for file in untracked.lines().filter(|line| !line.is_empty()) {
        text.push_str(&format!("\n?\t{file}（git の管理対象外）"));
    }
    text.push_str("\n\n");
    text.push_str(&patch);
    Ok(cap(text))
}

/// git の空の木。
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

fn short(rev: &str) -> &str {
    rev.get(..8).unwrap_or(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 長い返事は真ん中を省き_最後の返事を長く残す() {
        assert_eq!(cut_middle("abc", 5), "abc");
        let cut = cut_middle(&"あ".repeat(30), 9);
        assert!(cut.starts_with("ああああああ\n…（21 文字を省略しました）…\nあああ"));
        let turns = [Turn {
            from: "ユーザー".into(),
            request: "直して".into(),
            responses: vec!["x".repeat(1000), "y".repeat(1000)],
            tools: 2,
        }];
        let text = render_turns(&turns, 800);
        assert!(text.contains("ツールを 2 回"));
        // 最後の返事は 800 字、それより前は 600 字まで残す。
        assert_eq!(text.matches('y').count(), 800);
        assert_eq!(text.matches('x').count(), 600);
        assert_eq!(limits(&json!({})), (3, 4000));
        assert_eq!(
            limits(&json!({"turns": 99, "max_response_chars": 1})),
            (20, 200)
        );
    }

    #[test]
    fn ブランチの変更とまだ入っていないファイルを返す() {
        if !crate::worktree::tests::git_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        crate::worktree::tests::init_repo(dir.path());
        std::fs::write(dir.path().join("README.md"), "変えた\n").unwrap();
        std::fs::write(dir.path().join("new.txt"), "新しい\n").unwrap();
        let text = diff(dir.path(), None).unwrap();
        assert!(
            text.contains("README.md") && text.contains("+変えた"),
            "{text}"
        );
        assert!(text.contains("new.txt（git の管理対象外）"), "{text}");
        assert!(diff(dir.path(), Some("../x")).is_err());
        let only = diff(dir.path(), Some("new.txt")).unwrap();
        assert!(!only.contains("README.md"), "{only}");
        // 2 つ目以降の作業フォルダの変更も、フォルダごとに並べる。
        let other = tempfile::tempdir().unwrap();
        crate::worktree::tests::init_repo(other.path());
        std::fs::write(other.path().join("front.txt"), "画面\n").unwrap();
        let others = [other.path().to_path_buf()];
        let both = diff_all(dir.path(), &others, None).unwrap();
        assert!(
            both.contains("new.txt") && both.contains("front.txt"),
            "{both}"
        );
        let path = other.path().join("front.txt");
        let path = path.to_string_lossy();
        let only = diff_all(dir.path(), &others, Some(&path)).unwrap();
        assert!(
            only.contains("front.txt") && !only.contains("new.txt"),
            "{only}"
        );
        assert_eq!(diff_all(dir.path(), &[], None), diff(dir.path(), None));
    }
}
