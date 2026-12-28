//! コマンドの安全の表（正本はここと下のモジュールだけ）。
//!
//! コマンドを `shell_script` で部分に分け、部分ごとに次のどれかに決めます。全体はいちばん重い部分で決まります。
//!
//! - 安全: 読むだけの物・公開ページの取得・作業フォルダと一時フォルダの中の作成と削除・普段の開発のコマンド・
//!   自分のブランチへのコミットと通常の push。
//! - 判定: 表に無い物・読めない書き方・表に無いオプション（`CommandRisk`）。
//! - 人に聞く: 取り消せない操作（`irreversible`）。
//!
//! 変数・`cd`・埋め込んだコマンドの出力は値が決まる物だけを追います。`if` や `&&` で値が分かれるときはどの値も調べます。
//! 値が決まらない語があれば安全とみなしません。
//!
//! リポジトリのスクリプト・ビルド・テストは安全とします。中で何をするかは調べないため、サンドボックスの代わりには
//! なりません。
//!
//! - `options`: 許すオプションの一覧で引数を分ける。
//! - `readers`: 読むだけのコマンドの表。
//! - `tables`: 取り消せない操作・開発の道具・環境変数・URL の表。
//! - `inline`: `sed`・`awk`・`python3 -c` の短いプログラム。
//! - `files`: パスの調べ方と、ファイルを作る・移す・消すコマンド。
//! - `bulk`: フォルダごと写す・展開する物の中身の調べ方。
//! - `programs`: シェル・パッケージ・通信のコマンド。
//! - `git`: git のコマンド。

mod bulk;
mod files;
mod git;
mod inline;
mod options;
mod programs;
mod readers;
mod tables;
#[cfg(test)]
mod tests;

pub(crate) use tables::{Site, irreversible_patterns, site};

use crate::command_places::Surroundings;
use crate::delegation::CommandRisk;
use crate::irreversible::Irreversible;
use crate::shell_script::{self, Atom, Item, Join, Kind, Node, Redirect, Script, Word};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// 調べた結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Safe,
    Judge(CommandRisk),
    Human(Irreversible),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Checked {
    pub outcome: Outcome,
    /// 判定が必要だった部分の種類（`docker build` など。「このセッションで許可」の単位）。種類で表せない部分があれば
    /// `None` で、同じ文だけを許す。
    pub kinds: Option<BTreeSet<String>>,
    /// 名前で呼んだプログラム（パスで書いた物を除く）。
    pub programs: BTreeSet<String>,
    /// 読むだけの操作とは言えないか（ファイルや git の状態を変えるか、別のプログラムを動かす）。
    pub changes: bool,
}

/// 作業フォルダで動かすコマンドを調べます。
pub(crate) fn check(command: &str, around: &Surroundings) -> Checked {
    let mut checker = Checker::new(around);
    let mut state = State {
        vars: BTreeMap::new(),
        cwds: Some(vec![around.workspace.clone()]),
    };
    checker.text(&mut state, command, &Stream::default());
    checker.finish()
}

/// 動くフォルダの分からない文（ターミナルに打つ文）に、取り消せない操作か、そうかもしれないスクリプトの引数があるか。
/// ほかの理由は返さない（ターミナルの操作として判定に回るため）。
pub(crate) fn irreversible_in(command: &str, around: &Surroundings) -> Option<Outcome> {
    let mut checker = Checker::new(around);
    let mut state = State {
        vars: BTreeMap::new(),
        cwds: None,
    };
    checker.text(&mut state, command, &Stream::default());
    match checker.finish().outcome {
        found @ (Outcome::Human(_) | Outcome::Judge(CommandRisk::ScriptArgument)) => Some(found),
        Outcome::Judge(_) | Outcome::Safe => None,
    }
}

/// 値の分からない所に置く文字。コマンドの文には来ない（`shell_script` が制御文字を断る）。
const UNKNOWN: char = '\0';
/// 一覧を出すコマンドの出力の代わりに使う名前。
const ITEM: &str = "tanacode-item";
/// 数になる展開の代わりに使う値。
const NUMBER: &str = "7777777";
/// `$!` の代わりに使う値。
const JOB: &str = "7777778";
/// 1 つの語が取りうる値の数の上限。
const MAX_VALUES: usize = 64;
/// 語の値の組み合わせの数の上限。
const MAX_COMBINATIONS: usize = 256;
/// 1 回に調べる部分の数の上限。
const MAX_PARTS: usize = 4_000;
/// 入れ子の深さの上限。
const MAX_DEPTH: usize = 24;
/// 制御の入れ子の深さの上限（`eval` などで読み直した文の分も数える）。
const MAX_NESTED: usize = 48;
/// 文の途中で切り替えたブランチを覚える名前（変数の名前には来ない文字を使う）。
const CURRENT_BRANCH: &str = "@branch";
/// 外から取った物の保存先を覚えておく数の上限。
const MAX_FETCHED: usize = 2_000;
/// コマンドが外から取って置いたファイル。後のコマンドで動かすときに判定に回す。アプリの間だけ覚える。
static FETCHED: std::sync::LazyLock<std::sync::Mutex<BTreeSet<PathBuf>>> =
    std::sync::LazyLock::new(Default::default);

fn fetched_files() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    FETCHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 1 回に調べるパスの数の上限。
const MAX_PATHS: usize = 10_000;
/// パスの数の上限を超えた後も、後ろの部分がそれぞれ調べられるパスの数。引数の多いコマンドの後ろに続く
/// 取り消せない操作を見落とさないようにする。
const LATER_PATHS: usize = 100;
/// 1 つのコマンドの、値の組み合わせの数と引数の数を掛けた物の上限。
const MAX_WORDS: usize = 20_000;
/// 変数の数の上限。
const MAX_VARIABLES: usize = 200;
/// 1 つの変数の値の長さの合計の上限。
const MAX_VARIABLE_BYTES: usize = 16_000;
/// 1 つの語の値の長さの合計の上限。
const MAX_WORD_BYTES: usize = 1_000_000;
/// 調べる時間の上限。遅いファイルシステムでもエージェントを待たせ続けない。
const MAX_TIME: std::time::Duration = std::time::Duration::from_secs(3);

fn known(text: &str) -> bool {
    !text.contains(UNKNOWN)
}

/// 変数と今いるフォルダ。
#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    /// この文の中で決めた変数の取りうる値（分からなければ `None`）。
    vars: BTreeMap<String, Option<Vec<String>>>,
    /// 今いるかもしれないフォルダ（分からなければ `None`）。
    cwds: Option<Vec<PathBuf>>,
}

