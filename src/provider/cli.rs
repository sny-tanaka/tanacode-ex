//! 自分でエージェントのループを回す CLI（Claude Code・Codex）のアダプターが共通に使うもの。
//!
//! CLI の探し方・起動のしかた・標準エラーの読み方と、CLI 側に続きの会話が無いときに付ける記録を持ちます。
//! CLI ごとの引数や出力の形は、それぞれのアダプターに置きます。

use crate::{
    handover::{self, Handover},
    runtime::Message,
    shell_path, tools,
};
use anyhow::{Context, Result};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncReadExt;

/// 別の Provider と進めた会話を引き継ぐとき、依頼の前に付ける記録（と、前に渡らなかった文）の大きさの上限。
pub(super) const MAX_TRANSCRIPT_CHARS: usize = handover::CARRY_LIMIT;
pub(super) const MAX_TRANSCRIPT_TOOL_CHARS: usize = 4_000;
/// ツールの結果 `content` を、会話の写しで切らずに渡すか。
pub(crate) fn copied_whole(content: &str) -> bool {
    content.chars().count() <= MAX_TRANSCRIPT_TOOL_CHARS
}

/// 失敗の理由として残す、CLI の標準エラーの大きさ。
pub(super) const MAX_STDERR_BYTES: usize = 16 * 1024;
/// 版やログインの状態を聞く短いコマンドを待つ時間。
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// 利用者のログインシェルに CLI の場所を聞きます。Finder から起動したアプリの PATH は最小限なので、
/// PATH に無いときの最後の手段です。`name` はコマンドの名前（シェルに渡すので、英数字と `-`・`_` だけ）。
pub(super) async fn find_with_login_shell(name: &str) -> Option<PathBuf> {
    debug_assert!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    let mut command = tools::shell_command(&format!("command -v {name}"));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .map(|line| PathBuf::from(line.trim()))
        .find(|path| path.is_absolute() && path.is_file())
}

/// CLI を起動するコマンド。環境は引き継ぎ、認証にかかわるものには触れません。
/// 変えるのは PATH だけです。ユーザーのシェルの PATH を使い、CLI と同じ場所にある `node` などを使えるよう、
/// 先頭に CLI のあるフォルダーを加えます。
pub(super) fn base_command(cli: &Path) -> tokio::process::Command {
    base_command_with(cli, shell_path::user_path())
}

/// [`base_command`] の中身。`user_path` はユーザーのシェルの PATH（取得できなければ `None`）。
fn base_command_with(cli: &Path, user_path: Option<&OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(cli);
    let path = user_path
        .map(OsStr::to_owned)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let joined = cli
        .parent()
        .filter(|dir| dir.is_absolute())
        .and_then(|dir| shell_path::merge(dir.as_os_str(), &path));
    if let Some(path) = joined.as_deref().or(user_path) {
        command.env("PATH", path);
    }
    command
}

/// 自分だけが読み書きできるフォルダを作ります（途中のフォルダも）。
pub(super) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// シェルの一重引用符で囲みます（中の `'` は `'\''` に）。
pub(super) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// 標準エラーの終わりの方だけを残しながら読み切ります（読まないと CLI が詰まる）。
pub(super) async fn keep_tail(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    buffer: Arc<Mutex<Vec<u8>>>,
) {
    let mut chunk = [0_u8; 4096];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut buffer = buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                buffer.extend_from_slice(&chunk[..read]);
                let extra = buffer.len().saturating_sub(MAX_STDERR_BYTES);
                buffer.drain(..extra);
            }
        }
    }
}

/// CLI に渡す依頼の文を組みます。`earlier` はこれまでの会話、`prompt` はこの依頼。
/// - CLI 側の会話の続き（`resumed`）なら、前の依頼までに CLI に渡らなかった文だけを前に添える（写しから始め直すより、
///   送る量が少なくて済む）。
/// - 新しく始めるなら、これまでの記録の写しを付ける。渡らなかった文のうち、写しに入り切らなかった分も添える。写しと、添える
///   文を合わせて `MAX_TRANSCRIPT_CHARS` に収める。
///
/// 渡らなかった文が写しに入っているかは、会話の中の位置で決めます（`Handover::missed`）。
pub(super) fn compose(
    handover: &Handover,
    earlier: &[Message],
    prompt: &str,
    resumed: bool,
) -> String {
    let mut room = MAX_TRANSCRIPT_CHARS;
    let (base, used, missed) = loop {
        let (start, used, base) = if resumed {
            (earlier.len(), 0, prompt.to_owned())
        } else {
            with_transcript(earlier, prompt, room)
        };
        let missed = handover.missed(start);
        // 添える文の分を先に取り、残りを写しに使う。縮めて落ちた文があれば、それも添えるので、もう一度縮める。
        let need: usize = missed.iter().map(|(_, text)| text.chars().count()).sum();
        let left = MAX_TRANSCRIPT_CHARS.saturating_sub(need);
        if resumed || left >= room {
            break (base, used, missed);
        }
        room = left;
    };
    let (texts, cut) = handover::fit(missed, MAX_TRANSCRIPT_CHARS.saturating_sub(used));
    handover.mark_cut(cut);
    // 続きの会話では、これまでの会話が CLI 側に残っている（断られた会話は残さず、写しから始める）。
    if !resumed {
        handover.left_out(earlier, &base);
    }
    let text = handover::with_missed(&texts, &base);
    // アプリ側の会話には残さず、CLI に渡す文にだけ添える。
    match handover.tell_wrap_up(resumed) {
        Some(note) => format!("{note}\n\n{text}"),
        None => text,
    }
}

