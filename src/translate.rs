//! 会話の応答の翻訳（tanacode の `translate` の移植）。macOS 標準の翻訳で日本語に訳します。
//!
//! 訳すのは Mac の中だけで、外へは送りません。macOS 15 以降の Translation フレームワークを、
//! 同梱の補助プログラム（`native/translate/main.swift`、`scripts/build-translate-helper.sh` で作る）から呼びます。
//! 補助プログラムが無い・macOS でない・画面が日本語でないときは、ボタンを出しません。
//!
//! 訳し方は 2 つ: ボタンで訳す（訳を本文の下に開く）と、設定の「自動で訳す」（画面に出た返事と投稿を裏で順に訳し、
//! 本文の代わりに訳を出す。「原文を見る」で戻せる）。訳した文はデータベースの `translations` に残し、
//! 同じ本文を二度訳しません（キーは原文そのものなので、本文が直されたら別の文として訳し直します）。

use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, LazyLock, mpsc},
    time::{Duration, Instant},
};

/// 補助プログラムの名前。
pub(crate) const HELPER: &str = "tanacode-translate";
/// システム設定の「言語と地域」（翻訳データの入れ方を案内するときに開く）。
#[cfg(target_os = "macos")]
const LANGUAGE_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.Localization-Settings.extension";
/// 1 回に訳す量の上限（長い応答でも収まる大きさ。1 行に 50 ミリ秒ほどかかる）。
pub(crate) const MAX_TEXTS: usize = 1000;
pub(crate) const MAX_CHARS: usize = 100_000;
/// 訳した文を覚えておく数（データベースにも同じ数だけ残します。古く使ったものから捨てます）。
pub(crate) const MAX_CACHED: usize = 1000;
/// 「訳すか」を覚えておく本文の数（描くたびに判定し直さないため。超えたら全部忘れて判定し直します）。
const MAX_JUDGED: usize = 5000;
/// 覚えておく `layout_key` の数の上限。
const MAX_LAYOUTS: usize = 100_000;
/// `layout_key` を作り直すかを決める物（訳せるか・自動か・訳の様子と「原文を見る」を変えた回数）。
type LayoutsAt = (bool, bool, u64, u64);

/// 訳せないわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    /// 元が日本語。
    SameLanguage,
    /// 翻訳データ（言語）が入っていない。
    NotInstalled,
    /// macOS の翻訳が対応していない言語・言語を判定できない。
    Unsupported,
    /// そのほか（`message` にわけ）。
    Failed,
}

/// 補助プログラムの返事。`texts` は渡したものと同じ順・同じ数。`source` は元の言語（en など）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Done {
        texts: Vec<String>,
    },
    Failed {
        error: Error,
        source: Option<String>,
        message: Option<String>,
    },
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            error: Error::Failed,
            source: None,
            message: Some(message.into()),
        }
    }
}

// ---- 訳す前後の文字の扱い ----
// macOS の翻訳に複数行をまとめて渡すと、改行が空行に増える。そのため 1 行ずつ渡す。
// コードブロック（引用の中のものも）とリンクの参照の定義は訳さない。行頭の字下げ・引用・リスト・見出しの印は外して渡し、
// 訳したあとに付け直す（インラインコードは、訳しても `…` のまま残る）。

/// 囲みの印（引用の > の後ろも見る）と、その後ろ。
static FENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:>\s?)*\s*(`{3,}|~{3,})(.*)$").unwrap());
/// リンクの参照の定義（[1]: https://…）。訳すと、本文のリンクとつながらなくなる。
static LINK_DEFINITION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\[[^\]]+\]:\s*\S").unwrap());
static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(\s*(?:>\s*)*(?:[-*+]\s+(?:\[[ xX]\]\s+)?|\d+[.)]\s+|#{1,6}\s+)?)").unwrap()
});

/// 訳さずに残すもの: インラインのコード・URL・@メンション・ファイルのパス（`src/main.rs`・`~/x`・`main.rs`）。
/// 翻訳に渡す前に `⟦番号⟧` に置き換え、訳したあとに戻します。
static KEEP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"`[^`\n]+`|https?://\S+|@[\w\-.]+|(?:~|\.{1,2})?[\w.\-]*(?:/[\w.\-~@+]+)+/?|\b[\w\-]{2,}\.[a-z][a-z0-9]{0,5}\b",
    )
    .unwrap()
});
/// 残すものの後ろに付いた、文の区切りの字（残さずに訳に任せる）。
const TRAILING: &[char] = &['.', ',', ':', ';', '!', '?', ')'];

/// 残すものを `⟦番号⟧` に置き換えた文と、置き換えたもの（番号の順）。
fn protect(body: &str) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut kept = Vec::new();
    let mut last = 0;
    for found in KEEP.find_iter(body) {
        let piece = found.as_str();
        // インラインのコードはそのまま。ほかは後ろの区切りの字を外す（「see src/main.rs.」の「.」）。
        let piece = if piece.starts_with('`') {
            piece
        } else {
            piece.trim_end_matches(TRAILING)
        };
        if piece.is_empty() || piece == "/" {
            continue;
        }
        out.push_str(&body[last..found.start()]);
        out.push_str(&placeholder(kept.len()));
        kept.push(piece.to_owned());
        last = found.start() + piece.len();
    }
    out.push_str(&body[last..]);
    (out, kept)
}

fn placeholder(index: usize) -> String {
    format!("⟦{index}⟧")
}