impl State {
    /// どちらの状態もありうるときの状態にする。
    fn merge(&mut self, other: &State) {
        let names: BTreeSet<String> = self.vars.keys().chain(other.vars.keys()).cloned().collect();
        for name in names {
            // 片方だけで決めた変数は、もう片方では空か、外から来た値。
            let missing = || {
                if name == CURRENT_BRANCH {
                    None
                } else if inherited(&name) {
                    Some(vec![String::new(), UNKNOWN.to_string()])
                } else {
                    Some(vec![String::new()])
                }
            };
            let mine = self.vars.get(&name).cloned().unwrap_or_else(missing);
            let theirs = other.vars.get(&name).cloned().unwrap_or_else(missing);
            let both = mine.zip(theirs).map(|(mut mine, theirs)| {
                mine.extend(theirs);
                mine.sort();
                mine.dedup();
                mine
            });
            self.vars
                .insert(name, both.filter(|values| values.len() <= MAX_VALUES));
        }
        self.cwds = self
            .cwds
            .take()
            .zip(other.cwds.clone())
            .map(|(mut mine, theirs)| {
                mine.extend(theirs);
                mine.sort();
                mine.dedup();
                mine
            })
            .filter(|cwds| cwds.len() <= 8);
    }

    /// 別のシェルで動いた文が切り替えたブランチを引き継ぐ（変数とフォルダは戻るが、ブランチは戻らない）。
    fn carry(&mut self, inner: &State) {
        let switched = inner.vars.get(CURRENT_BRANCH);
        if switched == self.vars.get(CURRENT_BRANCH) {
            return;
        }
        let both = self
            .vars
            .get(CURRENT_BRANCH)
            .cloned()
            .flatten()
            .zip(switched.cloned().flatten())
            .map(|(mut mine, theirs)| {
                mine.extend(theirs);
                mine
            });
        self.vars.insert(CURRENT_BRANCH.to_owned(), both);
    }
}

/// 文の外から値が来る変数か。
fn inherited(name: &str) -> bool {
    [
        "HOME", "PWD", "OLDPWD", "TMPDIR", "RANDOM", "SECONDS", "LINENO", "UID", "PPID",
    ]
    .contains(&name)
        || std::env::var_os(name).is_some()
}

fn merge_into(all: &mut Option<State>, more: Option<State>) {
    match (all.as_mut(), more) {
        (Some(all), Some(more)) => all.merge(&more),
        (None, more) => *all = more,
        (Some(_), None) => {}
    }
}

/// コマンドの出力（次のコマンドの入力）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Stream {
    /// 1 つずつの取りうる値（分からなければ `None`）。
    items: Option<Vec<String>>,
    /// ファイルやコマンドの中身を含むか。
    data: bool,
    /// 全文（分からなければ `None`）。
    text: Option<String>,
}

impl Stream {
    /// 中身の分からない出力。
    fn data() -> Self {
        Self {
            data: true,
            ..Self::default()
        }
    }

    fn items(items: Vec<String>) -> Self {
        Self {
            items: Some(items),
            ..Self::default()
        }
    }

    fn empty() -> Self {
        Self::items(Vec::new())
    }

    /// 数や日付のような、パスにもオプションにもならない短い値。
    fn token() -> Self {
        Self::items(vec![NUMBER.to_owned()])
    }
}

/// 引数のパスをどう使うか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// パスではない。
    Ignore,
    /// 名前や大きさだけを見る。
    Meta,
    Read,
    /// 下のフォルダまで読む。
    Walk,
    /// 作るか書き換える。
    Write,
    /// フォルダを作る。
    Make,
    Delete,
}

/// 1 つのコマンドの、引数の並びの組み合わせ。
///
/// 語を足すたびに並びを作り直すと語の数の 2 乗の時間がかかるので、選び方が 1 通りの語はその場で後ろに足します。
/// 時間の上限はここでは確かめません。途中でやめると後ろの語の秘密の変数を見落とすためです。
struct Combinations {
    lists: Vec<Vec<String>>,
    /// 組み合わせの数。多すぎる並びを `lists` から捨てた後も数え続ける。
    count: usize,
    /// いちばん長い並びの語の数。
    longest: usize,
    /// 並びに書いた語の数（テストで調べた量を確かめる）。
    #[cfg(test)]
    copied: usize,
}

impl Combinations {
    fn new(lists: Vec<Vec<String>>) -> Self {
        let mut new = Self {
            count: lists.len(),
            longest: lists.iter().map(Vec::len).max().unwrap_or_default(),
            #[cfg(test)]
            copied: lists.iter().map(Vec::len).sum(),
            lists,
        };
        new.trim();
        new
    }

    /// 語が多すぎれば最初の並びだけを調べる。残りは作り続けない。
    fn trim(&mut self) {
        if self.too_many() {
            self.lists.truncate(1);
        }
    }

    /// 次の語の取りうる値を後ろに足す。組み合わせが多すぎれば、分からない値 1 つにする。
    fn push(&mut self, values: Vec<Vec<String>>) {
        if self.count * values.len() > MAX_COMBINATIONS {
            for list in &mut self.lists {
                list.push(UNKNOWN.to_string());
                #[cfg(test)]
                {
                    self.copied += 1;
                }
            }
            self.longest += 1;
        } else {
            self.count *= values.len();
            self.longest += values.iter().map(Vec::len).max().unwrap_or_default();
            if let [only] = values.as_slice() {
                for list in &mut self.lists {
                    list.extend_from_slice(only);
                    #[cfg(test)]
                    {
                        self.copied += only.len();
                    }
                }
            } else {
                self.lists = self
                    .lists
                    .iter()
                    .flat_map(|head| {
                        values
                            .iter()
                            .map(move |tail| head.iter().chain(tail).cloned().collect())
                    })
                    .collect();
                #[cfg(test)]
                {
                    self.copied += self.lists.iter().map(Vec::len).sum::<usize>();
                }
            }
        }
        self.trim();
    }

    fn too_many(&self) -> bool {
        self.count * self.longest > MAX_WORDS
    }
}

