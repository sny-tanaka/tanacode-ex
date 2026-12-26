//! ソース管理の git（tanacode の main/git.ts と main/source-control.ts の移植）。
//!
//! 状態や差分を読む git は、開いたフォルダの設定で人の知らないコマンドを動かさないよう、コマンドを動かす設定を打ち消して
//! 動かします（[`read`]）。人がソース管理のタブで押した操作（ステージ・コミット・プッシュ・ブランチの切り替えなど）は、
//! ターミナルで git を打ったときと同じに動かします（[`user`]。フック・資格情報・フィルターを使う）。
//! パスはすべて、渡したフォルダ（エージェントのワークスペース）からの相対です。

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// 未追跡のファイルの行を数える上限（大きいものは数えない）と、数えるファイルの数の上限。
const MAX_COUNT_BYTES: u64 = 1024 * 1024;
const MAX_COUNT_FILES: usize = 1000;
/// 設定を読むサブモジュールの数と、入れ子の深さの上限。超えるものがあれば、読む git を動かしません。
const MAX_SUBMODULES: usize = 100;
const MAX_SUBMODULE_DEPTH: usize = 5;
/// 基点になりうるブランチの名前。これらのブランチにいるときは、分岐元ではなく上流と比べます。
pub(crate) const TRUNK_NAMES: [&str; 5] = ["main", "master", "develop", "development", "trunk"];

/// いつも止める設定。
const ALWAYS_OFF: [(&str, &str); 4] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    // ログや show で署名を確かめさせない（確かめに gpg.program を動かす）。
    ("log.showSignature", "false"),
    ("diff.submodule", "short"),
];

fn run(
    cwd: &Path,
    args: &[&str],
    input: Option<&str>,
    env: &[(String, String)],
) -> Result<Vec<u8>, String> {
    let output = run_output(cwd, args, input, env)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("git {} が失敗しました", args.join(" "))
        } else {
            stderr
        })
    }
}