/// 訳の中の `⟦番号⟧` を元に戻します。どれかが無い・二度出る（翻訳に崩された）なら `None`（その行は原文のまま）。
fn restore(translated: &str, kept: &[String]) -> Option<String> {
    let mut out = translated.to_owned();
    for (index, piece) in kept.iter().enumerate() {
        let mark = placeholder(index);
        if out.matches(&mark).count() != 1 {
            return None;
        }
        out = out.replace(&mark, piece);
    }
    Some(out)
}

/// 訳す行と、外した行頭の印。
#[derive(Debug, PartialEq)]
pub(crate) struct Plan {
    lines: Vec<String>,
    /// 訳す行の番号と、外した行頭の印、訳さずに残したもの。
    slots: Vec<(usize, String, Vec<String>)>,
    /// 翻訳に渡す文字（`slots` と同じ順。残すものは `⟦番号⟧` に置き換え済み）。
    pub texts: Vec<String>,
    /// 置き換える前の文字（`texts` と同じ順。言語の判定に使う）。
    bodies: Vec<String>,
}

pub(crate) fn plan(text: &str) -> Plan {
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut slots = Vec::new();
    let mut texts = Vec::new();
    let mut bodies = Vec::new();
    let mut fence: Option<String> = None;
    for (index, line) in lines.iter().enumerate() {
        let found = FENCE.captures(line);
        let (mark, rest) = found.as_ref().map_or(("", ""), |caps| {
            (
                caps.get(1).map_or("", |m| m.as_str()),
                caps.get(2).map_or("", |m| m.as_str()),
            )
        });
        if let Some(open) = &fence {
            // 開いたときと同じ文字で、同じ長さ以上の印だけの行が来たら閉じる（```bash などは入れ子の中の開く印）。
            if !mark.is_empty()
                && mark.as_bytes()[0] == open.as_bytes()[0]
                && mark.len() >= open.len()
                && rest.trim().is_empty()
            {
                fence = None;
            }
            continue;
        }
        if !mark.is_empty() {
            fence = Some(mark.to_owned());
            continue;
        }
        if LINK_DEFINITION.is_match(line) {
            continue;
        }
        let prefix = PREFIX
            .captures(line)
            .map_or("", |caps| caps.get(1).map_or("", |m| m.as_str()));
        let raw = &line[prefix.len()..];
        let (body, kept) = protect(raw);
        // 文字（どの言語でも）を含む行だけ訳す。表の区切りの行（| --- |）や、パスやコードだけの行も訳さない。
        if !body.chars().any(char::is_alphabetic) {
            continue;
        }
        slots.push((index, prefix.to_owned(), kept));
        texts.push(body);
        bodies.push(raw.to_owned());
    }
    Plan {
        lines,
        slots,
        texts,
        bodies,
    }
}

/// 訳した文字を元の行に戻します。表の行は、区切りの | の数が変わったら（崩れたら）原文のままにします。
/// 残したもの（コード・パス・メンション）が訳の中で崩れた行も、原文のままにします。
pub(crate) fn apply(plan: &Plan, translated: &[String]) -> String {
    let mut lines = plan.lines.clone();
    for (index, (line, prefix, kept)) in plan.slots.iter().enumerate() {
        let Some(text) = translated.get(index).map(|text| text.trim()) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        // 区切りの数は、印に置き換えたあとの文で数える（インラインのコードの中の `\|` は数えない）。
        let original = &plan.texts[index];
        if original.contains('|') && original.matches('|').count() != text.matches('|').count() {
            continue;
        }
        let Some(text) = restore(text, kept) else {
            continue;
        };
        lines[*line] = format!("{prefix}{text}");
    }
    lines.join("\n")
}