struct Checker<'a> {
    around: &'a Surroundings,
    documents: Vec<Word>,
    human: Option<Irreversible>,
    judge: Option<CommandRisk>,
    kinds: BTreeSet<String>,
    /// 種類で表せない部分があった。
    exact_only: bool,
    programs: BTreeSet<String>,
    /// 読むだけではない部分があった。
    changes: bool,
    /// 今調べている部分の種類。
    kind: String,
    /// 外から取った物をファイルに書いたかもしれない。
    fetched: bool,
    /// 外から取るコマンドを動かした数。
    fetches: usize,
    /// この文の中で書いたファイルとその中身（分からなければ `None`）。
    written: BTreeMap<PathBuf, Option<String>>,
    /// 秘密らしい名前の変数を使った。
    secret_used: bool,
    /// 秘密らしい値を入れた変数。
    secret_vars: BTreeSet<String>,
    /// ファイルの中身を読んで出すコマンドを動かした。
    file_read: bool,
    /// 今の文の語にファイルの中身を埋め込んだ。
    file_embedded: bool,
    /// ファイルの中身を入れた変数。
    file_vars: BTreeSet<String>,
    /// 今の文は失敗しない（後ろの `&&` は必ず動く）。
    certain: bool,
    /// 今の文が失敗したときの状態（`cd` と、ブランチの切り替え）。
    failure: Option<State>,
    /// `break` と `continue` で抜けたときの状態。
    left: Option<State>,
    /// `trap` の中で使う変数。後で変えると、調べたときと違う値で動く。
    trapped: BTreeSet<String>,
    /// 埋め込んだ文の中でブランチを切り替えた。
    branch_lost: bool,
    /// ここまでにフォルダを消すか移したかもしれない（今あるフォルダへの `cd` も失敗しうる）。
    touched: bool,
    /// この文の中で作るか移すか写したリンクがありうる場所。調べた時点と違う所を指しうるので、下の読み書きを安全としない。
    suspects: BTreeSet<PathBuf>,
    /// この文の中で消した物。同じ場所に別の物を置ける。
    removed: BTreeSet<PathBuf>,
    /// この文の中で作るか書き換えた物。
    made: BTreeSet<PathBuf>,
    /// この文の中で写したか展開した物の、元と先。
    copies: BTreeSet<(bulk::Origin, PathBuf)>,
    /// この文の中で作ったアーカイブと、入れた物（元と、中での名前）。`None` は、今ある中身を捨てて作り直す印。
    packs: BTreeSet<(PathBuf, Option<(PathBuf, PathBuf)>)>,
    /// `find -name` で絞った名前（[`ITEM`] の代わりに入る物）。
    item_names: Vec<String>,
    /// `*` を `.` で始まる名前にも当てる設定にした。
    dots: bool,
    /// 外から来た物を展開した。今は無い名前の読み書きを安全としない。
    moved: bool,
    /// 今いるフォルダを移した。
    cwd_lost: bool,
    /// 今調べているパスは、書く名前がそのまま分かる 1 つのファイルかフォルダ（登録した成果物の置き場に書いてよい書き方）。
    single: bool,
    /// 空白を含む名前を作った。一覧の出力を分けて渡すと別の名前になる。
    spaced: bool,
    /// `read` の前に `IFS` を空でない値にした。
    splits_input: bool,
    /// ブランチを切り替えたか取り込んだ。今は無いフォルダの中の読み書きを安全としない。
    updated: bool,
    nested: usize,
    depth: usize,
    parts: usize,
    paths: usize,
    /// ここまでのパスは調べる。[`Self::allow_paths`] が後ろの部分のために増やす。
    path_limit: usize,
    started: std::time::Instant,
}

impl<'a> Checker<'a> {
    fn new(around: &'a Surroundings) -> Self {
        Self {
            around,
            documents: Vec::new(),
            human: None,
            judge: None,
            kinds: BTreeSet::new(),
            exact_only: false,
            programs: BTreeSet::new(),
            changes: false,
            kind: String::new(),
            fetched: false,
            fetches: 0,
            written: BTreeMap::new(),
            secret_used: false,
            secret_vars: BTreeSet::new(),
            file_read: false,
            file_embedded: false,
            file_vars: BTreeSet::new(),
            certain: false,
            failure: None,
            left: None,
            trapped: BTreeSet::new(),
            branch_lost: false,
            touched: false,
            suspects: BTreeSet::new(),
            removed: BTreeSet::new(),
            made: BTreeSet::new(),
            copies: BTreeSet::new(),
            packs: BTreeSet::new(),
            item_names: Vec::new(),
            dots: false,
            moved: false,
            cwd_lost: false,
            single: false,
            spaced: false,
            splits_input: false,
            updated: false,
            nested: 0,
            depth: 0,
            parts: 0,
            paths: 0,
            path_limit: MAX_PATHS,
            started: std::time::Instant::now(),
        }
    }

    /// 部分の数か時間の上限を超えたか。超えたら文を調べるのをやめ、安全とせずに判定に回す。
    ///
    /// パスの数の上限では文を調べるのをやめない。後ろの取り消せない操作を人に聞けなくなるため。
    fn is_over(&self) -> bool {
        self.parts > MAX_PARTS || self.started.elapsed() > MAX_TIME
    }

    /// これ以上パスを調べないか。調べ残した物は安全としない。
    fn paths_over(&self) -> bool {
        self.paths > self.path_limit || self.is_over()
    }

    /// パスを 1 つ数え、調べてよいかを返す。調べない分は数えない（後ろの部分の分が残る）。
    fn take_path(&mut self) -> bool {
        if self.paths <= self.path_limit {
            self.paths += 1;
        }
        !self.paths_over()
    }

    /// 部分を調べ始める前に、そこで調べられるパスの数を確かめる。全体でも上限の 2 倍まで。
    fn allow_paths(&mut self) {
        let wanted = (self.paths + LATER_PATHS).min(2 * MAX_PATHS);
        self.path_limit = self.path_limit.max(wanted);
    }

    fn finish(mut self) -> Checked {
        // 上限で抜ける所や、中の文だけが上限に達した所が、理由を残していないことがある。調べ残しを安全としない。
        if self.is_over() || self.paths > MAX_PATHS {
            self.unreadable();
        }
        let outcome = match (self.human, self.judge) {
            (Some(kind), _) => Outcome::Human(kind),
            (None, Some(risk)) => Outcome::Judge(risk),
            (None, None) => Outcome::Safe,
        };
        Checked {
            outcome,
            kinds: (!self.exact_only).then_some(self.kinds),
            programs: self.programs,
            changes: self.changes,
        }
    }

    fn ask_human(&mut self, kind: Irreversible) {
        self.human.get_or_insert(kind);
    }

    /// 判定に回す。判定できなかったときの扱いが重い理由を優先して残す。`ScriptArgument` はほかの理由より優先する。
    /// 別の理由で上書きすると、CLI の分類器だけで決まることがある（`runtime::cli_judges`）。
    fn ask_judge(&mut self, risk: CommandRisk) {
        if self.judge.is_none_or(|known| {
            known != CommandRisk::ScriptArgument
                && (risk == CommandRisk::ScriptArgument || known.unjudged() < risk.unjudged())
        }) {
            self.judge = Some(risk);
        }
        // 中身で働きが決まる物は、同じ文だけを許す。
        self.exact_only |= matches!(
            risk,
            CommandRisk::InlineCode
                | CommandRisk::LocalCode
                | CommandRisk::Downloaded
                | CommandRisk::AllVariables
                | CommandRisk::ScriptArgument
                | CommandRisk::UnlistedFiles
        );
        if self.kind.is_empty() {
            self.exact_only = true;
        } else {
            self.kinds.insert(self.kind.clone());
        }
    }

