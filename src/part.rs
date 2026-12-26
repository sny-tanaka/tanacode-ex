//! 一部だけの引用で選んだ所。字の写しは持たず、元の文の中の場所と指紋（[`Part`]）だけを
//! 持ち、出すとき・エージェントに渡すときに、今の元の文から切り出します。
//!
//! - 場所は「画面に出る字」（`crate::markdown_text::shown_text`。`**` などの印を外した物）から空白を除いた並びの中で数えます。選んだ字は
//!   egui から届き、部品の間の空白と改行は egui が足した物なので、空白は比べません。
//! - 元の文を直して場所がずれたら、同じ長さの所を指紋で探し直します。見つからなければ、引用した所はもう無い（[`Cited::Lost`]）。
//!   前の字は、どこにも持っていないので出せません。
//! - 短い字の指紋は、当てずっぽうで確かめられます。元の投稿を消したら、引用した側からこれも落とします。決まりは
//!   [`drop_gone`] の 1 つで、手元の物（`TanacodeApp::forget_quoted_parts`）・保存した物（`db` の `forget_quoted_parts`。
//!   投稿を消す書き込みと同じトランザクション）・あとから戻る物（`TanacodeApp::settle_quotes`）のどれもが使います。

use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
};

/// 引用した所。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Part {
    /// 空白を除いた並びの中の、始まりの字の番号。
    start: usize,
    /// 字の数（空白を除く）。
    len: usize,
    /// 指紋（`Print`）。
    print: u64,
}

/// 引用の元 `source` がもう無ければ（`gone`）、引用した所 `part` を落とします（全体の引用と同じ形になり、「削除された投稿」と
/// 出る）。落としたら真。保存した形（JSON）の物にも使うので、`part` の型は問いません。
pub(crate) fn drop_gone<T>(
    source: &str,
    part: &mut Option<T>,
    gone: impl FnOnce(&str) -> bool,
) -> bool {
    let dropped = part.is_some() && gone(source);
    if dropped {
        *part = None;
    }
    dropped
}

/// 引用に出す・渡す物。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Cited {
    /// 元の全部を引用した。
    Whole,
    /// 引用した所の、今の字。
    Part(Rc<str>),
    /// 元を直して、引用した所が無くなった。
    Lost,
}

/// 字の並びの指紋。1 字ずつ足し引きできるので、長い文を 1 回なめるだけで同じ所を探せます。保存するので、作り方は変えません。
struct Print {
    value: u64,
    /// いちばん古い字の重み。
    top: u64,
}

impl Print {
    /// 2^61 - 1（素数）。
    const MODULUS: u64 = (1 << 61) - 1;
    const BASE: u64 = 0x0a3b_1c5d_7e9f_2468;

    fn times(a: u64, b: u64) -> u64 {
        (u128::from(a) * u128::from(b) % u128::from(Self::MODULUS)) as u64
    }

    fn of(chars: &[(usize, char)]) -> Self {
        let mut print = Self { value: 0, top: 1 };
        for (at, (_, c)) in chars.iter().enumerate() {
            print.push(*c);
            if at > 0 {
                print.top = Self::times(print.top, Self::BASE);
            }
        }
        print
    }

    fn push(&mut self, c: char) {
        self.value = (Self::times(self.value, Self::BASE) + u64::from(c) + 1) % Self::MODULUS;
    }

    /// いちばん古い字 `old` を抜き、`new` を足す。
    fn slide(&mut self, old: char, new: char) {
        let old = Self::times(self.top, u64::from(old) + 1);
        self.value = (self.value + Self::MODULUS - old) % Self::MODULUS;
        self.push(new);
    }
}

/// 空白を除いた字と、`text` の中のその位置（バイト）。
fn solid(text: &str) -> Vec<(usize, char)> {
    text.char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .collect()
}

