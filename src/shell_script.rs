//! シェルのコマンドの文を、つなぎ・制御・代入・書き出し・埋め込みの部分に分けて読みます。
//!
//! 読むだけで、実行も展開もしません。部分ごとの安全の判断は `command_policy` が持ちます。sh・bash・zsh のどれで
//! 動いても同じ意味になる書き方だけを読み、シェルによって意味が変わる書き方・関数の定義・配列などは [`Unreadable`] を
//! 返します（読めない文を安全とみなさないため）。

/// 読めない文。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Unreadable;

type Read<T> = Result<T, Unreadable>;

/// 語の一部。`bool` は引用符の中か。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Atom {
    Char(char, bool),
    /// 変数（`$x`・`${x}`）。
    Var(String, bool),
    /// 埋め込んだコマンド（`$(…)`・`` `…` ``）。
    Sub(Script, bool),
    /// 数になる物（`$?`・`$$`・`${#x}`）。
    Number,
    /// `$!`（この文の中で始めたプロセスの番号）。
    Job,
    /// `$((…))` と `((…))`。中に書いた変数の名前を残す（値によってはシェルが値の中のコマンドを動かす）。
    Math(Vec<String>),
    /// `<(…)`・`>(…)`。
    Process(Script),
    /// 値の分からない展開（`$1`・`${!x}` など）。
    Opaque,
    /// 変数の値の一部か、値があればその値になる展開（`${x%.rs}`・`${x:-a}`・`${x:0:8}`）。
    Part(String),
}

pub(crate) type Word = Vec<Atom>;
pub(crate) type Script = Vec<Item>;

/// 区切りまでの 1 つ（パイプでつないだ物を含む）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub stages: Vec<Node>,
    pub join: Join,
}

