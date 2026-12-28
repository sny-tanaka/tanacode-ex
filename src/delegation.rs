//! 確認の 1 段目の判定（判定の表の正本）。人が決めた許しで通らなかった確認は、まずこの表を通ります。
//!
//! 表は確認を次の 3 つに分けます（`Route`）。
//!
//! - 安全（`Safe`）: 聞かずに通します。作業フォルダ・追加フォルダ・一時フォルダの中の書き換え、安全なコマンド
//!   （`command_policy`）、公開ページの取得です。
//! - 判定（`AskMaster`）: 危うさの種類（`Risk`）を付けて AI に回します。チャンネルのメンバー（とその子）は
//!   チャンネルマスターが、ほかのエージェントは判定役（`judge`）が答えます。
//! - 取り消せない操作（`AskHuman`）: チャンネルのメンバー（とその子）はチャンネルマスターに、ほかのエージェントは
//!   人に聞きます。一覧は `irreversible` が持ちます。
//!
//! 作業フォルダの外: 新しく作る物は判定に、書き換えと設定のファイルは人に回します。読む物はツールの準備が確かめずに通し、
//! 機微な場所とネットワークの場所だけを `PermissionDetail::ReadOutside` として回します（どこが機微かは
//! `outside_read_place` が正本で、ツールの準備とこの表が同じ関数を使う）。中か外かは `place` が決めます。
//!
//! 判定は `PermissionDetail` とツールの準備で分かった型の事実（`Facts`）だけから決め、Provider を知りません。
//! 判定の流れは `docs/architecture.md` の「チャンネルマスターが確認に答える」にあります。

use crate::command_policy::{Checked, Outcome, Site, site};
use crate::irreversible::Irreversible;
use crate::permission::PermissionDetail;
use std::path::{Component, Path, PathBuf};

/// 確認を誰が答えるか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// 明らかに安全。どのエージェントでも、聞かずにすぐ通す。
    Safe(SafeKind),
    /// 2 段目（チャンネルのメンバーならマスターのエージェント）に、中身と危うさの種類を渡して判断させる。
    AskMaster(Risk),
    /// 取り消せない操作。人が打った文ではっきり頼んだ物のほかは、チャンネルのメンバーならチャンネルマスターに、
    /// ほかのエージェントなら人に聞く。
    AskHuman(Irreversible),
}

impl Route {
    /// 「このセッションで許可」とスキルの `allowed-tools` では通さず、毎回確認する物か。取り消せない操作と、
    /// 名前か引数から公開や反映かもしれないスクリプト。
    pub(crate) fn always_asks(self) -> bool {
        matches!(
            self,
            Self::AskHuman(_) | Self::AskMaster(Risk::Command(CommandRisk::ScriptArgument))
        )
    }
}

/// 明らかに安全な物の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SafeKind {
    /// 作業フォルダ・追加フォルダ・一時フォルダの中のファイルの作成と書き換え（機微なパスを除く）。
    RootEdit,
    /// 安全の表で通ったコマンド（`command_policy`）。
    Command,
    /// 公開のサイトとこの Mac の中のページの取得。
    PublicPage,
}

/// 決まりの表が付ける危うさの種類。マスターに判断の材料として渡します。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Risk {
    /// 書き換えとコマンドのほかの操作（子エージェント・MCP・ターミナル・ブラウザ・PR へのコメントなど）。
    Action(ActionKind),
    /// 書く先が分からない（ファイルのツールの準備が書く先を決められなかった）。
    OutsideWorktree,
    /// 根（作業フォルダ・追加フォルダ）の外を読む・書く（`place` が外と決めた先）。外に書くのはいつも、読むのは
    /// 機微な場所とネットワークの場所だけがここに来ます。どこかは `OutsidePlace`。
    Outside(crate::outside_reads::Access, OutsidePlace),
    /// 作業フォルダの中にあっても危ないパス。
    SensitivePath(SensitivePath),
    /// 明らかに安全とは言えないコマンド。
    Command(CommandRisk),
    /// 取り消せない操作（`Route::AskHuman`）。表は付けません。人が依頼の文で頼んでいない物を、`runtime` がこの種類で
    /// チャンネルマスターに聞きます。
    Irreversible(Irreversible),
}