impl Part {
    /// 選んだ字 `picked` が、元の「画面に出る字」`shown` のどこか。空白だけなら `None`。全部を選んだとき・見つからないとき
    /// （別の投稿にまたがった・翻訳した文を選んだ）も `None` で、呼ぶ側はふつうの全体の引用にします。
    pub(crate) fn find(shown: &str, picked: &str) -> Option<Self> {
        let squeezed = |chars: &[(usize, char)]| chars.iter().map(|(_, c)| c).collect::<String>();
        let (whole, wanted) = (solid(shown), solid(picked));
        if wanted.is_empty() || wanted.len() >= whole.len() {
            return None;
        }
        let whole = squeezed(&whole);
        let at = whole.find(&squeezed(&wanted))?;
        Some(Self {
            start: whole[..at].chars().count(),
            len: wanted.len(),
            print: Print::of(&wanted).value,
        })
    }

    /// 今の「画面に出る字」`shown` の中の、引用した所（間の空白と改行も入る）。元を直してずれていれば、前の場所にいちばん近い
    /// 同じ字を探します。
    fn cut<'a>(&self, shown: &'a str) -> Option<&'a str> {
        let chars = solid(shown);
        if self.len == 0 || chars.len() < self.len {
            return None;
        }
        let mut print = Print::of(&chars[..self.len]);
        let mut best = (print.value == self.print).then_some(0);
        for at in 1..=chars.len() - self.len {
            print.slide(chars[at - 1].1, chars[at + self.len - 1].1);
            let nearer = |best: usize| at.abs_diff(self.start) < best.abs_diff(self.start);
            if print.value == self.print && best.is_none_or(nearer) {
                best = Some(at);
            }
        }
        let first = best?;
        let (end, last) = chars[first + self.len - 1];
        Some(&shown[chars[first].0..end + last.len_utf8()])
    }

    /// 保存する形。指紋は、スマホの画面（JavaScript の数）を通っても崩れないよう字にします。
    pub(crate) fn to_value(self) -> Value {
        json!({ "start": self.start, "len": self.len, "print": format!("{:016x}", self.print) })
    }

    /// `to_value` の形から戻します。読めなければ `None`（全体の引用として扱う）。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| usize::try_from(value[key].as_u64()?).ok();
        Some(Self {
            start: number("start")?,
            len: number("len").filter(|len| *len > 0)?,
            print: u64::from_str_radix(value["print"].as_str()?, 16).ok()?,
        })
    }
}

/// 元の文 `text` の「画面に出る字」。`plain` は、Markdown にせずに出す文（1 対 1 の会話の人の発言）。
pub(crate) fn shown(text: &str, plain: bool) -> String {
    if plain {
        text.to_owned()
    } else {
        crate::markdown_text::shown_text(text)
    }
}

/// スマホの画面で選んだ所。スマホは Markdown の印（`**` など）をそのまま字で出すので、出している文の中の場所で受け取り、
/// 「画面に出る字」の中の場所（[`Part`]）には Mac が直します。字は送らず、出している文が Mac と同じかは `sum` で確かめます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Spot {
    /// 始まりと終わり（JavaScript の字の数え方 = UTF-16 の単位）。
    from: usize,
    to: usize,
    /// 文の頭から `to` までの印（`sum_of`。`assets/remote/press.js` の `sum` と同じ作り方）。
    sum: u32,
}

/// 文の頭から選んだ所の終わりまでの印（UTF-16 の単位ごとの FNV-1a）。前の方が変わっていても、伸びただけでも見分けられます。
fn sum_of(units: &[u16]) -> u32 {
    units.iter().fold(0x811c_9dc5, |sum: u32, unit| {
        (sum ^ u32::from(*unit)).wrapping_mul(0x0100_0193)
    })
}

