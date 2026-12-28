//! ユーザーのシェルの設定にある PATH。
//!
//! Finder から起動したアプリの PATH は最小限で、Homebrew や asdf のコマンドが見つかりません。起動時に
//! ユーザーのシェルから PATH を取得し、CLI やコマンドを起動するときに渡します。取得するのは PATH だけで、
//! アプリ自身の環境変数は書き換えません。

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(unix)]
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// 対話シェルを待つ時間。`.zshrc` は重いことがあるため長めにする。
#[cfg(all(unix, not(test)))]
const INTERACTIVE_LIMIT: Duration = Duration::from_secs(10);
/// 対話なしのログインシェルを待つ時間。
#[cfg(all(unix, not(test)))]
const LOGIN_LIMIT: Duration = Duration::from_secs(5);
/// シェルの出力を読む上限。設定が無限に書き続けてもメモリーを使い切らないようにする。
#[cfg(unix)]
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// シェルの設定が書く文と PATH を区別するマーク。
#[cfg(unix)]
const BEGIN: &str = "__TANACODE_EX_PATH_BEGIN__";
#[cfg(unix)]
const END: &str = "__TANACODE_EX_PATH_END__";

/// 1 回だけ取得して使い回す PATH。
struct Cache(OnceLock<Option<OsString>>);

impl Cache {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    /// まだなら `resolve` で取得します。ほかのスレッドが取得中なら終わるまで待ちます。
    fn wait(&self, resolve: impl FnOnce() -> Option<OsString>) -> Option<&OsStr> {
        self.0.get_or_init(resolve).as_deref()
    }

    /// 取得済みの PATH。取得前と取得中は、待たずに `None` を返します。
    fn ready(&self) -> Option<&OsStr> {
        self.0.get()?.as_deref()
    }
}

#[cfg(all(unix, not(test)))]
static PATH: Cache = Cache::new();

/// ユーザーのシェルの PATH の後ろに今の PATH を加えたもの。取得できなければ `None`（今の PATH のまま使う）。
/// 最初の呼び出しはシェルが答えるまで待つので、画面のスレッドでは [`ready_path`] を使う。起動時に [`warm_up`] で
/// 先に取得する。
pub(crate) fn user_path() -> Option<&'static OsStr> {
    // テストはユーザーのシェルの設定を読まない。
    #[cfg(test)]
    {
        tests::fixed_path()
    }
    #[cfg(all(not(unix), not(test)))]
    {
        None
    }
    #[cfg(all(unix, not(test)))]
    {
        PATH.wait(|| {
            resolve(
                &crate::tools::user_shell(),
                &std::env::var_os("PATH").unwrap_or_default(),
                INTERACTIVE_LIMIT,
                LOGIN_LIMIT,
            )
        })
    }
}

/// 取得済みの [`user_path`]。まだ取得していなければ待たずに `None` を返すので、画面のスレッドからも呼べる。
pub(crate) fn ready_path() -> Option<&'static OsStr> {
    #[cfg(test)]
    {
        tests::fixed_path()
    }
    #[cfg(all(not(unix), not(test)))]
    {
        None
    }
    #[cfg(all(unix, not(test)))]
    {
        PATH.ready()
    }
}

/// 別のスレッドで PATH を取得しておきます。
pub(crate) fn warm_up() {
    std::thread::spawn(user_path);
}

/// ユーザーの PATH を渡して `name` を起動するコマンド。取得していなければ待ちます。
pub(crate) fn command(name: &str) -> std::process::Command {
    command_in_absolute_dirs(name, user_path())
}

/// [`command`] と同じですが、まだ取得していなければ待たずに今の PATH のままにします。
pub(crate) fn command_ready(name: &str) -> std::process::Command {
    command_in_absolute_dirs(name, ready_path())
}

