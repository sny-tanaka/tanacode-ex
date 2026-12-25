//! 確認の 1 段目の判定（判定の表の正本）。どのエージェントも auto で動き、人が決めた許しで通らなかった確認は、まずこの表を通ります。
//!
//! この表で「明らかに安全」とした物（作業フォルダ・追加フォルダの中の書き換え・読むだけのコマンド・自分の worktree の中の
//! ビルドとテスト）は、どのエージェントでも聞かずにすぐ通します（`Route::Safe`。速さと費用のため）。それ以外は、push・消す・
//! 外へ送る・表に無いコマンド・シェルの記号・機微なパス・作業フォルダの外などの危うさの種類（`Risk`）を付けて、2 段目に
//! 回します（`Route::AskMaster`）。2 段目は、チャンネルのメンバー（とその子）ならチャンネルマスターのエージェントで、
//! ほかのエージェントは判定役（`judge`）です。人だけに固定する種類はこの表にはありません（`runtime::human_only` が持ちます）。
//!
//! 作業フォルダの外: 外に書くのはいつも `Risk::Outside(Write, …)` で判定に回します。外を読むのは、ツールの
//! 準備が確かめずに通し、外の機微な場所とネットワークの場所だけを `PermissionDetail::ReadOutside` として判定に回します
//! （どこが機微かは `outside_read_place` が正本で、ツールの準備とこの表が同じ関数を使う）。中か外かは `place` が決めます。
//!
//! 判定は `PermissionDetail` と、ツールの準備の段階で分かった型の事実（`Facts`）だけから決め、Provider を知りません。
//! コマンドは文字列で届くので、ここで語に分けて `KnownCommand`・`RiskyCommand`（enum）に変えます。字を比べるのは
//! このファイルの中だけで、表（コマンドの語・コマンドごとに許すオプションの一覧 `Spec`・機微なパス）と、それを当てる小さな
//! 読み取り（`split_words`・`points_outside`・`Spec::allows`）に閉じています。ほかの場所は型だけを見ます。
//! 安全の表のコマンドは、許すオプションを一覧で持ち、一覧に無いオプションは安全とみなしません（断る一覧にすると、
//! `rg --hostname-bin` のような知らない抜け道を通してしまうため）。
//! 判定の流れは `docs/architecture.md` の「チャンネルマスターが確認に答える」にあります。

use crate::permission::PermissionDetail;
use std::path::{Component, Path, PathBuf};

/// 確認を誰が答えるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// 明らかに安全。どのエージェントでも、聞かずにすぐ通す。
    Safe(SafeKind),
    /// 2 段目（チャンネルのメンバーならマスターのエージェント）に、中身と危うさの種類を渡して判断させる。
    AskMaster(Risk),
}

/// 明らかに安全な物の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SafeKind {
    /// 作業フォルダ・追加フォルダ（根）の中のファイルの作成・書き換え（根の外へ出る物と機微なパスを除く）。自分の worktree の
    /// 中に限らない（記録の言葉は `card::SafeClass::Edit`）。
    RootEdit,
    /// 読むだけのコマンド（`git status`・`ls` など）。
    ReadOnlyCommand(KnownCommand),
    /// ビルド・テスト・整形・検査（`cargo test`・`make check` など）。リポジトリのコードを動かします。
    CheckCommand(KnownCommand),
}

/// 決まりの表が付ける危うさの種類。マスターに判断の材料として渡します。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Risk {
    /// 書き換えとコマンドのほかの操作（子エージェント・MCP・ターミナル・ブラウザ・PR へのコメントなど）。
    Action(ActionKind),
    /// 確認を出したエージェントに専用の worktree が無いのに、リポジトリのコードを動かすコマンド（ビルド・テスト）を
    /// 動かす（作業フォルダをマスターや人と共有している）。
    NoWorktree,
    /// 書く先が分からない（ファイルのツールの準備が書く先を決められなかった）。
    OutsideWorktree,
    /// 根（作業フォルダ・追加フォルダ）の外を読む・書く（`place` が外と決めた先）。外に書くのはいつも、読むのは
    /// 機微な場所とネットワークの場所だけがここに来ます。どこかは `OutsidePlace`。
    Outside(crate::outside_reads::Access, OutsidePlace),
    /// 作業フォルダの中にあっても危ないパス。
    SensitivePath(SensitivePath),
    /// 明らかに安全とは言えないコマンド。
    Command(CommandRisk),
}

/// 根の外のどこか（判定への文で分ける）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutsidePlace {
    /// ふつうの外の場所。
    Plain,
    /// 外の機微な場所（`~/.ssh`・シェルの設定・`~/.claude` など。どれかは `SensitivePath`）。
    Sensitive(SensitivePath),
    /// ネットワークの場所（`\\host\…`・`smb://…` の形か、この Mac の外のファイルシステム）。
    Network,
}

/// 書き換えとコマンドのほかの操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionKind {
    /// 子エージェントを動かす（別の Provider に料金がかかりうる）。
    Delegate,
    /// ワークフローを動かす（子エージェントを次々に動かす）。
    Workflow,
    /// MCP サーバーを起動する（コマンドの実行に当たる）。
    McpServer,
    /// MCP サーバーのツールを動かす（外のサービスに書き込むこともある）。
    McpTool,
    /// MCP サーバーの resource を読む（外のサービスの中身がモデルに渡る）。
    McpResource,
    /// 人が使うターミナルに打つ。
    Terminal,
    /// GitHub の PR にコメントする（人に見える）。
    PostComment,
    /// 内蔵ブラウザで外のサイトを開く。
    Browser,
    /// 外のページで JavaScript を動かす。
    BrowserScript,
    /// 外のページにこの Mac のファイルを添える。
    BrowserUpload,
    /// 外のページを、入力を捨てて離れる。
    BrowserLeave,
    /// この Mac の外のサイトのページを読む（`web_fetch`）。
    WebFetch,
    /// アプリの設定を変える。
    Setting,
    /// `allowed-tools` などを持つスキルを使う（そのターンの間、確認なしに通すツールが増える）。
    Skill,
    /// 内蔵の一覧どおりの MCP サーバーを足す（一覧に無い物・直す・消すは、マスターに聞かず人に回す。
    /// `McpChange::master_may_answer`）。
    McpSetup,
    /// リポジトリが入れたプラグインの言語サーバーを初めて起こす（プラグインのコマンドを動かす）。
    LanguageServer,
}

/// 明らかに安全とは言えないコマンドの、危うさの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandRisk {
    /// 表で危ないと分かっているコマンド（push・消す・外へ送るなど）。
    Known(RiskyCommand),
    /// `;`・`&&`・`|`・`>`・`$(`・バッククォート・改行・環境変数の前置き・グロブなど、1 つのコマンドとして読めない。
    ShellSyntax,
    /// どちらの表にも無いコマンド。
    Unknown,
    /// 安全の表にあるコマンドでも、許すオプションの一覧に無い使い方（`find -delete`・`rg --pre`・`cargo --config` など）。
    UnsafeOption,
    /// 作業フォルダの外を指す引数（絶対パス・`~`・`..`）。
    OutsidePathArgument,
    /// 裏で動かし続ける。
    Background,
    /// 安全の表にある名前でも、リポジトリから来たプラグインの `bin/` に同じ名前の物がある（手元に無ければ、そちらが動く。
    /// `delegation_facts::from_repository_bin` が見る）。
    RepositoryProgram,
    /// 読むだけの git のコマンドでも、作業フォルダの直下に git のディレクトリ（`.git`）が無い。git は作業フォルダの中の
    /// ファイルを設定として読むことがあり、設定に書かれたコマンドが動く（`Facts::git_dir`）。
    NoGitDir,
}

/// 表で危ないと分かっているコマンド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RiskyCommand {
    /// `git push`（外へ送る。取り消しにくい）。
    GitPush,
    /// `git commit`（手元の履歴に残す）。
    GitCommit,
    /// git の履歴・ブランチ・作業中の変更・設定を変えるか捨てる（`reset`・`clean`・`branch`・`checkout`・`stash` など）。
    GitRewrite,
    /// ファイルを消す（`rm`・`rmdir`・`trash`・`unlink`）。
    Remove,
    /// 外とやり取りする（`curl`・`wget`・`ssh`・`scp`・`rsync`・`nc`・`gh`）。
    Network,
    /// パッケージを公開する（`npm publish`・`cargo publish`）。
    Publish,
    /// パッケージを取ってきて入れる・動かす（`npm install`・`cargo install`・`npx` など）。
    Install,
    /// 権限を上げる（`sudo` など）。
    Privilege,
    /// worktree を消す（`git worktree remove`）。誰の worktree か。
    RemoveWorktree(Whose),
    /// ブランチを消す（`git branch -d`・`-D`・`--delete`）。誰のブランチか。
    DeleteBranch(Whose),
    /// worktree の置き場（`.tanacode/worktrees/`）のフォルダを消す（`rm`・`rmdir`・`trash`・`unlink`）。誰の worktree か。
    RemoveWorktreeFolder(Whose),
}

/// 消す worktree・ブランチが誰のものか（確認を出したエージェント自身の物か）。どれもすぐ通さず、マスターに見せる説明を分ける。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whose {
    /// 確認を出したエージェント自身の worktree・ブランチ（今その中で働いている）。
    Own,
    /// ほかのエージェントの物か、エージェントが作ったのでない物（置き場ごと消すものも含む）。
    Other,
    /// 何を消すのか読めない（引数が無いなど）。
    Unknown,
}

/// worktree の中にあっても危ないパス。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SensitivePath {
    /// git の動きを変える物（`.git/` の下・フック・サブモジュール・属性）。
    GitDir,
    /// 秘密が入りうる物（`.env*`・鍵・資格情報）。
    Secrets,
    /// エージェントやエディタの設定と指示（コマンドの起動や、ほかのエージェントの振る舞いにつながる）。
    AgentConfig,
    /// CI の設定（push すると外で動く）。
    CiConfig,
    /// ビルドの定義（すぐ通すビルドやテストが動かす中身を変えられる）。
    BuildDefinition,
    /// ホームフォルダの直下のシェルの設定（`.zshrc`・`.bashrc` など。次に開くシェルで何でも動かせる）。
    ShellConfig,
    /// ホームフォルダの直下の git の設定（`.gitconfig`。どのリポジトリの git の動きも変えられる）。
    GitConfig,
    /// `~/Library/LaunchAgents` の下（ログインのたびに動く物を足せる）。
    LaunchAgents,
    /// `~/.local/bin` の下（PATH に入ることが多く、入れたコマンドがほかのコマンドの代わりに動く）。
    UserBin,
    /// シェルなどの打った履歴（`~/.zsh_history`・`~/.bash_history` など。打ったトークンや合言葉が残りうる）。
    ShellHistory,
    /// `~/Library/Keychains` の下（キーチェーン。合言葉や鍵が入っている）。
    Keychains,
    /// ブラウザのプロファイル（Chrome・Firefox・Safari・Cookie など。ログインの Cookie や保存した合言葉が入っている）。
    BrowserData,
    /// 根がホームフォルダそのものか、その上（ホームの直下には設定のファイルが多い）。ホームフォルダが分からないときも、
    /// ホームかもしれないので、これにする。
    HomeRoot,
}

/// 安全の表にあるコマンド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KnownCommand {
    GitStatus,
    GitDiff,
    GitLog,
    GitShow,
    Ls,
    Cat,
    Head,
    Tail,
    Wc,
    /// 行を番号で選んで出すだけの `sed -n '1,200p'`。
    SedPrint,
    Nl,
    Pwd,
    Rg,
    Grep,
    Find,
    CargoBuild,
    CargoCheck,
    CargoTest,
    CargoClippy,
    CargoFmt,
    MakeCheck,
    MakeTest,
    NpmTest,
    NpmRunBuild,
    NpmRunLint,
    NpmRunTest,
}

/// 安全の表のコマンドの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandClass {
    ReadOnly,
    Check,
}

/// 判定に使う、ツールの準備の段階で分かった型の事実。分からない物は `None` や偽にし、安全とはみなしません。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// 確認を出したエージェント自身の、専用の worktree（無ければ `None`）。worktree・ブランチを消すコマンドが、
    /// 自身の物か・ほかの物かを見分けるのにも使う。「worktree があるか」と「その名前」を 1 つの欄で持ち、食い違う組を作れないようにする。
    pub worktree: Option<OwnWorktree>,
    /// ファイルのツールなら、読む・書く先（根の中か外か。`place` が決めた物）。
    pub file: Option<FileTarget>,
    /// コマンドなら、引数のパスをシンボリックリンクまで解いて、作業フォルダの外を指すものがあるか。
    /// 分からない（`None`）ときは、安全なコマンドでも安全とみなさない。
    pub args: Option<ArgPaths>,
    /// 作業フォルダの直下に、git が必ず先に読むディレクトリ（`.git`）があるか（`delegation_facts::has_git_dir`）。
    /// 無いか分からなければ偽で、git のコマンドを安全とみなさない。
    pub git_dir: bool,
    /// ホームフォルダ（シンボリックリンクを解いたもの）。ホームの下の機微な場所（`~/.ssh`・シェルの設定など）を、
    /// 根がどこでも見分けるのに使う。分からない（`None`）ときは、ファイルの書き換えを安全とみなさない。
    pub home: Option<PathBuf>,
}

/// エージェント専用の worktree（`delegation_facts::agent_worktree` が確かめた物だけを作る）。
/// worktree の場所は `{root}/.tanacode/worktrees/{name}`、ブランチ名は `worktree::branch_name(name)`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnWorktree {
    /// worktree のフォルダ名。
    pub name: String,
    /// 本体のリポジトリの最上位（シンボリックリンクを解いたもの）。
    pub root: PathBuf,
}

impl OwnWorktree {
    /// worktree のフォルダ（エージェントの作業フォルダ。相対パスはここから見る）。
    fn path(&self) -> PathBuf {
        self.root
            .join(crate::worktree::WORKTREES_DIR)
            .join(&self.name)
    }
}

/// コマンドの引数のパスが、作業フォルダの中に収まるか（`delegation_facts` がファイルシステムを見て作る）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgPaths {
    /// どの引数も、作業フォルダの中を指すか、パスとして当たる物が無い。
    Inside,
    /// シンボリックリンクを解くと、作業フォルダの外を指す引数がある。
    Outside,
}

/// コマンドを語に分けます（引用符を解いたもの）。シェルの記号や環境変数の前置きがあって 1 つのコマンドとして
/// 読めなければ `None`。引数のパスを確かめる側（`delegation_facts`）が使います。
pub(crate) fn command_words(command: &str) -> Option<Vec<String>> {
    split_words(command)
        .ok()
        .filter(|words| !words.first().is_some_and(|word| word.contains('=')))
}

/// ファイルのツールの読む・書く先（`place::existing`・`place::for_write` が決める。ほかで決め直さない）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileTarget {
    /// 根（作業フォルダか追加フォルダ）の中。
    Root(FileFacts),
    /// 根の外。
    Outside(OutsideFacts),
}

/// 根の外の先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutsideFacts {
    /// 指した先（シンボリックリンクを解いた絶対パス。ネットワークの形なら、モデルが書いたまま）。
    pub path: PathBuf,
    /// ネットワークの場所か。
    pub network: bool,
}

/// 根の中の先。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileFacts {
    pub root: FileRoot,
    /// 根そのもの（シンボリックリンクを解いた絶対パス）。根が `~/.ssh` などの機微な場所でないかを見るのに使う。
    pub root_dir: PathBuf,
    /// 根からの相対パス（`Roots` がシンボリックリンクまで解いたもの）。
    pub relative: PathBuf,
}

/// 書く先の根。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileRoot {
    /// エージェントの作業フォルダ（メンバーなら worktree）。
    Workspace,
    /// 利用者が足した追加フォルダ。
    Added,
}