impl Spot {
    /// 届いた値から読みます。形が違えば `None`（全体の引用として扱う）。
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| usize::try_from(value[key].as_u64()?).ok();
        let (from, to) = (number("from")?, number("to")?);
        let sum = u32::try_from(value["sum"].as_u64()?).ok()?;
        (from < to).then_some(Self { from, to, sum })
    }

    /// 元の文 `text` のどこか。`sent` はスマホに出している文（長ければ途中で切って「…」を付けた物）、`plain` は Markdown に
    /// せずに出す文か。一部でなければ、呼ぶ側は全体の引用にします（別の所を引用するより、全体になる方がよい）。
    pub(crate) fn fit(&self, text: &str, sent: &str, plain: bool) -> Fit {
        self.measure(text, sent, plain).unwrap_or(Fit::Unmatched)
    }

    #[cfg(test)]
    pub(crate) fn part(&self, text: &str, sent: &str, plain: bool) -> Option<Part> {
        self.fit(text, sent, plain).part()
    }

    /// `fit` の中身。当てられなければ `None`。
    fn measure(&self, text: &str, sent: &str, plain: bool) -> Option<Fit> {
        let units: Vec<u16> = sent.encode_utf16().take(self.to).collect();
        if units.len() < self.to || sum_of(&units) != self.sum {
            return None;
        }
        let from = byte_at(sent, self.from)?;
        let to = byte_at(sent, self.to)?;
        if sent[..from].trim().is_empty() && sent[to..].trim().is_empty() {
            return Some(Fit::All);
        }
        // 切った印の「…」は、元の文には無い。
        let held = if sent == text {
            sent.len()
        } else {
            sent.strip_suffix('…')
                .filter(|head| text.starts_with(head))?
                .len()
        };
        let (from, to) = (from.min(held), to.min(held));
        let shown = shown(text, plain);
        let chars = solid(&shown);
        let mut ruler = Ruler::new(text, plain, &chars)?;
        let (start, end) = (ruler.count(from)?, ruler.count(to)?);
        let picked = chars.get(start..end)?;
        // 念のため、当てた字が、選んだ所の中に同じ順で並んでいることも見る。
        let mut source = text[from..to].chars();
        let inside = picked.iter().all(|(_, c)| source.any(|other| other == *c));
        if picked.is_empty() || !inside {
            return None;
        }
        // 出ている字の全部（選ばなかったのは、頭と終わりの印だけ）。
        if start == 0 && ruler.count(held) == Some(end) {
            return Some(Fit::All);
        }
        Some(Fit::Part(Part {
            start,
            len: picked.len(),
            print: Print::of(picked).value,
        }))
    }
}

/// 選んだ所を、元の文に当てた結果（`Spot::fit`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// 一部だけ。
    Part(Part),
    /// 出している字の全部を選んだ。ふつうの全体の引用で、選んだとおり。
    All,
    /// 当てられない（文が違う・印だけを選んだ・場所を 1 つに決められない）。全体の引用にし、そのことを人に伝える。
    Unmatched,
}

impl Fit {
    pub(crate) fn part(self) -> Option<Part> {
        match self {
            Self::Part(part) => Some(part),
            Self::All | Self::Unmatched => None,
        }
    }

    /// スマホの画面に返す名前（`press.js` の `unmatched` が見る）。
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Part(_) => "part",
            Self::All => "all",
            Self::Unmatched => "unmatched",
        }
    }
}

/// UTF-16 の単位で `units` の所の、バイトの位置。字の途中や、文の外なら `None`。
fn byte_at(text: &str, units: usize) -> Option<usize> {
    let mut left = units;
    for (at, c) in text.char_indices() {
        if left == 0 {
            return Some(at);
        }
        left = left.checked_sub(c.len_utf16())?;
    }
    (left == 0).then_some(text.len())
}

/// 元の文の中の場所が、「画面に出る字」（空白を除く）の何字目かを測る物。
///
/// Markdown の読み方をここにも書くと、描く側とずれるので、文に無い印の字を 1 つ、測る所に挟んで [`shown`] に通し、印が出てきた
/// 所を見ます。印のせいで読み方が変わる所（`**` の間・行の頭の `#`・リンクの URL の中など）では、出る字が変わるか、印が消えるので
/// 測れません。そのときは前後の測れる所を探し、どちらも同じ字数なら（間に出る字が無いので）それに決めます。
struct Ruler<'a> {
    text: &'a str,
    plain: bool,
    chars: &'a [(usize, char)],
    mark: char,
    /// あと何バイトまで読んでよいか（長い文で画面を待たせない）。
    left: usize,
}

impl<'a> Ruler<'a> {
    /// 1 回の引用で読む量の上限（バイト）。
    const BUDGET: usize = 4_000_000;