/// 相対パスの要素（`./node_modules/.bin` など）は除きます。コマンドは作業フォルダで動くため、残すとリポジトリに
/// 置かれた `git` や `gh` をアプリが起動してしまいます。
fn command_in_absolute_dirs(name: &str, path: Option<&OsStr>) -> std::process::Command {
    let path = path
        .and_then(|path| {
            let dirs = std::env::split_paths(path).filter(|dir| dir.is_absolute());
            std::env::join_paths(dirs).ok()
        })
        .filter(|path| !path.is_empty());
    command_with_path(OsStr::new(name), path.as_deref())
}

/// `program` を起動するコマンドに PATH を渡します。名前だけの `program` は、先に `path` から探して絶対パスにします。
///
/// 名前のまま PATH を渡すと、標準ライブラリは `posix_spawn` ではなく `fork` を使います。XPC などを使うアプリでは、
/// `fork` した子が exec の前に落ちることがあります。
pub(crate) fn command_with_path(program: &OsStr, path: Option<&OsStr>) -> std::process::Command {
    use std::process::Command;
    let Some(path) = path else {
        return Command::new(program);
    };
    let mut command = if program.as_encoded_bytes().contains(&b'/') {
        Command::new(program)
    } else {
        let mut command = Command::new(find_program(program, path));
        // 起動されたコマンドには、これまでどおり名前を見せる。
        #[cfg(unix)]
        std::os::unix::process::CommandExt::arg0(&mut command, program);
        command
    };
    pass_path(&mut command, path);
    command
}

/// 子の PATH を設定するのは、この関数だけにします。`command` のプログラムはパスであること（[`command_with_path`]）。
pub(crate) fn pass_path(command: &mut std::process::Command, path: &OsStr) {
    debug_assert!(
        command.get_program().as_encoded_bytes().contains(&b'/') || cfg!(not(unix)),
        "名前だけのプログラムに PATH を渡している: {:?}",
        command.get_program()
    );
    command.env("PATH", path);
}

/// `path` の絶対パスの要素から、実行できる `name` を前から順に探します。
pub(crate) fn find_in_path(name: &OsStr, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| runnable(file))
}

/// 見つからないときも、起動に失敗する絶対パスを返します。実行できないファイルがあればそれを返し（権限のエラーになる）、
/// 無ければ何も置かれないフォルダのパスにします（ファイルが無いエラーになる）。
fn find_program(name: &OsStr, path: &OsStr) -> PathBuf {
    find_in_path(name, path)
        .or_else(|| {
            std::env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(name))
                .find(|file| file.is_file())
        })
        .unwrap_or_else(|| Path::new("/var/empty").join(name))
}

/// 実行できるファイルか。
pub(crate) fn runnable(file: &Path) -> bool {
    let Ok(meta) = file.metadata() else {
        return false;
    };
    #[cfg(unix)]
    let executable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = true;
    meta.is_file() && executable
}

/// 2 つの PATH をこの順につなぎ、重複と空の要素を除きます。
pub(crate) fn merge(first: &OsStr, second: &OsStr) -> Option<OsString> {
    let mut dirs = Vec::new();
    for dir in std::env::split_paths(first).chain(std::env::split_paths(second)) {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).ok()
}

/// `shell` から PATH を取得し、後ろに `original` を加えます。`.zshrc` も読む対話ありのログインシェルを先に試し、
/// 取得できなければ対話なしで試します。
#[cfg(unix)]
pub(crate) fn resolve(
    shell: &str,
    original: &OsStr,
    interactive_limit: Duration,
    login_limit: Duration,
) -> Option<OsString> {
    // csh と tcsh の `-l` は、ほかの引数と一緒に使えない。
    let csh = matches!(crate::tools::shell_name(shell), "csh" | "tcsh");
    let (interactive, login): (&[&str], &[&str]) = if csh {
        (&["-i", "-c"], &["-c"])
    } else {
        (&["-l", "-i", "-c"], &["-l", "-c"])
    };
    let found = capture(shell, interactive, original, interactive_limit)
        .or_else(|| capture(shell, login, original, login_limit))?;
    merge(&found, original)
}