/// 前の文とのつなぎ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Join {
    /// `;`・改行。いつも動く。`&` を付けた文は、別のシェルで動く 1 つの文にまとめる。
    Always,
    /// `&&`。
    And,
    /// `||`。
    Or,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Node {
    pub kind: Kind,
    pub redirects: Vec<Redirect>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind {
    Simple {
        assigns: Vec<(String, Word)>,
        words: Vec<Word>,
    },
    Group {
        body: Script,
        subshell: bool,
    },
    For {
        name: String,
        /// `in` が無ければ `None`（引数を順に見る）。
        words: Option<Vec<Word>>,
        body: Script,
    },
    /// `while` と `until`。
    Loop {
        condition: Script,
        body: Script,
    },
    /// `if`・`elif` の条件と中身の組と、`else` の中身。
    If {
        arms: Vec<(Script, Script)>,
        otherwise: Script,
    },
    Case {
        word: Word,
        /// パターンの語と中身の組。
        arms: Vec<(Vec<Word>, Script)>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Redirect {
    Read(Word),
    Write(Word),
    /// ヒアドキュメント（[`Parsed::documents`] の番号）。
    Document(usize),
    /// `<<<`。
    Text(Word),
}

/// 読んだ文。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Parsed {
    pub script: Script,
    pub documents: Vec<Word>,
}

/// 入れ子の深さの上限。
const MAX_DEPTH: usize = 24;
/// 読む文の長さの上限（文字）。
const MAX_TEXT: usize = 200_000;
/// 1 つの語の波括弧の数の上限。
const MAX_BRACES: usize = 8;
/// `{1..n}` を開く数の上限。
const MAX_RANGE: usize = 8;
/// 1 つの語を開いた語の数の上限。
const MAX_OPENED: usize = 256;

pub(crate) fn parse(text: &str) -> Read<Parsed> {
    if text.chars().nth(MAX_TEXT).is_some() {
        return Err(Unreadable);
    }
    let mut parser = Parser::new(text, 0);
    let script = parser.script(&[])?;
    if parser.peek().is_some() || !parser.pending.is_empty() {
        return Err(Unreadable);
    }
    Ok(Parsed {
        script,
        documents: parser.documents,
    })
}

/// 本文がまだ先にあるヒアドキュメント。
struct Pending {
    slot: usize,
    end: String,
    /// 終わりの語が引用符付きで、中を展開しない。
    literal: bool,
    /// `<<-`。
    strip: bool,
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    documents: Vec<Word>,
    pending: Vec<Pending>,
    /// `[[ … ]]` の中（正規表現の括弧で語を切る）。
    in_test: bool,
}

const RESERVED: &[&str] = &[
    "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "select", "coproc", "repeat", "foreach", "end", "{", "}", "!", "[[",
];

pub(crate) fn is_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(|c: char| c.is_ascii_digit())
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 引用符も展開も無い語なら、その文字列。
fn bare(word: &[Atom]) -> Option<String> {
    word.iter()
        .map(|atom| match atom {
            Atom::Char(c, false) => Some(*c),
            _ => None,
        })
        .collect()
}

impl Parser {
    fn new(text: &str, depth: usize) -> Self {
        Self {
            chars: text.chars().collect(),
            at: 0,
            depth,
            documents: Vec::new(),
            pending: Vec::new(),
            in_test: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn peek_at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = text
            .chars()
            .enumerate()
            .all(|(ahead, c)| self.peek_at(ahead) == Some(c));
        if found {
            self.at += text.chars().count();
        }
        found
    }

    /// 空白と、行の終わりの `\`。
    fn blanks(&mut self) {
        loop {
            if matches!(self.peek(), Some(' ' | '\t')) {
                self.at += 1;
            } else if !self.eat("\\\n") {
                return;
            }
        }
    }

    /// 空白・改行・コメント。改行のところでヒアドキュメントの本文を読む。
    fn gaps(&mut self) -> Read<()> {
        loop {
            self.blanks();
            match self.peek() {
                Some('#') => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                Some('\n') => {
                    self.at += 1;
                    self.read_documents()?;
                }
                _ => return Ok(()),
            }
        }
    }

    fn read_documents(&mut self) -> Read<()> {
        for pending in std::mem::take(&mut self.pending) {
            let mut body = String::new();
            loop {
                if self.at >= self.chars.len() {
                    return Err(Unreadable);
                }
                let mut line: String = self.chars[self.at..]
                    .iter()
                    .take_while(|c| **c != '\n')
                    .collect();
                self.at += line.chars().count();
                let ended = self.eat("\n");
                if pending.strip {
                    line = line.trim_start_matches('\t').to_owned();
                }
                if line == pending.end {
                    if ended {
                        // 後ろの文と区切るため、改行を残す。
                        self.at -= 1;
                    }
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
            let word = if pending.literal {
                body.chars().map(|c| Atom::Char(c, true)).collect()
            } else {
                let mut inner = Parser::new(&body, self.depth + 1);
                inner.documents = std::mem::take(&mut self.documents);
                let word = inner.expanded(None)?;
                self.documents = inner.documents;
                word
            };
            self.documents[pending.slot] = word;
        }
        Ok(())
    }

    /// 次の語が予約語なら、その語（読み進めない）。
    fn reserved(&self) -> Option<&'static str> {
        RESERVED.iter().copied().find(|word| {
            let length = word.chars().count();
            word.chars()
                .enumerate()
                .all(|(ahead, c)| self.peek_at(ahead) == Some(c))
                && self
                    .peek_at(length)
                    .is_none_or(|c| c.is_whitespace() || ";&|()<>".contains(c))
        })
    }

    fn expect(&mut self, word: &str) -> Read<()> {
        self.gaps()?;
        if self.reserved() == Some(word) && self.eat(word) {
            Ok(())
        } else {
            Err(Unreadable)
        }
    }

    /// `ends` の予約語か、`)`・`;;`・文の終わりまで読む。
    fn script(&mut self, ends: &[&str]) -> Read<Script> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Unreadable);
        }
        let mut items = Vec::new();
        let mut join = Join::Always;
        loop {
            self.gaps()?;
            let ended = match self.peek() {
                None | Some(')') => true,
                Some(';') => self.peek_at(1) == Some(';'),
                _ => self.reserved().is_some_and(|word| ends.contains(&word)),
            };
            if ended {
                if join != Join::Always {
                    return Err(Unreadable);
                }
                break;
            }
            let mut stages = vec![self.command()?];
            loop {
                self.blanks();
                if self.peek() == Some('|') && self.peek_at(1) != Some('|') {
                    self.at += 1;
                    let _ = self.eat("&");
                    self.gaps()?;
                    stages.push(self.command()?);
                } else {
                    break;
                }
            }
            items.push(Item { stages, join });
            join = if self.eat("&&") {
                Join::And
            } else if self.eat("||") {
                Join::Or
            } else {
                Join::Always
            };
            if join != Join::Always {
                continue;
            }
            match self.peek() {
                Some(';') if self.peek_at(1) != Some(';') => self.at += 1,
                Some('&') => {
                    self.at += 1;
                    // `a && b &` は全体が別のシェルで動く。
                    let start = items
                        .iter()
                        .rposition(|item: &Item| item.join == Join::Always)
                        .unwrap_or_default();
                    let body = items.split_off(start);
                    items.push(Item {
                        stages: vec![group(body, true)],
                        join: Join::Always,
                    });
                }
                Some('\n' | '#' | ';' | ')') | None => {}
                Some(_) => return Err(Unreadable),
            }
        }
        self.depth -= 1;
        Ok(items)
    }

    fn command(&mut self) -> Read<Node> {
        self.blanks();
        if self.peek() == Some('(') {
            if self.peek_at(1) == Some('(') {
                self.at += 2;
                let names = self.arithmetic(true)?;
                return Ok(Node {
                    kind: Kind::Simple {
                        assigns: Vec::new(),
                        words: vec![vec![Atom::Char(':', false)], vec![Atom::Math(names)]],
                    },
                    redirects: self.redirects()?,
                });
            }
            self.at += 1;
            let body = self.script(&[])?;
            if !self.eat(")") {
                return Err(Unreadable);
            }
            return Ok(Node {
                kind: Kind::Group {
                    body,
                    subshell: true,
                },
                redirects: self.redirects()?,
            });
        }
        let Some(word) = self.reserved() else {
            return self.simple();
        };
        let kind = match word {
            // `! !` のように重ねる書き方は読まない。
            "!" => {
                self.eat("!");
                self.blanks();
                if self.reserved() == Some("!") {
                    return Err(Unreadable);
                }
                // 中が失敗したときに後ろの `&&` が動くので、成功した状態だけを続けないように包む。
                let inner = self.command()?;
                return Ok(group(
                    vec![Item {
                        stages: vec![inner],
                        join: Join::Always,
                    }],
                    false,
                ));
            }
            "[[" => {
                self.eat("[[");
                return self.test();
            }
            "{" => {
                self.eat("{");
                let body = self.script(&["}"])?;
                self.expect("}")?;
                Kind::Group {
                    body,
                    subshell: false,
                }
            }
            "for" => {
                self.eat("for");
                self.blanks();
                let name = bare(&self.word()?)
                    .filter(|name| is_name(name))
                    .ok_or(Unreadable)?;
                self.gaps()?;
                let words = if self.reserved() == Some("in") {
                    self.eat("in");
                    let mut words = Vec::new();
                    loop {
                        self.blanks();
                        match self.peek() {
                            Some(';' | '\n') => break,
                            None | Some('&' | '|' | '(' | ')') => return Err(Unreadable),
                            Some(_) => words.push(self.word()?),
                        }
                    }
                    Some(words)
                } else {
                    None
                };
                let _ = self.eat(";");
                self.expect("do")?;
                let body = self.script(&["done"])?;
                self.expect("done")?;
                Kind::For { name, words, body }
            }
            "while" | "until" => {
                self.eat(word);
                let condition = self.script(&["do"])?;
                self.expect("do")?;
                let body = self.script(&["done"])?;
                self.expect("done")?;
                Kind::Loop { condition, body }
            }
            "if" => {
                self.eat("if");
                let mut arms = Vec::new();
                let mut otherwise = Vec::new();
                loop {
                    let condition = self.script(&["then"])?;
                    self.expect("then")?;
                    let body = self.script(&["elif", "else", "fi"])?;
                    arms.push((condition, body));
                    if self.reserved() == Some("elif") {
                        self.eat("elif");
                        continue;
                    }
                    if self.reserved() == Some("else") {
                        self.eat("else");
                        otherwise = self.script(&["fi"])?;
                    }
                    self.expect("fi")?;
                    break;
                }
                Kind::If { arms, otherwise }
            }
            "case" => {
                self.eat("case");
                self.blanks();
                let word = self.word()?;
                self.expect("in")?;
                let mut arms = Vec::new();
                loop {
                    self.gaps()?;
                    if self.reserved() == Some("esac") {
                        break;
                    }
                    let _ = self.eat("(");
                    let mut patterns = Vec::new();
                    loop {
                        self.blanks();
                        patterns.push(self.word()?);
                        self.blanks();
                        if self.eat(")") {
                            break;
                        }
                        if !self.eat("|") {
                            return Err(Unreadable);
                        }
                    }
                    arms.push((patterns, self.script(&["esac"])?));
                    self.gaps()?;
                    if !self.eat(";;") && self.reserved() != Some("esac") {
                        return Err(Unreadable);
                    }
                }
                self.expect("esac")?;
                Kind::Case { word, arms }
            }
            _ => return Err(Unreadable),
        };
        Ok(Node {
            kind,
            redirects: self.redirects()?,
        })
    }

    /// `[[` の後ろ。比べる語だけを引数として残す。
    fn test(&mut self) -> Read<Node> {
        let mut words: Vec<Word> = vec!["[[".chars().map(|c| Atom::Char(c, true)).collect()];
        self.in_test = true;
        loop {
            self.blanks();
            match self.peek() {
                None => return Err(Unreadable),
                Some(c) if "&|<>()\n".contains(c) => self.at += 1,
                Some(_) => {
                    let word = self.word()?;
                    if bare(&word).as_deref() == Some("]]") {
                        break;
                    }
                    // ここでは変数の中の空白で語が分かれない。
                    words.push(word.into_iter().map(quoted).collect());
                }
            }
        }
        self.in_test = false;
        Ok(Node {
            kind: Kind::Simple {
                assigns: Vec::new(),
                words,
            },
            redirects: self.redirects()?,
        })
    }

    fn redirects(&mut self) -> Read<Vec<Redirect>> {
        let mut found = Vec::new();
        loop {
            self.blanks();
            // `2>` のように、番号の付いた書き出し。
            let digits = (0..)
                .take_while(|ahead| self.peek_at(*ahead).is_some_and(|c| c.is_ascii_digit()))
                .count();
            if !matches!(self.peek_at(digits), Some('<' | '>'))
                && !(self.peek() == Some('&') && self.peek_at(1) == Some('>'))
            {
                return Ok(found);
            }
            // `<(…)` と `>(…)` は書き出しではなく語。
            if digits == 0 && self.peek_at(1) == Some('(') {
                return Ok(found);
            }
            self.at += digits;
            self.redirect(&mut found)?;
        }
    }

    fn redirect(&mut self, found: &mut Vec<Redirect>) -> Read<()> {
        let both = self.eat("&>");
        if both {
            let _ = self.eat(">");
            if self.peek() == Some('!') {
                return Err(Unreadable);
            }
        } else if self.eat("<<<") {
            self.blanks();
            found.push(Redirect::Text(self.word()?));
            return Ok(());
        } else if self.eat("<<") {
            let strip = self.eat("-");
            self.blanks();
            let word = self.word()?;
            let mut literal = false;
            let mut end = String::new();
            for atom in &word {
                let Atom::Char(c, quoted) = atom else {
                    return Err(Unreadable);
                };
                literal |= *quoted;
                end.push(*c);
            }
            let slot = self.documents.len();
            self.documents.push(Vec::new());
            self.pending.push(Pending {
                slot,
                end,
                literal,
                strip,
            });
            found.push(Redirect::Document(slot));
            return Ok(());
        } else if self.eat("<>") {
        } else if self.eat("<&") || self.eat(">&") {
            if self.peek() == Some('!') {
                return Err(Unreadable);
            }
            self.blanks();
            let word = self.word()?;
            let descriptor = bare(&word)
                .is_some_and(|text| text.chars().all(|c| c.is_ascii_digit() || c == '-'));
            if !descriptor {
                found.push(Redirect::Write(word));
            }
            return Ok(());
        } else if self.eat("<") {
            self.blanks();
            found.push(Redirect::Read(self.word()?));
            return Ok(());
        } else if self.eat(">>") || self.eat(">|") || self.eat(">") {
            // zsh の `>!` は次の語へ書き出すが、ほかのシェルでは意味が違う。
            if self.peek() == Some('!') {
                return Err(Unreadable);
            }
        } else {
            return Err(Unreadable);
        }
        self.blanks();
        found.push(Redirect::Write(self.word()?));
        Ok(())
    }

    fn simple(&mut self) -> Read<Node> {
        let mut assigns = Vec::new();
        let mut words: Vec<Word> = Vec::new();
        let mut redirects = Vec::new();
        loop {
            redirects.extend(self.redirects()?);
            match self.peek() {
                None | Some('\n' | ';' | '&' | '|' | ')' | '#') => break,
                Some('(') => return Err(Unreadable),
                Some(_) => {}
            }
            let word = self.word()?;
            // 語のすぐ後ろの `(` は、関数の定義か配列。
            if self.peek() == Some('(') {
                return Err(Unreadable);
            }
            if words.is_empty()
                && let Some((name, value)) = assignment(&word)
            {
                assigns.push((name, value));
            } else {
                words.push(word);
            }
        }
        if words.is_empty() && assigns.is_empty() && redirects.is_empty() {
            return Err(Unreadable);
        }
        Ok(Node {
            kind: Kind::Simple { assigns, words },
            redirects,
        })
    }

    fn word(&mut self) -> Read<Word> {
        let start = self.at;
        let mut word = Vec::new();
        while let Some(c) = self.peek() {
            match c {
                '<' | '>' if self.at == start && self.peek_at(1) == Some('(') => {
                    self.at += 2;
                    word.push(Atom::Process(self.embedded()?));
                }
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | ')' => break,
                '(' if self.in_test => break,
                '(' => return Err(Unreadable),
                '\\' => {
                    self.at += 1;
                    let next = self.peek().ok_or(Unreadable)?;
                    self.at += 1;
                    if next != '\n' {
                        word.push(Atom::Char(next, true));
                    }
                }
                '\'' => {
                    self.at += 1;
                    loop {
                        let next = self.peek().ok_or(Unreadable)?;
                        self.at += 1;
                        if next == '\'' {
                            break;
                        }
                        self.plain(next)?;
                        word.push(Atom::Char(next, true));
                    }
                }
                '"' => {
                    self.at += 1;
                    word.extend(self.expanded(Some('"'))?);
                }
                '$' => word.push(self.dollar(false)?),
                '`' => word.push(self.backquote(false)?),
                c => {
                    self.plain(c)?;
                    self.at += 1;
                    word.push(Atom::Char(c, false));
                }
            }
        }
        if self.at == start {
            return Err(Unreadable);
        }
        Ok(word)
    }

    /// 端末やシェルが特別に扱う制御文字は読まない。
    fn plain(&self, c: char) -> Read<()> {
        if c.is_control() && !matches!(c, '\n' | '\t') {
            Err(Unreadable)
        } else {
            Ok(())
        }
    }

    /// 二重引用符の中（`end` まで）か、ヒアドキュメントの本文（終わりまで）。
    fn expanded(&mut self, end: Option<char>) -> Read<Word> {
        let mut word = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return if end.is_none() {
                    Ok(word)
                } else {
                    Err(Unreadable)
                };
            };
            match c {
                c if Some(c) == end => {
                    self.at += 1;
                    return Ok(word);
                }
                '\\' => {
                    self.at += 1;
                    let next = self.peek().ok_or(Unreadable)?;
                    self.at += 1;
                    if next == '\n' {
                        continue;
                    }
                    if !(matches!(next, '$' | '`' | '\\') || Some(next) == end) {
                        word.push(Atom::Char('\\', true));
                    }
                    self.plain(next)?;
                    word.push(Atom::Char(next, true));
                }
                '$' => word.push(self.dollar(true)?),
                '`' => word.push(self.backquote(true)?),
                c => {
                    self.plain(c)?;
                    self.at += 1;
                    word.push(Atom::Char(c, true));
                }
            }
        }
    }

    /// 計算の `))` まで。中でコマンドを動かす物は読まない。文の始めの `((` なら `command`。中に書いた変数の名前を返す。
    fn arithmetic(&mut self, command: bool) -> Read<Vec<String>> {
        let start = self.at;
        let mut depth = 2;
        // 空白だけで並ぶ 2 つの語は計算ではない（入れ子の括弧とコマンドとして読むシェルがある）。
        let mut after_word = false;
        let mut after_blank = false;
        while depth > 0 {
            let c = self.peek().ok_or(Unreadable)?;
            let is_word = c.is_ascii_alphanumeric() || matches!(c, '_' | '$');
            if (is_word && after_word && after_blank)
                || matches!(c, ';' | '\n' | '\\')
                || (command && c == '/')
            {
                return Err(Unreadable);
            }
            if !c.is_whitespace() {
                after_word = is_word;
            }
            after_blank = c.is_whitespace();
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 1 && self.peek_at(1) != Some(')') {
                        return Err(Unreadable);
                    }
                }
                '`' | '\'' | '"' | '[' => return Err(Unreadable),
                '$' if self.peek_at(1) == Some('(') => return Err(Unreadable),
                _ => {}
            }
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        Ok(text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|name| is_name(name))
            .map(str::to_owned)
            .collect())
    }

    /// 埋め込んだ文と閉じる括弧。ヒアドキュメントの本文が括弧をまたぐと、シェルが本文をコマンドとして動かすことがあるので
    /// 読まない。
    fn embedded(&mut self) -> Read<Script> {
        if !self.pending.is_empty() {
            return Err(Unreadable);
        }
        let inner = self.script(&[])?;
        if self.pending.is_empty() && self.eat(")") {
            Ok(inner)
        } else {
            Err(Unreadable)
        }
    }

    fn dollar(&mut self, quoted: bool) -> Read<Atom> {
        self.at += 1;
        let Some(next) = self.peek() else {
            return Ok(Atom::Char('$', quoted));
        };
        match next {
            '(' if self.peek_at(1) == Some('(') => {
                self.at += 2;
                Ok(Atom::Math(self.arithmetic(false)?))
            }
            '(' => {
                self.at += 1;
                let in_test = std::mem::take(&mut self.in_test);
                let inner = self.embedded()?;
                self.in_test = in_test;
                Ok(Atom::Sub(inner, quoted))
            }
            '{' => {
                self.at += 1;
                let mut depth = 1;
                let mut inner = String::new();
                loop {
                    let c = self.peek().ok_or(Unreadable)?;
                    self.at += 1;
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        // 中のコマンドの埋め込みと、zsh の `${(e)x}` のような働き。
                        '(' | '`' | '\'' | '"' | '\\' | '\n' => return Err(Unreadable),
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    inner.push(c);
                }
                // `${x:?文}` は値が無ければ止まり、あればそのままの値になる。
                let required = inner
                    .split_once('?')
                    .filter(|(_, message)| !message.contains('$'))
                    .map(|(name, _)| name.strip_suffix(':').unwrap_or(name))
                    .filter(|name| is_name(name));
                if let Some(name) = required {
                    Ok(Atom::Var(name.to_owned(), quoted))
                } else if is_name(&inner) {
                    Ok(Atom::Var(inner, quoted))
                } else if inner.strip_prefix('#').is_some_and(is_name) {
                    Ok(Atom::Number)
                } else if changes_or_runs(&inner) {
                    Err(Unreadable)
                } else {
                    Ok(part_of(&inner))
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut name = String::new();
                while let Some(c) = self
                    .peek()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    name.push(c);
                    self.at += 1;
                }
                // zsh は `$x:h` で親フォルダ、`$x[1,3]` で値の一部にする（引用符の中でも）。
                let modified = self.peek() == Some(':')
                    && self
                        .peek_at(1)
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '&');
                if self.peek() == Some('[') {
                    let subscript: String = self.chars[self.at + 1..]
                        .iter()
                        .take_while(|c| **c != ']')
                        .collect();
                    return if plain_subscript(&subscript) {
                        Ok(Atom::Part(name))
                    } else {
                        Err(Unreadable)
                    };
                }
                Ok(if modified {
                    Atom::Part(name)
                } else {
                    Atom::Var(name, quoted)
                })
            }
            '!' => {
                self.at += 1;
                Ok(Atom::Job)
            }
            '?' | '#' | '$' => {
                self.at += 1;
                Ok(Atom::Number)
            }
            c if c.is_ascii_digit() || matches!(c, '@' | '*' | '-') => {
                self.at += 1;
                Ok(Atom::Opaque)
            }
            '\'' if !quoted => {
                // `$'\n'` のような、決まった 1 文字だけを読む。
                self.at += 1;
                let decoded = [("\\n'", '\n'), ("\\t'", '\t'), ("\\0'", ' ')]
                    .into_iter()
                    .find_map(|(text, c)| self.eat(text).then_some(c));
                decoded.map(|c| Atom::Char(c, true)).ok_or(Unreadable)
            }
            // シェルによって意味が変わる書き方。
            '"' | '~' | '=' | '^' | '+' | '[' if !quoted => Err(Unreadable),
            '[' | '=' | '^' | '~' | '+' if quoted => Err(Unreadable),
            _ => Ok(Atom::Char('$', quoted)),
        }
    }

    fn backquote(&mut self, quoted: bool) -> Read<Atom> {
        self.at += 1;
        let mut inner = String::new();
        loop {
            let c = self.peek().ok_or(Unreadable)?;
            self.at += 1;
            match c {
                '`' => break,
                '\\' => {
                    let next = self.peek().ok_or(Unreadable)?;
                    self.at += 1;
                    if !matches!(next, '`' | '\\' | '$') {
                        inner.push('\\');
                    }
                    inner.push(next);
                }
                c => inner.push(c),
            }
        }
        let mut parser = Parser::new(&inner, self.depth + 1);
        parser.documents = std::mem::take(&mut self.documents);
        let script = parser.script(&[])?;
        if parser.peek().is_some() || !parser.pending.is_empty() {
            return Err(Unreadable);
        }
        self.documents = parser.documents;
        Ok(Atom::Sub(script, quoted))
    }
}