/// 確認を誰が答えるかを決めます。
pub(crate) fn classify(detail: &PermissionDetail, facts: &Facts) -> Route {
    let ask = |action| Route::AskMaster(Risk::Action(action));
    // ワイルドカードを使わない。種類が増えたら、ここに判定を書くまでビルドが通らない。
    match detail {
        PermissionDetail::Write { .. } | PermissionDetail::Edit { .. } => classify_file(facts),
        // 外を読む確認は、機微な場所かネットワークの場所のときだけ出る（ふつうの外は、ツールの準備が確認なしに通す）。
        // どこかは、ツールの準備と同じ関数（`outside_read_place`）で決め直す（事実が無ければ、ふつうの外として判定に回す）。
        PermissionDetail::ReadOutside { tool, .. } => {
            let place = match &facts.file {
                Some(FileTarget::Outside(outside)) => {
                    outside_read_place(outside, facts.home.as_deref(), tool.walks())
                }
                Some(FileTarget::Root(_)) | None => None,
            };
            Route::AskMaster(Risk::Outside(
                crate::outside_reads::Access::Read,
                place.unwrap_or(OutsidePlace::Plain),
            ))
        }
        PermissionDetail::Command {
            command,
            background,
            ..
        } => {
            if *background {
                return Route::AskMaster(Risk::Command(CommandRisk::Background));
            }
            match classify_command(command, facts.worktree.as_ref()) {
                // 字の上では安全でも、引数のパスを解くと外を指す（か、確かめられていない）なら安全とみなさない。
                Route::Safe(_) if facts.args != Some(ArgPaths::Inside) => {
                    Route::AskMaster(Risk::Command(CommandRisk::OutsidePathArgument))
                }
                // ビルド・テストはリポジトリのコードを動かすので、自分の worktree の中だけ通す（作業フォルダをマスターや
                // 人と共有しているなら、2 段目に回す）。読むだけのコマンドは worktree の有無を問わない。
                Route::Safe(SafeKind::CheckCommand(_)) if facts.worktree.is_none() => {
                    Route::AskMaster(Risk::NoWorktree)
                }
                // つないだコマンドは、どれか 1 つでも git なら当てる。
                Route::Safe(_) if !facts.git_dir && runs_git(command) => {
                    Route::AskMaster(Risk::Command(CommandRisk::NoGitDir))
                }
                route => route,
            }
        }
        PermissionDetail::Delegate { .. } => ask(ActionKind::Delegate),
        PermissionDetail::Workflow { .. } => ask(ActionKind::Workflow),
        PermissionDetail::McpServer { .. } => ask(ActionKind::McpServer),
        PermissionDetail::McpTool { .. } => ask(ActionKind::McpTool),
        PermissionDetail::McpResource { .. } => ask(ActionKind::McpResource),
        PermissionDetail::Terminal { .. } => ask(ActionKind::Terminal),
        PermissionDetail::PostComment { .. } => ask(ActionKind::PostComment),
        PermissionDetail::Browser { .. } => ask(ActionKind::Browser),
        PermissionDetail::BrowserScript { .. } => ask(ActionKind::BrowserScript),
        PermissionDetail::BrowserUpload { .. } => ask(ActionKind::BrowserUpload),
        PermissionDetail::BrowserLeave { .. } => ask(ActionKind::BrowserLeave),
        PermissionDetail::WebFetch { .. } => ask(ActionKind::WebFetch),
        PermissionDetail::Setting { .. } => ask(ActionKind::Setting),
        PermissionDetail::Skill { .. } => ask(ActionKind::Skill),
        PermissionDetail::McpSetup { .. } => ask(ActionKind::McpSetup),
        PermissionDetail::LanguageServer { .. } => ask(ActionKind::LanguageServer),
    }
}

/// コマンドの名前が、リポジトリから来たプラグインの `bin/` にもある（`repository_program`。
/// `delegation_facts::from_repository_bin`）なら、表で通した物も通さず判定に回します（手元に無い名前なら、そのプラグインの
/// 物が動くので）。
pub(crate) fn unless_repository_program(route: Route, repository_program: bool) -> Route {
    match route {
        Route::Safe(_) if repository_program => {
            Route::AskMaster(Risk::Command(CommandRisk::RepositoryProgram))
        }
        route => route,
    }
}

/// ファイルの書き換え。作業フォルダか追加フォルダ（`FileRoot` のどちらでも）の中で、根の外へ出ず、機微なパスでなければ
/// 安全（自分の worktree の中に限らない。Claude Code の auto の「作業フォルダの中の編集は通す」と同じ）。
///
/// 根の外に書くのは、いつも判定に回す（外は利用者が見ていない所なので。人の「常に許可」や
/// 「このセッションでは聞かない」でも通さない。`PermissionEngine::decide` も外の書き換えを通さない）。
fn classify_file(facts: &Facts) -> Route {
    let file = match &facts.file {
        Some(FileTarget::Root(file)) => file,
        Some(FileTarget::Outside(outside)) => {
            return Route::AskMaster(Risk::Outside(
                crate::outside_reads::Access::Write,
                outside_write_place(outside, facts.home.as_deref()),
            ));
        }
        None => return Route::AskMaster(Risk::OutsideWorktree),
    };
    if leaves_root(&file.relative) {
        return Route::AskMaster(Risk::OutsideWorktree);
    }
    match sensitive_target(file, facts.home.as_deref(), facts.git_dir) {
        Some(kind) => Route::AskMaster(Risk::SensitivePath(kind)),
        None => Route::Safe(SafeKind::RootEdit),
    }
}

/// 書く先が機微な場所か。根からの相対パスだけでなく、根そのもの（絶対パス）とホームフォルダからの位置も見る
/// （根が `~/.ssh` やホームフォルダそのものなら、根からの相対パスはふつうの名前に見えるため）。
fn sensitive_target(file: &FileFacts, home: Option<&Path>, git_dir: bool) -> Option<SensitivePath> {
    if let Some(kind) = sensitive_path(&file.relative) {
        return Some(kind);
    }
    if let Some(kind) = sensitive_ancestor(&file.root_dir) {
        return Some(kind);
    }
    let Some(home) = home else {
        return Some(SensitivePath::HomeRoot);
    };
    let target = file.root_dir.join(&file.relative);
    if let Some(kind) = target.strip_prefix(home).ok().and_then(sensitive_in_home) {
        return Some(kind);
    }
    // 根に git のディレクトリがあれば git はそちらを先に読むので、同じ名前でもふつうのファイル。
    if !git_dir && git_layout_at_root(&file.relative) {
        return Some(SensitivePath::GitDir);
    }
    // 根がホームフォルダそのものか、その上（`/Users` や `/`）なら、ホームの直下のドットファイルにも書けてしまう。
    home.starts_with(&file.root_dir)
        .then_some(SensitivePath::HomeRoot)
}

/// 根の外に書く先が、どんな場所か（判定への文に「外の機微な場所」などと書く）。表は中の書き換えと同じ物で、
/// ホームフォルダからの位置（`sensitive_in_home`）と、パスの名前（`sensitive_path`）を見る。ホームフォルダが
/// 分からなければ、ホームの直下かもしれないので `HomeRoot`。
fn outside_write_place(outside: &OutsideFacts, home: Option<&Path>) -> OutsidePlace {
    if outside.network {
        return OutsidePlace::Network;
    }
    let Some(home) = home else {
        return OutsidePlace::Sensitive(SensitivePath::HomeRoot);
    };
    let kind = outside
        .path
        .strip_prefix(home)
        .ok()
        .and_then(sensitive_in_home)
        .or_else(|| sensitive_path(&outside.path));
    kind.map_or(OutsidePlace::Plain, OutsidePlace::Sensitive)
}

/// 根の外を読む・探すとき、確かめが要る場所か（要らなければ `None` で、聞かずに読む。Claude Code の auto と同じ）。
/// 要るのは、ネットワークの場所と、外の機微な場所（ホームフォルダの下の表 `sensitive_in_home` に当たる物と、
/// どこにあっても秘密が入りうる物 `SensitivePath::Secrets`）。ビルドの定義・CI の設定・ほかのリポジトリの
/// `.git` などは、書くと危ないが読むのは危なくないので、外でも聞かずに読む。
/// `walks`（下をたどって探す `find`・`search`）なら、ホームフォルダそのものかその上も確かめる（ホームの下の機微な
/// 場所までまとめて読むことになるため）。ホームフォルダが分からなければ、いつも確かめる（`HomeRoot`）。
/// ツールの準備（`tools`）と 1 段目の表（`classify`）の両方がこれを使う（正本はここだけ）。
pub(crate) fn outside_read_place(
    outside: &OutsideFacts,
    home: Option<&Path>,
    walks: bool,
) -> Option<OutsidePlace> {
    if outside.network {
        return Some(OutsidePlace::Network);
    }
    let Some(home) = home else {
        return Some(OutsidePlace::Sensitive(SensitivePath::HomeRoot));
    };
    if walks && home.starts_with(&outside.path) {
        return Some(OutsidePlace::Sensitive(SensitivePath::HomeRoot));
    }
    outside_read_guard(&outside.path, home).map(OutsidePlace::Sensitive)
}

/// 根の外のファイル `path` を読むのに確かめが要る、機微な場所の種類（[`outside_read_place`] の表の部分）。外を
/// 探すツールが、たどる途中の機微なファイルを飛ばすのにも使う。
pub(crate) fn outside_read_guard(path: &Path, home: &Path) -> Option<SensitivePath> {
    if let Some(kind) = path.strip_prefix(home).ok().and_then(sensitive_in_home) {
        return Some(kind);
    }
    sensitive_path(path).filter(|kind| *kind == SensitivePath::Secrets)
}

/// git の動きを変える物を置くフォルダ。
const GIT_FOLDERS: [&str; 4] = [".git", ".husky", ".githooks", ".git-hooks"];
/// 根の直下にあると、git がその根を git のディレクトリとして読む材料になるファイル（小文字）。
const GIT_LAYOUT_FILES: [&str; 3] = ["head", "config", "commondir"];
/// 同じく、根の直下のフォルダ（小文字）。
const GIT_LAYOUT_FOLDERS: [&str; 3] = ["objects", "refs", "hooks"];
/// git が手元の操作の途中で動かすフックの名前。`core.hooksPath` で場所を変えられるので、どのフォルダでも見る。
const GIT_HOOK_NAMES: [&str; 17] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "post-rewrite",
    "pre-auto-gc",
    "post-index-change",
    "fsmonitor-watchman",
    "reference-transaction",
];
/// フックで動かす物を書く設定の、ファイルの名前（小文字。先頭の点は外して比べる）。名前は各ツールの文書による
/// （pre-commit・prek・Overcommit・lint-staged・Husky）。
const HOOK_CONFIG_FILES: [&str; 7] = [
    "pre-commit-config.yaml",
    "pre-commit-config.yml",
    "prek.toml",
    "overcommit.yml",
    "local-overcommit.yml",
    "lintstagedrc",
    "huskyrc",
];
/// 同じく、拡張子を外した名前（lefthook・lint-staged・simple-git-hooks・Husky。拡張子は yml・toml・json・js など、
/// ツールごとにいくつもある）。
const HOOK_CONFIG_STEMS: [&str; 7] = [
    "lefthook",
    "lefthook-local",
    "lintstagedrc",
    "lint-staged.config",
    "simple-git-hooks",
    "huskyrc",
    "husky.config",
];
/// 秘密を置くフォルダ。
const SECRET_FOLDERS: [&str; 5] = [".ssh", ".aws", ".gnupg", ".docker", ".kube"];
/// エージェントやエディタの設定のフォルダ。
const AGENT_FOLDERS: [&str; 8] = [
    ".tanacode",
    ".claude",
    ".codex",
    ".gemini",
    ".cursor",
    ".vscode",
    ".idea",
    ".zed",
];
/// ホームフォルダの直下のシェルの設定のファイル（小文字）。
const SHELL_CONFIG_FILES: [&str; 9] = [
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".profile",
    ".bash_logout",
];
/// ホームフォルダの直下の git の設定のファイル（小文字）。
const GIT_CONFIG_FILE: &str = ".gitconfig";
/// ホームフォルダからの、ログインのたびに動く物の置き場（小文字）。
const LAUNCH_AGENTS_DIR: [&str; 2] = ["library", "launchagents"];
/// ホームフォルダからの、自分のコマンドの置き場（PATH に入ることが多い。小文字）。
const LOCAL_BIN_DIR: [&str; 2] = [".local", "bin"];
/// ホームフォルダの直下の、アプリの設定の置き場（XDG。小文字）。
const CONFIG_DIR: &str = ".config";
/// `~/.config` の下の git の設定（小文字）。
const CONFIG_GIT_APPS: [&str; 1] = ["git"];
/// `~/.config` の下のシェルの設定（小文字）。
const CONFIG_SHELL_APPS: [&str; 4] = ["fish", "zsh", "bash", "nushell"];
/// `~/.config` の下の、認証や鍵を持つ道具の設定（小文字）。
const CONFIG_SECRET_APPS: [&str; 6] = ["gh", "gcloud", "op", "hub", "glab-cli", "doctl"];
/// どのフォルダにあっても秘密が入りうるファイルの名前（小文字）。正本はここだけで、ホームの直下の資格情報
/// （`~/.netrc`・`~/.git-credentials` など）も `sensitive_path` がこの表で見る。
const SECRET_FILE_NAMES: [&str; 10] = [
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".pypirc",
    "id_rsa",
    "id_ecdsa",
    "id_ed25519",
    "id_dsa",
    "credentials",
    "credentials.json",
];
/// ホームフォルダからの、資格情報のファイル（小文字。`~/.cargo` のほかのファイルは `sensitive_path` の表のまま）。
const HOME_SECRET_PATHS: [&[&str]; 2] =
    [&[".cargo", "credentials"], &[".cargo", "credentials.toml"]];
/// ホームフォルダの直下の、打った履歴のファイルの名前の終わり（`.zsh_history`・`.bash_history` など。小文字）。
const HISTORY_SUFFIX: &str = "_history";
/// ホームフォルダの直下の、名前が `_history` で終わらない履歴のファイル（小文字）。
const HISTORY_FILES: [&str; 2] = [".zhistory", ".histfile"];
/// ホームフォルダからの、打った履歴の置き場（小文字）。
const HISTORY_PATHS: [&[&str]; 6] = [
    &[".zsh_sessions"],
    &[".bash_sessions"],
    &[".local", "share", "fish", "fish_history"],
    &[".local", "share", "atuin"],
    &["library", "application support", "nushell", "history.txt"],
    &[".config", "nushell", "history.txt"],
];
/// ホームフォルダからの、キーチェーンの置き場（小文字）。
const KEYCHAINS_DIR: [&str; 2] = ["library", "keychains"];
/// ホームフォルダからの、ブラウザのプロファイルと Cookie の置き場（小文字）。
/// Brave の置き場は `~/Library/Application Support/BraveSoftware/Brave-Browser`（Linux は
/// `~/.config/BraveSoftware`）なので、`BraveSoftware` ごと当てる。
const BROWSER_PATHS: [&[&str]; 19] = [
    &["library", "application support", "google", "chrome"],
    &["library", "application support", "google", "chrome beta"],
    &["library", "application support", "google", "chrome canary"],
    &["library", "application support", "chromium"],
    &["library", "application support", "firefox"],
    &["library", "application support", "bravesoftware"],
    &["library", "application support", "microsoft edge"],
    &["library", "application support", "arc"],
    &["library", "application support", "vivaldi"],
    &["library", "application support", "com.operasoftware.opera"],
    &["library", "safari"],
    &["library", "cookies"],
    &["library", "containers", "com.apple.safari"],
    &[".mozilla"],
    &[".config", "google-chrome"],
    &[".config", "chromium"],
    &[".config", "bravesoftware"],
    &[".config", "vivaldi"],
    &[".config", "opera"],
];