    /// 読めない所。「このセッションで許可」は同じ文だけに効かせる。
    fn unreadable(&mut self) {
        self.ask_judge(CommandRisk::ShellSyntax);
        self.exact_only = true;
    }

    fn text(&mut self, state: &mut State, text: &str, stdin: &Stream) -> Stream {
        self.depth += 1;
        let parsed = shell_script::parse(text)
            .ok()
            .filter(|_| self.depth <= MAX_DEPTH);
        let out = match parsed {
            Some(parsed) => {
                let outer = std::mem::replace(&mut self.documents, parsed.documents);
                let out = self.script(state, &parsed.script, stdin);
                self.documents = outer;
                out
            }
            None => {
                self.unreadable();
                Stream::data()
            }
        };
        self.depth -= 1;
        out
    }

    fn script(&mut self, state: &mut State, script: &Script, stdin: &Stream) -> Stream {
        self.nested += 1;
        let out = if self.nested > MAX_NESTED {
            self.unreadable();
            Stream::data()
        } else {
            self.items(state, script, stdin)
        };
        self.nested -= 1;
        out
    }

    fn items(&mut self, state: &mut State, script: &Script, stdin: &Stream) -> Stream {
        let mut out = Stream::empty();
        // 前の文が失敗して後ろの `&&` が動かなかったときの状態。
        let mut stopped: Option<State> = None;
        let mut before = state.clone();
        for item in script {
            if self.is_over() {
                self.unreadable();
                return Stream::data();
            }
            let failure = self.failure.take();
            let found = match item.join {
                Join::Always => {
                    merge_into(&mut stopped, failure);
                    if let Some(other) = stopped.take() {
                        state.merge(&other);
                    }
                    before = state.clone();
                    self.item(state, item, stdin)
                }
                Join::And => {
                    if !self.certain {
                        merge_into(&mut stopped, Some(state.clone()));
                    }
                    merge_into(&mut stopped, failure);
                    self.item(state, item, stdin)
                }
                Join::Or => {
                    let mut failed = before.clone();
                    failed.merge(state);
                    merge_into(&mut stopped, failure);
                    if let Some(other) = &stopped {
                        failed.merge(other);
                    }
                    let found = self.item(&mut failed, item, stdin);
                    if exits(item) {
                        // 失敗した道はここで終わる。
                        stopped = None;
                    } else {
                        state.merge(&failed);
                        let failure = self.failure.take();
                        merge_into(&mut stopped, failure);
                    }
                    self.certain = false;
                    found
                }
            };
            out = if script.len() == 1 {
                found
            } else {
                Stream {
                    data: out.data || found.data,
                    ..Stream::default()
                }
            };
        }
        let failure = self.failure.take();
        merge_into(&mut stopped, failure);
        if let Some(other) = stopped {
            state.merge(&other);
            self.certain = false;
        }
        out
    }

    fn item(&mut self, state: &mut State, item: &Item, stdin: &Stream) -> Stream {
        self.certain = false;
        if let [only] = item.stages.as_slice() {
            return self.node(state, only, stdin);
        }
        let mut input = stdin.clone();
        for (at, stage) in item.stages.iter().enumerate() {
            let mut inner = state.clone();
            input = self.node(&mut inner, stage, &input);
            self.failure = None;
            state.carry(&inner);
            // zsh ではパイプの最後のコマンドが今のシェルで動く。
            if at + 1 == item.stages.len() && inner != *state {
                state.merge(&inner);
            }
        }
        self.certain = false;
        input
    }

    /// 繰り返しの中身を、状態が変わらなくなるまで調べる。
    fn repeat(&mut self, state: &mut State, mut body: impl FnMut(&mut Self, &mut State)) {
        let outer = self.left.take();
        for round in 0.. {
            let before = state.clone();
            let marks = self.marks();
            body(self, state);
            state.merge(&before);
            // `break` と `continue` で抜けた所から後ろへ続く。
            if let Some(left) = self.left.take() {
                state.merge(&left);
            }
            if *state == before && self.marks() == marks {
                self.left = outer;
                return;
            }
            if round >= 4 {
                // 回るたびに変わる値は、分からない物として扱う。
                for (name, values) in &mut state.vars {
                    if before.vars.get(name) != Some(values) {
                        *values = None;
                    }
                }
                if state.cwds != before.cwds {
                    state.cwds = None;
                }
            }
            if round > 12 || self.is_over() {
                self.unreadable();
                self.left = outer;
                return;
            }
        }
    }

    /// 前の部分がした事の覚え。繰り返しの 2 周目の結果を変える。
    fn marks(&self) -> ([bool; 8], usize) {
        (
            [
                self.touched,
                self.moved,
                self.updated,
                self.fetched,
                self.spaced,
                self.branch_lost,
                self.cwd_lost,
                self.dots,
            ],
            self.suspects.len()
                + self.removed.len()
                + self.written.len()
                + self.made.len()
                + self.copies.len()
                + self.packs.len(),
        )
    }

    fn node(&mut self, state: &mut State, node: &Node, stdin: &Stream) -> Stream {
        self.parts += 1;
        if self.is_over() {
            self.unreadable();
            return Stream::data();
        }
        self.kind = String::new();
        self.allow_paths();
        let mut input = stdin.clone();
        for redirect in &node.redirects {
            input = self.redirect(state, redirect, input);
        }
        let fetches = self.fetches;
        let out = self.kind_of_node(state, &node.kind, &input);
        for redirect in &node.redirects {
            if let Redirect::Write(word) = redirect {
                let paths: Vec<String> = self.word(state, word).into_iter().flatten().collect();
                self.note_written(state, &paths, out.text.clone(), self.fetches > fetches);
            }
        }
        // 書き出しは失敗しうる。制御の文は中の最後の文と成否が違うことがある。
        if !node.redirects.is_empty() || !matches!(node.kind, Kind::Simple { .. }) {
            self.certain = false;
        }
        out
    }

