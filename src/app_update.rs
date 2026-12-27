//! Homebrew で入れた tanacode-ex の更新（tanacode の `homebrew-update.ts` を移したもの）。
//!
//! 新しいバージョンは、GitHub の Releases ではなく tap の cask で知ります。入れ替えるのは brew なので、Releases に出ていても
//! cask がまだ前のバージョンなら入れられないためです。
//! tap は、別のアプリの tanacode と同じ物です（1 つの tap に cask が 2 つ）。cask はいつも tap から名前までを全部書いて指し、
//! 返事も同じ名前の物だけを読むので、tanacode を入れていても取り違えません。
//! 決めたこと:
//! - Homebrew で入れたとき（`/Applications/tanacode-ex.app` で動いていて、この tap の cask が動いているのと同じバージョンで入っている）だけ動く
//! - 起動時と 1 時間ごと（と、押して確かめたとき）に `brew update` と `brew info` で tap の cask のバージョンを見て、
//!   新しければ `brew fetch` でキャッシュに落とすだけにする（`/Applications` の .app には触らない）
//! - 入れ替え（`brew upgrade`）は、アプリが終わってから切り離したシェルで行う。動いている .app の中身を入れ替えないため
//! - 入れ替えの結果はデータ領域に残し、次に起動したときに失敗していれば知らせる

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// tap の cask（`持ち主/tap/cask`）。同じ tap の tanacode や、Homebrew の公式の cask にできた同じ名前の物と取り違えないよう、
/// いつもこの全部の名前で指す。tap と cask の名前は、ここにだけ書く。
pub(crate) const CASK: &str = "sny-tanaka/tanacode/tanacode-ex";
/// cask が入れる先。
pub(crate) const APP_BUNDLE: &str = "/Applications/tanacode-ex.app";
/// brew の置き場所（Apple Silicon・Intel）。
const BREW_PATHS: [&str; 2] = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"];
/// 確かめる間隔（失敗したときも同じだけあける）。
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// 入れ替えのログと結果（データ領域の中）。
const LOG_FILE: &str = "update.log";
const RESULT_FILE: &str = "update-result";

/// HOMEBREW_NO_ASK: brew upgrade の確認（y/n）を出さない。HOMEBREW_NO_AUTO_UPDATE: brew update は先に済ませてある。
const BREW_ENV: [(&str, &str); 3] = [
    ("HOMEBREW_NO_ASK", "1"),
    ("HOMEBREW_NO_AUTO_UPDATE", "1"),
    ("HOMEBREW_NO_ENV_HINTS", "1"),
];

/// 終わるのを待ってから brew upgrade し、終わったら（relaunch が 1 なら）起動し直すシェル。
/// 引数: 1 待つプロセス 2 brew 3 cask 4 起動し直すアプリ 5 ログ 6 結果（brew upgrade の終了コード） 7 起動し直すか 8 open
/// 入力をつながないので、brew が何かを聞いても（sudo のパスワードなど）待たずに失敗する。1 分待っても終わらなければ、入れ替えずにやめる。
pub(crate) const UPGRADE_SCRIPT: &str = r#"
pid=$1 brew=$2 cask=$3 app=$4 log=$5 result=$6 relaunch=$7 opener=$8
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt 600 ]; then
    echo "tanacode-ex が終了しないため、更新を中止しました" >>"$log"
    echo 1 >"$result"
    exit 1
  fi
  sleep 0.1
done
"$brew" upgrade --cask "$cask" </dev/null >>"$log" 2>&1
echo $? >"$result"
if [ "$relaunch" = 1 ]; then "$opener" "$app"; fi
"#;

/// 終わるのを待ってから、同じアプリを開き直すシェル（入れ替えずに起動し直すとき）。
/// 引数: 1 待つプロセス 2 開くもの 3 開き方（open なら .app を open で開く。exec なら実行ファイルをそのまま裏で動かす）
/// 1 分待っても終わらなければ、開き直さずにやめる（二つ目のアプリは、1 つだけ起動の決まりで前の窓を前に出すだけになるため）。
pub(crate) const RELAUNCH_SCRIPT: &str = r#"
pid=$1 target=$2 how=$3
i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt 600 ]; then exit 1; fi
  sleep 0.1