fn group(body: Script, subshell: bool) -> Node {
    Node {
        kind: Kind::Group { body, subshell },
        redirects: Vec::new(),
    }
}

/// 引用符の中にあるとみなした一部。
fn quoted(atom: Atom) -> Atom {
    match atom {
        Atom::Var(name, _) => Atom::Var(name, true),
        Atom::Sub(script, _) => Atom::Sub(script, true),
        other => other,
    }
}

/// `${名前…}` の展開。`${x:+文}` は値を出さない。
fn part_of(inner: &str) -> Atom {
    let name: String = inner
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let rest = &inner[name.len()..];
    if is_name(&name) && !rest.starts_with('+') && !rest.starts_with(":+") {
        Atom::Part(name)
    } else {
        Atom::Opaque
    }
}

/// 添え字が数か全部を指す記号だけか。ほかは計算として読まれ、変数の値の中のコマンドが動くことがある。
fn plain_subscript(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '-' | ',' | '@' | '*'))
}

/// `${…}` の中が、変数を書き換えるか、変数の値の中のコマンドを動かしうるか。
fn changes_or_runs(inner: &str) -> bool {
    let name: String = inner
        .trim_start_matches(['#', '!'])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    let rest = &inner[inner.find(name.as_str()).unwrap_or_default() + name.len()..];
    let nested = rest.contains('$');
    // `${x:=…}`・`${x=…}`・`${x::=…}`。
    if rest.starts_with('=') || inner.contains(":=") || (nested && rest.contains('=')) {
        return true;
    }
    // `${x@P}` は値をプロンプトとして開く。
    if rest.starts_with('@') {
        return true;
    }
    if let Some(subscript) = rest.strip_prefix('[') {
        return !plain_subscript(subscript.split(']').next().unwrap_or_default());
    }
    // `${x:位置:長さ}` は計算として読まれる。`${x:-…}` などの代わりの値は計算ではない。
    rest.strip_prefix(':').is_some_and(|offset| {
        !offset.starts_with(['-', '+', '?'])
            && !offset
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ':' | ' ' | '-'))
    })
}