/// これまでの記録を、`limit` 字に収めて依頼の前に付けます。返すのは、写しに残した最初の会話の位置・写しの字の数・文。
fn with_transcript(earlier: &[Message], prompt: &str, limit: usize) -> (usize, usize, String) {
    if earlier.is_empty() {
        return (0, 0, prompt.to_owned());
    }
    let mut kept = Vec::new();
    let mut total = 0;
    let mut omitted = false;
    let mut partial = None;
    // 新しい方から、上限に収まる分だけ残す。
    for message in earlier.iter().rev() {
        let entry = transcript_entry(message);
        let length = entry.chars().count();
        // いちばん新しい物は、上限を超えても全部残す。ただし、渡らなかった文のために縮めているときは頭だけにする。
        let whole = kept.is_empty() && limit == MAX_TRANSCRIPT_CHARS;
        if total + length > limit && !whole {
            omitted = true;
            if kept.is_empty() && limit > 0 {
                partial = Some(tools::truncate_chars(&entry, limit));
                total = limit;
            }
            break;
        }
        total += length;
        kept.push(entry);
    }
    // 頭だけを残した物は、写しに入ったと数えない。
    let start = earlier.len() - kept.len();
    kept.extend(partial);
    kept.reverse();
    let text = format!(
        "This conversation has been going on in tanacode-ex, possibly with other models. \
         Its transcript so far is below for context. Continue from it and answer the user's new message.\n\n\
         <transcript>\n{}{}\n</transcript>\n\nThe user's new message:\n\n{prompt}",
        if omitted {
            "[Earlier messages omitted.]\n\n"
        } else {
            ""
        },
        kept.join("\n\n"),
    );
    (start, total, text)
}

fn transcript_entry(message: &Message) -> String {
    match message {
        Message::User(text) | Message::Skill { prompt: text, .. } => format!("[User]\n{text}"),
        Message::Assistant { content, calls } => {
            let mut entry = format!("[Assistant]\n{content}");
            for call in calls {
                entry.push_str(&format!(
                    "\n[Tool call] {} {}",
                    call.name,
                    tools::truncate_chars(&call.arguments.to_string(), 1_000)
                ));
            }
            entry
        }
        Message::Tool { name, content, .. } => format!(
            "[Tool result: {name}]\n{}",
            tools::truncate_chars(content, MAX_TRANSCRIPT_TOOL_CHARS)
        ),
    }
}

/// 依頼の間だけ置くファイルを、自分だけが読める形で新しく書きます（合言葉や添付の画像が入るため）。
pub(super) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .context("CLI に渡すファイルを作成できません")?;
    file.write_all(data)?;
    Ok(())
}

/// 依頼の間だけ置くファイルの置き場所。自分だけが読めるフォルダを作り、手放すと中身ごと消します。
pub(super) struct PrivateDir {
    pub path: PathBuf,
}

impl PrivateDir {
    pub(super) fn create() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("tanacode-ex-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&path)
            .context("CLI に渡すファイルの保存先を作成できません")?;
        Ok(Self { path })
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::shell_path::{
        resolve,
        tests::{MINIMAL, fake_shell, script},
    };

    #[tokio::test]
    async fn 最小限の_path_でもシェルの設定にあるコマンドが見つかる() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        script(&tools.join("tanacode-ex-test-tool"), "echo found");
        let cli = dir.path().join("cli/claude");
        script(&cli, "tanacode-ex-test-tool; echo \"$PATH\"");
        let run = async |user_path: Option<&OsStr>| {
            let output = base_command_with(&cli, user_path)
                .stdin(Stdio::null())
                .output()
                .await
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };

        assert!(!run(Some(OsStr::new(MINIMAL))).await.contains("found"));

        let shell = fake_shell(
            dir.path(),
            &format!("PATH=\"{}:$PATH\"; export PATH", tools.display()),
            "exit 1",
        );
        let limit = Duration::from_secs(20);
        let path = resolve(shell.to_str().unwrap(), OsStr::new(MINIMAL), limit, limit).unwrap();
        // CLI のフォルダーは先頭のまま。
        assert_eq!(
            run(Some(&path)).await,
            format!(
                "found\n{}:{}:{MINIMAL}\n",
                cli.parent().unwrap().display(),
                tools.display()
            )
        );
    }
}