done
if [ "$how" = open ]; then /usr/bin/open "$target"; else "$target" >/dev/null 2>&1 & fi
"#;

/// 開き直すもの。.app の中で動いていれば .app（open で開く）、そうでなければ実行ファイル（ソースからのビルド）。
pub(crate) fn relaunch_target(exe: &Path) -> (PathBuf, bool) {
    match exe
        .ancestors()
        .find(|dir| dir.extension().is_some_and(|extension| extension == "app"))
    {
        Some(bundle) => (bundle.to_path_buf(), true),
        None => (exe.to_path_buf(), false),
    }
}

/// このプロセスが終わるのを待って、同じアプリを開き直す、切り離したシェルを起動します。起動したら true。
/// 終える途中で呼ぶので、失敗しても止めない（開き直さずに終わる）。
pub(crate) fn relaunch_after_exit() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let (target, bundle) = relaunch_target(&exe);
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(RELAUNCH_SCRIPT)
        .arg("tanacode-ex-relaunch")
        .arg(std::process::id().to_string())
        .arg(target)
        .arg(if bundle { "open" } else { "exec" })
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // アプリが終わっても動き続けるよう、別のプロセスグループにする
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn().is_ok()
}

/// brew を動かして標準出力を返す（失敗したら Err）。テストで差し替える。
pub(crate) type BrewRunner = Arc<dyn Fn(&[&str]) -> Result<String, String> + Send + Sync>;

/// 更新の様子（画面に出す）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Status {
    /// Homebrew で入れたかを確かめている。
    Detecting,
    /// Homebrew で入れていない（ソースからのビルドなど）。何も出さない。
    Unmanaged,
    Checking,
    Latest,
    /// 新しいバージョンをダウンロードしている。
    Downloading(String),
    /// ダウンロード済み。終了すると入れ替えられる。
    Ready(String),
    /// 確かめられなかった・ダウンロードできなかった（あとでやり直す）。
    Failed,
}

/// tap の cask の今のバージョンと、入っているバージョン。
#[derive(Debug, PartialEq)]
pub(crate) struct CaskInfo {
    pub version: String,
    pub installed: Option<String>,
}

pub(crate) fn find_brew(exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    BREW_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| exists(path))
}

/// `brew info --cask --json=v2` の返事から、自分の cask（`CASK`）を読む。別の cask の物か、形が違えば None。
pub(crate) fn parse_cask_info(stdout: &str) -> Option<CaskInfo> {
    let value: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let cask = value["casks"].get(0)?;
    if cask["full_token"] != CASK {
        return None;
    }
    Some(CaskInfo {
        version: cask["version"].as_str()?.to_owned(),
        installed: cask["installed"].as_str().map(str::to_owned),
    })
}

/// `a` が `b` より新しいか（`1.2.10` > `1.2.9`。数でない部分は文字で比べる）。
pub(crate) fn newer(a: &str, b: &str) -> bool {
    let parts = |text: &str| -> Vec<(u64, String)> {
        text.trim_start_matches('v')
            .split(['.', '-', '+'])
            .map(|part| (part.parse().unwrap_or(0), part.to_owned()))
            .collect()
    };
    let (a, b) = (parts(a), parts(b));
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).cloned().unwrap_or_default();
        let right = b.get(index).cloned().unwrap_or_default();
        if left != right {
            return left > right;
        }
    }
    false
}

fn runner(brew: PathBuf) -> BrewRunner {
    Arc::new(move |args: &[&str]| {
        let output = std::process::Command::new(&brew)
            .args(args)
            .envs(BREW_ENV)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    })
}

struct Inner {
    status: Status,
    brew: Option<PathBuf>,
}