/// シェルを 1 回起動して PATH を取得します。どう終わっても、シェルが残した子孫プロセスを停止します。
#[cfg(unix)]
fn capture(shell: &str, args: &[&str], original: &OsStr, limit: Duration) -> Option<OsString> {
    use std::os::unix::process::CommandExt;
    // PATH の展開はシェルごとに違う（fish はリスト）ため、環境変数を外部コマンドで出力する。
    let script = format!("/bin/echo {BEGIN}; /usr/bin/printenv PATH; /bin/echo {END}");
    let mut command = Command::new(shell);
    command
        .args(args)
        .arg(script)
        .env("PATH", original)
        // oh-my-zsh の自動更新と tmux の自動起動を止める。
        .env("DISABLE_AUTO_UPDATE", "true")
        .env("ZSH_TMUX_AUTOSTART", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        command.current_dir(home);
    }
    // `pre_exec` があるので、ここは `fork` になる（macOS の標準ライブラリは `posix_spawn` でセッションを作れない）。
    // アプリの起動直後に呼び、失敗するともう 1 回呼ぶ。1 回目は最長で `INTERACTIVE_LIMIT` まで待つので、2 回目は
    // CEF などの初期化の後になることがある。子が exec の前に落ちても今の PATH で動き続けるため、`fork` のまま残す。
    // SAFETY: fork の後に呼ぶのは async-signal-safe な setsid だけ。
    unsafe {
        command.pre_exec(|| {
            // 対話シェルが端末を操作して止まらないよう、端末から切り離す。
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    let found = child
        .stdout
        .take()
        .and_then(|stdout| read_path(stdout, Instant::now() + limit));
    // wait の前に停止する。先に wait すると、シェルの番号が別のプロセスに再利用されうる。
    if let Ok(leader) = i32::try_from(child.id()) {
        kill_session(leader);
    }
    let _ = child.kill();
    let _ = child.wait();
    found
}

/// マークに囲まれた PATH が届くまで読みます。バックグラウンドのプロセスが stdout を開いたままにすることがあるため、
/// 出力の終わりは待ちません。
#[cfg(unix)]
fn read_path(mut stdout: std::process::ChildStdout, until: Instant) -> Option<OsString> {
    use std::{io::Read, os::fd::AsRawFd};
    let mut output = Vec::new();
    let mut chunk = [0_u8; 8192];
    while output.len() < MAX_OUTPUT_BYTES {
        let left = until.checked_duration_since(Instant::now())?;
        let mut poll = libc::pollfd {
            fd: stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let wait = i32::try_from(left.as_millis())
            .unwrap_or(i32::MAX)
            .saturating_add(1);
        // SAFETY: 渡すのは有効な pollfd 1 つで、fd は stdout が開いたまま持っている。
        let ready = unsafe { libc::poll(&mut poll, 1, wait) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if ready == 0 {
            return None;
        }
        match stdout.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(read) => output.extend_from_slice(&chunk[..read]),
        }
        if let Some(path) = parse(&output) {
            return Some(path);
        }
    }
    None
}

/// 出力からマークに囲まれた PATH を取り出します。絶対パスが 1 つも無ければ使いません。
#[cfg(unix)]
fn parse(output: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;
    let find = |text: &[u8], mark: &str| {
        text.windows(mark.len())
            .position(|part| part == mark.as_bytes())
    };
    let rest = &output[find(output, BEGIN)? + BEGIN.len()..];
    let path = OsStr::from_bytes(rest[..find(rest, END)?].trim_ascii());
    std::env::split_paths(path)
        .any(|dir| dir.is_absolute())
        .then(|| path.to_owned())
}

/// `leader` のセッションにいるプロセスをすべて停止します。対話シェルはジョブごとにプロセスグループを分けることが
/// あるため、グループだけでは足りません。自分でセッションを作った常駐プロセス（ssh-agent など）は停止しません。
#[cfg(unix)]
fn kill_session(leader: i32) {
    // SAFETY: killpg は引数の値を読むだけ。leader は setsid で作ったグループの番号で、まだ wait していない。
    unsafe { libc::killpg(leader, libc::SIGKILL) };
    // 停止する間に新しいプロセスが作られることがあるので、いなくなるまで繰り返す。
    #[cfg(target_os = "macos")]
    for _ in 0..20 {
        let members = session_members(leader);
        if members.is_empty() {
            break;
        }
        for pid in members {
            // SAFETY: kill は引数の値を読むだけ。直前にこのセッションのプロセスだと確かめている。
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "macos")]
fn session_members(leader: i32) -> Vec<i32> {
    // SAFETY: 領域を渡さずに呼ぶと、プロセスの数だけを返す。
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // 数えた後に増えた分も入るよう、余裕を持たせる。
    let mut pids = vec![0_i32; usize::try_from(count).unwrap_or(0) + 256];
    let Ok(size) = i32::try_from(std::mem::size_of_val(pids.as_slice())) else {
        return Vec::new();
    };
    // SAFETY: 渡す領域は pids そのもので、大きさも pids の大きさ。
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).unwrap_or(0));
    // SAFETY: getsid は引数の値を読むだけ。
    pids.retain(|pid| *pid > 0 && unsafe { libc::getsid(*pid) } == leader);
    pids
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;

    pub(crate) const MINIMAL: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
    const LONG: Duration = Duration::from_secs(20);

    thread_local! {
        static FIXED: std::cell::Cell<Option<&'static OsStr>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn fixed_path() -> Option<&'static OsStr> {
        FIXED.get()
    }

    /// 落とすまで、このスレッドの [`user_path`] と [`ready_path`] を決めた値にする。
    pub(crate) struct FixedPath;

    impl FixedPath {
        /// 先頭が `dir` で、後ろにテストを実行した環境の PATH が続く。
        pub(crate) fn before_current(dir: &Path) -> Self {
            let current = std::env::var_os("PATH").unwrap_or_default();
            Self::set(merge(dir.as_os_str(), &current).unwrap())
        }

        fn set(path: OsString) -> Self {
            FIXED.set(Some(Box::leak(path.into_boxed_os_str())));
            Self
        }
    }

    impl Drop for FixedPath {
        fn drop(&mut self) {
            FIXED.set(None);
        }
    }

    #[test]
    fn 取得が終わるまで待たずに今の_path_を使う() {
        let cache = Cache::new();
        assert_eq!(cache.ready(), None);
        std::thread::scope(|scope| {
            let (started, wait_started) = std::sync::mpsc::channel();
            let (finish, wait_finish) = std::sync::mpsc::channel::<()>();
            let cache = &cache;
            scope.spawn(move || {
                cache.wait(|| {
                    started.send(()).unwrap();
                    wait_finish.recv().unwrap();
                    Some("/tools/bin".into())
                });
            });
            wait_started.recv().unwrap();
            // 取得中。ここで待つと、finish を送れずテストが終わらない。
            assert_eq!(cache.ready(), None);
            finish.send(()).unwrap();
        });
        assert_eq!(cache.ready(), Some(OsStr::new("/tools/bin")));
    }

    fn path_of(command: &Command) -> Option<OsString> {
        command
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value.map(OsStr::to_owned))
    }

    #[test]
    fn アプリが起動するコマンドには絶対パスの要素だけを渡す() {
        let passed = |path: &str| path_of(&command_in_absolute_dirs("git", Some(OsStr::new(path))));
        assert_eq!(
            passed("./node_modules/.bin:/tools/bin:bin:/usr/bin"),
            Some("/tools/bin:/usr/bin".into())
        );
        assert_eq!(passed("bin"), None);
    }

    #[test]
    fn path_の前にある実行できるファイルを絶対パスで起動する() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        // 前から順に、実行できないファイル・同じ名前のフォルダ・本命・後ろの候補。
        std::fs::create_dir_all(at("plain")).unwrap();
        std::fs::write(at("plain/tool"), "").unwrap();
        std::fs::create_dir_all(at("folder/tool")).unwrap();
        script(&at("first/tool"), "exit 0");
        script(&at("second/tool"), "exit 0");
        let path = std::env::join_paths(["plain", "folder", "first", "second"].map(at)).unwrap();
        let command = command_with_path(OsStr::new("tool"), Some(&path));
        assert_eq!(command.get_program(), at("first/tool"));
        assert_eq!(path_of(&command), Some(path));

        // 相対パスの要素にあるファイルは選ばない。
        let relative = "target/tanacode-ex-relative";
        script(&Path::new(relative).join("tool"), "exit 0");
        let found = find_in_path(OsStr::new("tool"), OsStr::new(relative));
        std::fs::remove_dir_all(relative).unwrap();
        assert_eq!(found, None);
    }

    #[test]
    fn 見つからなければ起動がそのわけのエラーになる() {
        let dir = tempfile::tempdir().unwrap();
        let kind = |name: &str| {
            command_with_path(OsStr::new(name), Some(dir.path().as_os_str()))
                .spawn()
                .unwrap_err()
                .kind()
        };
        assert_eq!(kind("missing"), std::io::ErrorKind::NotFound);
        std::fs::write(dir.path().join("plain"), "").unwrap();
        assert_eq!(kind("plain"), std::io::ErrorKind::PermissionDenied);
    }

    /// `posix_spawn` は `pthread_atfork` の関数を呼ばないので、呼ばれた回数で `fork` を使ったかがわかる。
    #[test]
    fn path_を渡しても_fork_せず_引数の_0_番目は名前のまま() {
        thread_local! {
            static FORKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "C" fn count() {
            FORKS.set(FORKS.get() + 1);
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        // SAFETY: 渡す関数はこのプログラムにあり、fork の前に親のスレッドで数えるだけ。
        REGISTER.call_once(|| unsafe {
            assert_eq!(libc::pthread_atfork(Some(count), None, None), 0);
        });
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/bin/sh", dir.path().join("tanacode-ex-sh")).unwrap();
        let run = |mut command: Command| {
            let before = FORKS.get();
            let output = command
                .args(["-c", "echo \"$0\""])
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(output.status.success());
            (
                String::from_utf8(output.stdout).unwrap(),
                FORKS.get() - before,
            )
        };

        let command = command_with_path(OsStr::new("tanacode-ex-sh"), Some(dir.path().as_os_str()));
        assert_eq!(run(command), ("tanacode-ex-sh\n".to_owned(), 0));
        // 名前のまま PATH を渡すと fork になることも確かめ、数え方が効いていることを示す。
        let mut bare = Command::new("sh");
        bare.env("PATH", "/bin");
        assert_eq!(run(bare).1, 1);
    }

    /// 名前だけのプログラムに PATH を直接渡すと `fork` に戻るため、本体のコードでは [`command_with_path`] か [`pass_path`] を
    /// 使います。環境変数を外すだけの `env_remove` でも `fork` になります。
    #[test]
    fn 子の_path_を変えるのは決めた場所だけにする() {
        let direct = regex::Regex::new(r#"\.env(?:_remove)?\(\s*"PATH""#).unwrap();
        for code in [
            r#"Command::new("git").env("PATH", path)"#,
            "command.env(\n    \"PATH\",\n    path,\n);",
            r#"command.env_remove("PATH");"#,
        ] {
            assert!(direct.is_match(code), "見つからない: {code}");
        }
        let tests = regex::Regex::new(r"(?ms)^(?:pub\(crate\) )?mod tests \{$.*?^\}$").unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut left = vec![root.clone()];
        let mut found = Vec::new();
        while let Some(path) = left.pop() {
            // テストだけのファイルとフォルダは調べない。
            if path
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .ends_with("tests")
            {
                continue;
            }
            if path.is_dir() {
                left.extend(
                    std::fs::read_dir(&path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let code: String = std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .flat_map(|line| [line, "\n"])
                .collect();
            let code = tests.replace_all(&code, "");
            for hit in direct.find_iter(&code) {
                let start = code[..hit.start()].rfind('\n').map_or(0, |at| at + 1);
                let line = code[start..].lines().next().unwrap().trim();
                let name = path.strip_prefix(&root).unwrap().display();
                found.push(format!("{name}: {line}"));
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                // シェルの絶対パスを起動する `capture`
                r#"shell_path.rs: .env("PATH", original)"#,
                // `pass_path`
                r#"shell_path.rs: command.env("PATH", path);"#,
                // Windows だけのコード（`fork` が無い）
                r#"tools.rs: process.env("PATH", path);"#,
            ],
            "`command_with_path` か `pass_path` を使ってください"
        );
    }

    pub(crate) fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// 偽のシェル。対話ありなら `interactive`、なしなら `login` を設定として実行し、最後の引数のコマンドを実行する。
    pub(crate) fn fake_shell(dir: &Path, interactive: &str, login: &str) -> PathBuf {
        let shell = dir.join("fakesh");
        script(
            &shell,
            &format!(
                "case \" $* \" in *\" -i \"*)\n{interactive}\n;; *)\n{login}\n;; esac\n\
                 for last; do :; done\neval \"$last\""
            ),
        );
        shell
    }

    fn resolve_with(shell: &Path, interactive: Duration) -> Option<OsString> {
        resolve(
            shell.to_str().unwrap(),
            OsStr::new(MINIMAL),
            interactive,
            LONG,
        )
    }

    #[test]
    fn 設定が書く余計な文と残したプロセスに影響されない() {
        let dir = tempfile::tempdir().unwrap();
        let shell = fake_shell(
            dir.path(),
            "echo /noise/bin:/x; sleep 300 & PATH=\"/tools/bin:$PATH:/usr/bin\"; export PATH; printf 'no newline'",
            "exit 1",
        );
        let started = Instant::now();
        let path = resolve_with(&shell, LONG).unwrap();
        assert_eq!(path.to_str().unwrap(), format!("/tools/bin:{MINIMAL}"));
        // sleep が stdout を開いたままでも、時間切れまで待たない。
        assert!(started.elapsed() < LONG);
    }

    #[test]
    fn 時間切れなら子孫ごと停止して対話なしで取得する() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        // set -m で、子を別のプロセスグループにする。
        let shell = fake_shell(
            dir.path(),
            &format!(
                "set -m; sleep 300 & echo $! > '{}'; wait",
                pid_file.display()
            ),
            "PATH=\"/login/bin:$PATH\"; export PATH",
        );
        let path = resolve_with(&shell, Duration::from_secs(3)).unwrap();
        assert_eq!(path.to_str().unwrap(), format!("/login/bin:{MINIMAL}"));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let until = Instant::now() + LONG;
        // SAFETY: kill は引数の値を読むだけ。シグナル 0 は、プロセスがあるかを確かめるだけ。
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < until, "子孫プロセスが残っている");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn 失敗したら対話なしで取得しそれも駄目なら使わない() {
        let dir = tempfile::tempdir().unwrap();
        let shell = fake_shell(
            dir.path(),
            "exit 1",
            "PATH=\"/login/bin:$PATH\"; export PATH",
        );
        let path = resolve_with(&shell, LONG).unwrap();
        assert_eq!(path.to_str().unwrap(), format!("/login/bin:{MINIMAL}"));
        let shell = fake_shell(dir.path(), "exit 1", "exit 1");
        assert_eq!(resolve_with(&shell, LONG), None);
        assert_eq!(resolve_with(&dir.path().join("missing"), LONG), None);
    }

    #[test]
    fn 書き続ける設定は上限で打ち切る() {
        let dir = tempfile::tempdir().unwrap();
        let shell = fake_shell(dir.path(), "yes", "exit 1");
        let started = Instant::now();
        assert_eq!(resolve_with(&shell, Duration::from_secs(120)), None);
        assert!(started.elapsed() < Duration::from_secs(120));
    }

    #[test]
    fn 重複と空の要素を除いてつなぐ() {
        let path = merge(OsStr::new("/a::/b:/a"), OsStr::new("/b:/c:"));
        assert_eq!(path.unwrap(), "/a:/b:/c");
    }
}
