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
//! - `programs`: シェル・パッケージ・通信のコマンド。
//! - `git`: git のコマンド。

mod files;
mod git;
mod inline;
mod options;
mod programs;
mod readers;
mod tables;
#[cfg(test)]
mod tests;

pub(crate) use tables::{Site, site};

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

/// 動くフォルダの分からない文（ターミナルに打つ文）に取り消せない操作があるか。
pub(crate) fn irreversible_in(command: &str, around: &Surroundings) -> Option<Irreversible> {
    let mut checker = Checker::new(around);
    let mut state = State {
        vars: BTreeMap::new(),
        cwds: None,
    };
    checker.text(&mut state, command, &Stream::default());
    checker.human
}

/// 値の分からない所に置く文字。コマンドの文には来ない（`shell_script` が制御文字を断る）。
const UNKNOWN: char = '\0';
/// 一覧を出すコマンドの出力の代わりに使う名前。
const ITEM: &str = "tanacode-item";
/// 数になる展開の代わりに使う値。
const NUMBER: &str = "7777777";
/// 1 つの語が取りうる値の数の上限。
const MAX_VALUES: usize = 64;
/// 語の値の組み合わせの数の上限。
const MAX_COMBINATIONS: usize = 256;
/// 1 回に調べる部分の数の上限。
const MAX_PARTS: usize = 4_000;
/// 入れ子の深さの上限。
const MAX_DEPTH: usize = 24;
/// 1 回に調べるパスの数の上限。
const MAX_PATHS: usize = 10_000;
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
            // 片方だけで決めた変数は、もう片方では空。
            let empty = || Some(vec![String::new()]);
            let mine = self.vars.get(&name).cloned().unwrap_or_else(empty);
            let theirs = other.vars.get(&name).cloned().unwrap_or_else(empty);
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

