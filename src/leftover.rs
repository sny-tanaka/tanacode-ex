//! 前に落ちたアプリが残した子プロセス（CLI・コマンド・MCP サーバー）を、次の起動で止める。
//!
//! CLI やコマンドは自分のプロセスグループで動かすので、アプリが落ちても（強制終了・入れ替えの途中など）止まらずに残る。
//! 残ったまま同じ会話を再開すると、2 つの CLI が同じ会話を書く。そこで、見張っているプロセスグループを
//! データ領域のファイル（`RECORD_FILE`）に書いておき、次に起動したとき（1 つだけ起動の鍵を取ったあと）に読んで止める。
//!
//! プロセスの番号は使い回されるので、止めるのは次のすべてに当たるグループだけにする（ほかのプロセスは止めない）:
//! - グループの頭のプロセス（番号がグループと同じもの）がまだ動いている
//! - その親がいなくなり、launchd に引き取られている
//! - その起動の時刻が、書いておいた時刻と同じ（何日もあとに開いて番号が一巡しても、別のプロセスを止めない）
//! - そのコマンドの先頭が、書いておいたプログラムと同じ
//!
//! 起動の時刻を読めないとき（macOS の外など）は書かず、止めない。コマンドは起動したときの引数で比べるので、
//! シェバンで動くスクリプト（`npx` や Node のラッパーなど）は、コマンドの先頭が書いたプログラムと違って一致せず、止まらずに残る
//! （安全な側に倒す）。
//!
//! 照らし合わせは `ps` を 1 回動かすので、起動を遅らせないよう裏のスレッドで行う（`take_record` で先に読み、
//! `reap` で止める）。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 見張っているプロセスグループを書いておくファイル（データ領域の中）。
pub(crate) const RECORD_FILE: &str = "process-groups";

/// 親がいなくなったプロセスを引き取るプロセスの番号（launchd・init）。
const ADOPTED_PARENT: i32 = 1;

/// 前のアプリが残したプロセスを照らし合わせて止めている間か（その間は、アップデートの続きも、受け箱の依頼も始めない）。
static REAPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 前のアプリが残したプロセスを、まだ止めている途中か。
pub(crate) fn reaping() -> bool {
    REAPING.load(std::sync::atomic::Ordering::SeqCst)
}

/// 止めている途中の印。作ると「止めている途中」になり、手放すと（`reap` が途中で panic しても）戻ります。
/// 起動の主スレッドで作り、`reap` を流す裏のスレッドに渡します。
/// 入れ物はふだん `REAPING`。テストでは自分の入れ物を渡し、並んで動くほかのテストの `REAPING` を変えない。
pub(crate) struct Reaping(&'static std::sync::atomic::AtomicBool);

impl Reaping {
    pub(crate) fn start() -> Self {
        Self::start_on(&REAPING)
    }

    fn start_on(flag: &'static std::sync::atomic::AtomicBool) -> Self {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for Reaping {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        // 待たせていた受け箱の依頼を始められるよう、画面を起こす。
        crate::wake::wake();
    }
}

/// 書き出す先。起動したアプリだけが決める（テストでは決めないので、データ領域に書かない）。
static RECORD: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 見張っているプロセスグループ 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub pgid: i32,
    /// グループの頭のプロセスの起動の時刻（マイクロ秒）。
    pub started: u64,
    /// 起動したプログラム。
    pub program: String,
}

/// これから見張るプロセスグループを `path` に書くようにします。
pub(crate) fn record_to(path: PathBuf) {
    *RECORD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path);
}

/// 見張っているプロセスグループを書き出します。書く先が無ければ何もしません。
/// 書けなくても止めない（次の起動で残ったプロセスを止められないだけ）。
pub(crate) fn save(groups: &[Group]) {
    let Some(path) = RECORD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    else {
        return;
    };
    let _ = std::fs::write(path, format_record(groups));
}