    fn kind_of_node(&mut self, state: &mut State, kind: &Kind, input: &Stream) -> Stream {
        match kind {
            Kind::Simple { assigns, words } => self.simple(state, assigns, words, input),
            Kind::Group { body, subshell } => {
                if *subshell {
                    let mut inner = state.clone();
                    let out = self.script(&mut inner, body, input);
                    state.carry(&inner);
                    out
                } else {
                    self.script(state, body, input)
                }
            }
            Kind::For { name, words, body } => {
                let values = words.as_ref().and_then(|words| {
                    let values: Vec<String> = words
                        .iter()
                        .flat_map(|word| self.word(state, word))
                        .flatten()
                        .collect();
                    (values.len() <= MAX_VALUES && values.iter().all(|value| known(value)))
                        .then_some(values)
                });
                self.set(state, name, values, false);
                self.repeat(state, |checker, state| {
                    checker.script(state, body, input);
                });
                Stream::data()
            }
            Kind::Loop { condition, body } => {
                self.repeat(state, |checker, state| {
                    checker.script(state, condition, input);
                    checker.script(state, body, input);
                });
                Stream::data()
            }
            Kind::If { arms, otherwise } => {
                let mut ends = Vec::new();
                for (condition, body) in arms {
                    self.script(state, condition, input);
                    let mut inner = state.clone();
                    self.script(&mut inner, body, input);
                    if !always_exits(body) {
                        ends.push(inner);
                    }
                }
                let mut inner = state.clone();
                self.script(&mut inner, otherwise, input);
                if !always_exits(otherwise) {
                    ends.push(inner);
                }
                if let Some(first) = ends.pop() {
                    *state = first;
                    for end in &ends {
                        state.merge(end);
                    }
                }
                Stream::data()
            }
            Kind::Case { word, arms } => {
                let _ = self.word(state, word);
                let start = state.clone();
                for (patterns, body) in arms {
                    for pattern in patterns {
                        let _ = self.word(&start, pattern);
                    }
                    let mut inner = start.clone();
                    self.script(&mut inner, body, input);
                    state.merge(&inner);
                }
                Stream::data()
            }
        }
    }

    /// 書いたファイルの中身を覚える。`fetched` は外から取った物を書いたか。
    fn note_written(
        &mut self,
        state: &State,
        paths: &[String],
        text: Option<String>,
        fetched: bool,
    ) {
        for path in paths.iter().filter(|path| known(path)) {
            for cwd in state.cwds.iter().flatten() {
                let Some(path) = self.around.absolute(cwd, path) else {
                    continue;
                };
                let path = self.resolved(&path);
                if fetched {
                    let mut files = fetched_files();
                    if files.len() >= MAX_FETCHED {
                        files.pop_first();
                    }
                    files.insert(path);
                } else {
                    self.written.insert(path, text.clone());
                }
            }
        }
    }

    fn redirect(&mut self, state: &State, redirect: &Redirect, input: Stream) -> Stream {
        match redirect {
            Redirect::Read(word) => {
                self.file_read = true;
                for path in self.word(state, word).into_iter().flatten() {
                    self.path(state, &path, Role::Read);
                }
                Stream::data()
            }
            Redirect::Write(word) => {
                for path in self.word(state, word).into_iter().flatten() {
                    self.write_one(state, &path, Role::Write);
                }
                input
            }
            Redirect::Document(slot) => {
                let word = self.documents.get(*slot).cloned().unwrap_or_default();
                self.literal(state, &word)
            }
            Redirect::Text(word) => self.literal(state, word),
        }
    }

    /// 文の中に書いた入力。
    fn literal(&mut self, state: &State, word: &Word) -> Stream {
        let used = std::mem::take(&mut self.secret_used);
        let texts = self.texts(state, word);
        if std::mem::replace(&mut self.secret_used, used) {
            self.ask_human(Irreversible::ReadSecret);
        }
        match texts.as_slice() {
            [only] if known(only) => {
                let line = only.trim_end_matches('\n');
                Stream {
                    items: (!line.contains('\n')).then(|| vec![line.to_owned()]),
                    data: false,
                    text: Some(only.clone()),
                }
            }
            _ => Stream::data(),
        }
    }

    /// 語の取りうる値。波括弧と変数の中の空白で 1 つの語がいくつもの語になることがある。
    fn word(&mut self, state: &State, word: &Word) -> Vec<Vec<String>> {
        let mut lists: Vec<Vec<String>> = vec![Vec::new()];
        for word in shell_script::braces(word) {
            // zsh は `=cargo` を cargo の場所に置き換える。
            if let [Atom::Char('=', false), second, ..] = word.as_slice()
                && !matches!(second, Atom::Char('=' | '~', _))
            {
                self.unreadable();
            }
            // 引用符の無い変数と埋め込みは、中の空白で語が分かれる。
            let exposed = word
                .iter()
                .any(|atom| matches!(atom, Atom::Var(_, false) | Atom::Sub(_, false)));
            let written = word
                .iter()
                .filter(|atom| matches!(atom, Atom::Char(c, _) if c.is_whitespace()))
                .count();
            let mut next = Vec::new();
            for text in self.texts(state, &word) {
                let blanks = text.chars().filter(|c| c.is_whitespace()).count();
                let splits = exposed && (blanks > written || text.is_empty());
                let parts: Vec<String> = if splits {
                    text.split_whitespace().map(str::to_owned).collect()
                } else {
                    vec![text]
                };
                // 空白で分けるかは sh と zsh で違う。
                if parts.len() > 1 {
                    self.unreadable();
                }
                for list in &lists {
                    next.push(list.iter().chain(&parts).cloned().collect());
                }
            }
            if next.len() > MAX_COMBINATIONS {
                next = vec![vec![UNKNOWN.to_string()]];
            }
            lists = next;
        }
        lists
    }

    fn texts(&mut self, state: &State, word: &[Atom]) -> Vec<String> {
        let mut found = vec![String::new()];
        for atom in word {
            let values = match atom {
                Atom::Char(c, _) => {
                    for text in &mut found {
                        text.push(*c);
                    }
                    continue;
                }
                Atom::Number => vec![NUMBER.to_owned()],
                Atom::Job => vec![JOB.to_owned()],
                Atom::Math(names) => {
                    self.calculated(state, names);
                    vec![NUMBER.to_owned()]
                }
                Atom::Opaque => vec![UNKNOWN.to_string()],
                Atom::Part(name) => {
                    self.note_used(state, name);
                    vec![UNKNOWN.to_string()]
                }
                Atom::Process(script) => {
                    self.embedded(state, script);
                    vec!["/dev/fd/9".to_owned()]
                }
                Atom::Sub(script, _) => {
                    let out = self.embedded(state, script);
                    out.text
                        .map(|text| vec![text.trim_end_matches('\n').to_owned()])
                        .or(out.items)
                        .filter(|items| !items.is_empty() && !self.may_split(items))
                        .unwrap_or_else(|| vec![UNKNOWN.to_string()])
                }
                Atom::Var(name, _) => self.variable(state, name),
            };
            found = found
                .iter()
                .flat_map(|text| values.iter().map(move |value| format!("{text}{value}")))
                .collect();
            let length: usize = found.iter().map(String::len).sum();
            if found.len() > MAX_VALUES || length > MAX_WORD_BYTES {
                found = vec![UNKNOWN.to_string()];
            }
        }
        found
    }

    /// 一覧の名前に空白があり、分けると別の名前になるかもしれないか。
    fn may_split(&self, items: &[String]) -> bool {
        self.spaced && items.iter().any(|item| item.contains(ITEM))
    }