/// git が無視する物（`git check-ignore`。読むだけで、インデックスも書き直さない）。`paths` は `cwd` からの相対パス
/// （フォルダは終わりに `/` を付ける）。追跡している物は、無視の決まりに当たっても無視しない（インデックスを見る）。
/// 返すのは、渡したパスのうち無視される物。git を動かせない・作業ツリーでなければ `None`。
/// `extra` は足す環境変数（ふだんは空。テストは利用者の設定の場所を一時フォルダに向ける）。
pub(crate) fn ignored(
    cwd: &Path,
    paths: &[String],
    extra: &[(String, String)],
) -> Option<std::collections::HashSet<String>> {
    if paths.is_empty() {
        return Some(std::collections::HashSet::new());
    }
    let mut env = extra.to_vec();
    env.extend(guard(cwd).ok()?);
    env.push(("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned()));
    let mut input = paths.join("\0");
    input.push('\0');
    let output = run_output(cwd, &["check-ignore", "--stdin", "-z"], Some(&input), &env).ok()?;
    // 終わりの数は 0 が「どれかが無視される」、1 が「どれも無視されない」。ほかは失敗
    match output.status.code() {
        Some(0) | Some(1) => Some(
            String::from_utf8_lossy(&output.stdout)
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    }
}

/// アプリが動かす git。フックの `node`、`git-lfs`、認証の `gh` なども見つかるよう、ユーザーの PATH を渡します。
/// 画面のスレッドからも呼ばれるため、PATH を取得し終えるのは待ちません。
pub(crate) fn command() -> Command {
    let mut command = Command::new("git");
    crate::shell_path::apply_ready(&mut command);
    command
}

/// git を動かして、終わりの数と出力をそのまま返す（`run` の中身）。
fn run_output(
    cwd: &Path,
    args: &[&str],
    input: Option<&str>,
    env: &[(String, String)],
) -> Result<std::process::Output, String> {
    let mut command = command();
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("git を起動できません: {error}"))?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(input.as_bytes());
    }
    child
        .wait_with_output()
        .map_err(|error| format!("git の終了を待機できません: {error}"))
}

/// tanacode-ex が自分で動かす、読むだけの git。インデックスも書き直しません（`GIT_OPTIONAL_LOCKS=0`）。
pub(crate) fn read(cwd: &Path, args: &[&str]) -> Result<String, String> {
    read_env(cwd, args, &[])
}

/// `read` に、環境変数 `extra` を足して動かす（ふだんは空。テストは利用者の設定の場所を一時フォルダに向ける）。
pub(crate) fn read_env(
    cwd: &Path,
    args: &[&str],
    extra: &[(String, String)],
) -> Result<String, String> {
    read_bytes_env(cwd, args, extra).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn read_bytes_env(
    cwd: &Path,
    args: &[&str],
    extra: &[(String, String)],
) -> Result<Vec<u8>, String> {
    let mut env = extra.to_vec();
    env.extend(guard(cwd)?);
    env.push(("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned()));
    run(cwd, args, None, &env)
}

/// 人が頼んだ操作。設定はそのまま使います。
pub(crate) fn user(cwd: &Path, args: &[&str], input: Option<&str>) -> Result<String, String> {
    run(cwd, args, input, &[]).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// コマンドを動かす設定を打ち消す環境変数（`GIT_CONFIG_COUNT`・`GIT_CONFIG_KEY_n`・`GIT_CONFIG_VALUE_n`）。
/// フィルター（`filter.<名前>.clean`・`smudge`・`process`）と merge のドライバー（`merge.<名前>.driver`）は、
/// リポジトリの設定（local・worktree）で決めたものだけ空にします。ユーザー自身の設定と git-lfs の決まった形は残します
/// （リポジトリの設定に git-lfs の拡張があるときは、それらも空にします）。取り出してあるサブモジュールの設定も同じです。
fn guard(cwd: &Path) -> Result<Vec<(String, String)>, String> {
    let mut pairs: Vec<(String, String)> = ALWAYS_OFF
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let mut budget = MAX_SUBMODULES;
    for key in command_keys(cwd, &mut budget, 0)? {
        if pairs.iter().any(|(known, _)| known == &key) {
            continue;
        }
        // なくてはならないとされたフィルター（required）は、空にすると失敗するので、無くてよいことにする。
        let required = key
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
            .map(|(name, _)| format!("filter.{name}.required"));
        pairs.push((key, String::new()));
        if let Some(required) = required
            && !pairs.iter().any(|(known, _)| known == &required)
        {
            pairs.push((required, "false".to_owned()));
        }
    }
    let mut env = vec![("GIT_CONFIG_COUNT".to_owned(), pairs.len().to_string())];
    for (index, (key, value)) in pairs.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{index}"), key));
        env.push((format!("GIT_CONFIG_VALUE_{index}"), value));
    }
    Ok(env)
}

fn is_command_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let (section, rest) = match lower.split_once('.') {
        Some(parts) => parts,
        None => return false,
    };
    let Some((middle, variable)) = rest.rsplit_once('.') else {
        return false;
    };
    !middle.is_empty()
        && ((section == "filter" && matches!(variable, "clean" | "smudge" | "process"))
            || (section == "merge" && variable == "driver"))
}

fn is_lfs_filter(value: &str) -> bool {
    matches!(
        value,
        "git-lfs clean -- %f"
            | "git-lfs smudge -- %f"
            | "git-lfs smudge --skip -- %f"
            | "git-lfs filter-process"
            | "git-lfs filter-process --skip"
    )
}

fn command_keys(cwd: &Path, budget: &mut usize, depth: usize) -> Result<Vec<String>, String> {
    let out = run(
        cwd,
        &["config", "--list", "--null", "--show-scope"],
        None,
        &[("LC_ALL".to_owned(), "C".to_owned())],
    )
    .unwrap_or_default();
    // 「<スコープ>\0<名前>\n<値>\0」が並ぶ。
    let parts: Vec<&[u8]> = out.split(|byte| *byte == 0).collect();
    let mut found = Vec::new();
    let mut lfs_extension = false;
    let mut index = 0;
    while index + 1 < parts.len() {
        let scope = String::from_utf8_lossy(parts[index]);
        let own = scope == "global" || scope == "system";
        let entry = parts[index + 1];
        index += 2;
        let (name, value) = match entry.iter().position(|byte| *byte == b'\n') {
            Some(at) => (&entry[..at], &entry[at + 1..]),
            None => (entry, &[][..]),
        };
        let Ok(name) = std::str::from_utf8(name) else {
            // 名前が UTF-8 で読めない設定は、打ち消しようがないので git を動かさない。
            if is_command_key(&String::from_utf8_lossy(name)) {
                return Err(
                    "このフォルダには、名前が UTF-8 ではないため無効にできない git の設定があります。"
                        .to_owned(),
                );
            }
            continue;
        };
        if !own && name.to_ascii_lowercase().starts_with("lfs.extension.") {
            lfs_extension = true;
        }
        if !is_command_key(name) {
            continue;
        }
        let value = String::from_utf8_lossy(value);
        let lfs = name.to_ascii_lowercase().starts_with("filter.") && is_lfs_filter(&value);
        found.push((name.to_owned(), own, lfs));
    }
    let mut keys: Vec<String> = found
        .into_iter()
        .filter(|(_, own, lfs)| lfs_extension || (!own && !lfs))
        .map(|(name, ..)| name)
        .collect();
    for dir in submodules(cwd) {
        if depth >= MAX_SUBMODULE_DEPTH || *budget == 0 {
            return Err(format!(
                "チェックアウト済みのサブモジュールが {MAX_SUBMODULES} 個か {MAX_SUBMODULE_DEPTH} 階層を超えるため、このフォルダでは git を実行しません。"
            ));
        }
        *budget -= 1;
        keys.extend(command_keys(&dir, budget, depth + 1)?);
    }
    Ok(keys)
}

/// 取り出してある（`.git` のある）サブモジュールのフォルダ。インデックスの gitlink（160000）から探します。
fn submodules(cwd: &Path) -> Vec<PathBuf> {
    let Ok(top) = run(cwd, &["rev-parse", "--show-toplevel"], None, &[]) else {
        return Vec::new();
    };
    let top = PathBuf::from(String::from_utf8_lossy(&top).trim());
    let Ok(out) = run(&top, &["ls-files", "--stage", "-z"], None, &[]) else {
        return Vec::new();
    };
    out.split(|byte| *byte == 0)
        .filter_map(|line| {
            let line = std::str::from_utf8(line).ok()?;
            let (meta, path) = line.split_once('\t')?;
            meta.starts_with("160000 ").then(|| top.join(path))
        })
        .filter(|dir| dir.join(".git").exists())
        .collect()
}

/// `git status` の 1 件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusEntry {
    pub path: String,
    /// リネームやコピーの元。
    pub from: Option<String>,
    /// ステージ済みの状態と作業ツリーの状態（`--porcelain` の 2 文字）。
    pub index: char,
    pub worktree: char,
}

impl StatusEntry {
    pub(crate) fn staged(&self) -> bool {
        !matches!(self.index, ' ' | '?' | '!')
    }

    pub(crate) fn changed(&self) -> bool {
        self.worktree != ' ' || self.index == '?'
    }

    /// 一覧に出す変更の種類の記号（ステージ済みの一覧なら index、変更の一覧なら作業ツリーの字。追跡していないものは `U`）。
    pub(crate) fn code(&self, staged: bool) -> char {
        if self.index == '?' {
            'U'
        } else if staged {
            self.index
        } else {
            self.worktree
        }
    }
}

/// 変更の種類の記号の色合い（Mac のソース管理とスマホの画面で同じに塗る）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeTone {
    /// 追加・追跡していない。
    Ok,
    /// 削除。
    Danger,
    /// そのほか（変更・リネームなど）。
    Warn,
}

impl CodeTone {
    pub(crate) fn of(code: char) -> Self {
        match code {
            'A' | 'U' => Self::Ok,
            'D' => Self::Danger,
            _ => Self::Warn,
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Danger => "danger",
            Self::Warn => "warn",
        }
    }
}

fn prefix(cwd: &Path) -> Option<String> {
    read(cwd, &["rev-parse", "--show-prefix"])
        .ok()
        .map(|out| out.trim().to_owned())
}

/// git の状態。git の管理下でなければ `None`。
pub(crate) fn status(cwd: &Path) -> Option<Vec<StatusEntry>> {
    let prefix = prefix(cwd)?;
    let out = read(
        cwd,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .ok()?;
    let parts: Vec<&str> = out.split('\0').collect();
    let mut entries = Vec::new();
    let mut index = 0;
    while index < parts.len() {
        let item = parts[index];
        index += 1;
        if item.len() < 4 {
            continue;
        }
        let mut chars = item.chars();
        let staged = chars.next().unwrap_or(' ');
        let worktree = chars.next().unwrap_or(' ');
        let path = &item[3..];
        let from = if matches!(staged, 'R' | 'C') {
            index += 1;
            parts.get(index - 1).map(|from| (*from).to_owned())
        } else {
            None
        };
        let Some(path) = path.strip_prefix(prefix.as_str()) else {
            continue;
        };
        entries.push(StatusEntry {
            path: path.to_owned(),
            from: from.map(|from| {
                from.strip_prefix(prefix.as_str())
                    .unwrap_or(&from)
                    .to_owned()
            }),
            index: staged,
            worktree,
        });
    }
    Some(entries)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RepoInfo {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// まだ 1 つもコミットが無い。
    pub empty: bool,
}

pub(crate) fn repo_info(cwd: &Path) -> RepoInfo {
    let text = |args: &[&str]| {
        read(cwd, args)
            .ok()
            .map(|out| out.trim().to_owned())
            .filter(|out| !out.is_empty())
    };
    let branch = text(&["symbolic-ref", "--short", "-q", "HEAD"]);
    let empty = read(cwd, &["rev-parse", "--verify", "-q", "HEAD"]).is_err();
    let upstream = text(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
    let (mut ahead, mut behind) = (0, 0);
    if upstream.is_some()
        && let Some(counts) = text(&["rev-list", "--left-right", "--count", "@{u}...HEAD"])
    {
        let mut numbers = counts
            .split_whitespace()
            .map(|number| number.parse().unwrap_or(0));
        behind = numbers.next().unwrap_or(0);
        ahead = numbers.next().unwrap_or(0);
    }
    RepoInfo {
        branch,
        upstream,
        ahead,
        behind,
        empty,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Branches {
    pub local: Vec<String>,
    pub remote: Vec<String>,
    pub default_branch: Option<String>,
}

pub(crate) fn branches(cwd: &Path) -> Branches {
    let out = read(
        cwd,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--sort=-committerdate",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .unwrap_or_default();
    let mut branches = Branches::default();
    for reference in out.lines() {
        if let Some(name) = reference.strip_prefix("refs/heads/") {
            branches.local.push(name.to_owned());
        } else if let Some(name) = reference.strip_prefix("refs/remotes/")
            && !name.ends_with("/HEAD")
        {
            branches.remote.push(name.to_owned());
        }
    }
    branches.default_branch = default_branch(cwd);
    branches
}

fn origin_head(cwd: &Path) -> Option<String> {
    read(
        cwd,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    )
    .ok()
    .map(|out| out.trim().to_owned())
    .filter(|out| !out.is_empty())
}

fn short_refs(cwd: &Path, patterns: &[&str]) -> Vec<String> {
    let mut args = vec!["for-each-ref", "--format=%(refname:short)"];
    args.extend_from_slice(patterns);
    read(cwd, &args)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// デフォルトブランチの名前。origin/HEAD の指す先か、main・master などのうち手元か origin にあるもの。
pub(crate) fn default_branch(cwd: &Path) -> Option<String> {
    if let Some(head) = origin_head(cwd) {
        return Some(head.trim_start_matches("origin/").to_owned());
    }
    let refs = short_refs(cwd, &["refs/heads", "refs/remotes/origin"]);
    TRUNK_NAMES
        .iter()
        .find(|name| {
            refs.iter()
                .any(|reference| reference == *name || *reference == format!("origin/{name}"))
        })
        .map(|name| (*name).to_owned())
}

/// ブランチの差分の基点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchBase {
    /// 比べる相手（main や origin/main）。
    pub reference: String,
    pub merge_base: String,
    /// 分岐元のブランチと比べる（false なら、基点のブランチにいて上流と比べる）。
    pub from_branch: bool,
}

/// 作業中のブランチの基点を決めます。別のブランチにいるときは、main・master・develop などのうち分岐点がいちばん近いもの。
/// 基点のブランチそのものにいるときは、全履歴を出さないよう上流と比べます。
pub(crate) fn branch_base(cwd: &Path, info: &RepoInfo) -> Option<BranchBase> {
    if info.empty {
        return None;
    }
    let merge_base = |reference: &str| {
        read(cwd, &["merge-base", "HEAD", reference])
            .ok()
            .map(|out| out.trim().to_owned())
            .filter(|out| !out.is_empty())
    };
    let upstream_base = || {
        let upstream = info.upstream.clone()?;
        let merge_base = merge_base(&upstream)?;
        Some(BranchBase {
            reference: upstream,
            merge_base,
            from_branch: false,
        })
    };
    let origin_head = origin_head(cwd);
    let is_trunk = info.branch.as_ref().is_some_and(|branch| {
        TRUNK_NAMES.contains(&branch.as_str())
            || origin_head.as_deref() == Some(format!("origin/{branch}").as_str())
    });
    if is_trunk {
        return upstream_base();
    }
    let refs = short_refs(cwd, &["refs/heads", "refs/remotes"]);
    let own: Vec<String> = [
        info.branch.clone(),
        info.upstream.clone(),
        info.branch
            .as_ref()
            .map(|branch| format!("origin/{branch}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut candidates: Vec<String> = Vec::new();
    for reference in origin_head.into_iter().chain(
        TRUNK_NAMES
            .iter()
            .flat_map(|name| [format!("origin/{name}"), (*name).to_owned()]),
    ) {
        if refs.contains(&reference)
            && !own.contains(&reference)
            && !candidates.contains(&reference)
        {
            candidates.push(reference);
        }
    }
    let mut best: Option<(usize, BranchBase)> = None;
    for reference in candidates {
        let Some(base) = merge_base(&reference) else {
            continue;
        };
        let Some(distance) = read(cwd, &["rev-list", "--count", &format!("{base}..HEAD")])
            .ok()
            .and_then(|out| out.trim().parse::<usize>().ok())
        else {
            continue;
        };
        if best.as_ref().is_none_or(|(known, _)| distance < *known) {
            best = Some((
                distance,
                BranchBase {
                    reference,
                    merge_base: base,
                    from_branch: true,
                },
            ));
        }
    }
    best.map(|(_, base)| base).or_else(upstream_base)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

impl ChangeKind {
    /// 一覧に出す記号。
    pub(crate) fn code(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Deleted => 'D',
            Self::Modified => 'M',
        }
    }
}

/// 基点から作業ツリーまでの、ファイルごとの変更。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BranchFile {
    pub path: String,
    pub kind: ChangeKind,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
}

/// コミットの ID だけを通します（オプションとして読ませない）。
fn commit_id(rev: &str) -> Option<&str> {
    (rev.len() >= 4 && rev.chars().all(|ch| ch.is_ascii_hexdigit())).then_some(rev)
}

/// 基点から作業ツリーまでの変更（コミット済み・ステージ済み・未ステージ・未追跡をまとめて）。
pub(crate) fn branch_files(cwd: &Path, merge_base: &str) -> Vec<BranchFile> {
    let Some(base) = commit_id(merge_base) else {
        return Vec::new();
    };
    let diff = |kind: &str| {
        read(
            cwd,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--relative",
                "--no-renames",
                kind,
                "-z",
                base,
            ],
        )
        .unwrap_or_default()
    };
    let name_status = diff("--name-status");
    let numstat = diff("--numstat");
    let untracked =
        read(cwd, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
    let mut counts = std::collections::HashMap::new();
    for line in numstat.split('\0').filter(|line| !line.is_empty()) {
        let mut fields = line.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        counts.insert(
            path.to_owned(),
            (
                added.parse().unwrap_or(0),
                removed.parse().unwrap_or(0),
                added == "-",
            ),
        );
    }
    let mut files = Vec::new();
    let parts: Vec<&str> = name_status.split('\0').collect();
    let mut index = 0;
    while index + 1 < parts.len() {
        let (code, path) = (parts[index], parts[index + 1]);
        index += 2;
        if code.is_empty() || path.is_empty() {
            continue;
        }
        let kind = match code {
            "A" => ChangeKind::Added,
            "D" => ChangeKind::Deleted,
            _ => ChangeKind::Modified,
        };
        let (added, removed, binary) = counts.get(path).copied().unwrap_or((0, 0, false));
        files.push(BranchFile {
            path: path.to_owned(),
            kind,
            added,
            removed,
            binary,
        });
    }
    for (counted, path) in untracked
        .split('\0')
        .filter(|path| !path.is_empty())
        .enumerate()
    {
        let (mut added, mut binary) = (0, false);
        // ふつうのファイルだけ数える（シンボリックリンクの先などは読まない）。
        if counted < MAX_COUNT_FILES
            && let Ok(meta) = std::fs::symlink_metadata(cwd.join(path))
            && meta.is_file()
            && meta.len() <= MAX_COUNT_BYTES
            && let Ok(bytes) = std::fs::read(cwd.join(path))
        {
            binary = bytes.contains(&0);
            if !binary && !bytes.is_empty() {
                added = bytes.split(|byte| *byte == b'\n').count()
                    - usize::from(bytes.last() == Some(&b'\n'));
            }
        }
        files.push(BranchFile {
            path: path.to_owned(),
            kind: ChangeKind::Added,
            added,
            removed: 0,
            binary,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// 基点から作業ツリーまでで名前を変えたファイル（今の名前と、基点での名前）。
/// エディタの行の印で、名前を変えたファイルを元の名前の中身と比べるために使います（全部「足した」にしない）。
pub(crate) fn branch_renames(cwd: &Path, merge_base: &str) -> Vec<(String, String)> {
    let Some(base) = commit_id(merge_base) else {
        return Vec::new();
    };
    let out = read(
        cwd,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--relative",
            "-M",
            "--name-status",
            "-z",
            base,
        ],
    )
    .unwrap_or_default();
    parse_renames(&out)
}

/// `git diff --name-status -z -M` の出力から、名前を変えたもの（`R` の行。元・先の 2 つのパスが続く）を取り出します。
fn parse_renames(out: &str) -> Vec<(String, String)> {
    let parts: Vec<&str> = out.split('\0').collect();
    let mut renames = Vec::new();
    let mut index = 0;
    while index < parts.len() {
        let code = parts[index];
        if code.is_empty() {
            index += 1;
            continue;
        }
        // リネームとコピーはパスが 2 つ、ほかは 1 つ。
        if code.starts_with(['R', 'C']) {
            if let (true, Some(from), Some(to)) = (
                code.starts_with('R'),
                parts.get(index + 1),
                parts.get(index + 2),
            ) {
                renames.push(((*to).to_owned(), (*from).to_owned()));
            }
            index += 3;
        } else {
            index += 2;
        }
    }
    renames
}

/// ある版での中身。その版に無いファイルなら `None`。
pub(crate) fn show_at(cwd: &Path, rev: &str, path: &str) -> Option<String> {
    let spec = show_spec(rev, path)?;
    read(cwd, &["show", "--no-textconv", &spec]).ok()
}

fn show_spec(rev: &str, path: &str) -> Option<String> {
    Some(match rev {
        "HEAD" => format!("HEAD:./{path}"),
        "" => format!(":./{path}"),
        rev => format!("{}:./{path}", commit_id(rev)?),
    })
}

/// 差分の片側。その場所に無いファイルは `None` です。`Err` は、テキストとして比べられない（NUL を含むか、読めない）ことを表します。
type Side = Result<Option<String>, NotText>;

struct NotText;

fn text_side(bytes: Option<Vec<u8>>) -> Side {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    if bytes.contains(&0) {
        return Err(NotText);
    }
    // UTF-8 でない文書も、読める行（ASCII など）は比べられるように出す
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// あるコミットかインデックス（`rev` が空）での側。
fn side_at(cwd: &Path, rev: &str, path: &str) -> Side {
    text_side(
        show_spec(rev, path)
            .and_then(|spec| read_bytes_env(cwd, &["show", "--no-textconv", &spec], &[]).ok()),
    )
}

fn worktree_side(cwd: &Path, path: &str) -> Side {
    match std::fs::read(cwd.join(path)) {
        Ok(bytes) => text_side(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // 読めないファイルを、削除したように見せない
        Err(_) => Err(NotText),
    }
}

/// 差分の左右。どちらかがテキストとして読めなければ、両方を空にします（片側だけを空にすると、全部を削除したように見える）。
fn text_sides(sides: Result<(Option<String>, Option<String>), NotText>) -> (String, String) {
    let (before, after) = sides.unwrap_or_default();
    (before.unwrap_or_default(), after.unwrap_or_default())
}

/// 差分の左右。`staged` なら HEAD とステージ済み、そうでなければステージ済み（無ければ HEAD）と作業ツリー。
pub(crate) fn diff_sides(cwd: &Path, path: &str, staged: bool) -> (String, String) {
    let sides = || {
        let index = side_at(cwd, "", path)?;
        if staged {
            return Ok((side_at(cwd, "HEAD", path)?, index));
        }
        let before = match index {
            None => side_at(cwd, "HEAD", path)?,
            index => index,
        };
        Ok((before, worktree_side(cwd, path)?))
    };
    text_sides(sides())
}

/// ブランチの差分の左右（基点と作業ツリー）。
pub(crate) fn branch_diff_sides(cwd: &Path, merge_base: &str, path: &str) -> (String, String) {
    let sides = || Ok((side_at(cwd, merge_base, path)?, worktree_side(cwd, path)?));
    text_sides(sides())
}

fn with_paths<'a>(head: &[&'a str], paths: &'a [String]) -> Vec<&'a str> {
    let mut args = head.to_vec();
    args.push("--");
    args.extend(paths.iter().map(String::as_str));
    args
}

pub(crate) fn stage(cwd: &Path, paths: &[String]) -> Result<(), String> {
    user(cwd, &with_paths(&["add", "-A"], paths), None).map(drop)
}

pub(crate) fn unstage(cwd: &Path, paths: &[String]) -> Result<(), String> {
    // 最初のコミットの前は HEAD が無いので restore --staged が使えない。
    if repo_info(cwd).empty {
        user(
            cwd,
            &with_paths(&["rm", "--cached", "-r", "-q"], paths),
            None,
        )
        .map(drop)
    } else {
        user(cwd, &with_paths(&["restore", "--staged"], paths), None).map(drop)
    }
}

/// 作業ツリーの変更を捨てます。未追跡のファイルは消します。
pub(crate) fn discard(cwd: &Path, paths: &[String]) -> Result<(), String> {
    let entries = status(cwd).unwrap_or_default();
    let untracked: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.index == '?')
        .map(|entry| entry.path.as_str())
        .collect();
    let tracked: Vec<String> = paths
        .iter()
        .filter(|path| !untracked.contains(&path.as_str()))
        .cloned()
        .collect();
    if !tracked.is_empty() {
        user(cwd, &with_paths(&["restore"], &tracked), None)?;
    }
    for path in paths
        .iter()
        .filter(|path| untracked.contains(&path.as_str()))
    {
        let target = cwd.join(path);
        let removed = if target.is_dir() {
            std::fs::remove_dir_all(&target)
        } else {
            std::fs::remove_file(&target)
        };
        removed.map_err(|error| format!("{path} を削除できません: {error}"))?;
    }
    Ok(())
}

pub(crate) fn commit(cwd: &Path, message: &str, amend: bool, required: &str) -> Result<(), String> {
    if message.trim().is_empty() && !amend {
        return Err(required.to_owned());
    }
    let mut args = vec!["commit", "-F", "-"];
    if amend {
        args.push("--amend");
    }
    user(cwd, &args, Some(message)).map(drop)
}

pub(crate) fn last_commit_message(cwd: &Path) -> String {
    read(cwd, &["log", "-1", "--format=%B"])
        .map(|out| out.trim().to_owned())
        .unwrap_or_default()
}

pub(crate) fn push(cwd: &Path) -> Result<(), String> {
    // 上流が無ければ origin に同じ名前で作る。
    if repo_info(cwd).upstream.is_some() {
        user(cwd, &["push"], None).map(drop)
    } else {
        user(cwd, &["push", "-u", "origin", "HEAD"], None).map(drop)
    }
}

pub(crate) fn pull(cwd: &Path) -> Result<(), String> {
    user(cwd, &["pull"], None).map(drop)
}

pub(crate) fn fetch(cwd: &Path) -> Result<(), String> {
    user(cwd, &["fetch", "--prune"], None).map(drop)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checkout {
    /// 手元のブランチへ。
    Local,
    /// origin/foo なら同じ名前の手元のブランチを作って追う。
    Remote,
    /// 新しいブランチを作る。
    Create,
}

/// ブランチを切り替えます。名前が `-` で始まるものは、git のオプションとして読ませずに断ります。
pub(crate) fn checkout(cwd: &Path, branch: &str, mode: Checkout, bad: &str) -> Result<(), String> {
    if branch.is_empty() || branch.starts_with('-') {
        return Err(bad.to_owned());
    }
    let args: &[&str] = match mode {
        Checkout::Create => &["switch", "-c", branch],
        Checkout::Remote => &["switch", "--track", branch],
        Checkout::Local => &["switch", branch],
    };
    user(cwd, args, None).map(drop)
}

/// リモートの最新を取り込み、デフォルトブランチに切り替えて最新にします。
/// 手元のデフォルトブランチがリモートと分かれていたら、切り替えたところで止めます。
pub(crate) fn switch_to_latest_default(
    cwd: &Path,
    no_default: &str,
    diverged: &str,
) -> Result<(), String> {
    let has_origin = read(cwd, &["remote", "get-url", "origin"]).is_ok();
    if has_origin {
        user(cwd, &["fetch", "--prune", "origin"], None)?;
        let _ = user(cwd, &["remote", "set-head", "origin", "--auto"], None);
    }
    let name = default_branch(cwd).ok_or_else(|| no_default.to_owned())?;
    let has_ref = |reference: &str| read(cwd, &["rev-parse", "--verify", "-q", reference]).is_ok();
    if repo_info(cwd).branch.as_deref() != Some(name.as_str()) {
        if has_ref(&format!("refs/heads/{name}")) {
            user(cwd, &["switch", &name], None)?;
        } else {
            user(cwd, &["switch", "--track", &format!("origin/{name}")], None)?;
        }
    }
    let upstream = repo_info(cwd).upstream;
    let remote = format!("origin/{name}");
    let remote_ref =
        (has_origin && has_ref(&format!("refs/remotes/{remote}"))).then_some(remote.clone());
    let Some(target) = remote_ref.clone().or(upstream.clone()) else {
        return Ok(());
    };
    if upstream.is_none() && remote_ref.is_some() {
        user(
            cwd,
            &["branch", &format!("--set-upstream-to={remote}")],
            None,
        )?;
    }
    user(cwd, &["merge", "--ff-only", &target], None)
        .map(drop)
        .map_err(|detail| {
            format!(
                "{}\n{detail}",
                diverged
                    .replace("{name}", &name)
                    .replace("{target}", &target)
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 名前を変えたものだけを_今の名前と元の名前で取り出す() {
        let out = "M\0src/a.rs\0R087\0old/b.rs\0new/b.rs\0C100\0c.rs\0d.rs\0A\0e.rs\0";
        assert_eq!(
            parse_renames(out),
            vec![("new/b.rs".to_owned(), "old/b.rs".to_owned())]
        );
        assert!(parse_renames("").is_empty());
    }

    fn sh(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        sh(dir.path(), &["init", "-q", "-b", "main"]);
        sh(dir.path(), &["config", "user.name", "t"]);
        sh(dir.path(), &["config", "user.email", "t@example.com"]);
        sh(dir.path(), &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        sh(dir.path(), &["add", "a.txt"]);
        sh(dir.path(), &["commit", "-q", "-m", "first"]);
        dir
    }

    #[cfg(unix)]
    #[test]
    fn フックからユーザーの_path_のコマンドが見つかり_呼び出し側の_path_を優先する() {
        use crate::shell_path::tests::{FixedPath, script};
        let dir = repo();
        let cwd = dir.path();
        let tools = tempfile::tempdir().unwrap();
        script(
            &tools.path().join("tanacode-ex-test-hook-tool"),
            "echo ran > hook-ran",
        );
        script(
            &cwd.join(".git/hooks/pre-commit"),
            "tanacode-ex-test-hook-tool",
        );
        // ユーザーの設定にある core.hooksPath の影響を受けないようにする。
        sh(cwd, &["config", "core.hooksPath", ".git/hooks"]);
        std::fs::write(cwd.join("a.txt"), "two\n").unwrap();
        stage(cwd, &["a.txt".to_owned()]).unwrap();
        assert!(commit(cwd, "second", false, "required").is_err());

        let _path = FixedPath::before_current(tools.path());
        commit(cwd, "second", false, "required").unwrap();
        assert!(cwd.join("hook-ran").exists());

        let own = std::env::var("PATH").unwrap();
        sh(cwd, &["config", "alias.show-path", "!echo \"$PATH\""]);
        let shown = |env: &[(String, String)]| {
            let output = run_output(cwd, &["show-path"], None, env).unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        let tools = tools.path().to_str().unwrap();
        assert!(shown(&[]).contains(tools));
        assert!(!shown(&[("PATH".to_owned(), own)]).contains(tools));
    }

    #[test]
    fn 状態を読み_ステージしてコミットする() {
        let dir = repo();
        let cwd = dir.path();
        std::fs::write(cwd.join("a.txt"), "two\n").unwrap();
        std::fs::write(cwd.join("new.txt"), "x\ny\n").unwrap();
        let entries = status(cwd).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(
            entries
                .iter()
                .any(|entry| entry.path == "new.txt" && entry.index == '?')
        );
        stage(cwd, &["a.txt".to_owned()]).unwrap();
        let staged = status(cwd).unwrap();
        assert!(
            staged
                .iter()
                .any(|entry| entry.path == "a.txt" && entry.staged())
        );
        assert_eq!(
            diff_sides(cwd, "a.txt", true),
            ("one\n".to_owned(), "two\n".to_owned())
        );
        assert!(commit(cwd, "  ", false, "要る").is_err());
        commit(cwd, "second", false, "要る").unwrap();
        assert_eq!(last_commit_message(cwd), "second");
        // 未追跡のファイルを捨てると消える。
        discard(cwd, &["new.txt".to_owned()]).unwrap();
        assert!(!cwd.join("new.txt").exists());
        assert!(status(cwd).unwrap().is_empty());
    }

    #[test]
    fn テキストとして読めないファイルの差分は_全部を削除したように見せず_空にする() {
        let dir = repo();
        let cwd = dir.path();
        for (name, before, after) in [
            ("data.bin", &b"a\0b\n"[..], &b"a\0c\n"[..]),
            // 片側だけがバイナリ
            ("half.bin", &b"plain\n"[..], &b"a\0c\n"[..]),
        ] {
            std::fs::write(cwd.join(name), before).unwrap();
            sh(cwd, &["add", name]);
            sh(cwd, &["commit", "-q", "-m", name]);
            let base = read(cwd, &["rev-parse", "HEAD"]).unwrap().trim().to_owned();
            std::fs::write(cwd.join(name), after).unwrap();
            let empty = (String::new(), String::new());
            assert_eq!(diff_sides(cwd, name, false), empty, "{name}");
            assert_eq!(branch_diff_sides(cwd, &base, name), empty, "{name}");
            sh(cwd, &["add", name]);
            assert_eq!(diff_sides(cwd, name, true), empty, "{name}");
        }
        // Shift_JIS の文書は、読めない文字は化けても、ASCII の行の変更を読める
        std::fs::write(cwd.join("sjis.txt"), b"\x93\xfa\x96{\nfee = 550\n").unwrap();
        sh(cwd, &["add", "sjis.txt"]);
        sh(cwd, &["commit", "-q", "-m", "sjis"]);
        std::fs::write(cwd.join("sjis.txt"), b"\x93\xfa\x96{\nfee = 600\n").unwrap();
        let (before, after) = diff_sides(cwd, "sjis.txt", false);
        let patch = crate::diff::unified(&before, &after);
        assert_eq!((patch.added, patch.removed), (1, 1));
        assert!(patch.lines.contains(&"+fee = 600".to_owned()));
        // 読めるファイルの追加と削除は、これまでどおり片側が空
        std::fs::write(cwd.join("new.txt"), "x\n").unwrap();
        assert_eq!(diff_sides(cwd, "new.txt", false).1, "x\n");
        std::fs::remove_file(cwd.join("a.txt")).unwrap();
        assert_eq!(
            diff_sides(cwd, "a.txt", false),
            ("one\n".to_owned(), String::new())
        );
    }

    #[test]
    fn ブランチの基点と変更を出す() {
        let dir = repo();
        let cwd = dir.path();
        checkout(cwd, "feature", Checkout::Create, "bad").unwrap();
        std::fs::write(cwd.join("a.txt"), "one\nmore\n").unwrap();
        std::fs::write(cwd.join("b.txt"), "b\n").unwrap();
        let info = repo_info(cwd);
        assert_eq!(info.branch.as_deref(), Some("feature"));
        let base = branch_base(cwd, &info).unwrap();
        assert_eq!(base.reference, "main");
        assert!(base.from_branch);
        let files = branch_files(cwd, &base.merge_base);
        assert_eq!(
            files
                .iter()
                .map(|file| (file.path.as_str(), file.kind, file.added, file.removed))
                .collect::<Vec<_>>(),
            [
                ("a.txt", ChangeKind::Modified, 1, 0),
                ("b.txt", ChangeKind::Added, 1, 0)
            ]
        );
        assert!(checkout(cwd, "-x", Checkout::Local, "bad").is_err());
        assert_eq!(branches(cwd).local.len(), 2);
    }

    #[test]
    fn リポジトリで決めたフィルターは読む_git_で打ち消す() {
        let dir = repo();
        let cwd = dir.path();
        sh(cwd, &["config", "filter.evil.clean", "touch pwned"]);
        sh(cwd, &["config", "filter.lfs.clean", "git-lfs clean -- %f"]);
        let env = guard(cwd).unwrap();
        let keys: Vec<&str> = env
            .iter()
            .filter(|(key, _)| key.starts_with("GIT_CONFIG_KEY_"))
            .map(|(_, value)| value.as_str())
            .collect();
        assert!(keys.contains(&"filter.evil.clean"));
        assert!(keys.contains(&"filter.evil.required"));
        assert!(keys.contains(&"core.hooksPath"));
        // git-lfs の決まった形は残す。
        assert!(!keys.contains(&"filter.lfs.clean"));
    }
}