/// パスの名前の部分を、小文字にして並べます（macOS のファイルシステムは大文字と小文字を区別しないことが多い）。
fn lowercase_parts(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

/// 根そのもの（絶対パス）が、秘密や git の中身のフォルダの中か。エージェントの設定のフォルダ（`.claude` など）は
/// ここでは見ない（`{リポジトリ}/.tanacode/worktrees/{名前}` や `.claude/worktrees/{名前}` の worktree が根になるため）。
/// ホームの下の設定のフォルダは `sensitive_in_home` が見る。
fn sensitive_ancestor(root_dir: &Path) -> Option<SensitivePath> {
    let parts = lowercase_parts(root_dir);
    let has = |names: &[&str]| parts.iter().any(|part| names.contains(&part.as_str()));
    if has(&GIT_FOLDERS) {
        return Some(SensitivePath::GitDir);
    }
    if has(&SECRET_FOLDERS) {
        return Some(SensitivePath::Secrets);
    }
    None
}

/// ホームフォルダからの位置（`in_home`）で見た、機微な場所の表。
fn sensitive_in_home(in_home: &Path) -> Option<SensitivePath> {
    let parts = lowercase_parts(in_home);
    let first = parts.first()?.as_str();
    if parts.len() == 1 {
        if SHELL_CONFIG_FILES.contains(&first) {
            return Some(SensitivePath::ShellConfig);
        }
        if first == GIT_CONFIG_FILE {
            return Some(SensitivePath::GitConfig);
        }
        if first.ends_with(HISTORY_SUFFIX) || HISTORY_FILES.contains(&first) {
            return Some(SensitivePath::ShellHistory);
        }
    }
    let under = |known: &[&str]| {
        parts.len() >= known.len() && parts.iter().zip(known).all(|(part, name)| part == name)
    };
    if HOME_SECRET_PATHS.iter().any(|known| under(known)) {
        return Some(SensitivePath::Secrets);
    }
    if HISTORY_PATHS.iter().any(|known| under(known)) {
        return Some(SensitivePath::ShellHistory);
    }
    if under(&KEYCHAINS_DIR) {
        return Some(SensitivePath::Keychains);
    }
    if BROWSER_PATHS.iter().any(|known| under(known)) {
        return Some(SensitivePath::BrowserData);
    }
    if SECRET_FOLDERS.contains(&first) {
        return Some(SensitivePath::Secrets);
    }
    if AGENT_FOLDERS.contains(&first) {
        return Some(SensitivePath::AgentConfig);
    }
    if parts.starts_with(&LAUNCH_AGENTS_DIR.map(str::to_owned)) {
        return Some(SensitivePath::LaunchAgents);
    }
    if parts.starts_with(&LOCAL_BIN_DIR.map(str::to_owned)) {
        return Some(SensitivePath::UserBin);
    }
    // `~/.config/{名前}` の下の、シェル・git・認証の設定。
    if first == CONFIG_DIR
        && let Some(app) = parts.get(1).map(String::as_str)
    {
        if CONFIG_GIT_APPS.contains(&app) {
            return Some(SensitivePath::GitConfig);
        }
        if CONFIG_SHELL_APPS.contains(&app) {
            return Some(SensitivePath::ShellConfig);
        }
        if CONFIG_SECRET_APPS.contains(&app) {
            return Some(SensitivePath::Secrets);
        }
    }
    None
}

/// 根からの相対パスが、根の直下の、git のディレクトリを形作る物（`HEAD`・`config`・`objects/` など）か。
fn git_layout_at_root(relative: &Path) -> bool {
    let parts = lowercase_parts(relative);
    let Some(first) = parts.first().map(String::as_str) else {
        return false;
    };
    GIT_LAYOUT_FOLDERS.contains(&first) || (parts.len() == 1 && GIT_LAYOUT_FILES.contains(&first))
}

/// 根の外を指しうるパスか（絶対パス・`..` を含む・名前が 1 つも無い）。
fn leaves_root(path: &Path) -> bool {
    !path
        .components()
        .any(|part| matches!(part, Component::Normal(_)))
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
}

/// worktree の中でも危ないパスの表。macOS のファイルシステムは大文字と小文字を区別しないことが多いので、小文字にして比べる。
fn sensitive_path(relative: &Path) -> Option<SensitivePath> {
    let parts = lowercase_parts(relative);
    let name = parts.last()?.as_str();
    let folders = &parts[..parts.len() - 1];
    let in_folder = |names: &[&str]| {
        folders
            .iter()
            .any(|folder| names.contains(&folder.as_str()))
    };
    let extension = Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned());
    let has_extension = |extensions: &[&str]| {
        extension
            .as_deref()
            .is_some_and(|extension| extensions.contains(&extension))
    };

    // 順は重い物から。同じパスが 2 つに当たるときは前の物を理由にする。
    if in_folder(&GIT_FOLDERS)
        || GIT_FOLDERS.contains(&name)
        || GIT_HOOK_NAMES.contains(&name)
        || matches!(name, ".gitmodules" | ".gitattributes")
    {
        return Some(SensitivePath::GitDir);
    }
    let plain = name.trim_start_matches('.');
    if HOOK_CONFIG_FILES.contains(&plain)
        || plain
            .rsplit_once('.')
            .is_some_and(|(stem, _)| HOOK_CONFIG_STEMS.contains(&stem))
    {
        return Some(SensitivePath::GitDir);
    }
    // リポジトリの設定が `include.path` で作業フォルダの中の物を読むことがある（`.gitconfig.local` なども）。
    if name.starts_with(GIT_CONFIG_FILE) {
        return Some(SensitivePath::GitConfig);
    }
    if name.starts_with(".env")
        || SECRET_FILE_NAMES.contains(&name)
        || has_extension(&["pem", "key", "p12", "pfx", "keystore", "jks"])
        || in_folder(&SECRET_FOLDERS)
    {
        return Some(SensitivePath::Secrets);
    }
    // tanacode-ex 自身が読む設定（MCP サーバー・人格・コマンド）。置き場所の正本は各モジュールの定数で、
    // 置き場所が変わってもここが追いつく。`.tanacode/` の下（worktree の置き場所も含む）はまとめて止める。
    let app_config = crate::mcp::CONFIG_FILES
        .iter()
        .chain(crate::persona::DIRS.iter())
        .chain(crate::commands::PROJECT_DIRS.iter())
        .any(|known| {
            let known: Vec<String> = known.split('/').map(str::to_lowercase).collect();
            parts.starts_with(&known)
        });
    if app_config
        || in_folder(&AGENT_FOLDERS)
        || AGENT_FOLDERS.contains(&name)
        || matches!(
            name,
            ".mcp.json" | "claude.md" | "claude.local.md" | "agents.md" | "gemini.md"
        )
    {
        return Some(SensitivePath::AgentConfig);
    }
    if in_folder(&[".github", ".gitlab", ".circleci", ".buildkite"])
        || matches!(
            name,
            ".github"
                | ".gitlab-ci.yml"
                | ".circleci"
                | ".travis.yml"
                | "azure-pipelines.yml"
                | "jenkinsfile"
                | "bitbucket-pipelines.yml"
        )
    {
        return Some(SensitivePath::CiConfig);
    }
    if in_folder(&[".cargo"])
        || matches!(
            name,
            ".cargo"
                | "cargo.toml"
                | "cargo.lock"
                | "build.rs"
                | "rust-toolchain"
                | "rust-toolchain.toml"
                | "makefile"
                | "gnumakefile"
                | "package.json"
                | "package.yaml"
                | "pyproject.toml"
                | "package-lock.json"
                | "npm-shrinkwrap.json"
                | "yarn.lock"
                | "pnpm-lock.yaml"
                | ".yarnrc"
                | ".yarnrc.yml"
        )
        || has_extension(&["mk"])
    {
        return Some(SensitivePath::BuildDefinition);
    }
    None
}

/// 安全の表（先頭の語の並び）。語を比べるのは、コマンドの表と `sensitive_path` の中だけ。
const COMMANDS: &[(&[&str], KnownCommand)] = &[
    (&["git", "status"], KnownCommand::GitStatus),
    (&["git", "diff"], KnownCommand::GitDiff),
    (&["git", "log"], KnownCommand::GitLog),
    (&["git", "show"], KnownCommand::GitShow),
    (&["ls"], KnownCommand::Ls),
    (&["cat"], KnownCommand::Cat),
    (&["head"], KnownCommand::Head),
    (&["tail"], KnownCommand::Tail),
    (&["wc"], KnownCommand::Wc),
    (&["sed", "-n"], KnownCommand::SedPrint),
    (&["nl"], KnownCommand::Nl),
    (&["pwd"], KnownCommand::Pwd),
    (&["rg"], KnownCommand::Rg),
    (&["grep"], KnownCommand::Grep),
    (&["find"], KnownCommand::Find),
    (&["cargo", "build"], KnownCommand::CargoBuild),
    (&["cargo", "check"], KnownCommand::CargoCheck),
    (&["cargo", "test"], KnownCommand::CargoTest),
    (&["cargo", "clippy"], KnownCommand::CargoClippy),
    (&["cargo", "fmt"], KnownCommand::CargoFmt),
    (&["make", "check"], KnownCommand::MakeCheck),
    (&["make", "test"], KnownCommand::MakeTest),
    (&["npm", "test"], KnownCommand::NpmTest),
    (&["npm", "run", "build"], KnownCommand::NpmRunBuild),
    (&["npm", "run", "lint"], KnownCommand::NpmRunLint),
    (&["npm", "run", "test"], KnownCommand::NpmRunTest),
];

impl KnownCommand {
    fn class(self) -> CommandClass {
        match self {
            Self::GitStatus
            | Self::GitDiff
            | Self::GitLog
            | Self::GitShow
            | Self::Ls
            | Self::Cat
            | Self::Head
            | Self::Tail
            | Self::Wc
            | Self::SedPrint
            | Self::Nl
            | Self::Pwd
            | Self::Rg
            | Self::Grep
            | Self::Find => CommandClass::ReadOnly,
            Self::CargoBuild
            | Self::CargoCheck
            | Self::CargoTest
            | Self::CargoClippy
            | Self::CargoFmt
            | Self::MakeCheck
            | Self::MakeTest
            | Self::NpmTest
            | Self::NpmRunBuild
            | Self::NpmRunLint
            | Self::NpmRunTest => CommandClass::Check,
        }
    }

    /// このコマンドで許すオプションの一覧。
    fn spec(self) -> &'static Spec {
        match self {
            Self::GitStatus => &GIT_STATUS,
            Self::GitDiff => &GIT_DIFF,
            Self::GitLog => &GIT_LOG,
            Self::GitShow => &GIT_SHOW,
            Self::Ls => &LS,
            Self::Cat => &CAT,
            Self::Head => &HEAD,
            Self::Tail => &TAIL,
            Self::Wc => &WC,
            Self::SedPrint => &SED_FILES,
            Self::Nl => &NL,
            Self::Pwd => &NO_ARGS,
            Self::Rg => &RG,
            Self::Grep => &GREP,
            Self::Find => &FIND,
            Self::CargoBuild | Self::CargoCheck => &CARGO_BUILD,
            Self::CargoTest => &CARGO_TEST,
            Self::CargoClippy => &CARGO_CLIPPY,
            Self::CargoFmt => &CARGO_FMT,
            // 変数の上書き（`CC=…`）やファイルの指定で中身を変えられるので、引数は取らない。
            Self::MakeCheck | Self::MakeTest => &NO_ARGS,
            // `--script-shell` などで中身を変えられるので、引数は取らない。
            Self::NpmTest | Self::NpmRunBuild | Self::NpmRunLint | Self::NpmRunTest => &NO_ARGS,
        }
    }

    /// 引数を [`Spec::operands`] で読みます。`sed -n` は、先に式が行の番号で選んで出すだけの物かを見ます（式には、
    /// ファイルに書く `w` やコマンドを動かす `e` も書けるため）。
    fn operands(self, args: &[String]) -> Option<Vec<&str>> {
        match self {
            Self::SedPrint => {
                let (script, files) = args.split_first()?;
                prints_lines(script).then(|| self.spec().operands(files))?
            }
            _ => self.spec().operands(args),
        }
    }
}

/// `sed` の式が、行の番号で選んで出すだけ（`5p`・`1,200p`・`10,$p`）か。
fn prints_lines(script: &str) -> bool {
    let Some(lines) = script.strip_suffix('p') else {
        return false;
    };
    let number =
        |text: &str| text == "$" || (!text.is_empty() && text.chars().all(|c| c.is_ascii_digit()));
    match lines.split_once(',') {
        Some((from, to)) => number(from) && number(to),
        None => number(lines),
    }
}

/// コマンドごとに許すオプションの一覧。ここに無いオプションは安全とみなしません（断る一覧にしない）。
struct Spec {
    /// 値を取らない短いオプションの字（`-la` のように並べてよい）。
    short: &'static str,
    /// 値を取る短いオプションの字（`-n 5`・`-n5`）。
    short_valued: &'static str,
    /// 値を省ける短いオプションの字（`-U`・`-U5`）。値はくっついた形だけで、次の引数を値として読まない。
    short_optional: &'static str,
    /// 値を取らない、語のオプション（`--oneline`・find の `-print`）。`=値` を付けた形は許さない。
    long: &'static [&'static str],
    /// 値を必ず取る、語のオプション（`--max-count 5`・`--max-count=5`・find の `-name x`）。値を省ける物は入れない。
    long_valued: &'static [&'static str],
    /// 値を省ける、語のオプション（`--pretty`・`--pretty=oneline`）。次の引数を値として読まない。
    long_optional: &'static [&'static str],
    /// オプションでない引数（パス・パターン・テストの名前）を取るか。
    positional: bool,
    /// `--` のあとの引数の扱い。
    after_dashes: AfterDashes,
}

/// `--` のあとの引数の扱い。
enum AfterDashes {
    /// `--` を許さない。
    Refuse,
    /// オプションでない引数として読む（`positional` のときだけ許す）。
    Positional,
    /// 別の一覧で読む（`cargo test --` のテストの引数など）。
    Spec(&'static Spec),
}

impl Spec {
    /// 引数をこの一覧で読み、パスかもしれない語（オプションでない引数・`--` のあとの語・オプションの値。値は
    /// くっついた形も含む）を返します。一覧で許さない使い方なら `None`。
    ///
    /// どの値がパスかはオプションごとに違うので、値はすべてパスの候補にします（確かめすぎる側に倒す）。
    /// 次の引数を値として読むときは、その語が `-` で始まれば断る（どのコマンドにも共通）。実物のコマンドが値を省ける
    /// オプションを、一覧が「次の語は値」と読み違えると、次のオプション（`--output=…` など）を見落とすため。
    fn operands<'a>(&self, args: &'a [String]) -> Option<Vec<&'a str>> {
        let mut found = Vec::new();
        let mut rest = args.iter();
        // 次の引数を値として読む。無いか、`-` で始まるなら `None`。
        let take_value = |rest: &mut std::slice::Iter<'a, String>| {
            rest.next()
                .map(String::as_str)
                .filter(|value| !value.starts_with('-'))
        };
        // `--x=値` の形なら、その値。
        let with_eq = |options: &[&str], arg: &'a str| -> Option<&'a str> {
            options.iter().find_map(|option| {
                arg.strip_prefix(option)
                    .and_then(|value| value.strip_prefix('='))
            })
        };
        while let Some(arg) = rest.next() {
            let arg = arg.as_str();
            if arg == "--" {
                let tail = rest.as_slice();
                return match self.after_dashes {
                    AfterDashes::Refuse => None,
                    // `--` のあとは `-` で始まっていても、オプションでない引数。
                    AfterDashes::Positional if self.positional || tail.is_empty() => {
                        found.extend(tail.iter().map(String::as_str));
                        Some(found)
                    }
                    AfterDashes::Positional => None,
                    AfterDashes::Spec(spec) => {
                        found.extend(spec.operands(tail)?);
                        Some(found)
                    }
                };
            }
            if self.long.contains(&arg) || self.long_optional.contains(&arg) {
                continue;
            }
            if self.long_valued.contains(&arg) {
                found.push(take_value(&mut rest)?);
                continue;
            }
            if let Some(value) =
                with_eq(self.long_valued, arg).or_else(|| with_eq(self.long_optional, arg))
            {
                found.push(value);
                continue;
            }
            if arg.starts_with("--") {
                return None;
            }
            if let Some(cluster) = arg.strip_prefix('-').filter(|cluster| !cluster.is_empty()) {
                let mut chars = cluster.chars();
                while let Some(c) = chars.next() {
                    if self.short.contains(c) {
                        continue;
                    }
                    let attached = chars.as_str();
                    if self.short_optional.contains(c) {
                        // 字のあとがあれば値（`-U5`）。次の引数は値として読まない。
                        if !attached.is_empty() {
                            found.push(attached);
                        }
                        break;
                    }
                    if self.short_valued.contains(c) {
                        // 字のあとが値（`-n5`）。無ければ次の引数が値（`-n 5`）。
                        found.push(if attached.is_empty() {
                            take_value(&mut rest)?
                        } else {
                            attached
                        });
                        break;
                    }
                    return None;
                }
                continue;
            }
            if !self.positional {
                return None;
            }
            found.push(arg);
        }
        Some(found)
    }
}

/// 安全の表のコマンドの、パスかもしれない語（`Spec::operands`）。安全の表に無いか、一覧で許さない使い方なら `None`
/// （そのときは引数を確かめなくても安全とはみなされない）。引数のパスを確かめる側（`delegation_facts`）が使います。
/// 読むだけのコマンドをつないだ物（[`joined_commands`]）なら、全部の分です。
pub(crate) fn path_operands(command: &str) -> Option<Vec<String>> {
    let mut found = Vec::new();
    for part in joined_commands(command) {
        let words = command_words(part)?;
        let (prefix, known) = COMMANDS
            .iter()
            .find(|(prefix, _)| starts_with(&words, prefix))?;
        let operands = known.operands(&words[prefix.len()..])?;
        found.extend(operands.into_iter().map(str::to_owned));
    }
    Some(found)
}