/// Homebrew での更新。`status` を画面に出し、`check_now` で今すぐ確かめ、終えるときに `upgrade_after_exit` で入れ替える。
pub(crate) struct Updater {
    inner: Arc<Mutex<Inner>>,
    wake: mpsc::Sender<()>,
    upgrading: AtomicBool,
    data_dir: Option<PathBuf>,
}

impl PartialEq for Updater {
    /// 同じ物か（状態は比べない）。
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Updater {
    /// 動いているアプリの場所とバージョンから始める（確かめるのは裏のスレッド）。
    pub(crate) fn start(
        bundle: PathBuf,
        current: &str,
        data_dir: Option<PathBuf>,
        repaint: Option<crate::wake::Repaint>,
    ) -> Self {
        let brew = find_brew(Path::exists);
        let run = brew.clone().map(runner);
        Self::start_with(bundle, current, data_dir, brew, run, repaint)
    }

    pub(crate) fn start_with(
        bundle: PathBuf,
        current: &str,
        data_dir: Option<PathBuf>,
        brew: Option<PathBuf>,
        run: Option<BrewRunner>,
        repaint: Option<crate::wake::Repaint>,
    ) -> Self {
        let inner = Arc::new(Mutex::new(Inner {
            status: Status::Detecting,
            brew: None,
        }));
        let (wake, woken) = mpsc::channel();
        let shared = inner.clone();
        let current = current.to_owned();
        std::thread::spawn(move || {
            let set = |status: Status, brew: Option<&PathBuf>| {
                if let Ok(mut inner) = shared.lock() {
                    inner.status = status;
                    if let Some(brew) = brew {
                        inner.brew = Some(brew.clone());
                    }
                }
                if let Some(ctx) = &repaint {
                    ctx.request_repaint();
                }
            };
            let (Some(brew), Some(run)) = (brew, run) else {
                return set(Status::Unmanaged, None);
            };
            // Homebrew で入れたか。brew で入れたあとに zip やソースのビルドで上書きした場合を除くため、同じバージョンかも見る。
            let managed = bundle == Path::new(APP_BUNDLE)
                && run(&["info", "--cask", "--json=v2", CASK])
                    .ok()
                    .and_then(|stdout| parse_cask_info(&stdout))
                    .is_some_and(|info| info.installed.as_deref() == Some(current.as_str()));
            if !managed {
                return set(Status::Unmanaged, None);
            }
            set(Status::Checking, Some(&brew));
            let mut ready: Option<String> = None;
            loop {
                let status = match prepare(&run, &current, ready.as_deref(), |version| {
                    if ready.is_none() {
                        set(Status::Downloading(version.to_owned()), None);
                    }
                }) {
                    Ok(Some(version)) => {
                        ready = Some(version.clone());
                        Status::Ready(version)
                    }
                    Ok(None) => ready.clone().map_or(Status::Latest, Status::Ready),
                    Err(_) => ready.clone().map_or(Status::Failed, Status::Ready),
                };
                set(status, None);
                match woken.recv_timeout(CHECK_INTERVAL) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => {
                        if ready.is_none() {
                            set(Status::Checking, None);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self {
            inner,
            wake,
            upgrading: AtomicBool::new(false),
            data_dir,
        }
    }

    pub(crate) fn status(&self) -> Status {
        self.inner
            .lock()
            .map(|inner| inner.status.clone())
            .unwrap_or(Status::Failed)
    }

    /// テストで、新しいバージョンを用意できた形を作ります（確かめるスレッドは起動しない）。
    #[cfg(test)]
    pub(crate) fn ready_for_test(version: &str) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                status: Status::Ready(version.to_owned()),
                brew: None,
            })),
            wake: mpsc::channel().0,
            upgrading: AtomicBool::new(false),
            data_dir: None,
        }
    }

    /// 今すぐ確かめる。
    pub(crate) fn check_now(&self) {
        let _ = self.wake.send(());
    }

    /// 用意できていれば、このプロセスが終わるのを待って brew upgrade する、切り離したシェルを起動する。起動したら true。
    /// 終える途中で呼ぶので、失敗しても止めない（入れ替えずに終わる）。
    pub(crate) fn upgrade_after_exit(&self, relaunch: bool) -> bool {
        let (Status::Ready(version), Some(brew)) = ({
            let Ok(inner) = self.inner.lock() else {
                return false;
            };
            (inner.status.clone(), inner.brew.clone())
        }) else {
            return false;
        };
        let Some(dir) = &self.data_dir else {
            return false;
        };
        if self.upgrading.swap(true, Ordering::SeqCst) {
            return false;
        }
        let log = dir.join(LOG_FILE);
        let result = dir.join(RESULT_FILE);
        // ログは、この更新の分だけにする
        let prepared = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&log, format!("v{version} に更新します\n")))
            .map(|()| {
                let _ = std::fs::remove_file(&result);
            });
        if prepared.is_err() {
            self.upgrading.store(false, Ordering::SeqCst);
            return false;
        }
        let pid = std::process::id().to_string();
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(UPGRADE_SCRIPT)
            .arg("tanacode-ex-update")
            .arg(pid)
            .arg(brew)
            .arg(CASK)
            .arg(APP_BUNDLE)
            .arg(&log)
            .arg(&result)
            .arg(if relaunch { "1" } else { "0" })
            .arg("/usr/bin/open")
            .envs(BREW_ENV)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // アプリが終わっても動き続けるよう、別のプロセスグループにする
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        if command.spawn().is_err() {
            self.upgrading.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }
}