    fn new(text: &'a str, plain: bool, chars: &'a [(usize, char)]) -> Option<Self> {
        // 私用領域の字のうち、文に無い物。
        let mark = ('\u{e000}'..='\u{f8ff}').find(|mark| !text.contains(*mark))?;
        Some(Self {
            text,
            plain,
            chars,
            mark,
            left: Self::BUDGET,
        })
    }

    /// `at`（バイト）に印を挟んで測ります。測れなければ `None`。
    fn probe(&mut self, at: usize) -> Option<usize> {
        if at == 0 {
            return Some(0);
        }
        if at == self.text.len() {
            return Some(self.chars.len());
        }
        self.left = self.left.saturating_sub(self.text.len());
        let (before, after) = self.text.split_at(at);
        let marked = shown(&format!("{before}{}{after}", self.mark), self.plain);
        let marked = solid(&marked);
        let count = marked.iter().position(|(_, c)| *c == self.mark)?;
        let rest = marked[..count].iter().chain(&marked[count + 1..]);
        let same = rest.map(|(_, c)| c).eq(self.chars.iter().map(|(_, c)| c));
        same.then_some(count)
    }

    /// `at` より前に出る字の数。1 つに決められなければ `None`。
    fn count(&mut self, at: usize) -> Option<usize> {
        if let Some(count) = self.probe(at) {
            return Some(count);
        }
        let text = self.text;
        let back = text[..at].char_indices().rev().map(|(at, _)| at);
        let ahead = text[at..].char_indices().map(|(from, _)| at + from);
        let before = self.nearest(back)?;
        let after = self.nearest(ahead.skip(1).chain([text.len()]))?;
        (before == after).then_some(before)
    }

    fn nearest(&mut self, places: impl Iterator<Item = usize>) -> Option<usize> {
        for at in places {
            if self.left < self.text.len() {
                return None;
            }
            if let Some(count) = self.probe(at) {
                return Some(count);
            }
        }
        None
    }
}

/// 覚えておく切り出しの数の上限（超えたら全部忘れる。出している引用は少ないので、すぐ埋まり直す）。
const KEPT: usize = 256;

/// 元の文のハッシュと長さ・Markdown にしない文か・引用した所。
type CitedKey = (u64, usize, bool, Part);

thread_local! {
    /// 出している引用の切り出し。箱は毎フレーム描くので、元の文が変わらない間は切り出し直さない。
    static CITED: RefCell<HashMap<CitedKey, Cited>> = RefCell::default();
}