/// 判定できなかった確認をどうするか。後ろほど重い。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Unjudged {
    /// 取り消せるので通す。
    Allow,
    /// コミットしていない変更やブランチが失われるか、ほかの人に見える。断って理由をエージェントに返す。
    Refuse,
    /// 取り消せない操作（`irreversible`）を隠しているかもしれない。人に聞く。
    AskHuman,
}

impl Risk {
    /// 取り消せない操作か、そうかもしれない操作か（マスターへの依頼の文で、答え方の決まりを厳しくする）。
    pub(crate) fn irreversible(self) -> bool {
        matches!(
            self,
            Self::Irreversible(_) | Self::Command(CommandRisk::ScriptArgument)
        )
    }

    pub(crate) fn unjudged(self, detail: &PermissionDetail) -> Unjudged {
        match self {
            Self::Irreversible(_) => Unjudged::AskHuman,
            Self::Command(risk) => risk.unjudged(),
            Self::SensitivePath(path) => path.unjudged(),
            // 新しく作る物と、秘密の無い場所を読む物。
            Self::Outside(_, OutsidePlace::Plain | OutsidePlace::Network) => Unjudged::Allow,
            Self::Outside(_, OutsidePlace::Sensitive(_)) | Self::OutsideWorktree => {
                Unjudged::AskHuman
            }
            Self::Action(action) => match action {
                ActionKind::McpTool => match detail {
                    PermissionDetail::McpTool { tool, .. }
                        if crate::irreversible::reads_only(tool) =>
                    {
                        Unjudged::Allow
                    }
                    _ => Unjudged::AskHuman,
                },
                ActionKind::Delegate
                | ActionKind::Workflow
                | ActionKind::McpResource
                | ActionKind::PostComment
                | ActionKind::Browser
                | ActionKind::BrowserLeave
                | ActionKind::WebFetch
                | ActionKind::Setting => Unjudged::Allow,
                // 中で何でも動かせるか、判定なしに通すツールを増やす。
                ActionKind::Skill
                | ActionKind::McpServer
                | ActionKind::McpSetup
                | ActionKind::Terminal
                | ActionKind::BrowserScript
                | ActionKind::BrowserUpload
                | ActionKind::LanguageServer => Unjudged::AskHuman,
            },
        }
    }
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
    /// MCP サーバーの設定を足す・直す・消す（秘密の値を渡す物は人に聞く。`McpChange::sends_secret`）。
    McpSetup,
    /// リポジトリが入れたプラグインの言語サーバーを初めて起こす（プラグインのコマンドを動かす）。
    LanguageServer,
}

/// 明らかに安全とは言えないコマンドの、危うさの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandRisk {
    /// 表で危ないと分かっているコマンド（共有のブランチへの push・外へ送る物など）。
    Known(RiskyCommand),
    /// 部分に分けて読めない書き方か、値の決まらない語がある。
    ShellSyntax,
    /// 表に無いコマンド。
    Unknown,
    /// 許すオプションの一覧に無い使い方。
    UnsafeOption,
    /// 作業フォルダと一時フォルダの外を指す引数。
    OutsidePathArgument,
    /// 作業フォルダの中の機微なパスを書き換える。
    SensitivePath(SensitivePath),
    /// 作業フォルダか一時フォルダの全部を消す。
    WholeFolder,
    /// コマンドの動き方か探す場所を変える環境変数（`PATH`・`GIT_*` など）を決める。
    Environment,
    /// 引数か、同じ文の中で書いたファイルのプログラムが、画面に出すだけとは言えない。
    InlineCode,
    /// 同じく、計算と今のフォルダの下のファイルの読み書きだけに見える。
    LocalCode,
    /// 環境変数を全部出す（鍵が入っていることが多い）。
    AllVariables,
    /// 外から取った物を動かす。
    Downloaded,
    /// 安全の表にある名前でも、リポジトリから来たプラグインの `bin/` に同じ名前の物がある（ほかに無ければそちらが動く。
    /// `delegation_facts::from_repository_bin` が見る）。
    RepositoryProgram,
    /// git を動かすフォルダに git のディレクトリ（`.git`）が無い。git は作業フォルダの中のファイルを設定として読むことがあり、
    /// 設定に書かれたコマンドが動く。
    NoGitDir,
    /// スクリプトに渡した名前の一部に、公開や反映を表す語がある（`run.sh publish_with_images`）。関数の名前を渡しただけの
    /// こともあるので判定に回し、決まらなければ人に聞く。スクリプトの名前か引数が `release` の語だけで当たる物も同じ。
    ScriptArgument,
    /// 作業フォルダへ写すか展開する物の名前を、動かす前に全部は一覧できない（標準入力から読むアーカイブなど）。エージェントの
    /// 設定を書き換えるかもしれない。
    UnlistedFiles,
}