/// プロセスの起動の時刻（マイクロ秒）。読めなければ `None`（そのときは書かず、止めない）。
#[cfg(target_os = "macos")]
pub(crate) fn start_time(pid: i32) -> Option<u64> {
    // SAFETY: proc_bsdinfo は数だけの構造体なので、0 で埋めた値は正しい。
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: 渡す領域は info そのもので、大きさも info の大きさ。カーネルはそこに書くだけ。
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (written == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// macOS の外では起動の時刻を読まない（書かず、止めない）。
#[cfg(not(target_os = "macos"))]
pub(crate) fn start_time(_pid: i32) -> Option<u64> {
    None
}

fn format_record(groups: &[Group]) -> String {
    groups
        .iter()
        .map(|group| format!("{}\t{}\t{}\n", group.pgid, group.started, group.program))
        .collect()
}

fn parse_record(text: &str) -> Vec<Group> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let pgid = fields
                .next()?
                .parse()
                .ok()
                .filter(|pgid| *pgid > ADOPTED_PARENT)?;
            let started = fields.next()?.parse().ok().filter(|started| *started > 0)?;
            let program = fields.next().filter(|program| !program.is_empty())?;
            Some(Group {
                pgid,
                started,
                program: program.to_owned(),
            })
        })
        .collect()
}

/// `ps` の 1 行（pid・親の pid・グループ・コマンド）。
#[derive(Debug, PartialEq)]
struct Process {
    pid: i32,
    ppid: i32,
    pgid: i32,
    command: String,
}

fn parse_ps(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let ppid = fields.next()?.parse().ok()?;
            let pgid = fields.next()?.parse().ok()?;
            let command = fields.collect::<Vec<_>>().join(" ");
            Some(Process {
                pid,
                ppid,
                pgid,
                command,
            })
        })
        .collect()
}

/// 書いてあったグループのうち、止めるもの（このファイルの初めの決まり）。`started` はプロセスの起動の時刻を読む。
fn leftovers(
    record: &[Group],
    processes: &[Process],
    started: impl Fn(i32) -> Option<u64>,
) -> Vec<i32> {
    record
        .iter()
        .filter(|group| {
            processes.iter().any(|process| {
                process.pid == group.pgid
                    && process.pgid == group.pgid
                    && process.ppid == ADOPTED_PARENT
                    && (process.command == group.program
                        || process.command.starts_with(&format!("{} ", group.program)))
                    && started(process.pid) == Some(group.started)
            })
        })
        .map(|group| group.pgid)
        .collect()
}

/// 前のアプリが書いた `path` を読んで消します（このあとすぐ、このアプリが同じ所に書き始めるので、先に読む）。
pub(crate) fn take_record(path: &Path) -> Vec<Group> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(path);
    parse_record(&text)
}