/// 元の文 `text` から、引用した所 `part` を切り出します。
pub(crate) fn cited(text: &str, plain: bool, part: Option<Part>) -> Cited {
    let Some(part) = part else {
        return Cited::Whole;
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let key = (hasher.finish(), text.len(), plain, part);
    if let Some(known) = CITED.with(|kept| kept.borrow().get(&key).cloned()) {
        return known;
    }
    let found = part
        .cut(&shown(text, plain))
        .map_or(Cited::Lost, |cut| Cited::Part(cut.into()));
    CITED.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.len() >= KEPT {
            kept.clear();
        }
        kept.insert(key, found.clone());
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(text: &str, part: Part) -> Option<String> {
        match cited(text, false, Some(part)) {
            Cited::Part(text) => Some(text.to_string()),
            Cited::Lost => None,
            Cited::Whole => panic!("全体の引用になった"),
        }
    }

    #[test]
    fn 選んだ字を場所と指紋にし_直してずれても探し直し_無くなれば無いとする() {
        let text = "丸めは **税率ごと** に `round()` で行います。\n\n- 1 つ目\n- [2 つ目](https://e.com)\n\nはい。はい。";
        let shown = shown(text, false);
        // 印とリンクの URL は入らず、部品の間の空白は比べない。
        let part = Part::find(&shown, "税率ごとに  round()\nで").unwrap();
        assert_eq!(cut(text, part).as_deref(), Some("税率ごと に round() で"));
        let lines = Part::find(&shown, "1 つ目\n\n2 つ目").unwrap();
        assert_eq!(cut(text, lines).as_deref(), Some("1 つ目\n2 つ目"));
        // 前に書き足しても、印の付け方を変えても、同じ字を指す。
        let moved = format!("先に一言。\n\n{}", text.replace("**", ""));
        assert_eq!(cut(&moved, part).as_deref(), Some("税率ごと に round() で"));
        assert_eq!(cut(&text.replace("税率", "商品"), part), None);
        assert_eq!(cut("短い", part), None);
        // 同じ字が 2 か所にあれば、前の場所に近い方。
        let yes = Part::find("はい。別の話。はい。", "はい").unwrap();
        assert_eq!(
            yes.cut("はい。別の話。はい。").unwrap().as_ptr(),
            yes.cut("はい。別の話。はい。").unwrap().as_ptr()
        );
        let far = Part { start: 7, ..yes };
        let source = "はい。別の話。はい。";
        assert_eq!(
            far.cut(source).unwrap().as_ptr(),
            source[source.rfind("はい").unwrap()..].as_ptr()
        );
    }

    /// スマホで、出している文 `sent` の `from` から `to`（バイト）を選んだときに届く値。
    fn spot(sent: &str, from: usize, to: usize) -> Spot {
        let units = |at: usize| sent[..at].encode_utf16().count();
        let head: Vec<u16> = sent[..to].encode_utf16().collect();
        Spot {
            from: units(from),
            to: units(to),
            sum: sum_of(&head),
        }
    }

    #[test]
    fn スマホで選んだ所は_記号をまたいでも画面に出る字の同じ所になる() {
        let text = "# 見出しの **字**\n\n丸めは **税率ごと** に `round()` で、[設計の文書](https://e.com/a_b?c=税率) を見て 👨‍👩‍👧 はい。\n続きの行は *斜め* と @front です。\n\n- 1 つ目\n- 2 つ目\n\n> 引用の行\n\n| 品 | 率 |\n|---|---|\n| りんご | **8%** |\n| 本 | 10% |\n\n```rust\nfn main() { a * b * c }\n```\n\nはい。別の話。はい。";
        for (raw, expected) in [
            ("**税率ごと** に `round()`", Some("税率ごと に round()")),
            // 印の途中から途中まで。
            ("*税率ごと*", Some("税率ごと")),
            ("率ごと** に `rou", Some("率ごと に rou")),
            ("見出しの **字**\n\n丸め", Some("見出しの 字\n丸め")),
            ("# 見出しの", Some("見出しの")),
            // リンクは、字の側だけが引用になる。URL の途中で終わっても同じ。
            ("[設計の文書](https://e.com/a_b", Some("設計の文書")),
            (
                "計の文書](https://e.com/a_b?c=税率) を見て",
                Some("計の文書 を見て"),
            ),
            ("👨‍👩‍👧 はい。\n続き", Some("👨‍👩‍👧 はい。\n続き")),
            ("*斜め* と @front", Some("斜め と @front")),
            ("- 1 つ目\n- 2", Some("1 つ目\n2")),
            ("> 引用の行\n\n| 品 | 率 |\n|--", Some("引用の行\n品\n率")),
            ("|\n| りんご | **8%** |\n|", Some("りんご\n8%")),
            ("```rust\nfn main() { a * b", Some("fn main() { a * b")),
            (" * c }\n```\n\nはい。別", Some("* c }\nはい。別")),
            // 印や URL だけ。
            ("**\n", None),
            ("://e.com/a_b", None),
            ("|---|---|", None),
            ("```rust", None),
        ] {
            let from = text.find(raw).unwrap_or_else(|| panic!("{raw}"));
            let part = spot(text, from, from + raw.len()).part(text, text, false);
            let found = part.map(|part| cut(text, part).unwrap());
            assert_eq!(found.as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn スマホのどこからどこまでを選んでも_選んでいない字は引用に入らない() {
        let text = "a **b** a `c` [a](b) b\n\n- a\n\n| a | b |\n|---|---|\n| **a** | b |";
        let ends: Vec<usize> = (0..=text.len()).collect();
        let shown = shown(text, false);
        let mut found = 0;
        for from in &ends {
            for to in &ends[from + 1..] {
                let Some(part) = spot(text, *from, *to).part(text, text, false) else {
                    continue;
                };
                found += 1;
                let cut = part.cut(&shown).unwrap();
                let mut source = text[*from..*to].chars();
                let inside = |c: char| c.is_whitespace() || source.any(|other| other == c);
                assert!(cut.chars().all(inside), "{:?} → {cut:?}", &text[*from..*to]);
            }
        }
        assert!(found > 1_000, "{found}");
    }

    #[test]
    fn 前後の測り方が違う所から選んだら_当てずに全体の引用にする() {
        // 閉じていない `**` は字として出る。その間に印を挟むと読み方が変わって測れず、前後は 2 字ずれるので、決められない。
        for text in ["書きかけの**の印です", "書きかけの```の印です"] {
            let from = text.find("の印").unwrap() - 1;
            let picked = spot(text, from, text.find("です").unwrap());
            assert_eq!(picked.fit(text, text, false), Fit::Unmatched, "{text}");
            // 終わりが間に来たときも、選んだ記号を黙って落とさない。
            let (from, to) = (text.find("かけ").unwrap(), text.find("の印").unwrap() - 1);
            let picked = spot(text, from, to);
            assert_eq!(picked.fit(text, text, false), Fit::Unmatched, "{text}");
            // 間でなければ、記号も字として引用できる。
            let from = text.find("けの").unwrap() + "けの".len();
            let picked = spot(text, from, text.find("です").unwrap());
            let part = picked.fit(text, text, false).part();
            let expected = text["書きかけの".len()..].strip_suffix("です").unwrap();
            assert_eq!(cited(text, false, part), Cited::Part(expected.into()));
        }
    }

    #[test]
    fn 出ている字の全部を選んだのと_当てられなかったのを分ける() {
        for (text, picked) in [
            ("**結論だけ**", "結論だけ"),
            ("**結論だけ**", "**結論だけ"),
            ("# 見出し\n", "見出し"),
            ("```rust\nfn main() {}\n```", "fn main() {}"),
        ] {
            let from = text.find(picked).unwrap();
            let spot = spot(text, from, from + picked.len());
            assert_eq!(spot.fit(text, text, false), Fit::All, "{text} {picked}");
        }
        // 途中で切って出している文の、出ている字の全部。
        let (text, sent) = ("**結論**の続きがまだあります", "**結論**の続き…");
        let from = text.find("結論").unwrap();
        let all = spot(sent, from, sent.len());
        assert_eq!(all.fit(text, sent, false), Fit::All);
        // 印だけ・文が違う。
        let mark = spot("**結論** です", 0, 2);
        assert_eq!(
            mark.fit("**結論** です", "**結論** です", false),
            Fit::Unmatched
        );
        assert_eq!(all.fit("別の文", "別の文", false), Fit::Unmatched);
    }

    #[test]
    fn 同じ字が_2_回出る発言でも_スマホで選んだ方を指す() {
        for (text, plain) in [
            ("**はい。** 別の話。はい。", false),
            ("はい。 別の話。はい。", true),
        ] {
            let at = text.rfind("はい").unwrap();
            let part = spot(text, at, at + "はい".len()).part(text, text, plain);
            let shown = shown(text, plain);
            let cut = part.unwrap().cut(&shown).unwrap();
            assert_eq!(cut.as_ptr(), shown[shown.rfind("はい").unwrap()..].as_ptr());
        }
        // 人の発言は、印もそのまま出る字。
        let text = "見て **ここ** を";
        let at = text.find("**").unwrap();
        let part = spot(text, at, at + "**ここ".len()).part(text, text, true);
        assert_eq!(
            cited(text, true, part),
            Cited::Part("**ここ".into()),
            "印も引用に入る"
        );
    }

    #[test]
    fn スマホから届いた場所が_文と合わない_全部_でたらめなら_一部の引用にしない() {
        let text = "丸めは **税率ごと** 👍 に行う";
        let (from, to) = (text.find("税率").unwrap(), text.find("ごと").unwrap());
        let good = spot(text, from, to);
        assert!(good.part(text, text, false).is_some());
        // 書いている途中の返事が、後ろに伸びただけなら同じ所。前の方が変われば使わない。
        let grown = format!("{text}。続き");
        assert!(good.part(&grown, &grown, false).is_some());
        let changed = text.replace("丸め", "端数");
        assert_eq!(good.part(&changed, &changed, false), None);
        assert_eq!(good.part("", "", false), None);
        assert_eq!(spot(text, 0, text.len()).part(text, text, false), None);
        // 字の途中（絵文字の半分）と、文の外。
        let emoji = spot(text, text.find("👍").unwrap(), text.find(" に").unwrap());
        for broken in [
            Spot {
                from: emoji.from + 1,
                ..emoji
            },
            Spot { to: 9_999, ..good },
            Spot {
                to: usize::MAX,
                ..good
            },
            Spot {
                from: good.to,
                ..good
            },
        ] {
            assert_eq!(broken.part(text, text, false), None, "{broken:?}");
        }
        // 途中で切って出している文: 切った印まで選んでも、出している所まで。出している全部なら全体の引用。
        let sent = "丸めは **税率ごと** 👍…";
        let part = spot(sent, from, sent.len()).part(text, sent, false);
        assert_eq!(cited(text, false, part), Cited::Part("税率ごと 👍".into()));
        assert_eq!(spot(sent, 0, sent.len()).part(text, sent, false), None);
        for value in [
            json!(null),
            json!({ "from": 3, "to": 3, "sum": 1 }),
            json!({ "from": -1, "to": 3, "sum": 1 }),
            json!({ "from": 1, "to": 3 }),
            json!({ "from": 1, "to": 3, "sum": u64::MAX }),
            json!({ "from": "1", "to": 3, "sum": 1 }),
        ] {
            assert_eq!(Spot::from_value(&value), None, "{value}");
        }
    }

    #[test]
    fn 長い文でも_場所を直すのに時間がかからない() {
        let link = format!("[文書](https://e.com/{})", "a".repeat(2_000));
        let text = format!("頭 **太字** {link} {}", "本文の字です。".repeat(20_000));
        let from = text.find("太字").unwrap();
        // ほかの仕事で混んでいても変わらないよう、このスレッドが計算した時間で測る。
        let spent = || {
            let mut time = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: 書ける `time` を渡し、このスレッドの時計を読むだけ。
            assert_eq!(
                unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) },
                0
            );
            time.tv_sec
        };
        let start = spent();
        assert!(
            spot(&text, from, from + 6)
                .part(&text, &text, false)
                .is_some()
        );
        // 測れない所が長く続けば、あきらめて全体の引用にする。
        let at = text.find("aaaa").unwrap() + 1_000;
        assert_eq!(spot(&text, from, at).part(&text, &text, false), None);
        assert!(spent() - start < 5);
    }

    #[test]
    fn 全部を選んだ_空白だけ_含まれない字は_一部の引用にしない() {
        let shown = "一つ目の文。\n二つ目の文。";
        for picked in [
            "",
            " \n ",
            "一つ目の文。二つ目の文。",
            "別の文",
            "二つ目の文。\n次の投稿",
        ] {
            assert_eq!(Part::find(shown, picked), None, "{picked:?}");
        }
        assert!(Part::find(shown, "一つ目の文。\n二つ目の文").is_some());
    }

    #[test]
    fn 場所と指紋は_保存しても同じで_字は残らず_壊れた形は読まない() {
        let part = Part::find("秘密の合言葉は山と川です", "山と川").unwrap();
        let value = part.to_value();
        assert_eq!(Part::from_value(&value), Some(part));
        assert!(!value.to_string().contains('山'));
        // 作り方を変えると、前に保存した引用が全部「無くなった」になる。
        assert_eq!(value["print"], "1ee319438eaf00b3");
        for broken in [
            json!(null),
            json!({ "start": 1, "len": 0, "print": "1" }),
            json!({ "start": -1, "len": 2, "print": "1" }),
            json!({ "start": 1, "len": 2, "print": 5 }),
        ] {
            assert_eq!(Part::from_value(&broken), None);
        }
    }
}