impl CommandRisk {
    pub(crate) fn unjudged(self) -> Unjudged {
        match self {
            Self::Known(command) => command.unjudged(),
            Self::SensitivePath(path) => path.unjudged(),
            // 動かすプログラムの場所や設定を変えるだけの物は、リポジトリのスクリプトと同じに扱う。
            Self::Unknown | Self::LocalCode | Self::Environment => Unjudged::Allow,
            Self::WholeFolder => Unjudged::Refuse,
            Self::ShellSyntax
            | Self::UnsafeOption
            | Self::OutsidePathArgument
            | Self::InlineCode
            | Self::AllVariables
            | Self::Downloaded
            | Self::RepositoryProgram
            | Self::NoGitDir
            | Self::ScriptArgument
            | Self::UnlistedFiles => Unjudged::AskHuman,
        }
    }
}

impl RiskyCommand {
    fn unjudged(self) -> Unjudged {
        match self {
            Self::Install | Self::GitHub => Unjudged::Allow,
            // 共有のブランチへの push・作業中の変更を捨てる物・ブランチと worktree の削除。
            Self::GitPush
            | Self::GitRewrite
            | Self::Remove
            | Self::DeleteBranch(_)
            | Self::RemoveWorktree(_)
            | Self::RemoveWorktreeFolder(_) => Unjudged::Refuse,
            Self::Network | Self::Privilege => Unjudged::AskHuman,
        }
    }
}

impl SensitivePath {
    /// ほかのコマンドの動きを変える物は通さない。
    fn unjudged(self) -> Unjudged {
        match self {
            Self::Secrets | Self::AgentConfig | Self::CiConfig | Self::BuildDefinition => {
                Unjudged::Allow
            }
            _ => Unjudged::AskHuman,
        }
    }

    /// 鍵やパスワードが入っている場所か（読むだけでも人に聞く）。
    pub(crate) fn holds_secrets(self) -> bool {
        matches!(
            self,
            Self::Secrets | Self::Keychains | Self::BrowserData | Self::ShellHistory
        )
    }
}

/// 表で危ないと分かっているコマンド。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RiskyCommand {
    /// `git push`（外へ送る。取り消しにくい）。
    GitPush,
    /// git の履歴・ブランチ・作業中の変更・設定を変えるか捨てる（`reset`・`clean`・`branch`・`checkout`・`stash` など）。
    GitRewrite,
    /// ファイルを消す（`rm`・`rmdir`・`trash`・`unlink`）。
    Remove,
    /// 外とやり取りする（`curl`・`wget`・`ssh`・`scp`・`rsync`・`nc`・`gh`）。
    Network,
    /// GitHub の PR と issue を作るか直す（後から直せる）。
    GitHub,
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