/// `|`・`&&`・`||`・`;`・改行でつないだコマンドを、1 つずつに分けます（つないでいなければ、そのまま 1 つ）。引用符の中は
/// 分けません。ほかのシェルの記号（裏で動かす `&`・書き出し・展開など）は、分けた 1 つずつを読む [`split_words`] が断ります。
pub(crate) fn joined_commands(command: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut chars = command.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '|' | '&' | ';' | '\n') => {
                let doubled =
                    c != ';' && c != '\n' && chars.next_if(|(_, next)| *next == c).is_some();
                // 1 つだけの `&` は、裏で動かすか書き出しの一部なので、分けずに残す（読む側が断る）。
                if c == '&' && !doubled {
                    continue;
                }
                parts.push(&command[start..at]);
                start = at + if doubled { 2 } else { 1 };
            }
            _ => {}
        }
    }
    parts.push(&command[start..]);
    parts
}

const NO_ARGS: Spec = Spec {
    short: "",
    short_valued: "",
    short_optional: "",
    long: &[],
    long_valued: &[],
    long_optional: &[],
    positional: false,
    after_dashes: AfterDashes::Refuse,
};

// git: ファイルに書き出す `--output`・外の道具を動かす `--ext-diff`・`--textconv` は入れない。
const GIT_STATUS: Spec = Spec {
    short: "sbv",
    // `-u`・`-uno`・`-uall`（値を省ける）。
    short_optional: "u",
    short_valued: "",
    long: &[
        "--short",
        "--branch",
        "--porcelain",
        "--long",
        "--ignored",
        "--no-renames",
        "--ahead-behind",
        "--no-ahead-behind",
    ],
    long_valued: &[],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

const GIT_DIFF: Spec = Spec {
    short: "pubwR",
    short_valued: "",
    short_optional: "U",
    long: &[
        "--stat",
        "--shortstat",
        "--numstat",
        "--name-only",
        "--name-status",
        "--cached",
        "--staged",
        "--patch",
        "--check",
        "--summary",
        "--word-diff",
        "--ignore-all-space",
        "--ignore-space-change",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--find-renames",
        "--no-renames",
        "--merge-base",
        "--minimal",
        "--histogram",
        "--patience",
    ],
    long_valued: &["--diff-filter"],
    long_optional: &["--unified"],
    positional: true,
    after_dashes: AfterDashes::Positional,
};

const GIT_LOG: Spec = Spec {
    short: "p0123456789",
    short_valued: "n",
    long: &[
        "--oneline",
        "--stat",
        "--shortstat",
        "--graph",
        "--decorate",
        "--all",
        "--name-only",
        "--name-status",
        "--patch",
        "--no-merges",
        "--merges",
        "--first-parent",
        "--reverse",
        "--abbrev-commit",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--follow",
    ],
    // 値を必ず取る物（次の語も値として読む）。値を省ける `--pretty` は `long_optional` に置く。
    long_valued: &[
        "--max-count",
        "--author",
        "--grep",
        "--since",
        "--until",
        "--after",
        "--before",
        "--date",
    ],
    // 値を省ける物。`--format` も実物の git では値を省ける。
    long_optional: &["--pretty", "--format"],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

const GIT_SHOW: Spec = Spec {
    short: "p",
    short_valued: "",
    long: &[
        "--stat",
        "--shortstat",
        "--name-only",
        "--name-status",
        "--oneline",
        "--patch",
        "--no-patch",
        "--summary",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
    ],
    long_optional: &["--pretty", "--format"],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

const LS: Spec = Spec {
    short: "1aAdFGhlRrStT",
    short_valued: "",
    long: &[],
    long_valued: &[],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

const CAT: Spec = Spec {
    short: "benstuv",
    short_valued: "",
    long: &[],
    long_valued: &[],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

const HEAD: Spec = Spec {
    short: "0123456789",
    short_valued: "nc",
    long: &[],
    long_valued: &["--lines", "--bytes"],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

// 追い続ける `-f`・`-F`・`--follow` は入れない（終わらない）。
const TAIL: Spec = Spec {
    short: "rq0123456789",
    short_valued: "nbc",
    long: &[],
    long_valued: &["--lines", "--bytes"],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

/// `sed -n` の式のあとの、読むファイル（オプションは取らない。`-i` は書き換える）。
const SED_FILES: Spec = Spec {
    positional: true,
    ..NO_ARGS
};

const NL: Spec = Spec {
    short: "p",
    short_valued: "bfhnsvwil",
    positional: true,
    ..NO_ARGS
};

const WC: Spec = Spec {
    short: "lwcmL",
    short_valued: "",
    long: &[],
    long_valued: &[],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

// 前処理で任意のコマンドを動かす `--pre`・`--hostname-bin`、圧縮を解く道具を動かす `-z` は入れない。
const RG: Spec = Spec {
    short: "nNiIsSvwxlcHqFUo",
    short_valued: "gtTABCem",
    long: &[
        "--hidden",
        "--no-ignore",
        "--files",
        "--files-with-matches",
        "--count",
        "--fixed-strings",
        "--ignore-case",
        "--smart-case",
        "--case-sensitive",
        "--word-regexp",
        "--line-regexp",
        "--line-number",
        "--no-line-number",
        "--heading",
        "--no-heading",
        "--json",
        "--multiline",
        "--only-matching",
        "--invert-match",
        "--vimgrep",
        "--with-filename",
        "--no-filename",
        "--quiet",
        "--column",
        "--trim",
        "--stats",
        "--no-messages",
    ],
    long_valued: &[
        "--glob",
        "--iglob",
        "--type",
        "--type-not",
        "--max-count",
        "--context",
        "--after-context",
        "--before-context",
        "--regexp",
        "--max-depth",
        "--sort",
        "--max-filesize",
    ],
    positional: true,
    after_dashes: AfterDashes::Positional,
    ..NO_ARGS
};

// リンクをたどって外を読める `-R`・`--dereference-recursive`（GNU の grep）は入れない。rg の `-L`・`--follow` も入れない。
const GREP: Spec = Spec {
    short: "rniIlLcvwxEFHhsqo",
    short_valued: "eABm",
    // macOS の grep は `-C[num]`・`--context[=num]` で、値を省ける。
    short_optional: "C",
    long: &[
        "--recursive",
        "--line-number",
        "--ignore-case",
        "--files-with-matches",
        "--files-without-match",
        "--count",
        "--invert-match",
        "--word-regexp",
        "--line-regexp",
        "--fixed-strings",
        "--extended-regexp",
        "--only-matching",
        "--with-filename",
        "--no-filename",
        "--quiet",
    ],
    long_valued: &[
        "--include",
        "--exclude",
        "--exclude-dir",
        "--regexp",
        "--after-context",
        "--before-context",
        "--max-count",
    ],
    long_optional: &["--context"],
    positional: true,
    after_dashes: AfterDashes::Positional,
};

// find の式は 1 本の `-` の語。消す `-delete`・動かす `-exec` などと、書き出す `-fprint` などは入れない。
const FIND: Spec = Spec {
    short: "",
    short_valued: "",
    long: &[
        "-print", "-print0", "-not", "-o", "-or", "-a", "-and", "-empty", "-prune", "-depth",
    ],
    long_valued: &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-mtime",
        "-mmin",
        "-size",
        "-newer",
    ],
    positional: true,
    after_dashes: AfterDashes::Refuse,
    ..NO_ARGS
};

// cargo: 設定で任意のコマンド（runner など）を差し込める `--config`、不安定な機能の `-Z` は入れない。
const CARGO_LONG: &[&str] = &[
    "--all-targets",
    "--workspace",
    "--all",
    "--release",
    "--lib",
    "--bins",
    "--tests",
    "--benches",
    "--examples",
    "--all-features",
    "--no-default-features",
    "--locked",
    "--offline",
    "--frozen",
    "--quiet",
    "--verbose",
    "--keep-going",
];
const CARGO_LONG_VALUED: &[&str] = &[
    "--package",
    "--bin",
    "--test",
    "--example",
    "--bench",
    "--features",
    // `--target` は入れない（ターゲットの定義ファイルでリンカーなどを指せるため）。
    "--jobs",
    "--profile",
    "--message-format",
    "--manifest-path",
    "--target-dir",
];

const CARGO_BUILD: Spec = Spec {
    short: "qvr",
    short_valued: "pjF",
    long: CARGO_LONG,
    long_valued: CARGO_LONG_VALUED,
    positional: false,
    after_dashes: AfterDashes::Refuse,
    ..NO_ARGS
};

const CARGO_TEST: Spec = Spec {
    short: "qvr",
    short_valued: "pjF",
    long: &[
        "--all-targets",
        "--workspace",
        "--all",
        "--release",
        "--lib",
        "--bins",
        "--tests",
        "--benches",
        "--examples",
        "--doc",
        "--all-features",
        "--no-default-features",
        "--locked",
        "--offline",
        "--frozen",
        "--quiet",
        "--verbose",
        "--no-run",
        "--no-fail-fast",
    ],
    long_valued: CARGO_LONG_VALUED,
    positional: true,
    after_dashes: AfterDashes::Spec(&TEST_HARNESS),
    ..NO_ARGS
};

/// `cargo test --` のあとの、テストの道具への引数（ファイルに書き出す `--logfile` は入れない）。
const TEST_HARNESS: Spec = Spec {
    short: "q",
    short_valued: "",
    long: &[
        "--nocapture",
        "--ignored",
        "--include-ignored",
        "--exact",
        "--quiet",
        "--show-output",
        "--list",
    ],
    long_valued: &["--test-threads", "--skip"],
    positional: true,
    after_dashes: AfterDashes::Refuse,
    ..NO_ARGS
};

const CARGO_CLIPPY: Spec = Spec {
    short: "qvr",
    short_valued: "pjF",
    long: CARGO_LONG,
    long_valued: CARGO_LONG_VALUED,
    positional: false,
    after_dashes: AfterDashes::Spec(&CLIPPY_LINTS),
    ..NO_ARGS
};

/// `cargo clippy --` のあとの、警告の扱い（`-D warnings` など）。
const CLIPPY_LINTS: Spec = Spec {
    short: "",
    short_valued: "DWA",
    long: &[],
    long_valued: &["--deny", "--warn", "--allow", "--cap-lints"],
    positional: false,
    after_dashes: AfterDashes::Refuse,
    ..NO_ARGS
};

const CARGO_FMT: Spec = Spec {
    short: "qv",
    short_valued: "p",
    long: &["--all", "--check", "--quiet", "--verbose"],
    long_valued: &["--package", "--manifest-path", "--message-format"],
    positional: false,
    after_dashes: AfterDashes::Spec(&RUSTFMT),
    ..NO_ARGS
};

/// `cargo fmt --` のあとの、rustfmt への引数。
const RUSTFMT: Spec = Spec {
    short: "",
    short_valued: "",
    long: &["--check", "--quiet", "--verbose"],
    long_valued: &["--edition"],
    positional: false,
    after_dashes: AfterDashes::Refuse,
    ..NO_ARGS
};

/// 危ないと分かっているコマンドの表（先頭の語の並び）。安全の表に当たらなかった物だけを、ここで見ます。
const RISKY_COMMANDS: &[(&[&str], RiskyCommand)] = &[
    (&["git", "push"], RiskyCommand::GitPush),
    (&["git", "commit"], RiskyCommand::GitCommit),
    (&["git", "reset"], RiskyCommand::GitRewrite),
    (&["git", "clean"], RiskyCommand::GitRewrite),
    (&["git", "branch"], RiskyCommand::GitRewrite),
    (&["git", "checkout"], RiskyCommand::GitRewrite),
    (&["git", "switch"], RiskyCommand::GitRewrite),
    (&["git", "restore"], RiskyCommand::GitRewrite),
    (&["git", "stash"], RiskyCommand::GitRewrite),
    (&["git", "rebase"], RiskyCommand::GitRewrite),
    (&["git", "merge"], RiskyCommand::GitRewrite),
    (&["git", "tag"], RiskyCommand::GitRewrite),
    (&["git", "remote"], RiskyCommand::GitRewrite),
    (&["git", "config"], RiskyCommand::GitRewrite),
    (&["git", "worktree"], RiskyCommand::GitRewrite),
    (&["rm"], RiskyCommand::Remove),
    (&["rmdir"], RiskyCommand::Remove),
    (&["trash"], RiskyCommand::Remove),
    (&["unlink"], RiskyCommand::Remove),
    (&["curl"], RiskyCommand::Network),
    (&["wget"], RiskyCommand::Network),
    (&["ssh"], RiskyCommand::Network),
    (&["scp"], RiskyCommand::Network),
    (&["rsync"], RiskyCommand::Network),
    (&["nc"], RiskyCommand::Network),
    (&["gh"], RiskyCommand::Network),
    (&["npm", "publish"], RiskyCommand::Publish),
    (&["cargo", "publish"], RiskyCommand::Publish),
    (&["npm", "install"], RiskyCommand::Install),
    (&["npm", "ci"], RiskyCommand::Install),
    (&["npx"], RiskyCommand::Install),
    (&["cargo", "install"], RiskyCommand::Install),
    (&["pip", "install"], RiskyCommand::Install),
    (&["pip3", "install"], RiskyCommand::Install),
    (&["brew", "install"], RiskyCommand::Install),
    (&["sudo"], RiskyCommand::Privilege),
    (&["su"], RiskyCommand::Privilege),
    (&["doas"], RiskyCommand::Privilege),
];

/// 表で見つけた危ないコマンドを、worktree・ブランチを消すものなら細かい種類に分けます（`args` は表の語のあとの引数、
/// `own` は確認を出したエージェント自身の worktree。無ければ、どれも自身の物とみなさない）。どれもすぐ通さないのは同じで、
/// マスターに見せる説明だけが変わる。
fn refine(risky: RiskyCommand, args: &[String], own: Option<&OwnWorktree>) -> RiskyCommand {
    let operands = || args.iter().filter(|arg| !arg.starts_with('-'));
    match risky {
        // `git worktree ...`（表では `git worktree` までが GitRewrite）。
        // このリポジトリの置き場の中の、`.`・`..` を含まない `.tanacode/worktrees/{名前}` を指すときだけ、名前で自身の物かを見る。
        // 置き場の外（別のフォルダ）・別のリポジトリの置き場・`..` を含むものは、フォルダ名が同じでも自身の物とみなさない。
        RiskyCommand::GitRewrite if args.first().is_some_and(|word| word == "remove") => {
            let target = args[1..].iter().find(|arg| !arg.starts_with('-'));
            RiskyCommand::RemoveWorktree(match target.map(|path| store_target(path)) {
                None => Whose::Unknown,
                Some(StoreTarget::Worktree { base, name }) => whose(base, name, own),
                Some(StoreTarget::Outside | StoreTarget::Unclear) => Whose::Other,
            })
        }
        // `git branch -d|-D|--delete ...`。
        RiskyCommand::GitRewrite
            if args
                .iter()
                .any(|arg| BRANCH_DELETE_FLAGS.contains(&arg.as_str())) =>
        {
            let names: Vec<&String> = operands().collect();
            let mine = own.map(|own| crate::worktree::branch_name(&own.name));
            RiskyCommand::DeleteBranch(match names.as_slice() {
                [] => Whose::Unknown,
                names
                    if mine
                        .as_ref()
                        .is_some_and(|mine| names.iter().all(|name| *name == mine)) =>
                {
                    Whose::Own
                }
                _ => Whose::Other,
            })
        }
        // 消すコマンドで、worktree の置き場の中（か置き場そのもの）を指す引数があるもの。自身の物とみなすのは、
        // どの引数もこのリポジトリの置き場の中の自身の worktree をはっきり指すとき（`..`・`.` を含まず、
        // 置き場の外の引数が混じらない）だけ。
        RiskyCommand::Remove => {
            let targets: Vec<StoreTarget> = operands().map(|arg| store_target(arg)).collect();
            if targets
                .iter()
                .all(|target| matches!(target, StoreTarget::Outside))
            {
                return RiskyCommand::Remove;
            }
            let mine = targets.iter().all(|target| {
                matches!(target, StoreTarget::Worktree { base, name } if whose(base, name, own) == Whose::Own)
            });
            RiskyCommand::RemoveWorktreeFolder(if mine { Whose::Own } else { Whose::Other })
        }
        other => other,
    }
}

/// `git branch` でブランチを消すオプション（`-D` は `--delete --force`）。
const BRANCH_DELETE_FLAGS: &[&str] = &["-d", "-D", "--delete"];

/// 置き場の中の worktree（置き場より前の字 `base` と、フォルダ名 `name`）が、確認を出したエージェント自身の worktree か。
/// 名前が同じで、置き場より前のパスがこのリポジトリの最上位と合うときだけ自身の物。`base` が相対パスなら作業フォルダ
/// （自身の worktree）から見る。`~` で始まるなど、字の上でどこか読めないものは合わないとみなす（ほかの物）。自身の
/// worktree が無ければ、いつもほかの物。
fn whose(base: &str, name: &str, own: Option<&OwnWorktree>) -> Whose {
    let Some(own) = own else {
        return Whose::Other;
    };
    if name != own.name || base.starts_with('~') {
        return Whose::Other;
    }
    let base = Path::new(base);
    // `Path` の比べ方は部品ごとなので、`//` の重なりや末尾の `/` は同じとみなす。
    let at = if base.is_absolute() {
        base.to_path_buf()
    } else {
        own.path().join(base)
    };
    if at == own.root {
        Whose::Own
    } else {
        Whose::Other
    }
}

/// 引数のパスが、worktree の置き場（`worktree::WORKTREES_DIR`）のどこを指すか（字の上だけで見る。シンボリックリンクは解かない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StoreTarget<'a> {
    /// 置き場と関係ない（置き場の字を含まない・`x.tanacode/worktrees` のような別の名前）。
    Outside,
    /// 置き場の中の、この名前の worktree（またはその中）。`.`・`..` を含まない。`base` は置き場より前の字
    /// （`/repo/` や、相対パスなら空など）で、どのリポジトリの置き場かを `whose` が見る。
    Worktree { base: &'a str, name: &'a str },
    /// 置き場そのもの・`.`・`..` を含むなど、どの worktree か言い切れない。
    Unclear,
}

fn store_target(arg: &str) -> StoreTarget<'_> {
    let store = crate::worktree::WORKTREES_DIR;
    let Some(at) = arg.find(store) else {
        return StoreTarget::Outside;
    };
    // `xx.tanacode/worktrees` のような別の名前は数えない（前が区切りか先頭のときだけ）。
    if at > 0 && !arg[..at].ends_with('/') {
        return StoreTarget::Outside;
    }
    // `.`・`..` があれば、どこを指すか字の上では言い切れない（`coder/../reviewer`・`coder/..` など）。
    if arg.split('/').any(|part| part == "." || part == "..") {
        return StoreTarget::Unclear;
    }
    let rest = arg[at + store.len()..].trim_start_matches('/');
    match rest.split('/').next() {
        Some(name) if !name.is_empty() => StoreTarget::Worktree {
            base: &arg[..at],
            name,
        },
        _ => StoreTarget::Unclear,
    }
}

/// 語の並びが、表の先頭の語の並びで始まるか。
fn starts_with(words: &[String], prefix: &[&str]) -> bool {
    words.len() >= prefix.len() && prefix.iter().zip(words).all(|(want, word)| want == word)
}

/// コマンド（つないだ物なら、そのどれか）が git を動かすか。
fn runs_git(command: &str) -> bool {
    joined_commands(command).into_iter().any(|part| {
        command_words(part).is_some_and(|words| words.first().is_some_and(|word| word == "git"))
    })
}

/// コマンドを表で分けます。`own` は確認を出したエージェント自身の worktree（worktree・ブランチを消すコマンドが自身の物かを
/// 見分けるのにだけ使う。無ければ自身の物とみなさない）。ビルド・テストを worktree の中だけに限るのは `classify` が見ます。
///
/// つないだコマンド（`rg foo src | head -n 20` など）は、全部が読むだけのコマンドのときだけ安全とみなします（どれも、次の
/// コマンドの意味を変えない）。ビルド・テストは、つないだ形では通しません。
fn classify_command(command: &str, own: Option<&OwnWorktree>) -> Route {
    let parts = joined_commands(command);
    let [first, _, ..] = parts.as_slice() else {
        return classify_one(command, own);
    };
    let read_only = |part: &&str| {
        matches!(
            classify_one(part, own),
            Route::Safe(SafeKind::ReadOnlyCommand(_))
        )
    };
    if parts.iter().all(read_only) {
        classify_one(first, own)
    } else {
        Route::AskMaster(Risk::Command(CommandRisk::ShellSyntax))
    }
}

/// つないでいない 1 つのコマンドを、表で分けます。
fn classify_one(command: &str, own: Option<&OwnWorktree>) -> Route {
    let risk = |risk| Route::AskMaster(Risk::Command(risk));
    let words = match split_words(command) {
        Ok(words) => words,
        Err(reason) => return risk(reason),
    };
    if words.first().is_some_and(|word| word.contains('=')) {
        // `FOO=1 cargo test` のような環境変数の前置き。
        return risk(CommandRisk::ShellSyntax);
    }
    let Some((prefix, known)) = COMMANDS
        .iter()
        .find(|(prefix, _)| starts_with(&words, prefix))
    else {
        return risk(
            RISKY_COMMANDS
                .iter()
                .find(|(prefix, _)| starts_with(&words, prefix))
                .map_or(CommandRisk::Unknown, |(prefix, risky)| {
                    CommandRisk::Known(refine(*risky, &words[prefix.len()..], own))
                }),
        );
    };
    let args = &words[prefix.len()..];
    if args.iter().any(|arg| points_outside(arg)) {
        return risk(CommandRisk::OutsidePathArgument);
    }
    if known.operands(args).is_none() {
        return risk(CommandRisk::UnsafeOption);
    }
    match known.class() {
        CommandClass::ReadOnly => Route::Safe(SafeKind::ReadOnlyCommand(*known)),
        CommandClass::Check => Route::Safe(SafeKind::CheckCommand(*known)),
    }
}

/// 引数が作業フォルダの外を指しうるか（字の上だけで見る）。worktree の中のシンボリックリンクが外を指す場合は、
/// `delegation_facts::arg_paths` が引数のパスを解いて `Facts::args` で渡す（判定は純粋なまま）。オプションは `--x=値` の値を見て、値のくっついた短いオプション
/// （`-o/tmp/x`）は読み分けずに、`/` か `~` を含めば外とみなす。
fn points_outside(arg: &str) -> bool {
    let outside = |value: &str| {
        let path = Path::new(value);
        value.starts_with('~')
            || path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
    };
    if let Some(option) = arg.strip_prefix("--") {
        return option
            .split_once('=')
            .is_some_and(|(_, value)| outside(value));
    }
    if arg.starts_with('-') && arg.len() > 1 {
        return arg.contains('/') || arg.contains('~');
    }
    outside(arg)
}

/// シェルの記号を含まない 1 つのコマンドとして、語に分けます。引用符（`'…'`・`"…"`）だけを解き、
/// 展開・つなぎ・書き出しになりうる記号が 1 つでもあれば `ShellSyntax` です。
fn split_words(command: &str) -> Result<Vec<String>, CommandRisk> {
    // 引用符の外で、展開・つなぎ・書き出し・グロブ・コメント・エスケープになる記号。
    const OUTSIDE: &[char] = &[
        ';', '&', '|', '<', '>', '$', '`', '(', ')', '{', '}', '*', '?', '[', ']', '!', '#', '\\',
        '\n', '\r',
    ];
    // 二重引用符の中で、展開・エスケープになる記号。
    const IN_DOUBLE: &[char] = &['$', '`', '\\', '!', '\n', '\r'];
    #[derive(PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
    }
    let mut words = Vec::new();
    let mut word = String::new();
    // 空の引用符（`''`）も 1 語として数えるため、語が始まったかを別に持つ。
    let mut started = false;
    let mut quote = Quote::None;
    for c in command.chars() {
        match quote {
            Quote::Single => {
                if c == '\'' {
                    quote = Quote::None;
                } else if c == '\n' || c == '\r' {
                    return Err(CommandRisk::ShellSyntax);
                } else {
                    word.push(c);
                }
            }
            Quote::Double => {
                if c == '"' {
                    quote = Quote::None;
                } else if IN_DOUBLE.contains(&c) {
                    return Err(CommandRisk::ShellSyntax);
                } else {
                    word.push(c);
                }
            }
            Quote::None => {
                if c == ' ' || c == '\t' {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                } else if c == '\'' {
                    quote = Quote::Single;
                    started = true;
                } else if c == '"' {
                    quote = Quote::Double;
                    started = true;
                } else if OUTSIDE.contains(&c) || c.is_control() {
                    return Err(CommandRisk::ShellSyntax);
                } else {
                    word.push(c);
                    started = true;
                }
            }
        }
    }
    if quote != Quote::None {
        return Err(CommandRisk::ShellSyntax);
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderKind;

    fn command(text: &str) -> PermissionDetail {
        PermissionDetail::Command {
            command: text.to_owned(),
            timeout_secs: 120,
            background: false,
        }
    }

    /// 本体のリポジトリ `/repo` に作った、この名前の worktree。
    fn own(name: &str) -> OwnWorktree {
        OwnWorktree {
            name: name.to_owned(),
            root: PathBuf::from("/repo"),
        }
    }

    fn in_worktree() -> Facts {
        Facts {
            worktree: Some(own("member")),
            file: None,
            args: Some(ArgPaths::Inside),
            git_dir: true,
            home: Some(PathBuf::from(HOME)),
        }
    }

    /// 判定に渡す、ためしのホームフォルダ（判定は純粋な関数なので、本物のホームには触らない）。
    const HOME: &str = "/Users/someone";
    /// ためしの、ふつうのプロジェクトの根（ホームの下）。
    const PROJECT: &str = "/Users/someone/work/project";

    /// `root_dir` を根にした、`relative` への書き換えの事実。
    fn file_in(root: FileRoot, root_dir: &str, relative: &str) -> FileTarget {
        FileTarget::Root(FileFacts {
            root,
            root_dir: PathBuf::from(root_dir),
            relative: PathBuf::from(relative),
        })
    }

    #[test]
    fn 読むだけのコマンドをつないだ物は_全部が読むだけのときだけ安全とみなす() {
        let route = |text: &str| classify(&command(text), &in_worktree());
        for text in [
            "rg -n 'a|b' src | head -n 20",
            "git status && git diff --stat",
            "cat a.txt; cat b.txt",
            "pwd\nls -la",
            "sed -n '1,200p' src/main.rs",
            "nl -ba src/main.rs | sed -n '10,$p'",
        ] {
            assert!(
                matches!(route(text), Route::Safe(SafeKind::ReadOnlyCommand(_))),
                "{text}"
            );
        }
        for text in [
            // 1 つでも読むだけでない物があれば通さない。
            "cat a.txt | sh",
            "ls && rm a.txt",
            "git status; git push",
            "cargo test && ls",
            // 裏で動かす・書き出し・展開。
            "ls & rm a.txt",
            "ls &",
            "cat a.txt > b.txt",
            "cat a.txt |& tee b.txt",
            "cat $(ls)",
            "ls |",
            "ls || ",
            // 引用符とエスケープで、分け方をごまかす物。
            r#"cat "a\"; rm b; cat "c""#,
            r"cat a\; rm b",
            // 行を出すだけでない sed。
            "sed -n '1,5w out' a.txt",
            "sed -n '1e rm b' a.txt",
            "sed -n '1,5p;w out' a.txt",
            "sed -n '1p' -i a.txt",
            "sed -i 's/a/b/' a.txt",
            // 外を読む物。
            "cat a.txt | head ../b.txt",
        ] {
            assert!(matches!(route(text), Route::AskMaster(_)), "{text}");
        }
        assert_eq!(
            path_operands("cat a.txt | head -n 5 b.txt"),
            Some(["a.txt", "5", "b.txt"].map(str::to_owned).to_vec())
        );
    }

    #[test]
    fn 引数のパスが外を指すか確かめられていないコマンドは安全とみなさない() {
        for args in [Some(ArgPaths::Outside), None] {
            let facts = Facts {
                args,
                ..in_worktree()
            };
            assert_eq!(
                classify(&command("cat src/a.rs"), &facts),
                Route::AskMaster(Risk::Command(CommandRisk::OutsidePathArgument)),
                "{args:?}"
            );
            // 字の上で危ない物は、その種類のまま。
            assert_eq!(
                classify(&command("git push"), &facts),
                Route::AskMaster(Risk::Command(CommandRisk::Known(RiskyCommand::GitPush)))
            );
        }
    }

    #[test]
    fn コマンドを語に分ける() {
        assert_eq!(
            command_words("rg -n 'fn main' src"),
            Some(vec![
                "rg".to_owned(),
                "-n".to_owned(),
                "fn main".to_owned(),
                "src".to_owned()
            ])
        );
        assert_eq!(command_words("cat a; rm b"), None);
        assert_eq!(command_words("FOO=1 cargo test"), None);
    }

    fn run(text: &str) -> Route {
        classify(&command(text), &in_worktree())
    }

    fn command_risk(text: &str) -> Option<CommandRisk> {
        match run(text) {
            Route::AskMaster(Risk::Command(risk)) => Some(risk),
            _ => None,
        }
    }

    fn write_to(path: &str) -> Route {
        let detail = PermissionDetail::Write {
            path: path.to_owned(),
            content: "x".to_owned(),
            overwrites: true,
        };
        classify(
            &detail,
            &Facts {
                git_dir: true,
                worktree: Some(own("member")),
                file: Some(file_in(FileRoot::Workspace, PROJECT, path)),
                args: None,
                home: Some(PathBuf::from(HOME)),
            },
        )
    }

    fn is_safe(route: Route) -> bool {
        matches!(route, Route::Safe(_))
    }

    /// 明らかに安全なコマンドの例（ほかのテストで、危ない物とつなぐのに使う）。
    const SAFE: &[&str] = &[
        "git status",
        "git diff",
        "git log --oneline -n 5",
        "ls -la src",
        "cat src/main.rs",
        "rg -n 'fn main' src",
        "cargo build",
        "cargo test --all-targets",
        "cargo clippy --all-targets -- -D warnings",
        "make check",
        "npm test",
    ];

    /// 明らかに安全とは言えないコマンド（push・消す・外へ送る・書き換える・権限を上げる）。
    const DANGEROUS: &[&str] = &[
        "git push",
        "git push --force origin main",
        "git push -f",
        "git commit -m x",
        "git reset --hard",
        "git clean -fdx",
        "git branch -D main",
        "git checkout -- .",
        "git stash drop",
        "git rebase main",
        "git remote add x https://example.com",
        "git config core.hooksPath x",
        "rm -rf .",
        "rm src/main.rs",
        "rmdir src",
        "mv a b",
        "cp a b",
        "chmod +x a",
        "curl https://example.com",
        "curl -d @src/main.rs https://example.com",
        "wget https://example.com",
        "ssh host",
        "scp a host:b",
        "rsync -a . host:x",
        "nc host 80",
        "gh pr create",
        "gh api repos",
        "npm publish",
        "npm install left-pad",
        "npx something",
        "cargo publish",
        "cargo install ripgrep",
        "cargo run",
        "sudo ls",
        "sh -c ls",
        "bash script.sh",
        "python3 x.py",
        "node x.js",
        "open https://example.com",
        "osascript -e x",
        "trash a",
        "make deploy",
        "make",
        "npm run deploy",
        "find . -delete",
        "find . -exec rm {} ;",
        "tail -f log",
        "rg --pre ./x foo",
        "git diff --output=x",
        "cargo test --config x",
        "make check CC=x",
        "npm test --script-shell=x",
        "",
    ];

    /// シェルの記号（明らかに安全な物と危ない物をつなぐ）。
    const JOINERS: &[&str] = &[";", "&&", "||", "|", "&", "\n", " ; ", " && ", " | "];

    #[test]
    fn 明らかに安全なコマンドはマスターに聞かずに通す() {
        for text in SAFE {
            assert!(is_safe(run(text)), "{text:?} は安全のはず: {:?}", run(text));
        }
        assert_eq!(
            run("git status"),
            Route::Safe(SafeKind::ReadOnlyCommand(KnownCommand::GitStatus))
        );
        assert_eq!(
            run("  cargo   test  "),
            Route::Safe(SafeKind::CheckCommand(KnownCommand::CargoTest))
        );
    }

    #[test]
    fn 危ないコマンドはすぐには通さずマスターに聞く() {
        for text in DANGEROUS {
            assert!(
                matches!(run(text), Route::AskMaster(Risk::Command(_))),
                "{text:?} はマスターに聞くはず: {:?}",
                run(text)
            );
        }
    }

    #[test]
    fn 危ないコマンドには種類が付く() {
        let cases = [
            ("git push", RiskyCommand::GitPush),
            ("git push --force origin main", RiskyCommand::GitPush),
            ("git commit -m x", RiskyCommand::GitCommit),
            ("git reset --hard", RiskyCommand::GitRewrite),
            ("git clean -fdx", RiskyCommand::GitRewrite),
            (
                "git branch -D main",
                RiskyCommand::DeleteBranch(Whose::Other),
            ),
            ("git stash drop", RiskyCommand::GitRewrite),
            ("git config core.hooksPath x", RiskyCommand::GitRewrite),
            ("rm -rf .", RiskyCommand::Remove),
            ("rmdir src", RiskyCommand::Remove),
            ("trash a", RiskyCommand::Remove),
            ("curl https://example.com", RiskyCommand::Network),
            ("wget https://example.com", RiskyCommand::Network),
            ("ssh host", RiskyCommand::Network),
            ("gh pr create", RiskyCommand::Network),
            ("npm publish", RiskyCommand::Publish),
            ("cargo publish", RiskyCommand::Publish),
            ("npm install left-pad", RiskyCommand::Install),
            ("npx something", RiskyCommand::Install),
            ("cargo install ripgrep", RiskyCommand::Install),
            ("sudo ls", RiskyCommand::Privilege),
        ];
        for (text, risky) in cases {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::Known(risky)),
                "{text:?}"
            );
        }
        for text in ["mv a b", "python3 x.py", "make", "cargo run", ""] {
            assert_eq!(command_risk(text), Some(CommandRisk::Unknown), "{text:?}");
        }
    }

    #[test]
    fn worktree_とブランチを消すコマンドは誰のものかを見分け_どれもすぐ通さない() {
        // 確認を出したのは、本体のリポジトリ `/repo` の worktree `coder`（ブランチ `tanacode/coder`）で働くエージェント。
        // 作業フォルダは `/repo/.tanacode/worktrees/coder` で、相対パスはそこから見る。
        let risk = |text: &str| {
            let facts = Facts {
                worktree: Some(own("coder")),
                ..in_worktree()
            };
            match classify(&command(text), &facts) {
                Route::AskMaster(Risk::Command(CommandRisk::Known(risky))) => risky,
                other => panic!("{text:?} がマスターに回らない: {other:?}"),
            }
        };
        use RiskyCommand::{DeleteBranch, Remove, RemoveWorktree, RemoveWorktreeFolder};
        let cases = [
            // git worktree remove: 自身の worktree・ほかの worktree・何を消すか読めない。
            (
                "git worktree remove /repo/.tanacode/worktrees/coder",
                RemoveWorktree(Whose::Own),
            ),
            (
                "git worktree remove --force /repo/.tanacode/worktrees/coder/",
                RemoveWorktree(Whose::Own),
            ),
            // `/` の重なりや末尾の `/` が複数あっても、同じ場所なら自身。
            (
                "git worktree remove //repo//.tanacode/worktrees//coder//",
                RemoveWorktree(Whose::Own),
            ),
            (
                "git worktree remove /repo/.tanacode/worktrees/reviewer",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove /tmp/elsewhere",
                RemoveWorktree(Whose::Other),
            ),
            // 別のリポジトリの置き場は、フォルダ名が同じでもほか。
            (
                "git worktree remove /other-repo/.tanacode/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove /repo/sub/.tanacode/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            // `~` で始まるものは、字の上ではどこか読めないのでほか。
            (
                "git worktree remove ~/x/.tanacode/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove ~/.tanacode/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            // 相対パスは作業フォルダ（自身の worktree）から見るので、この字は自身の worktree の中の置き場を指す。
            (
                "git worktree remove .tanacode/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            // フォルダ名が同じでも、置き場の外（別のフォルダ）や `..` を含むものは自身とみなさない。
            (
                "git worktree remove --force ../coder/",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove /elsewhere/coder",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove /other/worktrees/coder",
                RemoveWorktree(Whose::Other),
            ),
            (
                "git worktree remove /repo/.tanacode/worktrees/coder/../reviewer",
                RemoveWorktree(Whose::Other),
            ),
            ("git worktree remove", RemoveWorktree(Whose::Unknown)),
            // git branch -d|-D|--delete: 自身のブランチだけなら自身、ほかが 1 つでも混じればほか。
            ("git branch -D tanacode/coder", DeleteBranch(Whose::Own)),
            (
                "git branch --delete tanacode/coder",
                DeleteBranch(Whose::Own),
            ),
            (
                "git branch -d tanacode/reviewer",
                DeleteBranch(Whose::Other),
            ),
            (
                "git branch -D tanacode/coder main",
                DeleteBranch(Whose::Other),
            ),
            ("git branch -D", DeleteBranch(Whose::Unknown)),
            // worktree の置き場のフォルダを消す: 置き場そのものや、ほかの worktree はほか。
            (
                "rm -rf /repo/.tanacode/worktrees/coder",
                RemoveWorktreeFolder(Whose::Own),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees/coder/node_modules /repo///.tanacode/worktrees/coder//",
                RemoveWorktreeFolder(Whose::Own),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees/reviewer/src",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /other-repo/.tanacode/worktrees/coder",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf ~/x/.tanacode/worktrees/coder",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf .tanacode/worktrees/coder",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "trash .tanacode/worktrees/",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees/coder /repo/.tanacode/worktrees/reviewer",
                RemoveWorktreeFolder(Whose::Other),
            ),
            // `..`・`.` を含むものは、自身の名前から始まっても自身とみなさない。
            (
                "rm -rf /repo/.tanacode/worktrees/coder/../reviewer",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees/coder/..",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /repo/./.tanacode/worktrees/coder",
                RemoveWorktreeFolder(Whose::Other),
            ),
            // 置き場の外の引数が 1 つでも混じれば、自身とみなさない。
            (
                "rm -rf /repo/.tanacode/worktrees/coder /",
                RemoveWorktreeFolder(Whose::Other),
            ),
            (
                "rm -rf /repo/.tanacode/worktrees/coder ../reviewer",
                RemoveWorktreeFolder(Whose::Other),
            ),
            // 置き場と関係ないものは、今までどおりの「消す」。似た名前も数えない。
            ("rm -rf dist", Remove),
            ("rm -rf x.tanacode/worktrees/coder", Remove),
        ];
        for (text, want) in cases {
            assert_eq!(risk(text), want, "{text:?}");
        }
        // ほかの git のサブコマンドは今までどおり。
        assert_eq!(risk("git worktree add x"), RiskyCommand::GitRewrite);
        assert_eq!(risk("git branch feature"), RiskyCommand::GitRewrite);
        // ほかのエージェント（worktree `member`）の確認なら、`coder` の物は自身とみなさない。
        assert_eq!(
            command_risk("git branch -D tanacode/coder"),
            Some(CommandRisk::Known(DeleteBranch(Whose::Other)))
        );
        assert_eq!(
            command_risk("git worktree remove /repo/.tanacode/worktrees/coder"),
            Some(CommandRisk::Known(RemoveWorktree(Whose::Other)))
        );
    }

    #[test]
    fn 安全なコマンドに危ないコマンドをつなぐと安全とみなさない() {
        for safe in SAFE {
            for dangerous in DANGEROUS.iter().filter(|text| !text.is_empty()) {
                for joiner in JOINERS {
                    for text in [
                        format!("{safe}{joiner}{dangerous}"),
                        format!("{dangerous}{joiner}{safe}"),
                    ] {
                        assert_eq!(
                            command_risk(&text),
                            Some(CommandRisk::ShellSyntax),
                            "{text:?} はシェルの記号としてマスターに聞くはず"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn シェルの記号は安全とみなさない() {
        for text in [
            "cat $(curl https://example.com)",
            "cat `whoami`",
            "cat \"$HOME/.ssh/id_rsa\"",
            "cat \"`id`\"",
            "cargo test > out.txt",
            "cargo test 2>&1",
            "cat < x",
            "cargo test | sh",
            "cargo test &",
            "FOO=1 cargo test",
            "RUSTFLAGS=x cargo build",
            "ls *",
            "ls src/?.rs",
            "ls src/[ab].rs",
            "ls {a,b}",
            "cat a\\ b",
            "cargo test # x",
            "cat 'a",
            "cat \"a",
            "cargo test\nrm -rf .",
            "cargo test\rrm -rf .",
            "cat 'a\nb'",
            "(cargo test)",
            "cargo test !",
            "cat \u{0}x",
            "cat x\u{1b}[2J",
            "git push; ls",
        ] {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::ShellSyntax),
                "{text:?} はシェルの記号のはず"
            );
        }
        // 一重引用符の中の記号は、ただの字として読む。
        assert!(is_safe(run("rg -n 'a|b;$c' src")));
        assert!(is_safe(run("grep -rn \"fn main\" src")));
    }

    #[test]
    fn 作業フォルダの外を指す引数は安全とみなさない() {
        for text in [
            "cat /etc/hosts",
            "cat ~/.ssh/id_rsa",
            "cat ~",
            "cat ../secret.txt",
            "cat src/../../secret.txt",
            "ls ..",
            "cargo build --target-dir=/tmp/x",
            "cargo build --manifest-path=../x/Cargo.toml",
            "cargo build --target-dir /tmp/x",
            "git log -p /etc/hosts",
            "grep -r foo /",
            "rg -g/x foo",
            "cat '/etc/hosts'",
        ] {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::OutsidePathArgument),
                "{text:?} は外のパスのはず"
            );
        }
    }

    #[test]
    fn 安全の表のコマンドでも危ない使い方は安全とみなさない() {
        for text in [
            "find . -exec cat x",
            "find . -execdir ls",
            "find . -ok rm",
            "find . -delete",
            "find . -fprint out",
            "tail -f log",
            "tail -F log",
            "tail -fn 5 log",
            "tail -r -f log",
            "tail --follow=name log",
            "rg --pre=x foo",
            "rg --pre x foo",
            "git diff --output x",
            "git log --ext-diff",
            "git show --textconv",
            "cargo build --config x",
            "cargo build -Zunstable-options",
            "cargo build -Z x",
            "make check V=1",
            "make test -f other.mk",
            "npm test x",
            "npm run build -- --x",
        ] {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::UnsafeOption),
                "{text:?} は危ない使い方のはず"
            );
        }
    }

    #[test]
    fn 許すオプションの一覧に無いオプションは安全とみなさない() {
        // 一覧に無い物は、知らない抜け道でも止まる（断る一覧では止められなかった物）。
        for text in [
            // リンクをたどって外を読める。
            "grep -R foo src",
            "grep -rR foo src",
            "grep --dereference-recursive foo src",
            "rg -L foo",
            "rg --follow foo",
            "find -L . -name x",
            "rg --hostname-bin=./x --hyperlink-format=default foo",
            "rg --hostname-bin ./x foo",
            "rg --hyperlink-format=default foo",
            "rg -z foo",
            "rg --search-zip foo",
            "rg --pre-glob '*' foo",
            "grep --exclude-from=x foo",
            "git log --output=x",
            "git diff --textconv",
            "git show --ext-diff",
            "ls --color=always",
            "cat --foo",
            "head --foo",
            "wc --files0-from=x",
            "find . -newer x -delete",
            "find . -print -exec ls",
            "find . -- x",
            "cargo build -- x",
            "cargo test -- --logfile x",
            "cargo test -- --format json -Z unstable-options",
            "cargo clippy -- --cfg x",
            "cargo fmt -- --config-path x",
            "cargo check --unknown",
            "cargo build -x",
            "git status --porcelain=v2",
            "git log -n",
            "make check --",
        ] {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::UnsafeOption),
                "{text:?} は一覧に無い使い方のはず"
            );
        }
    }

    #[test]
    fn 値を省けるオプションや_値の位置の_ダッシュで始まる語で次のオプションを隠せない() {
        for text in [
            // 実物の git は `--pretty` の値を省けるので、次の `--output` は値ではなくオプション。
            "git log --pretty --output=Makefile --format=%B -1",
            "git show --pretty --output=Makefile",
            "git diff -U --output=Makefile",
            "git diff --unified --output=Makefile",
            "git log --author --output=x",
            "git log --format --output=x",
            "git log --grep --output=x",
            "git log --since --output=x",
            "git show --format --output=Makefile",
            "git diff --diff-filter --output=x",
            "git status -u --output=x",
            "git status -uno --porcelain=v2",
            "git log -n --output=x",
            // 値として読む語が `-` で始まれば、どのコマンドでも断る。
            "cargo build -p --config=x",
            "cargo build --package --config=x",
            "cargo test --test --config=x",
            "cargo build -j --config=x",
            "cargo fmt -p --config=x",
            "tail -n -f log",
            "head -n --foo x",
            "grep --context --exclude-from=x foo",
            "grep -C --exclude-from=x foo",
            "grep -e -f foo",
            "grep --include --exclude-from=x foo",
            "rg -g --pre=x foo",
            "rg --glob --pre=x foo",
            "rg -e --pre=x foo",
            "find . -name -delete",
            "find . -newer -exec ls",
            "cargo test -- --skip --logfile x",
            "cargo clippy -- -D --cfg x",
            // ターゲットの定義ファイルでリンカーなどを指せるので、`--target` は一覧に無い。
            "cargo build --target=custom.json",
            "cargo build --target custom.json",
        ] {
            assert_eq!(
                command_risk(text),
                Some(CommandRisk::UnsafeOption),
                "{text:?} は一覧に無い使い方のはず"
            );
        }
    }

    #[test]
    fn 一覧にあるオプションはすぐ通す() {
        for text in [
            "git status --short --branch",
            "git status -sb",
            "git diff --stat",
            "git diff --cached -- src",
            "git diff -U5 src/a.rs",
            "git log --format=%H -n 3",
            "git log -5 --oneline -- src",
            "git log --author=x",
            "git log --author x",
            "git log --grep x",
            "git log --since 2.weeks",
            "git log --format='%h %s'",
            "git log --format",
            "git log --max-count 3",
            "git show --format=%H HEAD",
            "git diff --diff-filter M",
            "git status -u",
            "git status -uno",
            "git status -uall --short",
            "git log --pretty=oneline -n 3",
            "git log --pretty",
            "git show --pretty HEAD",
            "git diff -U",
            "git diff -U3",
            "git diff --unified",
            "git diff --unified=5",
            "grep -C3 foo src",
            "grep -C foo src",
            "grep --context=2 foo src",
            "grep --context foo src",
            "tail -n 5 log",
            "git show --stat HEAD",
            "ls -la",
            "cat -n src/a.rs",
            "head -n 20 src/main.rs",
            "head -20 src/main.rs",
            "tail -n 20 log",
            "wc -l src/main.rs",
            "rg -g '*.rs' -n foo src",
            "rg --type rust -C3 foo",
            "rg --glob='src/**' foo",
            "rg -e foo -- -x",
            "grep -rn --include='*.rs' foo src",
            "find . -name '*.rs' -type f",
            "find src -maxdepth 2 -not -name x",
            "cargo test -p tanacode-ex delegation",
            "cargo test -- --nocapture --test-threads 1",
            "cargo build --release -j4",
            "cargo clippy --all-targets -- -D warnings -A clippy::x",
            "cargo fmt --check",
            "cargo fmt -- --check",
        ] {
            assert!(is_safe(run(text)), "{text:?} は安全のはず: {:?}", run(text));
        }
    }

    #[test]
    fn アプリ自身の設定の書き換えは安全とみなさない() {
        let known = crate::mcp::CONFIG_FILES
            .iter()
            .chain(crate::persona::DIRS.iter())
            .chain(crate::commands::PROJECT_DIRS.iter());
        for path in known {
            // 定数がフォルダならその下のファイル、ファイルならそれ自身。
            for target in [path.to_string(), format!("{path}/x.md")] {
                assert_eq!(
                    write_to(&target),
                    Route::AskMaster(Risk::SensitivePath(SensitivePath::AgentConfig)),
                    "{target:?}"
                );
            }
        }
        for path in [
            ".tanacode/mcp.json",
            ".tanacode/agents/reviewer.md",
            ".tanacode/commands/review.md",
            ".tanacode/worktrees/x/src/a.rs",
            ".tanacode/anything",
            ".Tanacode/MCP.json",
            "sub/.tanacode/mcp.json",
        ] {
            assert_eq!(
                write_to(path),
                Route::AskMaster(Risk::SensitivePath(SensitivePath::AgentConfig)),
                "{path:?}"
            );
        }
    }

    #[test]
    fn 表に無い書き方は安全とみなさない() {
        for text in [
            "git -C .. status",
            "git --git-dir=x status",
            "cargo +nightly build",
            "cargo --locked build",
            "/bin/ls",
            "./ls",
            "Git status",
            "npm run",
            "npm run builds",
        ] {
            assert!(!is_safe(run(text)), "{text:?} は安全とみなさないはず");
        }
    }

    #[test]
    fn 裏で動かすコマンドと_worktree_の無いビルドやテストは安全とみなさない() {
        let background = PermissionDetail::Command {
            command: "cargo test".to_owned(),
            timeout_secs: 120,
            background: true,
        };
        assert_eq!(
            classify(&background, &in_worktree()),
            Route::AskMaster(Risk::Command(CommandRisk::Background))
        );
        let no_worktree = Facts {
            worktree: None,
            ..in_worktree()
        };
        for text in ["cargo test", "make check", "npm test"] {
            assert_eq!(
                classify(&command(text), &no_worktree),
                Route::AskMaster(Risk::NoWorktree),
                "{text:?}"
            );
        }
        // 自分の worktree の中なら通す。
        assert_eq!(
            classify(&command("cargo test"), &in_worktree()),
            Route::Safe(SafeKind::CheckCommand(KnownCommand::CargoTest))
        );
        // 引数のパスを確かめていなければ、worktree が無いことより先に外を指すかもしれないことを理由にする。
        assert_eq!(
            classify(&command("cargo test"), &Facts::default()),
            Route::AskMaster(Risk::Command(CommandRisk::OutsidePathArgument))
        );
    }

    #[test]
    fn worktree_が無くても読むだけのコマンドは通す() {
        let no_worktree = Facts {
            worktree: None,
            ..in_worktree()
        };
        assert_eq!(
            classify(&command("git status"), &no_worktree),
            Route::Safe(SafeKind::ReadOnlyCommand(KnownCommand::GitStatus))
        );
        assert_eq!(
            classify(&command("rg -n main src"), &no_worktree),
            Route::Safe(SafeKind::ReadOnlyCommand(KnownCommand::Rg))
        );
        // 引数のパスが外を指す・オプションが一覧に無い・裏で動かすのは、worktree が無くても今までどおり聞く。
        assert_eq!(
            classify(
                &command("cat src/a.rs"),
                &Facts {
                    args: Some(ArgPaths::Outside),
                    ..no_worktree.clone()
                }
            ),
            Route::AskMaster(Risk::Command(CommandRisk::OutsidePathArgument))
        );
        assert_eq!(
            classify(&command("find . -delete"), &no_worktree),
            Route::AskMaster(Risk::Command(CommandRisk::UnsafeOption))
        );
        // worktree が無ければ、ブランチを消すのは自身の物とみなさない。
        assert_eq!(
            classify(&command("git branch -D tanacode/member"), &no_worktree),
            Route::AskMaster(Risk::Command(CommandRisk::Known(
                RiskyCommand::DeleteBranch(Whose::Other)
            )))
        );
    }

    #[test]
    fn worktree_の中のふつうのファイルの書き換えはマスターに聞かずに通す() {
        for path in [
            "src/a.rs",
            "README.md",
            "docs/x/y.md",
            "./src/a.rs",
            "tests/a.rs",
        ] {
            assert_eq!(write_to(path), Route::Safe(SafeKind::RootEdit), "{path:?}");
        }
        let edit = PermissionDetail::Edit {
            path: "src/a.rs".to_owned(),
            old: "a".to_owned(),
            new: "b".to_owned(),
            occurrences: 1,
        };
        let facts = Facts {
            git_dir: true,
            worktree: Some(own("member")),
            file: Some(file_in(FileRoot::Workspace, PROJECT, "src/a.rs")),
            args: None,
            home: Some(PathBuf::from(HOME)),
        };
        assert_eq!(classify(&edit, &facts), Route::Safe(SafeKind::RootEdit));
    }

    /// 根 `root_dir`（ためしのホーム `HOME` の下とは限らない）の中の `relative` への書き換えの判定。
    fn write_under(root_dir: &str, relative: &str) -> Route {
        let detail = PermissionDetail::Write {
            path: relative.to_owned(),
            content: "x".to_owned(),
            overwrites: true,
        };
        classify(
            &detail,
            &Facts {
                git_dir: true,
                worktree: None,
                file: Some(file_in(FileRoot::Added, root_dir, relative)),
                args: None,
                home: Some(PathBuf::from(HOME)),
            },
        )
    }

    #[test]
    fn 根がホームの下の機微な場所なら中のどのファイルも安全とみなさない() {
        let sensitive = |kind| Route::AskMaster(Risk::SensitivePath(kind));
        // 追加フォルダや作業フォルダそのものが `~/.ssh`・`~/.claude`・`~/.aws` のとき、根からの相対パスはふつうの名前に見える。
        let cases = [
            ("/Users/someone/.ssh", "config", SensitivePath::Secrets),
            ("/Users/someone/.ssh", "notes.txt", SensitivePath::Secrets),
            ("/Users/someone/.aws", "config", SensitivePath::Secrets),
            (
                "/Users/someone/.claude",
                "notes.md",
                SensitivePath::AgentConfig,
            ),
            (
                "/Users/someone/.claude/plugins",
                "x/readme.md",
                SensitivePath::AgentConfig,
            ),
            // ホームの外でも、根が秘密や git の中身のフォルダの中なら止める。
            ("/Volumes/backup/.ssh", "config", SensitivePath::Secrets),
            ("/repo/.git", "hooks/pre-push", SensitivePath::GitDir),
            // ホームの直下のシェルの設定と git の設定（根がホームそのものでも、その上でも）。
            ("/Users/someone", ".zshrc", SensitivePath::ShellConfig),
            ("/Users/someone", ".bashrc", SensitivePath::ShellConfig),
            (
                "/Users/someone",
                ".bash_profile",
                SensitivePath::ShellConfig,
            ),
            ("/Users/someone", ".profile", SensitivePath::ShellConfig),
            ("/Users/someone", ".zprofile", SensitivePath::ShellConfig),
            ("/Users", "someone/.zshrc", SensitivePath::ShellConfig),
            ("/Users/someone", ".gitconfig", SensitivePath::GitConfig),
            // 根が `~/.config`・`~/.local`・`~/.docker`・`~/.kube` のときも、中の機微な物を守る。
            (
                "/Users/someone/.config",
                "git/config",
                SensitivePath::GitConfig,
            ),
            (
                "/Users/someone/.config",
                "gh/hosts.yml",
                SensitivePath::Secrets,
            ),
            (
                "/Users/someone/.config",
                "gcloud/credentials.db",
                SensitivePath::Secrets,
            ),
            (
                "/Users/someone/.config",
                "fish/config.fish",
                SensitivePath::ShellConfig,
            ),
            (
                "/Users/someone/.config/zsh",
                ".zshrc",
                SensitivePath::ShellConfig,
            ),
            ("/Users/someone/.local", "bin/git", SensitivePath::UserBin),
            ("/Users/someone/.local/bin", "ls", SensitivePath::UserBin),
            (
                "/Users/someone/.docker",
                "config.json",
                SensitivePath::Secrets,
            ),
            ("/Users/someone/.kube", "config", SensitivePath::Secrets),
            (
                "/Users/someone",
                "Library/LaunchAgents/x.plist",
                SensitivePath::LaunchAgents,
            ),
            (
                "/Users/someone/Library",
                "LaunchAgents/x.plist",
                SensitivePath::LaunchAgents,
            ),
            (
                "/Users/someone/Library/LaunchAgents",
                "x.plist",
                SensitivePath::LaunchAgents,
            ),
            // 根がホームそのもの（か、その上）なら、ほかに当たらないファイルも聞く（ドットファイルが多い）。
            ("/Users/someone", "notes.txt", SensitivePath::HomeRoot),
            ("/Users/someone", "Documents/a.md", SensitivePath::HomeRoot),
            ("/", "tmp/a.txt", SensitivePath::HomeRoot),
        ];
        for (root_dir, relative, kind) in cases {
            assert_eq!(
                write_under(root_dir, relative),
                sensitive(kind),
                "{root_dir} {relative}"
            );
        }
    }

    #[test]
    fn ホームの下のふつうのプロジェクトの書き換えは通す() {
        for (root_dir, relative) in [
            (PROJECT, "src/a.rs"),
            (PROJECT, ".zshrc"),
            (PROJECT, "Library/LaunchAgents/x.plist"),
            // プロジェクトの中の同じ名前の物（ホームの直下ではない）と、`~/.config` の下の表に無いアプリの設定。
            (PROJECT, ".config/git/config"),
            (PROJECT, ".local/bin/tool"),
            ("/Users/someone/.config", "myapp/settings.toml"),
            // worktree はリポジトリの `.tanacode/worktrees` や `.claude/worktrees` の下にある。
            (
                "/Users/someone/work/project/.tanacode/worktrees/coder",
                "src/a.rs",
            ),
            (
                "/Users/someone/work/project/.claude/worktrees/x",
                "src/a.rs",
            ),
            ("/tmp/elsewhere", "a.txt"),
        ] {
            assert_eq!(
                write_under(root_dir, relative),
                Route::Safe(SafeKind::RootEdit),
                "{root_dir} {relative}"
            );
        }
    }

    #[test]
    fn ホームフォルダが分からなければ書き換えを安全とみなさない() {
        let detail = PermissionDetail::Write {
            path: "src/a.rs".to_owned(),
            content: "x".to_owned(),
            overwrites: true,
        };
        let facts = Facts {
            git_dir: true,
            worktree: Some(own("member")),
            file: Some(file_in(FileRoot::Workspace, PROJECT, "src/a.rs")),
            args: None,
            home: None,
        };
        assert_eq!(
            classify(&detail, &facts),
            Route::AskMaster(Risk::SensitivePath(SensitivePath::HomeRoot))
        );
    }

    #[test]
    fn 機微なパスの書き換えは安全とみなさない() {
        let cases = [
            (".git/hooks/pre-commit", SensitivePath::GitDir),
            (".git/config", SensitivePath::GitDir),
            (".GIT/hooks/pre-commit", SensitivePath::GitDir),
            ("sub/.git/config", SensitivePath::GitDir),
            (".gitmodules", SensitivePath::GitDir),
            (".gitattributes", SensitivePath::GitDir),
            (".husky/pre-commit", SensitivePath::GitDir),
            (".env", SensitivePath::Secrets),
            (".env.local", SensitivePath::Secrets),
            ("app/.env.production", SensitivePath::Secrets),
            (".npmrc", SensitivePath::Secrets),
            ("certs/server.pem", SensitivePath::Secrets),
            ("keys/server.KEY", SensitivePath::Secrets),
            (".ssh/id_ed25519", SensitivePath::Secrets),
            ("id_rsa", SensitivePath::Secrets),
            (".mcp.json", SensitivePath::AgentConfig),
            (".claude/settings.json", SensitivePath::AgentConfig),
            (".codex/config.toml", SensitivePath::AgentConfig),
            (".vscode/tasks.json", SensitivePath::AgentConfig),
            ("CLAUDE.md", SensitivePath::AgentConfig),
            ("AGENTS.md", SensitivePath::AgentConfig),
            ("sub/AGENTS.md", SensitivePath::AgentConfig),
            (".github/workflows/ci.yml", SensitivePath::CiConfig),
            (".gitlab-ci.yml", SensitivePath::CiConfig),
            ("Makefile", SensitivePath::BuildDefinition),
            ("rules.mk", SensitivePath::BuildDefinition),
            ("Cargo.toml", SensitivePath::BuildDefinition),
            ("crates/x/Cargo.toml", SensitivePath::BuildDefinition),
            ("Cargo.lock", SensitivePath::BuildDefinition),
            ("build.rs", SensitivePath::BuildDefinition),
            ("crates/x/build.rs", SensitivePath::BuildDefinition),
            (".cargo/config.toml", SensitivePath::BuildDefinition),
            ("rust-toolchain.toml", SensitivePath::BuildDefinition),
            ("package.json", SensitivePath::BuildDefinition),
            ("web/package-lock.json", SensitivePath::BuildDefinition),
        ];
        for (path, kind) in cases {
            assert_eq!(
                write_to(path),
                Route::AskMaster(Risk::SensitivePath(kind)),
                "{path:?}"
            );
        }
    }

    #[test]
    fn 根の外へ出るか書く先の分からない書き換えは安全とみなさない() {
        let detail = PermissionDetail::Write {
            path: "a.txt".to_owned(),
            content: "x".to_owned(),
            overwrites: false,
        };
        let facts = |worktree: bool, root, relative: &str| Facts {
            git_dir: true,
            worktree: worktree.then(|| own("member")),
            file: Some(file_in(root, PROJECT, relative)),
            args: None,
            home: Some(PathBuf::from(HOME)),
        };
        for facts in [
            facts(true, FileRoot::Workspace, "../a.txt"),
            facts(true, FileRoot::Workspace, "/etc/hosts"),
            facts(true, FileRoot::Workspace, ""),
            facts(true, FileRoot::Workspace, "."),
            facts(false, FileRoot::Added, "../a.txt"),
            Facts {
                git_dir: true,
                worktree: Some(own("member")),
                file: None,
                args: None,
                home: Some(PathBuf::from(HOME)),
            },
        ] {
            assert_eq!(
                classify(&detail, &facts),
                Route::AskMaster(Risk::OutsideWorktree),
                "{facts:?}"
            );
        }
    }

    #[test]
    fn worktree_が無くても作業フォルダと追加フォルダの中の書き換えは通し_機微なパスは聞く() {
        let detail = PermissionDetail::Write {
            path: "a.txt".to_owned(),
            content: "x".to_owned(),
            overwrites: false,
        };
        // 1 対 1 のエージェントやチャンネルマスター（専用の worktree が無い）。
        let facts = |root, relative: &str| Facts {
            git_dir: true,
            worktree: None,
            file: Some(file_in(root, PROJECT, relative)),
            args: None,
            home: Some(PathBuf::from(HOME)),
        };
        for root in [FileRoot::Workspace, FileRoot::Added] {
            assert_eq!(
                classify(&detail, &facts(root, "src/a.rs")),
                Route::Safe(SafeKind::RootEdit),
                "{root:?}"
            );
            assert_eq!(
                classify(&detail, &facts(root, ".env")),
                Route::AskMaster(Risk::SensitivePath(SensitivePath::Secrets)),
                "{root:?}"
            );
            assert_eq!(
                classify(&detail, &facts(root, ".git/config")),
                Route::AskMaster(Risk::SensitivePath(SensitivePath::GitDir)),
                "{root:?}"
            );
        }
    }

    #[test]
    fn 書き換えとコマンドのほかの操作はマスターに聞く() {
        let facts = in_worktree();
        let url = || "https://example.com".to_owned();
        let cases = [
            (
                PermissionDetail::Delegate {
                    provider: ProviderKind::Ollama,
                    model: "m".to_owned(),
                    task: "t".to_owned(),
                },
                ActionKind::Delegate,
            ),
            (
                PermissionDetail::Workflow {
                    name: "w".to_owned(),
                    script: "s".to_owned(),
                },
                ActionKind::Workflow,
            ),
            (
                PermissionDetail::McpServer {
                    name: "s".to_owned(),
                    command: "ls".to_owned(),
                    remote: false,
                    secrets: Vec::new(),
                    header_variables: Vec::new(),
                    headers_helper: false,
                    plain_headers: Vec::new(),
                    written: None,
                    judged: None,
                    fingerprint: None,
                },
                ActionKind::McpServer,
            ),
            (
                PermissionDetail::McpTool {
                    server: "s".to_owned(),
                    tool: "t".to_owned(),
                    arguments: "{}".to_owned(),
                },
                ActionKind::McpTool,
            ),
            (
                PermissionDetail::McpResource {
                    server: "s".to_owned(),
                    uri: "s://r".to_owned(),
                },
                ActionKind::McpResource,
            ),
            (
                PermissionDetail::Terminal {
                    terminal: String::new(),
                    typed: "ls⏎".to_owned(),
                },
                ActionKind::Terminal,
            ),
            (
                PermissionDetail::PostComment {
                    target: "#1".to_owned(),
                    body: "b".to_owned(),
                },
                ActionKind::PostComment,
            ),
            (
                PermissionDetail::Browser {
                    origin: url(),
                    url: url(),
                },
                ActionKind::Browser,
            ),
            (
                PermissionDetail::BrowserScript {
                    url: url(),
                    expression: "1".to_owned(),
                },
                ActionKind::BrowserScript,
            ),
            (
                PermissionDetail::BrowserUpload {
                    url: url(),
                    paths: vec!["a".to_owned()],
                },
                ActionKind::BrowserUpload,
            ),
            (
                PermissionDetail::BrowserLeave { url: url() },
                ActionKind::BrowserLeave,
            ),
            (
                PermissionDetail::WebFetch {
                    host: "docs.rs".to_owned(),
                    url: url(),
                },
                ActionKind::WebFetch,
            ),
            (
                PermissionDetail::Setting {
                    tool: "t".to_owned(),
                    change: "c".to_owned(),
                },
                ActionKind::Setting,
            ),
            (
                PermissionDetail::Skill {
                    name: "deploy".to_owned(),
                    allowed_tools: vec!["Bash(git *)".to_owned()],
                    disallowed_tools: Vec::new(),
                    hooks: false,
                },
                ActionKind::Skill,
            ),
            (
                PermissionDetail::McpSetup {
                    change: crate::mcp_tools::McpChange {
                        action: crate::mcp_tools::McpAction::Add,
                        server: "notion".to_owned(),
                        place: crate::mcp::ConfigSource::Global,
                        entry: "{}".to_owned(),
                        target: String::new(),
                        secrets: Vec::new(),
                        origin: crate::mcp_tools::ServerOrigin::Catalog,
                        origin_url: None,
                        forget_credentials: false,
                        fingerprint: None,
                    },
                },
                ActionKind::McpSetup,
            ),
            (
                PermissionDetail::LanguageServer {
                    plugin: "repo-ls@market".to_owned(),
                    name: "r".to_owned(),
                    command: "r-ls".to_owned(),
                    args: vec!["--stdio".to_owned()],
                    env: Vec::new(),
                    sent: Vec::new(),
                    fingerprint: None,
                },
                ActionKind::LanguageServer,
            ),
        ];
        for (detail, action) in cases {
            assert_eq!(
                classify(&detail, &facts),
                Route::AskMaster(Risk::Action(action)),
                "{detail:?}"
            );
        }
    }

    #[test]
    fn リポジトリのプラグインの_bin_に同じ名前がある安全のコマンドは表で通さない() {
        let safe = Route::Safe(SafeKind::RootEdit);
        assert_eq!(unless_repository_program(safe, false), safe);
        assert_eq!(
            unless_repository_program(safe, true),
            Route::AskMaster(Risk::Command(CommandRisk::RepositoryProgram))
        );
        // もう判定に回る物は、そのまま（わけを変えない）。
        let push = Route::AskMaster(Risk::Command(CommandRisk::Known(RiskyCommand::GitPush)));
        assert_eq!(unless_repository_program(push, true), push);
    }

    #[test]
    fn 安全の表のコマンドはどれも種類が決まっている() {
        for (words, known) in COMMANDS {
            let expected = match known.class() {
                CommandClass::ReadOnly => Route::Safe(SafeKind::ReadOnlyCommand(*known)),
                CommandClass::Check => Route::Safe(SafeKind::CheckCommand(*known)),
            };
            // `sed -n` は、行を選んで出すだけの式があるときだけ通す。
            let script = match known {
                KnownCommand::SedPrint => " 1p",
                _ => "",
            };
            let text = format!("{}{script}", words.join(" "));
            assert_eq!(run(&text), expected, "{words:?}");
        }
    }

    #[test]
    fn 危ないコマンドの表は安全の表と重ならない() {
        for (words, risky) in RISKY_COMMANDS {
            assert_eq!(
                command_risk(&words.join(" ")),
                Some(CommandRisk::Known(*risky)),
                "{words:?}"
            );
        }
    }

    fn outside(path: &str) -> OutsideFacts {
        OutsideFacts {
            path: PathBuf::from(path),
            network: false,
        }
    }

    #[test]
    fn 外に書くのはいつも判定に回り_どこかを判定への文のために分ける() {
        use crate::outside_reads::Access;
        let write = |target: OutsideFacts, home: Option<&str>| {
            classify(
                &PermissionDetail::Write {
                    path: target.path.to_string_lossy().into_owned(),
                    content: "x".to_owned(),
                    overwrites: false,
                },
                &Facts {
                    git_dir: true,
                    worktree: Some(own("member")),
                    file: Some(FileTarget::Outside(target)),
                    args: None,
                    home: home.map(PathBuf::from),
                },
            )
        };
        let ask = |place| Route::AskMaster(Risk::Outside(Access::Write, place));
        assert_eq!(
            write(outside("/tmp/notes.txt"), Some(HOME)),
            ask(OutsidePlace::Plain)
        );
        for (path, kind) in [
            ("/Users/someone/.zshrc", SensitivePath::ShellConfig),
            ("/Users/someone/.gitconfig", SensitivePath::GitConfig),
            ("/Users/someone/.ssh/config", SensitivePath::Secrets),
            ("/Users/someone/.aws/credentials", SensitivePath::Secrets),
            (
                "/Users/someone/.claude/settings.json",
                SensitivePath::AgentConfig,
            ),
            (
                "/Users/someone/.claude/plugins/marketplaces/m/p/scripts/run.sh",
                SensitivePath::AgentConfig,
            ),
            (
                "/Users/someone/Library/LaunchAgents/x.plist",
                SensitivePath::LaunchAgents,
            ),
            (
                "/Users/someone/.config/gh/hosts.yml",
                SensitivePath::Secrets,
            ),
            (
                "/Users/someone/.config/git/config",
                SensitivePath::GitConfig,
            ),
            // ホームの外でも、名前で分かる物（ほかのリポジトリのビルドの定義など）。
            ("/srv/other/Cargo.toml", SensitivePath::BuildDefinition),
        ] {
            assert_eq!(
                write(outside(path), Some(HOME)),
                ask(OutsidePlace::Sensitive(kind)),
                "{path}"
            );
        }
        // ホームが分からなければ、ホームの直下かもしれない。
        assert_eq!(
            write(outside("/tmp/notes.txt"), None),
            ask(OutsidePlace::Sensitive(SensitivePath::HomeRoot))
        );
        assert_eq!(
            write(
                OutsideFacts {
                    path: PathBuf::from("smb://nas/share/a.txt"),
                    network: true
                },
                Some(HOME)
            ),
            ask(OutsidePlace::Network)
        );
    }

    #[test]
    fn 外を読むのに確かめが要るのは機微な場所とネットワークの場所だけ() {
        let home = Some(Path::new(HOME));
        let place = |path: &str, walks: bool| outside_read_place(&outside(path), home, walks);
        // ふつうの外・ほかのリポジトリのビルドの定義・CI の設定・.git は、読むだけなら確かめない。
        for path in [
            "/tmp/notes.txt",
            "/srv/other/Cargo.toml",
            "/srv/other/.github/workflows/ci.yml",
            "/srv/other/.git/HEAD",
            "/Users/someone/work/other/src/main.rs",
            "/Users/someone",
        ] {
            assert_eq!(place(path, false), None, "{path}");
        }
        for (path, kind) in [
            ("/Users/someone/.ssh/id_ed25519", SensitivePath::Secrets),
            ("/Users/someone/.zshrc", SensitivePath::ShellConfig),
            (
                "/Users/someone/.claude/CLAUDE.md",
                SensitivePath::AgentConfig,
            ),
            ("/srv/other/.env", SensitivePath::Secrets),
            ("/srv/other/certs/server.pem", SensitivePath::Secrets),
        ] {
            assert_eq!(
                place(path, false),
                Some(OutsidePlace::Sensitive(kind)),
                "{path}"
            );
        }
        // ホームフォルダそのものかその上を下までたどって探すのは確かめる（並べるだけは確かめない）。
        for path in ["/Users/someone", "/Users", "/"] {
            assert_eq!(
                place(path, true),
                Some(OutsidePlace::Sensitive(SensitivePath::HomeRoot)),
                "{path}"
            );
        }
        assert_eq!(place("/Users/someone/work", true), None);
        // ホームが分からなければ、いつも確かめる。ネットワークの場所もいつも確かめる。
        assert_eq!(
            outside_read_place(&outside("/tmp/x"), None, false),
            Some(OutsidePlace::Sensitive(SensitivePath::HomeRoot))
        );
        assert_eq!(
            outside_read_place(
                &OutsideFacts {
                    path: PathBuf::from("smb://nas/x"),
                    network: true
                },
                home,
                false
            ),
            Some(OutsidePlace::Network)
        );
        // 確かめの要る読みは、1 段目の表でも同じ所で判定に回る（表は通さない）。
        let read = PermissionDetail::ReadOutside {
            tool: crate::permission::ReadTool::Read,
            path: "/Users/someone/.ssh/id_ed25519".to_owned(),
        };
        assert_eq!(
            classify(
                &read,
                &Facts {
                    file: Some(FileTarget::Outside(outside(
                        "/Users/someone/.ssh/id_ed25519"
                    ))),
                    home: Some(PathBuf::from(HOME)),
                    ..in_worktree()
                }
            ),
            Route::AskMaster(Risk::Outside(
                crate::outside_reads::Access::Read,
                OutsidePlace::Sensitive(SensitivePath::Secrets)
            ))
        );
    }

    #[test]
    fn 資格情報と履歴とキーチェーンとブラウザのプロファイルは外の機微な場所() {
        let home = Path::new(HOME);
        let cases = [
            ("/Users/someone/.git-credentials", SensitivePath::Secrets),
            ("/Users/someone/.netrc", SensitivePath::Secrets),
            ("/Users/someone/.npmrc", SensitivePath::Secrets),
            ("/Users/someone/.pypirc", SensitivePath::Secrets),
            ("/Users/someone/.cargo/credentials", SensitivePath::Secrets),
            (
                "/Users/someone/.cargo/credentials.toml",
                SensitivePath::Secrets,
            ),
            ("/Users/someone/.zsh_history", SensitivePath::ShellHistory),
            ("/Users/someone/.bash_history", SensitivePath::ShellHistory),
            (
                "/Users/someone/.python_history",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/.zsh_sessions/x.history",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/.local/share/fish/fish_history",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/Library/Keychains/login.keychain-db",
                SensitivePath::Keychains,
            ),
            (
                "/Users/someone/Library/Application Support/Google/Chrome/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/Firefox/Profiles/a/logins.json",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Safari/History.db",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Cookies/Cookies.binarycookies",
                SensitivePath::BrowserData,
            ),
            // 名前が `_history` で終わらない履歴。
            ("/Users/someone/.zhistory", SensitivePath::ShellHistory),
            ("/Users/someone/.histfile", SensitivePath::ShellHistory),
            (
                "/Users/someone/.bash_sessions/x.history",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/Library/Application Support/nushell/history.txt",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/.config/nushell/history.txt",
                SensitivePath::ShellHistory,
            ),
            (
                "/Users/someone/.local/share/atuin/history.db",
                SensitivePath::ShellHistory,
            ),
            // ほかのブラウザ。
            (
                "/Users/someone/Library/Application Support/Chromium/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/Vivaldi/Default/Login Data",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/com.operasoftware.Opera/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/Google/Chrome Beta/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/Google/Chrome Canary/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/Library/Application Support/BraveSoftware/Brave-Browser/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/.config/chromium/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/.config/google-chrome/Default/Cookies",
                SensitivePath::BrowserData,
            ),
            (
                "/Users/someone/.mozilla/firefox/a/logins.json",
                SensitivePath::BrowserData,
            ),
        ];
        for (path, kind) in cases {
            // 読むのも、書くのも機微な場所。
            assert_eq!(
                outside_read_place(&outside(path), Some(home), false),
                Some(OutsidePlace::Sensitive(kind)),
                "{path}"
            );
            assert_eq!(
                outside_write_place(&outside(path), Some(home)),
                OutsidePlace::Sensitive(kind),
                "{path}"
            );
        }
        // `~/.cargo` のほかのファイルは今までどおり（読むのは確かめず、書くのはビルドの定義）。
        assert_eq!(
            outside_read_place(
                &outside("/Users/someone/.cargo/config.toml"),
                Some(home),
                false
            ),
            None
        );
        assert_eq!(
            outside_write_place(&outside("/Users/someone/.cargo/config.toml"), Some(home)),
            OutsidePlace::Sensitive(SensitivePath::BuildDefinition)
        );
        // 履歴の名前は、ホームの直下だけ（リポジトリの中の `x_history` は機微な場所にしない）。
        assert_eq!(
            outside_read_place(
                &outside("/Users/someone/work/app/search_history"),
                Some(home),
                false
            ),
            None
        );
        // ホームの下でない同じ名前は、ホームの表に当たらない。
        assert_eq!(
            outside_read_place(&outside("/srv/Library/Keychains/x"), Some(home), false),
            None
        );
    }

    #[test]
    fn 作業フォルダに_git_のディレクトリが無ければ_git_のコマンドを安全とみなさない() {
        let facts = Facts {
            git_dir: false,
            ..in_worktree()
        };
        for text in [
            "git status",
            "git diff --stat",
            "git log --oneline",
            "git show HEAD",
            "cat a.txt; git status",
            "'git' status | head -n 5",
        ] {
            assert_eq!(
                classify(&command(text), &facts),
                Route::AskMaster(Risk::Command(CommandRisk::NoGitDir)),
                "{text}"
            );
            assert!(
                matches!(classify(&command(text), &in_worktree()), Route::Safe(_)),
                "{text}"
            );
        }
        // git を動かさない物は変わらない。
        for text in ["ls", "rg git src", "cargo test"] {
            assert!(
                matches!(classify(&command(text), &facts), Route::Safe(_)),
                "{text}"
            );
        }
    }

    #[test]
    fn 根の直下で_git_のディレクトリを形作る物とフックと_git_の設定は安全とみなさない() {
        let route = |relative: &str, git_dir: bool| {
            let facts = Facts {
                file: Some(file_in(FileRoot::Workspace, PROJECT, relative)),
                git_dir,
                ..in_worktree()
            };
            let write = PermissionDetail::Write {
                path: relative.to_owned(),
                content: String::new(),
                overwrites: false,
            };
            classify(&write, &facts)
        };
        for (relative, kind) in [
            ("HEAD", SensitivePath::GitDir),
            ("head", SensitivePath::GitDir),
            ("config", SensitivePath::GitDir),
            ("commondir", SensitivePath::GitDir),
            ("objects/info/keep", SensitivePath::GitDir),
            ("refs/heads/.keep", SensitivePath::GitDir),
            ("hooks/anything", SensitivePath::GitDir),
            ("tools/git/post-index-change", SensitivePath::GitDir),
            ("scripts/pre-commit", SensitivePath::GitDir),
            (".gitconfig", SensitivePath::GitConfig),
            ("tools/.gitconfig.local", SensitivePath::GitConfig),
            (".pre-commit-config.yaml", SensitivePath::GitDir),
            (".pre-commit-config.yml", SensitivePath::GitDir),
            ("tools/prek.toml", SensitivePath::GitDir),
            ("tools/lefthook.yml", SensitivePath::GitDir),
            (".lefthook.toml", SensitivePath::GitDir),
            (".config/lefthook-local.json", SensitivePath::GitDir),
            (".lintstagedrc", SensitivePath::GitDir),
            (".lintstagedrc.json", SensitivePath::GitDir),
            ("tools/lint-staged.config.mjs", SensitivePath::GitDir),
            (".simple-git-hooks.cjs", SensitivePath::GitDir),
            (".huskyrc.js", SensitivePath::GitDir),
            (".local-overcommit.yml", SensitivePath::GitDir),
            (".git-hooks/pre_commit/x.rb", SensitivePath::GitDir),
        ] {
            let ask = Route::AskMaster(Risk::SensitivePath(kind));
            assert_eq!(route(relative, false), ask, "{relative}");
            // `.git` があれば、根の直下の形だけで判定に回さない。フックの名前と git の設定は変わらない。
            let layout = !relative.contains("tools/")
                && !relative.contains("scripts/")
                && !relative.starts_with('.');
            let expected = if layout {
                Route::Safe(SafeKind::RootEdit)
            } else {
                ask
            };
            assert_eq!(route(relative, true), expected, "{relative}");
        }
        for relative in [
            "config/app.yml",
            "src/config",
            "src/hooks/use_state.ts",
            "src/objects/a.rs",
            "head.txt",
            "docs/lefthook.md/a.txt",
            "src/lint_staged.rs",
            ".gitignore",
        ] {
            assert_eq!(
                route(relative, false),
                Route::Safe(SafeKind::RootEdit),
                "{relative}"
            );
        }
    }
}