struct Checker<'a> {
    around: &'a Surroundings,
    documents: Vec<Word>,
    human: Option<Irreversible>,
    judge: Option<CommandRisk>,
    kinds: BTreeSet<String>,
    /// 種類で表せない部分があった。
    exact_only: bool,
    programs: BTreeSet<String>,
    /// 今調べている部分の種類。
    kind: String,
    /// 外から取った物をファイルに書いたかもしれない。
    fetched: bool,
    /// 秘密らしい名前の変数を使った。
    secret_used: bool,
    /// 今の文は失敗しない（後ろの `&&` は必ず動く）。
    certain: bool,
    depth: usize,
    parts: usize,
    paths: usize,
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
            kind: String::new(),
            fetched: false,
            secret_used: false,
            certain: false,
            depth: 0,
            parts: 0,
            paths: 0,
            started: std::time::Instant::now(),
        }
    }

    /// 上限を超えたか。超えたら調べるのをやめ、安全とせずに判定に回す。
    fn is_over(&self) -> bool {
        self.parts > MAX_PARTS || self.paths > MAX_PATHS || self.started.elapsed() > MAX_TIME
    }

    fn finish(self) -> Checked {
        let outcome = match (self.human, self.judge) {
            (Some(kind), _) => Outcome::Human(kind),
            (None, Some(risk)) => Outcome::Judge(risk),
            (None, None) => Outcome::Safe,
        };
        Checked {
            outcome,
            kinds: (!self.exact_only).then_some(self.kinds),
            programs: self.programs,
        }
    }

    fn ask_human(&mut self, kind: Irreversible) {
        self.human.get_or_insert(kind);
    }

    /// 判定に回す。判定できなかったときの扱いが重い理由を優先して残す。
    fn ask_judge(&mut self, risk: CommandRisk) {
        if self
            .judge
            .is_none_or(|known| known.unjudged() < risk.unjudged())
        {
            self.judge = Some(risk);
        }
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
        let mut out = Stream::empty();
        // 前の文が失敗して後ろの `&&` が動かなかったときの状態。
        let mut stopped: Vec<State> = Vec::new();
        let mut before = state.clone();
        for item in script {
            if self.is_over() {
                self.unreadable();
                return Stream::data();
            }
            let found = match item.join {
                Join::Always => {
                    for other in stopped.drain(..) {
                        state.merge(&other);
                    }
                    before = state.clone();
                    self.item(state, item, stdin)
                }
                Join::And => {
                    if !self.certain {
                        stopped.push(state.clone());
                    }
                    self.item(state, item, stdin)
                }
                Join::Or => {
                    let mut failed = before.clone();
                    failed.merge(state);
                    for other in &stopped {
                        failed.merge(other);
                    }
                    let found = self.item(&mut failed, item, stdin);
                    if leaves(item) {
                        // 失敗した道はここで終わる。
                        stopped.clear();
                    } else {
                        state.merge(&failed);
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
        for other in stopped {
            state.merge(&other);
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
        for round in 0.. {
            let before = state.clone();
            body(self, state);
            state.merge(&before);
            if *state == before {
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
                return;
            }
        }
    }

    fn node(&mut self, state: &mut State, node: &Node, stdin: &Stream) -> Stream {
        self.parts += 1;
        if self.is_over() {
            self.unreadable();
            return Stream::data();
        }
        self.kind = String::new();
        let mut input = stdin.clone();
        for redirect in &node.redirects {
            input = self.redirect(state, redirect, input);
        }
        match &node.kind {
            Kind::Simple { assigns, words } => self.simple(state, assigns, words, &input),
            Kind::Group { body, subshell } => {
                if *subshell {
                    self.script(&mut state.clone(), body, &input)
                } else {
                    self.script(state, body, &input)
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
                    checker.script(state, body, &input);
                });
                Stream::data()
            }
            Kind::Loop { condition, body } => {
                self.repeat(state, |checker, state| {
                    checker.script(state, condition, &input);
                    checker.script(state, body, &input);
                });
                Stream::data()
            }
            Kind::If { arms, otherwise } => {
                let mut ends = Vec::new();
                for (condition, body) in arms {
                    self.script(state, condition, &input);
                    let mut inner = state.clone();
                    self.script(&mut inner, body, &input);
                    if !body.last().is_some_and(leaves) {
                        ends.push(inner);
                    }
                }
                let mut inner = state.clone();
                self.script(&mut inner, otherwise, &input);
                if !otherwise.last().is_some_and(leaves) {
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
                for arm in arms {
                    let mut inner = start.clone();
                    self.script(&mut inner, arm, &input);
                    state.merge(&inner);
                }
                Stream::data()
            }
        }
    }

    fn redirect(&mut self, state: &State, redirect: &Redirect, input: Stream) -> Stream {
        match redirect {
            Redirect::Read(word) => {
                for path in self.word(state, word).into_iter().flatten() {
                    self.path(state, &path, Role::Read);
                }
                Stream::data()
            }
            Redirect::Write(word) => {
                for path in self.word(state, word).into_iter().flatten() {
                    self.path(state, &path, Role::Write);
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
                let line = only.trim_end();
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
            let whole = matches!(word.as_slice(), [Atom::Var(_, false) | Atom::Sub(_, false)]);
            let mut next = Vec::new();
            for text in self.texts(state, &word) {
                let parts: Vec<String> = if whole {
                    text.split_whitespace().map(str::to_owned).collect()
                } else {
                    vec![text]
                };
                // 空白で分けるかは sh と zsh で違う。
                if whole && parts.len() > 1 {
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
                Atom::Opaque => vec![UNKNOWN.to_string()],
                Atom::Process(script) => {
                    self.embedded(state, script);
                    vec!["/dev/fd/9".to_owned()]
                }
                Atom::Sub(script, _) => {
                    let out = self.embedded(state, script);
                    out.text
                        .map(|text| vec![text.trim_end().to_owned()])
                        .or(out.items)
                        .filter(|items| !items.is_empty())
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

    /// 埋め込んだコマンドを、外側の調べ方を変えずに調べる。
    fn embedded(&mut self, state: &State, script: &Script) -> Stream {
        let kind = std::mem::take(&mut self.kind);
        let certain = self.certain;
        let used = self.secret_used;
        let out = self.script(&mut state.clone(), script, &Stream::default());
        self.kind = kind;
        self.certain = certain;
        self.secret_used = used;
        out
    }

    fn variable(&mut self, state: &State, name: &str) -> Vec<String> {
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
            _ => {
                self.secret_used |= crate::masking::secret_name(name);
                unknown()
            }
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
        let values = self.texts(state, word);
        values.iter().all(|value| known(value)).then_some(values)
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
                let values = self.assigned(state, word);
                self.set(state, name, values, false);
            }
            self.certain = true;
            return Stream::empty();
        };
        self.secret_used = false;
        let mut combinations = self.word(state, first);
        let reads = combinations
            .first()
            .and_then(|list| list.first())
            .is_some_and(|name| name == "read");
        for (name, word) in assigns {
            let values = self.assigned(state, word);
            // `IFS= read` は `read` の分け方だけを変える。
            if !(reads && name == "IFS") {
                self.set(&mut state.clone(), name, values, true);
            }
        }
        for word in others {
            let lists = self.word(state, word);
            if combinations.len() * lists.len() > MAX_COMBINATIONS {
                for list in &mut combinations {
                    list.push(UNKNOWN.to_string());
                }
                continue;
            }
            combinations = combinations
                .iter()
                .flat_map(|head| {
                    lists
                        .iter()
                        .map(move |tail| head.iter().chain(tail).cloned().collect())
                })
                .collect();
        }
        let longest = combinations.iter().map(Vec::len).max().unwrap_or_default();
        if combinations.len() * longest > MAX_WORDS {
            self.unreadable();
            combinations.truncate(1);
        }
        let secret = self.secret_used;
        let start = state.clone();
        let mut out: Option<Stream> = None;
        let mut certain = true;
        for (at, words) in combinations.iter().enumerate() {
            let mut inner = start.clone();
            self.certain = false;
            let found = self.command(&mut inner, words, stdin);
            certain &= self.certain;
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
        self.certain = certain;
        out.unwrap_or_default()
    }

    fn command(&mut self, state: &mut State, words: &[String], stdin: &Stream) -> Stream {
        self.parts += 1;
        self.depth += 1;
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
        let name = match lower.rsplit_once('/') {
            None => {
                self.programs.insert(program.clone());
                lower.as_str()
            }
            Some((folder, name)) if self.is_system_folder(folder) => name,
            Some((_, name)) => {
                self.kind = program.clone();
                // `node_modules/.bin/wrangler deploy` のような道具の名前でも見る。
                self.irreversible(name, args);
                self.run_file(state, program, args);
                return Stream::data();
            }
        };
        self.kind = tables::kind_of(name, args);
        self.irreversible(name, args);
        if !args.iter().all(|arg| known(arg)) && !tables::TOLERANT.contains(&name) {
            self.unreadable();
        }
        // 引用符の中に残った `$(…)` を、これらの組み込みが配列の添え字として動かすシェルがある。
        let expands = [
            "test", "[", "read", "unset", "export", "local", "declare", "typeset", "readonly",
        ];
        if (expands.contains(&name)
            && args
                .iter()
                .any(|arg| arg.contains("$(") || arg.contains('`')))
            || (name == "printf" && args.first().is_some_and(|arg| arg.starts_with("-v")))
        {
            self.unreadable();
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
        if tables::DEV_TOOLS.contains(&name) {
            self.dev_tool(state, name, args);
            return Stream::data();
        }
        self.special(state, name, args, stdin)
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
        let plain: Vec<String> = args
            .iter()
            .filter(|arg| !arg.starts_with('-') || *arg == "--export-secret-keys")
            .take(5)
            .map(|arg| arg.to_lowercase())
            .collect();
        let hit = tables::IRREVERSIBLE.iter().find(|(program, sub, _)| {
            *program == name
                && (sub.is_empty()
                    || plain
                        .windows(sub.len())
                        .any(|found| found.iter().zip(*sub).all(|(a, b)| a == b)))
        });
        if let Some((_, _, kind)) = hit {
            if args.iter().any(|arg| REHEARSALS.contains(&arg.as_str())) {
                self.ask_judge(CommandRisk::Unknown);
            } else {
                self.ask_human(*kind);
            }
        }
        // 引数なしの `vercel` は反映する。
        if name == "vercel" && (plain.is_empty() || args.iter().any(|arg| arg == "--prod")) {
            self.ask_human(Irreversible::Deploy);
        }
    }

    /// 知らないコマンドの引数が別のコマンドになっているとき、その取り消せない操作を見る（`run.sh cargo publish` など）。
    fn tail(&mut self, state: &State, args: &[String]) {
        for at in 0..args.len().min(8) {
            let lower = args[at].to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or_default();
            if !tables::COMMAND_STARTS.contains(&name) {
                continue;
            }
            let mut inner = Checker::new(self.around);
            inner.depth = self.depth;
            inner.parts = self.parts;
            inner.paths = self.paths;
            inner.started = self.started;
            let mut words = args[at..].to_vec();
            words[0] = name.to_owned();
            inner.command(&mut state.clone(), &words, &Stream::data());
            self.parts = inner.parts;
            self.paths = inner.paths;
            if let Some(kind) = inner.human {
                self.ask_human(kind);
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
            return listing(operands, name == "ls");
        }
        if operands.is_empty() && name == "cat" {
            return stdin.clone();
        }
        if operands.is_empty() && readers::FILTERS.contains(&name) {
            return Stream {
                text: None,
                ..stdin.clone()
            };
        }
        match name {
            "wc" | "seq" | "date" | "id" | "whoami" | "uname" | "nproc" | "stat" | "du" => {
                Stream::token()
            }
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

/// 後ろの文へ進まない文か。
fn leaves(item: &Item) -> bool {
    let Some(node) = item.stages.last() else {
        return false;
    };
    match &node.kind {
        Kind::Simple { words, .. } => words.first().is_some_and(|word| {
            let name: Option<String> = word
                .iter()
                .map(|atom| match atom {
                    Atom::Char(c, _) => Some(*c),
                    _ => None,
                })
                .collect();
            name.is_some_and(|name| {
                ["exit", "return", "continue", "break"].contains(&name.as_str())
            })
        }),
        Kind::Group {
            body,
            subshell: false,
        } => body.last().is_some_and(leaves),
        _ => false,
    }
}