/// 日本語でない文か。印に置き換える前の本文から、コード・URL・パスを除いた文字で、日本語の文字がラテン文字の 1 割に満たなければ、日本語でないとみなします
/// （ラテン文字の言語だけが対象。英語の 1〜2 語のような短いものには出しません）。
pub(crate) fn is_mostly_foreign(text: &str) -> bool {
    static INLINE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`[^`\n]*`").unwrap());
    static NOT_PROSE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"https?://\S+|\S*(?:/|\w\.\w)\S*").unwrap());
    const MIN_LATIN: usize = 20;
    let joined = plan(text).bodies.join("\n");
    let prose = INLINE_CODE.replace_all(&joined, "");
    let prose = NOT_PROSE.replace_all(&prose, "");
    let latin = prose.chars().filter(char::is_ascii_alphabetic).count();
    let japanese = prose
        .chars()
        .filter(|c| matches!(*c as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xFF66..=0xFF9F))
        .count();
    latin >= MIN_LATIN && japanese * 10 < latin
}

/// 補助プログラムの返事（JSON 1 行）を読みます。形が違えば Failed。
pub(crate) fn parse_output(stdout: &str, count: usize) -> Outcome {
    let unreadable = || Outcome::failed("翻訳の補助プログラムの応答を読み取れませんでした");
    let Ok(data) = serde_json::from_str::<Value>(stdout.trim()) else {
        return unreadable();
    };
    let source = data["source"].as_str().map(str::to_owned);
    if data["ok"] == true
        && let Some(texts) = data["texts"].as_array()
        && texts.len() == count
        && texts.iter().all(Value::is_string)
    {
        return Outcome::Done {
            texts: texts
                .iter()
                .filter_map(|text| text.as_str().map(str::to_owned))
                .collect(),
        };
    }
    if data["ok"] == false {
        let error = match data["error"].as_str() {
            Some("same-language") => Error::SameLanguage,
            Some("not-installed") => Error::NotInstalled,
            Some("unsupported") => Error::Unsupported,
            Some("failed") => Error::Failed,
            _ => return unreadable(),
        };
        return Outcome::Failed {
            error,
            source,
            message: data["message"].as_str().map(str::to_owned),
        };
    }
    unreadable()
}

/// 補助プログラムの場所。`.app` の中なら Contents/Resources、`cargo run` ならビルドの出力先（target/native）。
fn helper_path() -> Option<PathBuf> {
    helper_beside(&std::env::current_exe().ok()?)
}

/// `exe`（`.app/Contents/MacOS/…` か、`target/debug/…`・`--target` を付けた `target/<種類>/debug/…`）から見た、
/// 補助プログラムの場所。
/// ビルドしたときのフォルダ（`CARGO_MANIFEST_DIR`）は使わない。配る物に、ビルドした人のフォルダの名前が入ってしまうため。
fn helper_beside(exe: &std::path::Path) -> Option<PathBuf> {
    let above = exe.parent()?.parent()?;
    let built = [Some(above), above.parent()];
    std::iter::once(above.join("Resources"))
        .chain(built.into_iter().flatten().map(|dir| dir.join("native")))
        .map(|dir| dir.join(HELPER))
        .find(|path| path.is_file())
}

/// 使えるか（macOS 15 以降で、補助プログラムがある）なら、その場所。
fn available_helper() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let version = Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    let major: u32 = String::from_utf8_lossy(&version.stdout)
        .trim()
        .split('.')
        .next()?
        .parse()
        .ok()?;
    (major >= 15).then(helper_path).flatten()
}

/// 補助プログラムを 1 回動かします。訳す文字は標準入力で渡します。
/// 補助プログラムも自分で止まる（20 秒 + 1 行 0.1 秒）が、それより少し長く待っても返事が無ければ止めます。
fn run_helper(path: &std::path::Path, texts: &[String]) -> Outcome {
    let timeout = Duration::from_millis(30_000 + 150 * texts.len() as u64);
    let mut child = match Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return Outcome::failed(error.to_string()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        // 補助プログラムが先に終わっていたときの書き込みの失敗は、下の結果で分かるので捨てる。
        let _ = stdin.write_all(json!({ "texts": texts }).to_string().as_bytes());
    }
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        if let Some(stdout) = stdout.as_mut() {
            let _ = stdout.read_to_string(&mut out);
        }
        out
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Outcome::failed("時間内に翻訳が完了しませんでした");
            }
        }
    }
    parse_output(&reader.join().unwrap_or_default(), texts.len())
}

/// 文を訳すもの（テストでは差し替えます）。
pub(crate) type Runner = Arc<dyn Fn(&[String]) -> Outcome + Send + Sync>;

/// ブロックの訳文の様子（どれも、その原文に対してのもの）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum State {
    Loading,
    Open(String),
    Failed(Outcome),
}

/// 入れた順に、多くても `limit` 件だけ覚える表（古く入れたものから捨てます）。
/// 訳した文・訳文の様子・「原文を見る」の覚えに使い、どれも同じやり方で捨てます。
struct Bounded<V> {
    map: HashMap<String, V>,
    order: VecDeque<String>,
    limit: usize,
    /// 中身を変えた回数。
    revision: u64,
}

impl<V> Bounded<V> {
    fn new(limit: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            limit,
            revision: 0,
        }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.map.get(key)
    }

    fn contains(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    /// 入れます。前からあるものは中身だけ替え、順は変えません。
    fn insert(&mut self, key: &str, value: V) {
        self.revision += 1;
        if self.map.insert(key.to_owned(), value).is_none() {
            self.order.push_back(key.to_owned());
        }
        while self.order.len() > self.limit {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }

    fn remove(&mut self, key: &str) -> Option<V> {
        let value = self.map.remove(key)?;
        self.revision += 1;
        self.order.retain(|old| old != key);
        Some(value)
    }

    fn retain(&mut self, mut keep: impl FnMut(&V) -> bool) {
        self.revision += 1;
        self.map.retain(|_, value| keep(value));
        let map = &self.map;
        self.order.retain(|key| map.contains_key(key));
    }
}

/// 自動で訳し始めたものを、画面に出なくなってから取り消すまでのフレームの数。
const UNSEEN_FRAMES: u64 = 2;

/// 会話と投稿の訳文。訳すのは 1 つずつ順に（続けて押されても、たくさんの投稿が一度に画面に出ても、
/// 補助プログラムを一度にたくさん起動しない。訳している間も画面は止まらない）。
///
/// 順番を待っているものは `wanted` に入れ、裏のスレッドは訳す前にまだ要るかを確かめます。自動で訳し始めて画面の外に
/// 流れたもの・自動を切ったあとのもの・画面の言語を替えたあとのものは `wanted` から外すので、補助プログラムを起動しません。
pub(crate) struct Translations {
    runner: Option<Runner>,
    jobs: Option<mpsc::Sender<(String, Vec<String>)>>,
    results: Option<mpsc::Receiver<(String, Outcome)>>,
    /// まだ訳してほしいもの（キーは原文。裏のスレッドと分け合う）。
    wanted: Arc<std::sync::Mutex<HashSet<String>>>,
    /// 開いている・訳している途中・訳せなかったブロック（キーは原文）。
    states: Bounded<State>,
    /// 訳した文（キーは原文）。多くなったら古く訳したものから捨てます（データベースと同じ順）。
    cache: Bounded<String>,
    /// 自動で訳すか（設定の「自動で訳す」）。
    auto: bool,
    /// 自動で訳したもののうち、「原文を見る」で原文に戻しているもの（キーは原文）。
    originals: Bounded<()>,
    /// 自動で訳し始めて、まだ届いていないものと、最後に画面に出たフレーム。
    seen: HashMap<String, u64>,
    /// `poll` を呼んだ数（フレームの数）。
    frame: u64,
    /// 訳すか（日本語でない文か）を判定した結果（キーは原文）。
    judged: HashMap<String, bool>,
    /// 本文ごとの `layout_key`（キーは本文の見分け）と、作ったときの訳の様子。
    layouts: (LayoutsAt, HashMap<u64, u64>),
    /// 訳し終わって、まだデータベースに残していないもの（原文と訳）。
    fresh: Vec<(String, String)>,
}

/// 自動で訳すときに、本文の代わりに出すもの。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shown<'a> {
    /// 原文（訳していない・訳している途中・訳せなかった・「原文を見る」を押した）。
    Original,
    /// 訳。
    Translated(&'a str),
}

impl Translations {
    /// `enabled` が偽（画面が日本語でない）なら、何も訳しません。
    pub(crate) fn new(enabled: bool) -> Self {
        Self::with_runner(helper_runner(enabled))
    }

    pub(crate) fn with_runner(runner: Option<Runner>) -> Self {
        Self {
            runner,
            jobs: None,
            results: None,
            wanted: Arc::default(),
            states: Bounded::new(MAX_CACHED),
            cache: Bounded::new(MAX_CACHED),
            auto: false,
            originals: Bounded::new(MAX_CACHED),
            seen: HashMap::new(),
            frame: 0,
            judged: HashMap::new(),
            layouts: Default::default(),
            fresh: Vec::new(),
        }
    }

    /// 画面の言語が変わったとき: 日本語になったら訳せるように、日本語でなくなったら訳さないようにします。
    /// 順番を待っているものは取り消します（訳している途中の 1 件は、訳し終えて覚えるだけ）。
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.runner = helper_runner(enabled);
        self.jobs = None;
        self.cancel_where(|_| true);
    }

    /// 訳せるか（macOS 15 以降で補助プログラムがあり、画面が日本語）。
    pub(crate) fn available(&self) -> bool {
        self.runner.is_some()
    }

    pub(crate) fn auto(&self) -> bool {
        self.auto
    }

    /// 自動で訳すかを切り替えます。切るときは、自動で訳したもの・訳している途中のもの・訳せなかったものを外し
    /// （ボタンで訳す形に戻る）、順番を待っているものは取り消します。訳している途中の 1 件は、届いたら覚えて残すだけで開きません。
    pub(crate) fn set_auto(&mut self, auto: bool) {
        if self.auto == auto {
            return;
        }
        self.auto = auto;
        if !auto {
            self.cancel_where(|_| true);
            self.states.retain(|_| false);
            self.originals.retain(|_| false);
        }
    }

    /// 前に訳して残した文を読み込みます（起動したとき。古いものから順に渡します）。
    pub(crate) fn preload(&mut self, entries: impl IntoIterator<Item = (String, String)>) {
        for (text, translated) in entries {
            self.cache.insert(&text, translated);
        }
    }

    /// 投稿が消されたとき: その原文の訳と様子を忘れます（データベースの行は呼ぶ側が消す）。
    pub(crate) fn forget(&mut self, text: &str) {
        self.cache.remove(text);
        self.states.remove(text);
        self.originals.remove(text);
        self.cancel_where(|key| key == text);
    }

    /// 本文 `text` の出し方に効く訳の様子（訳せるか・自動か・訳す操作を出すか・訳の様子と訳文・原文を見ているか）。
    /// 画面の行の高さの覚えの鍵に入れます（`virtual_rows`。見えない所で訳が届いても、鍵が変わって測り直す）。
    ///
    /// 表は本文全体をキーに引くので、毎フレーム全部の行で引くと会話が長いほど重くなります。訳の様子がどれも変わって
    /// いない間は、前に作った鍵を軽い見分け（`virtual_rows::body_mark`）で引きます。
    pub(crate) fn layout_key(&mut self, text: &str) -> u64 {
        let now = (
            self.runner.is_some(),
            self.auto,
            self.states.revision,
            self.originals.revision,
        );
        if self.layouts.0 != now || self.layouts.1.len() >= MAX_LAYOUTS {
            self.layouts = (now, HashMap::new());
        }
        let mark = crate::virtual_rows::key(crate::virtual_rows::body_mark(text));
        if let Some(&known) = self.layouts.1.get(&mark) {
            return known;
        }
        let key = self.make_layout_key(text);
        self.layouts.1.insert(mark, key);
        key
    }

    fn make_layout_key(&mut self, text: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let offers = self.offers(text);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.runner.is_some(), self.auto, offers).hash(&mut hasher);
        match self.states.get(text) {
            None => 0u8.hash(&mut hasher),
            Some(State::Loading) => 1u8.hash(&mut hasher),
            Some(State::Open(translated)) => (2u8, translated).hash(&mut hasher),
            Some(State::Failed(outcome)) => (3u8, format!("{outcome:?}")).hash(&mut hasher),
        }
        self.originals.contains(text).hash(&mut hasher);
        hasher.finish()
    }

    /// このブロックを訳すか（訳せて、日本語でない文か）。判定は覚えておきます。
    pub(crate) fn offers(&mut self, text: &str) -> bool {
        if self.runner.is_none() {
            return false;
        }
        if let Some(&offers) = self.judged.get(text) {
            return offers;
        }
        if self.judged.len() >= MAX_JUDGED {
            self.judged.clear();
        }
        let offers = is_mostly_foreign(text);
        self.judged.insert(text.to_owned(), offers);
        offers
    }

    pub(crate) fn state(&self, text: &str) -> Option<&State> {
        self.states.get(text)
    }

    /// 自動で訳すときに、本文の代わりに出すもの。
    pub(crate) fn shown(&self, text: &str) -> Shown<'_> {
        match self.states.get(text) {
            Some(State::Open(translated)) if self.auto && !self.originals.contains(text) => {
                Shown::Translated(translated)
            }
            _ => Shown::Original,
        }
    }

    /// 「原文を見る」を押しているか。
    pub(crate) fn showing_original(&self, text: &str) -> bool {
        self.originals.contains(text)
    }

    /// 「原文を見る」「訳を見る」を押したとき。
    pub(crate) fn toggle_original(&mut self, text: &str) {
        if self.originals.remove(text).is_none() {
            self.originals.insert(text, ());
        }
    }

    /// 自動で訳すとき、画面に出たブロックで呼びます。まだ訳していなければ、覚えた訳を出すか、裏で訳し始めます。
    /// 訳せなかったものは訳し直しません（`retry` で訳し直す）。
    pub(crate) fn request(&mut self, text: &str, ctx: &eframe::egui::Context) {
        if !self.auto {
            return;
        }
        if let Some(seen) = self.seen.get_mut(text) {
            *seen = self.frame;
            return;
        }
        if self.states.contains(text) {
            return;
        }
        if self.open_or_start(text, ctx) {
            self.seen.insert(text.to_owned(), self.frame);
        }
    }

    /// 訳せなかったものを訳し直します（翻訳データを入れたあとなど）。
    pub(crate) fn retry(&mut self, text: &str, ctx: &eframe::egui::Context) {
        if matches!(self.states.get(text), Some(State::Failed(_))) {
            self.states.remove(text);
            self.open_or_start(text, ctx);
        }
    }

    /// ボタンを押したとき。開いていれば閉じ、訳した文があれば開き、無ければ訳し始めます
    /// （訳せなかったあとは、翻訳データを入れたあとなどのために、そのまま訳し直します）。
    pub(crate) fn toggle(&mut self, text: &str, ctx: &eframe::egui::Context) {
        match self.states.get(text) {
            Some(State::Loading) => return,
            Some(State::Open(_)) => {
                self.states.remove(text);
                return;
            }
            _ => {}
        }
        self.open_or_start(text, ctx);
    }

    /// 覚えた訳があれば開き、無ければ裏の順番に入れます。順番に入れたら真。
    fn open_or_start(&mut self, text: &str, ctx: &eframe::egui::Context) -> bool {
        if let Some(cached) = self.cache.get(text).cloned() {
            self.states.insert(text, State::Open(cached));
            return false;
        }
        let Some(runner) = self.runner.clone() else {
            return false;
        };
        let texts = plan(text).texts;
        if texts.len() > MAX_TEXTS || texts.iter().map(String::len).sum::<usize>() > MAX_CHARS {
            self.states.insert(
                text,
                State::Failed(Outcome::failed("長すぎるため翻訳できません")),
            );
            return false;
        }
        if self.jobs.is_none() {
            let (jobs, queue) = mpsc::channel::<(String, Vec<String>)>();
            let (done, results) = mpsc::channel();
            let repaint = ctx.clone();
            let wanted = self.wanted.clone();
            std::thread::spawn(move || {
                for (key, texts) in queue {
                    // 取り消されたもの（画面の外に流れた・自動を切った・言語を替えた）は、補助プログラムを起動しない。
                    let still = wanted.lock().is_ok_and(|wanted| wanted.contains(&key));
                    if !still {
                        continue;
                    }
                    let outcome = runner(&texts);
                    if done.send((key, outcome)).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            });
            self.jobs = Some(jobs);
            self.results = Some(results);
        }
        self.states.insert(text, State::Loading);
        if let Ok(mut wanted) = self.wanted.lock() {
            wanted.insert(text.to_owned());
        }
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send((text.to_owned(), texts));
        }
        true
    }

    /// 順番を待っているもののうち `cancel` が真のものを取り消し、その「訳している途中」を外します。
    fn cancel_where(&mut self, mut cancel: impl FnMut(&str) -> bool) {
        let cancelled: Vec<String> = match self.wanted.lock() {
            Ok(mut wanted) => {
                let cancelled: Vec<String> =
                    wanted.iter().filter(|key| cancel(key)).cloned().collect();
                for key in &cancelled {
                    wanted.remove(key);
                }
                cancelled
            }
            Err(_) => Vec::new(),
        };
        for key in cancelled {
            self.seen.remove(&key);
            if matches!(self.states.get(&key), Some(State::Loading)) {
                self.states.remove(&key);
            }
        }
    }

    /// 届いた訳文を受け取ります（描く前に毎フレーム呼びます）。自動で訳し始めて、しばらく画面に出ていないものは取り消します
    /// （また画面に出たら訳し始める）。
    pub(crate) fn poll(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        let unseen: HashSet<String> = self
            .seen
            .iter()
            .filter(|(_, seen)| **seen + UNSEEN_FRAMES < frame)
            .map(|(key, _)| key.clone())
            .collect();
        if !unseen.is_empty() {
            self.cancel_where(|key| unseen.contains(key));
        }
        let Some(results) = &self.results else {
            return;
        };
        let arrived: Vec<_> = results.try_iter().collect();
        for (text, outcome) in arrived {
            if let Ok(mut wanted) = self.wanted.lock() {
                wanted.remove(&text);
            }
            self.seen.remove(&text);
            let state = match outcome {
                Outcome::Done { texts } => {
                    let translated = apply(&plan(&text), &texts);
                    self.cache.insert(&text, translated.clone());
                    self.fresh.push((text.clone(), translated.clone()));
                    State::Open(translated)
                }
                failed => State::Failed(failed),
            };
            // 訳している間に閉じた（取り消した・自動を切った）ものには出さない（訳は覚えて残すだけ）。
            if matches!(self.states.get(&text), Some(State::Loading)) {
                self.states.insert(&text, state);
            }
        }
    }

    /// 訳し終わって、まだ残していないもの（原文と訳）を渡し、空にします。呼ぶ側がデータベースに残します。
    pub(crate) fn take_fresh(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.fresh)
    }

    /// 順番を待っているものの数（テスト用）。
    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.wanted.lock().map_or(0, |wanted| wanted.len())
    }
}

/// 補助プログラムで訳すもの（`enabled` が偽・使えないなら無し）。
fn helper_runner(enabled: bool) -> Option<Runner> {
    enabled
        .then(available_helper)
        .flatten()
        .map(|path| Arc::new(move |texts: &[String]| run_helper(&path, texts)) as Runner)
}

/// 言語の日本語の名前（よく出るものだけ。ほかは言語のコードのまま）。訳すのは画面が日本語のときだけなので、日本語で出します。
pub(crate) fn language_name(code: &str) -> String {
    let names = [
        ("en", "英語"),
        ("zh", "中国語"),
        ("ko", "韓国語"),
        ("fr", "フランス語"),
        ("de", "ドイツ語"),
        ("es", "スペイン語"),
        ("it", "イタリア語"),
        ("pt", "ポルトガル語"),
        ("ru", "ロシア語"),
    ];
    let base = code.split(['-', '_']).next().unwrap_or(code);
    names
        .iter()
        .find(|(id, _)| *id == base)
        .map_or_else(|| code.to_owned(), |(_, name)| (*name).to_owned())
}

/// システム設定の「言語と地域」を開きます（翻訳データを入れてもらうとき）。
pub(crate) fn open_language_settings() {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(LANGUAGE_SETTINGS_URL).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 補助プログラムは_app_の中とビルドの出力先のどちらからも見つかる() {
        let dir = tempfile::tempdir().unwrap();
        for (exe, helper) in [
            (
                "X.app/Contents/MacOS/tanacode-ex",
                "X.app/Contents/Resources",
            ),
            ("target/debug/tanacode-ex", "target/native"),
            (
                "cross/target/aarch64-apple-darwin/debug/tanacode-ex",
                "cross/target/native",
            ),
        ] {
            let exe = dir.path().join(exe);
            let helper = dir.path().join(helper).join(HELPER);
            assert_eq!(helper_beside(&exe), None);
            std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
            std::fs::write(&helper, "x").unwrap();
            assert_eq!(helper_beside(&exe), Some(helper));
        }
    }

    #[test]
    fn コードと参照の定義は訳さず_行頭の印は付け直す() {
        let text = "# Title\n- item one\n> quoted text\n```rust\nlet x = 1;\n```\n[1]: https://example.com\n| a | b |\n| --- | --- |\n1. step";
        let plan = plan(text);
        assert_eq!(
            plan.texts,
            ["Title", "item one", "quoted text", "| a | b |", "step"]
        );
        let translated: Vec<String> = ["題", "項目", "引用", "| あ | い |", "手順"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            apply(&plan, &translated),
            "# 題\n- 項目\n> 引用\n```rust\nlet x = 1;\n```\n[1]: https://example.com\n| あ | い |\n| --- | --- |\n1. 手順"
        );
        // 表の区切りの数が変わったら、原文のまま。
        let broken: Vec<String> = ["題", "項目", "引用", "あ い", "手順"]
            .map(str::to_owned)
            .to_vec();
        assert!(apply(&plan, &broken).contains("| a | b |"));
    }

    #[test]
    fn 日本語でない文だけを翻訳の対象にする() {
        assert!(is_mostly_foreign(
            "I read the README and fixed the typo in the second paragraph."
        ));
        assert!(!is_mostly_foreign("README の 2 段落目の誤字を直しました。"));
        assert!(!is_mostly_foreign("Done."));
        assert!(!is_mostly_foreign(
            "`src/main.rs` と https://example.com/some/long/path を見ました。"
        ));
    }

    #[test]
    fn 補助プログラムの返事を読む() {
        assert_eq!(
            parse_output(r#"{"ok":true,"texts":["あ","い"],"source":"en"}"#, 2),
            Outcome::Done {
                texts: vec!["あ".to_owned(), "い".to_owned()]
            }
        );
        assert_eq!(
            parse_output(r#"{"ok":false,"error":"not-installed","source":"en"}"#, 2),
            Outcome::Failed {
                error: Error::NotInstalled,
                source: Some("en".to_owned()),
                message: None
            }
        );
        assert!(matches!(
            parse_output(r#"{"ok":true,"texts":["あ"]}"#, 2),
            Outcome::Failed {
                error: Error::Failed,
                ..
            }
        ));
    }

    #[test]
    fn 押すと訳し_もう一度押すと閉じ_次は覚えた訳文を出す() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let runner: Runner = Arc::new(move |texts: &[String]| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Outcome::Done {
                texts: texts.iter().map(|text| format!("訳:{text}")).collect(),
            }
        });
        let mut translations = Translations::with_runner(Some(runner));
        let ctx = eframe::egui::Context::default();
        let text = "- First line of the reply\n- Second line";
        translations.toggle(text, &ctx);
        assert_eq!(translations.state(text), Some(&State::Loading));
        let started = Instant::now();
        while translations.state(text) == Some(&State::Loading) {
            assert!(started.elapsed() < crate::test_wait::LIMIT);
            std::thread::sleep(Duration::from_millis(10));
            translations.poll();
        }
        assert_eq!(
            translations.state(text),
            Some(&State::Open(
                "- 訳:First line of the reply\n- 訳:Second line".to_owned()
            ))
        );
        translations.toggle(text, &ctx);
        assert_eq!(translations.state(text), None);
        translations.toggle(text, &ctx);
        assert!(matches!(translations.state(text), Some(State::Open(_))));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn コード_パス_url_メンションは訳さずにそのまま残す() {
        let text = "Run `cargo test` in src/main.rs, see https://example.com/a and ask @alice.";
        let plan = plan(text);
        assert_eq!(plan.texts, ["Run ⟦0⟧ in ⟦1⟧, see ⟦2⟧ and ask ⟦3⟧."]);
        let translated = vec!["⟦1⟧ で ⟦0⟧ を実行し、⟦2⟧ を見て ⟦3⟧ に聞く。".to_owned()];
        assert_eq!(
            apply(&plan, &translated),
            "src/main.rs で `cargo test` を実行し、https://example.com/a を見て @alice に聞く。"
        );
        // 置き換えの印が崩れた行は原文のまま。
        let broken = vec!["実行して聞く。".to_owned()];
        assert_eq!(apply(&plan, &broken), text);
        // パスやコードだけの行は訳さない。
        assert!(plan_texts("`make check` ./scripts/build.sh").is_empty());
    }

    fn plan_texts(text: &str) -> Vec<String> {
        plan(text).texts
    }

    /// 訳し終わるまで待ちます（自動で訳すときは、画面に出し続けている形にする）。
    fn wait(translations: &mut Translations, text: &str) {
        let ctx = eframe::egui::Context::default();
        let started = Instant::now();
        while matches!(translations.state(text), Some(State::Loading)) {
            assert!(started.elapsed() < crate::test_wait::LIMIT);
            std::thread::sleep(Duration::from_millis(10));
            translations.poll();
            translations.request(text, &ctx);
        }
    }

    /// 開けるまで止まる翻訳（何回呼ばれたかも数える）。
    fn gated() -> (
        Runner,
        mpsc::Sender<()>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let (open, gate) = mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let runner: Runner = Arc::new(move |texts: &[String]| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = gate.lock().unwrap().recv();
            Outcome::Done {
                texts: texts.iter().map(|text| format!("訳:{text}")).collect(),
            }
        });
        (runner, open, calls)
    }

    #[test]
    fn 自動を切ったあとに届いた訳は開かずに覚えて残すだけで_待っているものは訳さない() {
        let (runner, open, calls) = gated();
        let mut translations = Translations::with_runner(Some(runner));
        let ctx = eframe::egui::Context::default();
        translations.set_auto(true);
        let first = "The first English post on the screen.";
        let second = "The second English post on the screen.";
        translations.request(first, &ctx);
        translations.request(second, &ctx);
        // 1 つ目を訳している間に切る。
        let started = Instant::now();
        while calls.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(started.elapsed() < crate::test_wait::LIMIT);
            std::thread::sleep(Duration::from_millis(5));
        }
        translations.set_auto(false);
        assert_eq!(translations.state(first), None);
        assert_eq!(translations.state(second), None);
        assert_eq!(translations.waiting(), 0);
        open.send(()).unwrap();
        let started = Instant::now();
        while translations.cache.get(first).is_none() {
            assert!(started.elapsed() < crate::test_wait::LIMIT);
            std::thread::sleep(Duration::from_millis(10));
            translations.poll();
        }
        // 届いた訳は開かず（下に訳の欄を出さない）、残すためにだけ渡す。
        assert_eq!(translations.state(first), None);
        assert_eq!(
            translations.take_fresh(),
            vec![(first.to_owned(), format!("訳:{first}"))]
        );
        // 2 つ目は取り消したので、補助プログラムを起動しない。
        let _ = open.send(());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn 画面の外に流れたものは取り消し_また出たら訳し始める() {
        let (runner, open, calls) = gated();
        let mut translations = Translations::with_runner(Some(runner));
        let ctx = eframe::egui::Context::default();
        translations.set_auto(true);
        let texts: Vec<String> = (0..5)
            .map(|index| format!("English post number {index} in a long channel."))
            .collect();
        for text in &texts {
            translations.request(text, &ctx);
        }
        // どれも画面に出なくなった（request を呼ばずにフレームが進む）。
        for _ in 0..=UNSEEN_FRAMES + 1 {
            translations.poll();
        }
        assert!(texts.iter().all(|text| translations.state(text).is_none()));
        assert_eq!(translations.waiting(), 0);
        for _ in 0..5 {
            let _ = open.send(());
        }
        std::thread::sleep(Duration::from_millis(100));
        // 裏で訳し始めていた 1 件のほかは、補助プログラムを起動しない。
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) <= 1);
        // また画面に出たら訳し始める。
        let calls_before = calls.load(std::sync::atomic::Ordering::SeqCst);
        translations.request(&texts[4], &ctx);
        assert!(matches!(
            translations.state(&texts[4]),
            Some(State::Loading) | Some(State::Open(_))
        ));
        open.send(()).unwrap();
        wait(&mut translations, &texts[4]);
        assert!(calls.load(std::sync::atomic::Ordering::SeqCst) > calls_before);
    }

    #[test]
    fn 覚えは上限を超えたら古く入れたものから捨て_消した投稿は忘れる() {
        let mut bounded = Bounded::new(3);
        for key in ["a", "b", "c", "d"] {
            bounded.insert(key, ());
        }
        assert!(!bounded.contains("a"));
        assert!(bounded.contains("d"));
        bounded.insert("b", ());
        bounded.insert("e", ());
        assert!(!bounded.contains("b"));
        let mut translations = Translations::with_runner(None);
        translations.set_auto(true);
        let text = "A post that will be deleted later on.";
        translations.preload([(text.to_owned(), "消す投稿。".to_owned())]);
        translations.request(text, &eframe::egui::Context::default());
        assert_eq!(translations.shown(text), Shown::Translated("消す投稿。"));
        translations.forget(text);
        assert_eq!(translations.state(text), None);
        assert!(translations.cache.get(text).is_none());
    }

    #[test]
    fn 表の区切りは印に置き換えたあとの文で数える() {
        let plan = plan("| `a \\| b` | value here |");
        assert_eq!(plan.texts, ["| ⟦0⟧ | value here |"]);
        let translated = vec!["| ⟦0⟧ | 値 |".to_owned()];
        assert_eq!(apply(&plan, &translated), "| `a \\| b` | 値 |");
    }

    #[test]
    fn 自動で訳すと本文の代わりに訳を出し_原文に切り替えられ_訳は一度だけ() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let runner: Runner = Arc::new(move |texts: &[String]| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Outcome::Done {
                texts: texts.iter().map(|text| format!("訳:{text}")).collect(),
            }
        });
        let mut translations = Translations::with_runner(Some(runner));
        let ctx = eframe::egui::Context::default();
        let text = "This post was written in English by someone.";
        // 切のときは訳し始めない。
        translations.request(text, &ctx);
        assert_eq!(translations.state(text), None);
        translations.set_auto(true);
        translations.request(text, &ctx);
        assert_eq!(translations.shown(text), Shown::Original);
        wait(&mut translations, text);
        let expected = format!("訳:{text}");
        assert_eq!(translations.shown(text), Shown::Translated(&expected));
        // 「原文を見る」と「訳を見る」。
        translations.toggle_original(text);
        assert_eq!(translations.shown(text), Shown::Original);
        translations.toggle_original(text);
        assert_eq!(translations.shown(text), Shown::Translated(&expected));
        // 新しく訳したものは、残すために一度だけ渡す。
        assert_eq!(
            translations.take_fresh(),
            vec![(text.to_owned(), expected.clone())]
        );
        assert!(translations.take_fresh().is_empty());
        // 切ると訳を閉じ、入れ直すと覚えた訳を出す（訳し直さない）。
        translations.set_auto(false);
        assert_eq!(translations.shown(text), Shown::Original);
        translations.set_auto(true);
        translations.request(text, &ctx);
        assert_eq!(translations.shown(text), Shown::Translated(&expected));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 本文が直されたら、別の文として訳し直す。
        let edited = "This post was edited in English by someone.";
        translations.request(edited, &ctx);
        wait(&mut translations, edited);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn 残した訳を読み込めば訳さずに出し_訳せなかったものは自動では訳し直さない() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let runner: Runner = Arc::new(move |_: &[String]| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Outcome::Failed {
                error: Error::NotInstalled,
                source: Some("en".to_owned()),
                message: None,
            }
        });
        let mut translations = Translations::with_runner(Some(runner));
        translations.set_auto(true);
        let ctx = eframe::egui::Context::default();
        let saved = "Saved translation from the last run.";
        translations.preload([(saved.to_owned(), "前に訳した文。".to_owned())]);
        translations.request(saved, &ctx);
        assert_eq!(
            translations.shown(saved),
            Shown::Translated("前に訳した文。")
        );
        let text = "This one cannot be translated right now.";
        translations.request(text, &ctx);
        wait(&mut translations, text);
        assert!(matches!(translations.state(text), Some(State::Failed(_))));
        assert_eq!(translations.shown(text), Shown::Original);
        translations.request(text, &ctx);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        // 「訳し直す」は訳し直す。
        translations.retry(text, &ctx);
        wait(&mut translations, text);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(translations.take_fresh().is_empty());
    }
}