/// 判定に使う、ツールの準備の段階で分かった型の事実。分からない物は `None` や偽にし、安全とはみなしません。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// ファイルのツールなら、読む・書く先（根の中か外か。`place` が決めた物）。
    pub file: Option<FileTarget>,
    /// 根の外の先が一時フォルダの中か。
    pub temporary: bool,
    /// コマンドを部分に分けて調べた結果（`command_policy::check`）。
    pub command: Option<Checked>,
    /// ターミナルに打つ文にある、取り消せない操作かもしれない部分（`command_policy::irreversible_in`）。
    pub typed: Option<Outcome>,
    /// 根の直下に git が必ず先に読むディレクトリ（`.git`）があるか（`delegation_facts::has_git_dir`）。
    pub git_dir: bool,
    /// ホームフォルダ（シンボリックリンクを解いたもの）。ホームの下の機微な場所（`~/.ssh`・シェルの設定など）を見分けるのに
    /// 使う。分からない（`None`）ときはファイルの書き換えを安全とみなさない。
    pub home: Option<PathBuf>,
    /// ユーザーが登録した、確認なしに書いてよい `.claude/` の下のフォルダ（`output_folders`）。
    pub output_folders: Vec<String>,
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
    if let Some(kind) = crate::irreversible::of_detail(detail) {
        return Route::AskHuman(kind);
    }
    // ワイルドカードを使わない。種類が増えたら、ここに判定を書くまでビルドが通らない。
    match detail {
        PermissionDetail::Write { overwrites, .. } => classify_file(facts, *overwrites),
        PermissionDetail::Edit { .. } => classify_file(facts, true),
        // 外を読む確認は、機微な場所かネットワークの場所のときだけ出る（普通の外はツールの準備が確認なしに通す）。
        // どこかは、ツールの準備と同じ関数（`outside_read_place`）で決め直す（事実が無ければ普通の外として判定に回す）。
        PermissionDetail::ReadOutside { tool, .. } => {
            let place = match &facts.file {
                Some(FileTarget::Outside(outside)) => {
                    outside_read_place(outside, facts.home.as_deref(), tool.walks())
                }
                Some(FileTarget::Root(_)) | None => None,
            };
            match place.unwrap_or(OutsidePlace::Plain) {
                OutsidePlace::Sensitive(kind) if kind.holds_secrets() => {
                    Route::AskHuman(Irreversible::ReadSecret)
                }
                place => Route::AskMaster(Risk::Outside(crate::outside_reads::Access::Read, place)),
            }
        }
        PermissionDetail::Command { .. } => match facts.command.as_ref().map(|it| it.outcome) {
            Some(Outcome::Safe) => Route::Safe(SafeKind::Command),
            Some(Outcome::Judge(risk)) => Route::AskMaster(Risk::Command(risk)),
            Some(Outcome::Human(kind)) => Route::AskHuman(kind),
            None => Route::AskMaster(Risk::Command(CommandRisk::ShellSyntax)),
        },
        PermissionDetail::Terminal { .. } => match facts.typed {
            Some(Outcome::Human(kind)) => Route::AskHuman(kind),
            Some(Outcome::Judge(risk)) => Route::AskMaster(Risk::Command(risk)),
            Some(Outcome::Safe) | None => ask(ActionKind::Terminal),
        },
        PermissionDetail::WebFetch { url, .. } => match site(url) {
            Site::Local | Site::Public => Route::Safe(SafeKind::PublicPage),
            Site::Unclear => ask(ActionKind::WebFetch),
        },
        PermissionDetail::Delegate { .. } => ask(ActionKind::Delegate),
        PermissionDetail::Workflow { .. } => ask(ActionKind::Workflow),
        PermissionDetail::McpServer { .. } => ask(ActionKind::McpServer),
        PermissionDetail::McpTool { .. } => ask(ActionKind::McpTool),
        PermissionDetail::McpResource { .. } => ask(ActionKind::McpResource),
        PermissionDetail::PostComment { .. } => ask(ActionKind::PostComment),
        PermissionDetail::Browser { .. } => ask(ActionKind::Browser),
        PermissionDetail::BrowserScript { .. } => ask(ActionKind::BrowserScript),
        PermissionDetail::BrowserUpload { .. } => ask(ActionKind::BrowserUpload),
        PermissionDetail::BrowserLeave { .. } => ask(ActionKind::BrowserLeave),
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

/// ファイルの書き換え。作業フォルダ・追加フォルダ・一時フォルダの中で、機微なパスでなければ安全（ビルドの定義は
/// 普段の開発で直すので安全とする）。根の外は、新しく作る物を判定に、書き換えと設定のファイルを人に回す。
fn classify_file(facts: &Facts, overwrites: bool) -> Route {
    let home = facts.home.as_deref();
    let file = match &facts.file {
        Some(FileTarget::Root(file)) => file,
        Some(FileTarget::Outside(outside)) => {
            let git = sensitive_path(&outside.path) == Some(SensitivePath::GitDir);
            return if facts.temporary && !git {
                Route::Safe(SafeKind::RootEdit)
            } else if !facts.temporary && (overwrites || changes_settings(outside, home)) {
                Route::AskHuman(Irreversible::OutsideChange)
            } else {
                Route::AskMaster(Risk::Outside(
                    crate::outside_reads::Access::Write,
                    outside_write_place(outside, home),
                ))
            };
        }
        None => return Route::AskMaster(Risk::OutsideWorktree),
    };
    if leaves_root(&file.relative) {
        return Route::AskMaster(Risk::OutsideWorktree);
    }
    match sensitive_target(file, home, facts.git_dir, &facts.output_folders) {
        Some(SensitivePath::BuildDefinition) | None => Route::Safe(SafeKind::RootEdit),
        Some(kind) => Route::AskMaster(Risk::SensitivePath(kind)),
    }
}

/// 根の外の先が、新しく作るだけでもほかの物の動きを変える場所（シェルの設定・ログインのたびに動く物など）か。
pub(crate) fn changes_settings(outside: &OutsideFacts, home: Option<&Path>) -> bool {
    matches!(
        outside_write_place(outside, home),
        OutsidePlace::Sensitive(kind)
            if !matches!(kind, SensitivePath::BuildDefinition | SensitivePath::CiConfig)
    )
}

/// 書く先が機微な場所か。根からの相対パスだけでなく、根そのもの（絶対パス）とホームフォルダからの位置も見る
/// （根が `~/.ssh` やホームフォルダそのものなら、根からの相対パスはふつうの名前に見えるため）。
/// 作業フォルダの、登録した成果物の置き場（`output_folders`）の中は、エージェントの設定とはみなさない。
pub(crate) fn sensitive_target(
    file: &FileFacts,
    home: Option<&Path>,
    git_dir: bool,
    output_folders: &[String],
) -> Option<SensitivePath> {
    let is_output = file.root == FileRoot::Workspace
        && crate::output_folders::covers(output_folders, &file.relative);
    if let Some(kind) = sensitive_path(&file.relative).filter(|_| !is_output) {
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
pub(crate) fn git_layout_at_root(relative: &Path) -> bool {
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
pub(crate) fn sensitive_path(relative: &Path) -> Option<SensitivePath> {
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

/// 表で見つけた危ないコマンドを、worktree・ブランチを消すものなら細かい種類に分けます（`args` は表の語のあとの引数、
/// `own` は確認を出したエージェント自身の worktree。無ければ、どれも自身の物とみなさない）。どれもすぐ通さないのは同じで、
/// マスターに見せる説明だけが変わる。
pub(crate) fn refine(
    risky: RiskyCommand,
    args: &[String],
    own: Option<&OwnWorktree>,
) -> RiskyCommand {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderKind;

    /// 本体のリポジトリ `/repo` に作った、この名前の worktree。
    fn own(name: &str) -> OwnWorktree {
        OwnWorktree {
            name: name.to_owned(),
            root: PathBuf::from("/repo"),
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
                file: Some(file_in(FileRoot::Workspace, PROJECT, path)),
                home: Some(PathBuf::from(HOME)),
                ..Facts::default()
            },
        )
    }

    #[test]
    fn worktree_とブランチを消すコマンドは誰のものかを見分け_どれもすぐ通さない() {
        // 確認を出したのは、本体のリポジトリ `/repo` の worktree `coder`（ブランチ `tanacode/coder`）で働くエージェント。
        // 作業フォルダは `/repo/.tanacode/worktrees/coder` で、相対パスはそこから見る。
        let refined = |text: &str, own_name: &str| {
            let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
            let (command, args) = match words[0].as_str() {
                "git" => (RiskyCommand::GitRewrite, &words[2..]),
                _ => (RiskyCommand::Remove, &words[1..]),
            };
            refine(command, args, Some(&own(own_name)))
        };
        let risk = |text: &str| refined(text, "coder");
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
            refined("git branch -D tanacode/coder", "member"),
            DeleteBranch(Whose::Other)
        );
        assert_eq!(
            refined(
                "git worktree remove /repo/.tanacode/worktrees/coder",
                "member"
            ),
            RemoveWorktree(Whose::Other)
        );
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
            file: Some(file_in(FileRoot::Workspace, PROJECT, "src/a.rs")),
            home: Some(PathBuf::from(HOME)),
            ..Facts::default()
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
                file: Some(file_in(FileRoot::Added, root_dir, relative)),
                home: Some(PathBuf::from(HOME)),
                ..Facts::default()
            },
        )
    }

    #[test]
    fn 登録した成果物の置き場は_作業フォルダの中だけで安全とする() {
        let write = |root, root_dir: &str, relative: &str, folders: &[&str]| {
            let detail = PermissionDetail::Write {
                path: relative.to_owned(),
                content: "x".to_owned(),
                overwrites: false,
            };
            classify(
                &detail,
                &Facts {
                    git_dir: true,
                    file: Some(file_in(root, root_dir, relative)),
                    home: Some(PathBuf::from(HOME)),
                    output_folders: folders.iter().map(|&folder| folder.to_owned()).collect(),
                    ..Facts::default()
                },
            )
        };
        let folders = [".claude/design-briefs"];
        let brief = ".claude/design-briefs/feature/x.md";
        let config = Route::AskMaster(Risk::SensitivePath(SensitivePath::AgentConfig));
        // 既定は空で、今までどおり確かめる。
        assert_eq!(write(FileRoot::Workspace, "/repo", brief, &[]), config);
        for root in ["/repo", "/repo/.tanacode/worktrees/member"] {
            let route = write(FileRoot::Workspace, root, brief, &folders);
            assert_eq!(route, Route::Safe(SafeKind::RootEdit), "{root}");
        }
        for (root, root_dir, relative) in [
            (FileRoot::Workspace, "/repo", ".claude/settings.json"),
            (FileRoot::Workspace, "/repo", ".claude/agents/a.md"),
            (
                FileRoot::Workspace,
                "/repo",
                ".claude/design-briefs/CLAUDE.md",
            ),
            (
                FileRoot::Workspace,
                "/repo",
                ".claude/design-briefs/hooks/a.sh",
            ),
            (
                FileRoot::Workspace,
                "/repo",
                ".claude/design-briefs/settings.json",
            ),
            // 追加フォルダと、作業フォルダがホームそのもののとき（`~/.claude` の下になる）。
            (FileRoot::Added, "/repo", brief),
            (FileRoot::Workspace, HOME, brief),
        ] {
            let route = write(root, root_dir, relative, &folders);
            assert_eq!(route, config, "{root_dir} {relative}");
        }
        // 置き場の中でも、ほかの理由で確かめる物はそのまま。
        let secret = write(
            FileRoot::Workspace,
            "/repo",
            ".claude/design-briefs/.env",
            &folders,
        );
        assert_eq!(
            secret,
            Route::AskMaster(Risk::SensitivePath(SensitivePath::Secrets))
        );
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
            file: Some(file_in(FileRoot::Workspace, PROJECT, "src/a.rs")),
            ..Facts::default()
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
            // ビルドの定義は普段の開発で直すので通す。
            let want = if kind == SensitivePath::BuildDefinition {
                Route::Safe(SafeKind::RootEdit)
            } else {
                Route::AskMaster(Risk::SensitivePath(kind))
            };
            assert_eq!(write_to(path), want, "{path:?}");
        }
    }

    #[test]
    fn 根の外へ出るか書く先の分からない書き換えは安全とみなさない() {
        let detail = PermissionDetail::Write {
            path: "a.txt".to_owned(),
            content: "x".to_owned(),
            overwrites: false,
        };
        let facts = |root, relative: &str| Facts {
            git_dir: true,
            file: Some(file_in(root, PROJECT, relative)),
            home: Some(PathBuf::from(HOME)),
            ..Facts::default()
        };
        for facts in [
            facts(FileRoot::Workspace, "../a.txt"),
            facts(FileRoot::Workspace, "/etc/hosts"),
            facts(FileRoot::Workspace, ""),
            facts(FileRoot::Workspace, "."),
            facts(FileRoot::Added, "../a.txt"),
            Facts {
                git_dir: true,
                file: None,
                home: Some(PathBuf::from(HOME)),
                ..Facts::default()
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
            file: Some(file_in(root, PROJECT, relative)),
            home: Some(PathBuf::from(HOME)),
            ..Facts::default()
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
        let facts = Facts::default();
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
                    judged: Some(Box::new(("ls".to_owned(), Vec::new()))),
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
                PermissionDetail::BrowserLeave { url: url() },
                ActionKind::BrowserLeave,
            ),
            (
                PermissionDetail::WebFetch {
                    host: "192.168.0.1".to_owned(),
                    url: "http://192.168.0.1/".to_owned(),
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
        // 公開ページの取得は通し、この Mac のファイルを外へ送る物は人に聞く。
        let fetch = PermissionDetail::WebFetch {
            host: "docs.rs".to_owned(),
            url: "https://docs.rs/serde".to_owned(),
        };
        assert_eq!(classify(&fetch, &facts), Route::Safe(SafeKind::PublicPage));
        let upload = PermissionDetail::BrowserUpload {
            url: url(),
            paths: vec!["a".to_owned()],
        };
        assert_eq!(
            classify(&upload, &facts),
            Route::AskHuman(Irreversible::SendFile)
        );
        // 調べられなかったコマンドは通さない。
        let command = PermissionDetail::Command {
            command: "ls".to_owned(),
            timeout_secs: 1,
            background: false,
        };
        assert_eq!(
            classify(&command, &facts),
            Route::AskMaster(Risk::Command(CommandRisk::ShellSyntax))
        );
    }

    fn outside(path: &str) -> OutsideFacts {
        OutsideFacts {
            path: PathBuf::from(path),
            network: false,
        }
    }

    #[test]
    fn 外は新しく作る物だけ判定に回し_書き換えと設定のファイルは人に聞く() {
        use crate::outside_reads::Access;
        let write = |target: OutsideFacts, overwrites: bool, temporary: bool| {
            classify(
                &PermissionDetail::Write {
                    path: target.path.to_string_lossy().into_owned(),
                    content: "x".to_owned(),
                    overwrites,
                },
                &Facts {
                    file: Some(FileTarget::Outside(target)),
                    temporary,
                    home: Some(PathBuf::from(HOME)),
                    ..Facts::default()
                },
            )
        };
        let ask = |place| Route::AskMaster(Risk::Outside(Access::Write, place));
        let human = Route::AskHuman(Irreversible::OutsideChange);
        let plain = || outside("/srv/notes.txt");
        assert_eq!(write(plain(), false, false), ask(OutsidePlace::Plain));
        assert_eq!(write(plain(), true, false), human);
        // 一時フォルダの中は作業フォルダと同じ。git の設定だけは判定に回す。
        let temp = || outside("/tmp/x/notes.txt");
        assert_eq!(write(temp(), true, true), Route::Safe(SafeKind::RootEdit));
        assert_eq!(
            write(outside("/tmp/x/.git/config"), true, true),
            ask(OutsidePlace::Sensitive(SensitivePath::GitDir))
        );
        for path in [
            "/Users/someone/.zshrc",
            "/Users/someone/.gitconfig",
            "/Users/someone/.ssh/config",
            "/Users/someone/.aws/credentials",
            "/Users/someone/.claude/settings.json",
            "/Users/someone/Library/LaunchAgents/x.plist",
            "/Users/someone/.config/gh/hosts.yml",
            "/Users/someone/.config/git/config",
        ] {
            assert_eq!(write(outside(path), false, false), human, "{path}");
        }
        assert_eq!(
            write(outside("/srv/other/Cargo.toml"), false, false),
            ask(OutsidePlace::Sensitive(SensitivePath::BuildDefinition))
        );
        // ネットワークの場所。
        let share = OutsideFacts {
            path: PathBuf::from("smb://nas/share/a.txt"),
            network: true,
        };
        assert_eq!(write(share, false, false), ask(OutsidePlace::Network));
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
                    ..Facts::default()
                }
            ),
            Route::AskHuman(Irreversible::ReadSecret)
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
    fn 根の直下で_git_のディレクトリを形作る物とフックと_git_の設定は安全とみなさない() {
        let route = |relative: &str, git_dir: bool| {
            let facts = Facts {
                file: Some(file_in(FileRoot::Workspace, PROJECT, relative)),
                git_dir,
                home: Some(PathBuf::from(HOME)),
                ..Facts::default()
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