    /// 計算に使う変数。値に添え字があれば、シェルはその中のコマンドを動かす。
    fn calculated(&mut self, state: &State, names: &[String]) {
        let risky = names.iter().any(|name| match state.vars.get(name) {
            None => false,
            Some(None) => true,
            Some(Some(values)) => values
                .iter()
                .any(|value| !known(value) || value.contains('[')),
        });
        if risky {
            self.unreadable();
        }
    }

    /// 埋め込んだコマンドを、外側の調べ方を変えずに調べる。
    fn embedded(&mut self, state: &State, script: &Script) -> Stream {
        let kind = std::mem::take(&mut self.kind);
        let certain = self.certain;
        let used = self.secret_used;
        let embedded = self.file_embedded;
        let read = std::mem::take(&mut self.file_read);
        let mut inner = state.clone();
        let out = self.script(&mut inner, script, &Stream::default());
        self.file_embedded = embedded | std::mem::replace(&mut self.file_read, read);
        self.branch_lost |= inner.vars.get(CURRENT_BRANCH) != state.vars.get(CURRENT_BRANCH);
        self.kind = kind;
        self.certain = certain;
        self.secret_used = used;
        out
    }

    /// 値を使う変数が、秘密らしい物か、ファイルの中身を入れた物か。
    fn note_used(&mut self, state: &State, name: &str) {
        let inherited = !state.vars.contains_key(name) && crate::masking::secret_name(name);
        self.secret_used |= inherited || self.secret_vars.contains(name);
        self.file_embedded |= self.file_vars.contains(name);
    }

    fn variable(&mut self, state: &State, name: &str) -> Vec<String> {
        self.note_used(state, name);
        let unknown = || vec![UNKNOWN.to_string()];
        if let Some(values) = state.vars.get(name) {
            return values
                .clone()
                .filter(|values| !values.is_empty())
                .unwrap_or_else(unknown);
        }
        let path = |path: &Path| vec![path.to_string_lossy().into_owned()];
        match name {
            "HOME" => self.around.home.as_deref().map_or_else(unknown, path),
            "TMPDIR" => self
                .around
                .temps
                .first()
                .map_or_else(unknown, |temp| path(temp)),
            "PWD" => state.cwds.as_ref().map_or_else(unknown, |cwds| {
                cwds.iter()
                    .map(|cwd| cwd.to_string_lossy().into_owned())
                    .collect()
            }),
            "RANDOM" | "SECONDS" | "LINENO" | "UID" | "PPID" => vec![NUMBER.to_owned()],
            _ => unknown(),
        }
    }