/// `名前=値` の形なら、名前と値。`名前+=値` は、値が分からない物として読む。
fn assignment(word: &[Atom]) -> Option<(String, Word)> {
    let equals = word
        .iter()
        .position(|atom| *atom == Atom::Char('=', false))?;
    let name = bare(&word[..equals])?;
    if let Some(name) = name.strip_suffix('+') {
        return is_name(name).then(|| (name.to_owned(), vec![Atom::Opaque]));
    }
    is_name(&name).then(|| (name, word[equals + 1..].to_vec()))
}

/// 引用符の外の `{a,b}` を開いた語の並び（無ければそのまま 1 つ）。`{1..5}` と、開くと多すぎる語は値の分からない物にする。
pub(crate) fn braces(word: &[Atom]) -> Vec<Word> {
    let opens = word
        .iter()
        .filter(|atom| **atom == Atom::Char('{', false))
        .count();
    if opens == 0 {
        vec![word.to_vec()]
    } else if opens > MAX_BRACES || opened_count(word) > MAX_OPENED {
        vec![vec![Atom::Opaque]]
    } else {
        open_braces(word)
    }
}

/// 開いた語の数の見積もり。波括弧ごとの選択肢の数を掛けて多めに数える。
fn opened_count(word: &[Atom]) -> usize {
    let mut groups: Vec<usize> = Vec::new();
    let mut total: usize = 1;
    // `{1..5}` も選択肢と同じに増える。
    let ranges = word
        .windows(2)
        .filter(|pair| *pair == [Atom::Char('.', false), Atom::Char('.', false)])
        .count();
    for _ in 0..ranges {
        total = total.saturating_mul(MAX_RANGE);
    }
    for atom in word {
        match atom {
            Atom::Char('{', false) => groups.push(1),
            Atom::Char(',', false) => {
                if let Some(choices) = groups.last_mut() {
                    *choices += 1;
                }
            }
            Atom::Char('}', false) => {
                total = total.saturating_mul(groups.pop().unwrap_or(1));
            }
            _ => {}
        }
    }
    total
}