/// 読んだ記録のうち、残っているプロセスグループを止めます。止めた数を返します。`ps` を動かすので、裏のスレッドで呼びます。
pub(crate) fn reap(record: &[Group]) -> usize {
    if record.is_empty() {
        return 0;
    }
    let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,command="])
        .output()
    else {
        return 0;
    };
    let processes = parse_ps(&String::from_utf8_lossy(&output.stdout));
    let groups = leftovers(record, &processes, start_time);
    let count = groups.len();
    crate::tools::stop_groups(groups);
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(pgid: i32, started: u64, program: &str) -> Group {
        Group {
            pgid,
            started,
            program: program.to_owned(),
        }
    }

    #[test]
    fn 止めている途中の印は手放すと戻り_裏のスレッドが落ちても戻る() {
        use std::sync::atomic::{AtomicBool, Ordering};
        // 全体の `REAPING` を真にすると、並んで動くアプリのテストが続きを送れなくなるので、このテストの入れ物を使う。
        static FLAG: AtomicBool = AtomicBool::new(false);
        let guard = Reaping::start_on(&FLAG);
        assert!(FLAG.load(Ordering::SeqCst));
        let thread = std::thread::spawn(move || {
            let _guard = guard;
            panic!("照らし合わせの途中で落ちた");
        });
        assert!(thread.join().is_err());
        assert!(!FLAG.load(Ordering::SeqCst));
    }

    #[test]
    fn 書いたグループを読み戻し_壊れた行と番号は捨てる() {
        let record = vec![
            group(4_321, 1_700_000_000_000_000, "/opt/homebrew/bin/claude"),
            group(99, 5, "/bin/zsh -l"),
        ];
        assert_eq!(parse_record(&format_record(&record)), record);
        // 前の版の形（時刻の無い 2 つの欄）・時刻が 0・番号が 1 以下・プログラムが空は捨てる。
        assert!(
            parse_record("7\t/bin/zsh\n8\t0\t/bin/zsh\n1\t5\t/bin/zsh\n9\t5\t\nx\t5\t/bin/sh")
                .is_empty()
        );
    }

    #[test]
    fn 親がいなくなり起動の時刻とプログラムが同じグループの頭だけを止める() {
        let record = vec![
            group(100, 11, "/usr/local/bin/claude"),
            group(200, 22, "/bin/zsh"),
            group(300, 33, "/usr/local/bin/codex"),
            group(400, 44, "/usr/local/bin/claude"),
            group(500, 55, "/usr/local/bin/claude"),
            group(600, 66, "/bin/zsh"),
        ];
        let processes = parse_ps(
            " 100     1   100 /usr/local/bin/claude -p --output-format stream-json\n\
             201   200   200 /bin/sleep 30\n\
             200   555   200 /bin/zsh -l -c make\n\
             300     1   300 /usr/bin/python3 server.py\n\
             400     1   400 /usr/local/bin/claude-helper\n\
             500     1   500 /usr/local/bin/claude --resume s-1\n\
             601     1   600 /bin/zsh\n",
        );
        assert_eq!(
            processes[0].command,
            "/usr/local/bin/claude -p --output-format stream-json"
        );
        // 500 は、番号が一巡して利用者が別に起動した claude（起動の時刻が違う）。
        let started = |pid: i32| match pid {
            100 => Some(11),
            200 => Some(22),
            300 => Some(33),
            400 => Some(44),
            500 => Some(999),
            _ => None,
        };
        // 100: 引き取られた claude で、時刻も同じ → 止める。200: 親（別のアプリ）がいる → 止めない。
        // 300: 番号が使い回され、別のプログラム → 止めない。400: 名前の前が一致するだけの別のプログラム → 止めない。
        // 500: 起動の時刻が違う（番号の一巡） → 止めない。600: グループの頭がもういない → 止めない。
        assert_eq!(leftovers(&record, &processes, started), vec![100]);
        // 起動の時刻を読めなければ止めない。
        assert!(leftovers(&record, &processes, |_| None).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn 落ちたアプリが残したプロセスを次の起動で止め_記録を消す() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        // 自分のグループの頭として sleep を動かし、その親（シェル）はすぐ終わる。sleep は launchd に引き取られる
        // （アプリが落ちて、CLI が残ったのと同じ形）。
        let output = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "/usr/bin/perl -e 'setpgrp(0,0); exec \"/bin/sleep\", \"30\"' >/dev/null 2>&1 & echo $!",
            ])
            .process_group(0)
            .output()
            .unwrap();
        let sleep: i32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut stopped = 0;
        while stopped == 0 && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let Some(started) = start_time(sleep) else {
                continue;
            };
            let path = dir.path().join(RECORD_FILE);
            std::fs::write(&path, format_record(&[group(sleep, started, "/bin/sleep")])).unwrap();
            let record = take_record(&path);
            assert!(!path.exists());
            // 起動の時刻が違えば止めない（番号の使い回し）。
            assert_eq!(reap(&[group(sleep, started + 1, "/bin/sleep")]), 0);
            stopped = reap(&record);
        }
        assert_eq!(stopped, 1);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: kill は引数の値を読むだけ。合図 0 は、まだあるかを確かめるだけ。
        while unsafe { libc::kill(sleep, 0) == 0 } {
            assert!(
                std::time::Instant::now() < until,
                "残ったプロセスが止まっていません"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}