    fn set(&mut self, state: &mut State, name: &str, values: Option<Vec<String>>, exported: bool) {
        let only = match values.as_deref() {
            Some([only]) => Some(only.as_str()),
            _ => None,
        };
        if tables::changes_programs(name, only, exported) {
            self.ask_judge(CommandRisk::Environment);
            self.exact_only = true;
        }
        // zsh の `read 'x?…'` や `export 'x[1]=…'` は別の変数を変える。
        let indexed = values
            .iter()
            .flatten()
            .any(|value| value.contains('[') && (value.contains("$(") || value.contains('`')));
        if !shell_script::is_name(name)
            || self.trapped.contains(name)
            || indexed
            || tables::SHELL_VARIABLES.contains(&name)
        {
            self.unreadable();
        }
        // ビルドの出力先。`cargo clean` が消す。
        if ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"].contains(&name) {
            self.outside_args(state, values.as_deref().unwrap_or_default());
        }
        if state.vars.len() >= MAX_VARIABLES && !state.vars.contains_key(name) {
            return self.unreadable();
        }
        let values = values.filter(|values| {
            values.len() <= MAX_VALUES
                && values.iter().map(String::len).sum::<usize>() <= MAX_VARIABLE_BYTES
        });
        state.vars.insert(name.to_owned(), values);
    }

    fn assigned(&mut self, state: &State, word: &Word) -> Option<Vec<String>> {
        // zsh は値の始めと `:` の後ろの `=cargo` を cargo の場所に置き換える。
        let equals = Atom::Char('=', false);
        let replaced = word.len() > 1 && word[0] == equals
            || word
                .windows(2)
                .any(|pair| matches!(pair[0], Atom::Char(':', _)) && pair[1] == equals);
        if replaced {
            self.unreadable();
        }
        let values = self.texts(state, word);
        values.iter().all(|value| known(value)).then_some(values)
    }

    /// 今の文で使った値の出どころを、変数 `name` に引き継ぐ。
    fn taint(&mut self, name: &str) {
        if self.secret_used {
            self.secret_vars.insert(name.to_owned());
        }
        if self.file_embedded {
            self.file_vars.insert(name.to_owned());
        }
    }

    fn simple(
        &mut self,
        state: &mut State,
        assigns: &[(String, Word)],
        words: &[Word],
        stdin: &Stream,
    ) -> Stream {
        let Some((first, others)) = words.split_first() else {
            for (name, word) in assigns {
                self.secret_used = false;
                self.file_embedded = false;
                let values = self.assigned(state, word);
                self.taint(name);
                self.set(state, name, values, false);
            }
            // 埋め込んだコマンドが失敗すると、代入の文も失敗する。
            self.certain = assigns
                .iter()
                .flat_map(|(_, word)| word)
                .all(|atom| !matches!(atom, Atom::Sub(..)));
            return Stream::empty();
        };
        self.secret_used = false;
        self.file_embedded = false;
        let mut combinations = Combinations::new(self.word(state, first));
        let reads = combinations
            .lists
            .first()
            .and_then(|list| list.first())
            .is_some_and(|name| name == "read");
        // コマンドの前の代入は、動かすコマンドの中で使われる。値は追わない。
        let mut given: Vec<&String> = Vec::new();
        self.splits_input = false;
        for (name, word) in assigns {
            let values = self.assigned(state, word);
            // `IFS= read` は `read` の分け方だけを変える。
            if reads && name == "IFS" {
                self.splits_input = values.is_none_or(|values| values != [""]);
            } else {
                self.set(&mut state.clone(), name, values, true);
                given.push(name);
            }
        }
        for word in others {
            combinations.push(self.word(state, word));
        }
        if combinations.too_many() {
            self.unreadable();
        }
        let combinations = combinations.lists;
        let secret = self.secret_used;
        // `export X=$KEY` のように、組み込みのコマンドで決める変数。
        for words in &combinations {
            let declares = words.first().is_some_and(|name| {
                ["export", "declare", "typeset", "local", "readonly"].contains(&name.as_str())
            });
            for (name, _) in words.iter().filter_map(|word| word.split_once('=')) {
                if declares {
                    self.taint(name);
                }
            }
        }
        let original = state.clone();
        let mut start = state.clone();
        for name in &given {
            start.vars.insert((*name).clone(), None);
        }
        let mut failure: Option<State> = None;
        let mut out: Option<Stream> = None;
        let mut certain = true;
        for (at, words) in combinations.iter().enumerate() {
            let mut inner = start.clone();
            self.certain = false;
            let found = self.command(&mut inner, words, stdin);
            certain &= self.certain;
            let failed = self.failure.take();
            merge_into(&mut failure, failed);
            if at == 0 {
                *state = inner;
            } else {
                state.merge(&inner);
            }
            out = Some(match out {
                None => found,
                Some(earlier) => Stream {
                    items: earlier.items.zip(found.items).map(|(mut all, more)| {
                        all.extend(more);
                        all
                    }),
                    data: earlier.data || found.data,
                    text: None,
                },
            });
            // 秘密らしい変数の値を画面か外へ出す。
            if secret
                && words.first().is_some_and(|name| {
                    ["echo", "printf", "curl", "wget", "http"].contains(&name.as_str())
                })
            {
                self.ask_human(Irreversible::ReadSecret);
            }
        }
        // 組み込みのコマンドの前の代入は、後ろまで残るシェルがある。
        let builtin = combinations
            .first()
            .and_then(|list| list.first())
            .is_some_and(|name| tables::BUILTINS.contains(&name.as_str()));
        if !builtin {
            for name in given {
                match original.vars.get(name) {
                    Some(values) => state.vars.insert(name.clone(), values.clone()),
                    None => state.vars.remove(name),
                };
            }
        }
        self.failure = failure;
        self.certain = certain;
        out.unwrap_or_default()
    }

    fn command(&mut self, state: &mut State, words: &[String], stdin: &Stream) -> Stream {
        self.parts += 1;
        self.depth += 1;
        self.allow_paths();
        let out = if self.depth > MAX_DEPTH || self.is_over() {
            self.unreadable();
            Stream::data()
        } else {
            self.dispatch(state, words, stdin)
        };
        self.depth -= 1;
        out
    }

    fn dispatch(&mut self, state: &mut State, words: &[String], stdin: &Stream) -> Stream {
        let Some((program, args)) = words.split_first() else {
            return Stream::default();
        };
        self.kind = String::new();
        if !known(program) || program.is_empty() || program.contains(['*', '?', '{']) {
            self.unreadable();
            self.tail(state, args);
            return Stream::data();
        }
        // macOS のファイルシステムは大文字と小文字を区別しないので、`RM` も `rm` として見る。
        let lower = program.to_lowercase();
        match lower.rsplit_once('/') {
            None => {
                self.programs.insert(program.clone());
                self.named(state, &lower, args, stdin)
            }
            // `/usr/bin/cd` のような別のプログラムは、今のシェルの状態を変えない。
            Some((folder, name)) if self.is_system_folder(folder) => self
                .apart(state, |checker, state| {
                    checker.named(state, name, args, stdin)
                }),
            Some((_, name)) => {
                self.kind = program.clone();
                self.changes = true;
                // `node_modules/.bin/wrangler deploy` のような道具の名前でも見る。
                self.irreversible(name, args);
                self.run_file(state, program, args);
                Stream::data()
            }
        }
    }

    /// 別のプログラムとして動かす。フォルダと変数の変化は今のシェルに残らない。
    fn apart(
        &mut self,
        state: &mut State,
        run: impl FnOnce(&mut Self, &mut State) -> Stream,
    ) -> Stream {
        let mut inner = state.clone();
        let out = run(self, &mut inner);
        state.carry(&inner);
        self.failure = None;
        out
    }

    /// 名前で決まるコマンド。
    fn named(&mut self, state: &mut State, name: &str, args: &[String], stdin: &Stream) -> Stream {
        self.kind = tables::kind_of(name, args);
        self.irreversible(name, args);
        if !args.iter().all(|arg| known(arg)) && !tables::TOLERANT.contains(&name) {
            self.unreadable();
        }
        // 引用符の中に残った `$(…)` を、これらの組み込みが配列の添え字として動かすシェルがある。
        let expands = [
            "test", "[", "[[", "read", "unset", "export", "local", "declare", "typeset", "readonly",
        ];
        if (expands.contains(&name)
            && args
                .iter()
                .any(|arg| arg.contains("$(") || arg.contains('`')))
            || (name == "printf" && args.first().is_some_and(|arg| arg.starts_with("-v")))
        {
            self.unreadable();
        }
        if name == "[[" {
            self.compared(state, args);
        }
        if matches!(args, [only] if only == "--version" || only == "--help") {
            return Stream::default();
        }
        if let Some(reader) = readers::READERS.iter().find(|reader| reader.name == name) {
            return self.reader(state, reader, args, stdin);
        }
        if let Some(wrapper) = tables::WRAPPERS.iter().find(|wrapper| wrapper.name == name) {
            return self.wrapper(state, wrapper, args, stdin);
        }
        self.touched |= !tables::KEEPS_FOLDERS.contains(&name);
        if tables::DEV_TOOLS.contains(&name) {
            self.changes = true;
            self.dev_tool(state, name, args);
            return Stream::data();
        }
        self.special(state, name, args, stdin)
    }

    /// `[[ … -eq … ]]` は両側を計算として読む。
    fn compared(&mut self, state: &State, args: &[String]) {
        const NUMERIC: [&str; 6] = ["-eq", "-ne", "-lt", "-le", "-gt", "-ge"];
        if !args.iter().any(|arg| NUMERIC.contains(&arg.as_str())) {
            return;
        }
        for arg in args {
            if !known(arg) || (arg.contains('[') && arg.contains(']')) {
                self.unreadable();
            }
            self.calculated(state, std::slice::from_ref(arg));
        }
    }

    fn is_system_folder(&self, folder: &str) -> bool {
        const SYSTEM: [&str; 9] = [
            "/bin",
            "/usr/bin",
            "/sbin",
            "/usr/sbin",
            "/usr/local/bin",
            "/opt/homebrew/bin",
            "/opt/local/bin",
            "/usr/libexec",
            "~/.cargo/bin",
        ];
        SYSTEM.contains(&folder)
            || self.around.home.as_ref().is_some_and(|home| {
                folder == format!("{}/.cargo/bin", home.to_string_lossy().to_lowercase())
            })
    }

    /// 取り消せない操作の表に当たるか。
    fn irreversible(&mut self, name: &str, args: &[String]) {
        const REHEARSALS: [&str; 4] = [
            "--dry-run",
            "--dryrun",
            "--dry-run=client",
            "--dry-run=server",
        ];
        let Some(kind) = tables::irreversible_kind(name, args) else {
            return;
        };
        let rehearses = args.iter().any(|arg| REHEARSALS.contains(&arg.as_str()));
        if rehearses || (kind != Irreversible::ReadSecret && tables::targets_local(name, args)) {
            self.ask_judge(CommandRisk::Unknown);
        } else {
            self.ask_human(kind);
        }
    }

    /// 知らないコマンドの引数が別のコマンドになっているとき、その取り消せない操作を見る（`run.sh cargo publish` など）。
    fn tail(&mut self, state: &State, args: &[String]) {
        self.scan(state, args, false, &Stream::data());
    }

    /// [`Self::tail`] の中身。`contained` なら、コンテナの中で動くコマンド（`docker compose exec db psql …`）。中のファイルは
    /// この Mac の物ではないので、データの削除・反映・公開などだけを見る。`stdin` は中のコマンドに渡る標準入力。
    fn scan(&mut self, state: &State, args: &[String], contained: bool, stdin: &Stream) {
        let limit = if contained { 16 } else { 8 };
        for at in 0..args.len().min(limit) {
            if self.is_over() {
                return self.unreadable();
            }
            let lower = args[at].to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or_default();
            let starts = if contained {
                tables::may_be_irreversible(name)
            } else {
                tables::COMMAND_STARTS.contains(&name)
            };
            if !starts {
                continue;
            }
            let mut inner = Checker::new(self.around);
            inner.depth = self.depth;
            inner.parts = self.parts;
            inner.paths = self.paths;
            inner.path_limit = self.path_limit;
            inner.started = self.started;
            inner.nested = self.nested;
            let mut words = args[at..].to_vec();
            words[0] = name.to_owned();
            inner.command(&mut state.clone(), &words, stdin);
            self.parts = inner.parts;
            self.paths = inner.paths;
            self.path_limit = inner.path_limit;
            let reaches = |kind: &Irreversible| {
                use Irreversible::{DeleteData, Deploy, Payment, Publish, RewriteRemote};
                !contained
                    || matches!(
                        kind,
                        DeleteData | Deploy | Payment | Publish | RewriteRemote
                    )
            };
            if let Some(kind) = inner.human.filter(reaches) {
                self.ask_human(kind);
            }
            // 外側のコマンドが安全でも、中のスクリプトの引数は判定に回す。
            if inner.judge == Some(CommandRisk::ScriptArgument) {
                self.ask_judge(CommandRisk::ScriptArgument);
            }
            // コンテナの名前がコマンドの名前と同じこともあるので、後ろも見る。
            if contained {
                continue;
            }
            return;
        }
    }

    /// 表に無いコマンド。
    fn unknown(&mut self, state: &State, args: &[String]) -> Stream {
        self.ask_judge(CommandRisk::Unknown);
        for arg in args {
            if ["deploy", "publish"].contains(&arg.to_lowercase().as_str())
                && let Some(kind) = tables::task_effect(arg)
            {
                self.ask_human(kind);
            }
        }
        self.outside_args(state, args);
        self.tail(state, args);
        Stream::data()
    }

    fn check_split(&mut self, split: &options::Split) {
        if split.strange {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
    }

    fn reader(
        &mut self,
        state: &State,
        reader: &readers::Reader,
        args: &[String],
        stdin: &Stream,
    ) -> Stream {
        let name = reader.name;
        let split = reader.options.split(args);
        // 数や照らした結果だけを出す物は、中身を出さない。
        self.file_read = !readers::SUMMARIES.contains(&name)
            && (self.file_read
                || (matches!(reader.role, Role::Read | Role::Walk) && !split.rest.is_empty()));
        self.check_split(&split);
        let searches = readers::SEARCHERS.contains(&name) || name == "fgrep";
        let pattern_given =
            searches && (split.value(&["-e", "--regexp"]).is_some() || split.has("--files"));
        let skip = if pattern_given { 0 } else { reader.skip };
        let operands = split.rest.get(skip..).unwrap_or_default();
        if split.rest.len() > reader.most {
            // 書き出し先になる引数。
            self.ask_judge(CommandRisk::UnsafeOption);
            for arg in operands {
                self.path(state, arg, Role::Write);
            }
        }
        // 時刻の設定になる引数。
        if name == "date"
            && operands.iter().any(|arg| !arg.starts_with('+'))
            && split.value(&["-f", "-r"]).is_none()
        {
            self.ask_judge(CommandRisk::UnsafeOption);
        }
        for arg in operands {
            self.path(state, arg, reader.role);
        }
        let names_only = readers::SEARCHERS.contains(&name) && split.has_any(&readers::NAMES_ONLY);
        if names_only || readers::LISTERS.contains(&name) {
            // `ls -l` のように名前のほかも出す物は追わない。
            if name == "ls" && !split.only(&["-1", "-a", "-A", "-t", "-r", "-S", "-d"]) {
                return Stream::data();
            }
            let mut out = listing(operands, name == "ls");
            if name == "ls"
                && split.has("-a")
                && let Some(items) = &mut out.items
            {
                items.push("..".to_owned());
            }
            return out;
        }
        if operands.is_empty() && readers::passes_lines(name, &split) {
            return Stream {
                text: stdin.text.clone().filter(|_| name == "cat"),
                ..stdin.clone()
            };
        }
        if readers::prints_number(name, &split, operands) {
            return Stream::token();
        }
        match name {
            "tr" | "cut" | "column" | "rev" => Stream {
                data: stdin.data || !operands.is_empty(),
                ..Stream::default()
            },
            "sleep" | "wait" | "which" => Stream::default(),
            _ => Stream::data(),
        }
    }
}