/// `1..3` のような短い数の並び。
fn numbers(range: &[Atom]) -> Option<Vec<Word>> {
    let text = bare(range)?;
    let (from, to) = text.split_once("..")?;
    // `01` は桁をそろえるシェルがある。
    let number = |text: &str| -> Option<usize> {
        let plain =
            text.chars().all(|c| c.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
        text.parse().ok().filter(|_| plain)
    };
    let (from, to) = (number(from)?, number(to)?);
    (from <= to && to - from < MAX_RANGE).then(|| {
        (from..=to)
            .map(|number| {
                number
                    .to_string()
                    .chars()
                    .map(|c| Atom::Char(c, false))
                    .collect()
            })
            .collect()
    })
}

fn open_braces(word: &[Atom]) -> Vec<Word> {
    let is = |atom: &Atom, c: char| *atom == Atom::Char(c, false);
    let Some(open) = word.iter().position(|atom| is(atom, '{')) else {
        return vec![word.to_vec()];
    };
    let mut depth = 0;
    let mut cuts = vec![open];
    let mut close = None;
    for (at, atom) in word.iter().enumerate().skip(open) {
        if is(atom, '{') {
            depth += 1;
        } else if is(atom, '}') {
            depth -= 1;
            if depth == 0 {
                close = Some(at);
                break;
            }
        } else if depth == 1 && is(atom, ',') {
            cuts.push(at);
        }
    }
    let Some(close) = close else {
        return vec![word.to_vec()];
    };
    let tails = open_braces(&word[close + 1..]);
    let inner = &word[open + 1..close];
    let range = inner
        .windows(2)
        .any(|pair| is(&pair[0], '.') && is(&pair[1], '.'));
    let middles: Vec<Word> = if cuts.len() > 1 {
        cuts.push(close);
        cuts.windows(2)
            .flat_map(|pair| open_braces(&word[pair[0] + 1..pair[1]]))
            .collect()
    } else if range {
        numbers(inner).unwrap_or_else(|| vec![vec![Atom::Opaque]])
    } else {
        vec![word[open..=close].to_vec()]
    };
    middles
        .iter()
        .flat_map(|middle| {
            tails.iter().map(move |tail| {
                let mut whole = word[..open].to_vec();
                whole.extend(middle.iter().cloned());
                whole.extend(tail.iter().cloned());
                whole
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn つないだ文と制御と埋め込みを読む() {
        for text in [
            "a; b && c || d | e & f",
            "for f in a b; do echo \"$f\"; done",
            "while IFS= read -r x; do echo $x; done < list",
            "if [ -f a ]; then b; elif c; then d; else e; fi",
            "case $x in a|b) c ;; *) d;; esac",
            "x=$(git rev-parse HEAD) && echo `date`",
            "cat <<'EOF' > out\n$(not run)\nEOF\necho done",
            "git commit -m \"$(cat <<'EOF'\n題\n\n本文\nEOF\n)\"",
            "[[ $x =~ ^(a|b)$ && -f y ]] && echo ok",
            "(cd a && ls) 2>&1 | head",
            "echo $((1 + (2 * 3))) # コメント",
            "{ a; b; } > out 2>/dev/null",
            "echo a \\\n  b",
            "echo ${x%.rs} ${x:-a} ${x:0:3} ${x[1]} ${x##*/} ${x%=*}",
        ] {
            assert!(parse(text).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn シェルによって意味が変わる文と崩れた文は読まない() {
        for text in [
            "f() { rm x; }",
            "function f { a; }",
            "a=(1 2)",
            "echo 'x",
            "echo $(ls",
            "echo x >! y",
            "echo ${(e)x}",
            "rm $~x",
            "ls *(e:'rm x':)",
            "a &&",
            "cat <<EOF\nx",
            "echo $'\\x41'",
            "ls\r\nrm x",
            "if a; then b",
            ": ${D:=x}",
            ": ${D=x}",
            "echo ${x@P}",
            "echo ${x[y]}",
            "echo ${x:y}",
            "echo $x[y]",
            "x=$(cat <<'E')\nls\nE",
            "cat <(cat <<'E')\nls\nE",
            "echo <<'A' $(echo x\nls\nA\n)",
            "echo x &>! y",
            "echo x >&! y",
        ] {
            assert!(parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn 波括弧を開く() {
        let words = |text: &str| -> Vec<String> {
            let parsed = parse(text).unwrap();
            let Kind::Simple { words, .. } = &parsed.script[0].stages[0].kind else {
                panic!()
            };
            words
                .iter()
                .flat_map(|word| braces(word))
                .map(|word| bare(&word).unwrap_or_else(|| "?".to_owned()))
                .collect()
        };
        assert_eq!(
            words("mkdir a/{b,c{d,e}}/f"),
            ["mkdir", "a/b/f", "a/cd/f", "a/ce/f"]
        );
        assert_eq!(
            words("echo {} {x} a{1..3} {a..c} {1..99}"),
            ["echo", "{}", "{x}", "a1", "a2", "a3", "?", "?"]
        );
    }
}