/// tap の cask を見て、今（用意できていればそのバージョン）より新しければダウンロードする。ダウンロードしたらそのバージョン。
fn prepare(
    run: &BrewRunner,
    current: &str,
    ready: Option<&str>,
    downloading: impl Fn(&str),
) -> Result<Option<String>, String> {
    run(&["update"])?;
    let stdout = run(&["info", "--cask", "--json=v2", CASK])?;
    let info = parse_cask_info(&stdout).ok_or("cask を読めません")?;
    if !newer(&info.version, ready.unwrap_or(current)) {
        return Ok(None);
    }
    downloading(&info.version);
    run(&["fetch", "--cask", CASK])?;
    Ok(Some(info.version))
}

/// 前回の入れ替えの結果。失敗していればログの場所を返し、結果は消す（1 度だけ知らせる）。
pub(crate) fn take_failed_upgrade(data_dir: &Path) -> Option<PathBuf> {
    let result = data_dir.join(RESULT_FILE);
    let code = std::fs::read_to_string(&result).ok()?;
    let _ = std::fs::remove_file(&result);
    (code.trim() != "0").then(|| data_dir.join(LOG_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str, installed: &str) -> String {
        info_of(CASK, version, installed)
    }

    /// `brew info --cask --json=v2` の返事（使う所だけ）。
    fn info_of(cask: &str, version: &str, installed: &str) -> String {
        let (tap, token) = cask.rsplit_once('/').unwrap();
        serde_json::json!({"casks": [{
            "token": token,
            "full_token": cask,
            "tap": tap,
            "version": version,
            "installed": installed,
        }]})
        .to_string()
    }

    /// 同じ tap にある、別のアプリの cask。
    const OTHER_APP: &str = "sny-tanaka/tanacode/tanacode";

    /// `/Applications` の .app として、`run` の brew で始める。
    fn start(run: BrewRunner) -> Updater {
        Updater::start_with(
            PathBuf::from(APP_BUNDLE),
            "0.1.0",
            None,
            Some(PathBuf::from("/opt/homebrew/bin/brew")),
            Some(run),
            None,
        )
    }

    #[test]
    fn tap_と_cask_の名前は_1_か所にだけ書き_文書の入れ方と同じ() {
        let source = include_str!("app_update.rs");
        let code = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert_eq!(code.matches("sny-tanaka/").count(), 1);
        assert!(code.contains(&format!("\"{CASK}\"")));
        let token = CASK.rsplit('/').next().unwrap();
        assert_eq!(APP_BUNDLE, format!("/Applications/{token}.app"));
        for document in [
            include_str!("../README.md"),
            include_str!("../README.en.md"),
            include_str!("../docs/guide.md"),
            include_str!("../docs/guide.en.md"),
        ] {
            let installs: Vec<&str> = document
                .lines()
                .filter(|line| line.starts_with("brew install --cask"))
                .collect();
            assert_eq!(installs, [format!("brew install --cask {CASK}")]);
        }
    }

    #[test]
    fn 同じ_tap_の別のアプリを_自分の更新と取り違えない() {
        // 返事が別のアプリの物なら、バージョンが合っていても、入っているとは見なさない。
        assert_eq!(parse_cask_info(&info_of(OTHER_APP, "9.9.9", "0.1.0")), None);
        let updater = start(Arc::new(|_| Ok(info_of(OTHER_APP, "9.9.9", "0.1.0"))));
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        // cask を渡す命令は、どれも全部の名前で自分だけを指す。
        let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let run: BrewRunner = {
            let calls = calls.clone();
            Arc::new(move |args: &[&str]| {
                let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
                calls.lock().unwrap().push(args);
                Ok(info("0.2.0", "0.1.0"))
            })
        };
        let updater = start(run);
        assert_eq!(
            wait_for(&updater, |s| matches!(s, Status::Ready(_))),
            Status::Ready("0.2.0".into())
        );
        for args in calls.lock().unwrap().iter() {
            let casks: Vec<&String> = args[1..].iter().filter(|a| !a.starts_with('-')).collect();
            if args[0] == "update" {
                assert!(casks.is_empty(), "{args:?}");
            } else {
                assert_eq!(casks, [CASK], "{args:?}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn 入れ替えのシェルは_渡した_cask_だけを_upgrade_する() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let brew = dir.path().join("brew");
        std::fs::write(&brew, "#!/bin/sh\necho \"$@\"\nexit 3\n").unwrap();
        std::fs::set_permissions(&brew, std::fs::Permissions::from_mode(0o755)).unwrap();
        // もう終わったプロセス。
        let mut ended = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        ended.wait().unwrap();
        let log = dir.path().join(LOG_FILE);
        let result = dir.path().join(RESULT_FILE);
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", UPGRADE_SCRIPT, "test"])
            .arg(ended.id().to_string())
            .arg(&brew)
            .args([CASK, APP_BUNDLE])
            .args([&log, &result])
            .args(["0", "/usr/bin/false"])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("upgrade --cask {CASK}\n")
        );
        // 失敗は、次の起動で知らせる。
        assert_eq!(take_failed_upgrade(dir.path()), Some(log));
    }

    #[test]
    fn brew_や_cask_が無ければ何も出さず_あとで読めなくなったら確かめられなかったにする() {
        // Homebrew が無い。
        let bundle = PathBuf::from(APP_BUNDLE);
        let updater = Updater::start_with(bundle, "0.1.0", None, None, None, None);
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        // tap を足していない・tap に cask がまだ無い（どちらも brew info が失敗する）。
        let updater = start(Arc::new(|_| Err("unavailable".to_owned())));
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        // cask はあるが、zip を直接入れた（brew では入れていない）。
        let updater = start(Arc::new(|_| {
            Ok(
                serde_json::json!({"casks": [{"full_token": CASK, "version": "0.2.0", "installed": null}]})
                    .to_string(),
            )
        }));
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        // brew で入れたあとで、オフラインになった。
        let updater = start(Arc::new(|args: &[&str]| {
            if args[0] == "update" {
                Err("offline".to_owned())
            } else {
                Ok(info("0.1.0", "0.1.0"))
            }
        }));
        assert_eq!(wait_for(&updater, |s| *s == Status::Failed), Status::Failed);
        assert!(!updater.upgrade_after_exit(true));
    }

    fn wait_for(updater: &Updater, want: impl Fn(&Status) -> bool) -> Status {
        for _ in crate::test_wait::tries() {
            let status = updater.status();
            if want(&status) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        updater.status()
    }

    #[test]
    fn 開き直すのは_app_の中なら_app_そうでなければ実行ファイル() {
        assert_eq!(
            relaunch_target(Path::new(
                "/Applications/tanacode-ex.app/Contents/MacOS/tanacode-ex"
            )),
            (PathBuf::from("/Applications/tanacode-ex.app"), true)
        );
        assert_eq!(
            relaunch_target(Path::new("/work/target/debug/tanacode-ex")),
            (PathBuf::from("/work/target/debug/tanacode-ex"), false)
        );
    }

    #[test]
    fn バージョンを比べる() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("v1.0.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.1.1"));
        assert!(newer("0.2", "0.1.5"));
    }

    #[test]
    fn caskの返事を読む() {
        assert_eq!(
            parse_cask_info(&info("0.2.0", "0.1.0")),
            Some(CaskInfo {
                version: "0.2.0".into(),
                installed: Some("0.1.0".into())
            })
        );
        // ほかの tap の同じ名前の cask は読まない
        assert_eq!(
            parse_cask_info(
                r#"{"casks":[{"token":"tanacode-ex","full_token":"tanacode-ex","tap":"homebrew/cask","version":"9.9.9"}]}"#
            ),
            None
        );
        assert_eq!(parse_cask_info("not json"), None);
    }

    #[test]
    fn homebrew_で入れていなければ何もしない() {
        let run: BrewRunner = Arc::new(|_| Ok(info("0.2.0", "0.1.0")));
        // 別の場所で動いている（ソースからのビルド）
        let updater = Updater::start_with(
            PathBuf::from("/Users/me/tanacode-ex/target/release/tanacode-ex.app"),
            "0.1.0",
            None,
            Some(PathBuf::from("/opt/homebrew/bin/brew")),
            Some(run.clone()),
            None,
        );
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        // 入っている cask のバージョンが違う（brew で入れたあとに上書きした）
        let updater = Updater::start_with(
            PathBuf::from(APP_BUNDLE),
            "0.1.5",
            None,
            Some(PathBuf::from("/opt/homebrew/bin/brew")),
            Some(run),
            None,
        );
        assert_eq!(
            wait_for(&updater, |s| *s != Status::Detecting),
            Status::Unmanaged
        );
        assert!(!updater.upgrade_after_exit(false));
    }

    #[test]
    fn 新しいバージョンがあればダウンロードして用意する() {
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let latest = Arc::new(Mutex::new("0.1.0".to_owned()));
        let run: BrewRunner = {
            let calls = calls.clone();
            let latest = latest.clone();
            Arc::new(move |args: &[&str]| {
                calls.lock().unwrap().push(args.join(" "));
                Ok(if args[0] == "info" {
                    info(&latest.lock().unwrap(), "0.1.0")
                } else {
                    String::new()
                })
            })
        };
        let updater = Updater::start_with(
            PathBuf::from(APP_BUNDLE),
            "0.1.0",
            None,
            Some(PathBuf::from("/opt/homebrew/bin/brew")),
            Some(run),
            None,
        );
        assert_eq!(wait_for(&updater, |s| *s == Status::Latest), Status::Latest);
        assert!(!calls.lock().unwrap().iter().any(|c| c.starts_with("fetch")));
        *latest.lock().unwrap() = "0.2.0".to_owned();
        updater.check_now();
        assert_eq!(
            wait_for(&updater, |s| matches!(s, Status::Ready(_))),
            Status::Ready("0.2.0".into())
        );
        assert!(
            calls
                .lock()
                .unwrap()
                .contains(&format!("fetch --cask {CASK}"))
        );
    }

    #[test]
    fn 前回の入れ替えが失敗していれば一度だけ知らせる() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take_failed_upgrade(dir.path()), None);
        std::fs::write(dir.path().join(RESULT_FILE), "0\n").unwrap();
        assert_eq!(take_failed_upgrade(dir.path()), None);
        std::fs::write(dir.path().join(RESULT_FILE), "1\n").unwrap();
        assert_eq!(
            take_failed_upgrade(dir.path()),
            Some(dir.path().join(LOG_FILE))
        );
        assert_eq!(take_failed_upgrade(dir.path()), None);
    }
}