/// `folders`（無ければ今のフォルダ）の下のファイルの名前の並び。`bare` はフォルダの名前を付けない。
fn listing(folders: &[String], bare: bool) -> Stream {
    let mut items = Vec::new();
    if folders.is_empty() || bare {
        items.push(ITEM.to_owned());
    }
    for folder in folders {
        if !known(folder) {
            return Stream::data();
        }
        items.push(below(folder));
        if bare || folder.contains(['*', '?', '[']) {
            items.push(folder.clone());
        }
    }
    Stream::items(items)
}

/// フォルダの下のどれか 1 つ。
fn below(folder: &str) -> String {
    format!("{}/{ITEM}", folder.trim_end_matches('/'))
}

/// 必ず `exit` で終わる文の並びか。
fn always_exits(script: &Script) -> bool {
    script
        .last()
        .is_some_and(|item| item.join == Join::Always && exits(item))
}

/// 動けばシェルを終える文か。
fn exits(item: &Item) -> bool {
    // パイプの中の `exit` は別のシェルを終えるだけ。
    let [node] = item.stages.as_slice() else {
        return false;
    };
    if !node.redirects.is_empty() {
        return false;
    }
    match &node.kind {
        // 引数が多いと終わらないシェルがある。
        Kind::Simple { words, .. } => {
            words.len() <= 2
                && words.first().is_some_and(|word| {
                    let name: Option<String> = word
                        .iter()
                        .map(|atom| match atom {
                            Atom::Char(c, _) => Some(*c),
                            _ => None,
                        })
                        .collect();
                    name.as_deref() == Some("exit")
                })
        }
        Kind::Group {
            body,
            subshell: false,
        } => always_exits(body),
        _ => false,
    }
}
