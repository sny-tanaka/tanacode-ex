//! 投稿とエージェントの返事に使う、小さな Markdown 表示。
//!
//! 段落、見出し、箇条書き（番号付きも）、引用、区切り線、コードブロックと、行の中の
//! インラインコード・太字・斜体・リンク・メンションと、表（GitHub の書き方）を扱います。画像は扱わず、そのまま字で出します。

use crate::overlay::Tip;
use crate::{
    channel,
    file_links::Files,
    icons::{ButtonTone, Icon},
    theme,
    tokens::{self, TextRole},
};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Margin, Rect, Sense, Stroke, Ui, Vec2,
    text::{LayoutJob, TextFormat},
};

/// 行の中の一続きの字。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Span {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    Link {
        text: String,
        url: String,
    },
    Mention(String),
    /// ファイルのパスらしい字（`mark_files` だけが作る。リンクにするかは、描くときに `Options::files` に聞く）。
    Path(PathText),
}

impl Span {
    /// 画面に出る字（印や URL を外した物）。描くとき（`layout`）と、選んだ所を元の文から切り出すとき（`shown_text`）の両方が使う。
    fn shown(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Text(text)
            | Self::Bold(text)
            | Self::Italic(text)
            | Self::Code(text)
            | Self::Link { text, .. }
            | Self::Path(PathText { text, .. }) => text.into(),
            Self::Mention(name) => format!("@{name}").into(),
        }
    }
}

/// 本文の中の、ファイルのパスらしい字。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PathText {
    /// 画面に出す字（行番号も含む）。
    pub text: String,
    path: String,
    line: Option<usize>,
    /// 文の中のコードだったか。
    code: bool,
    /// 見出しの中か（リンクでなければ太字にする）。
    bold: bool,
}

/// 1 つのまとまり。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Block {
    Paragraph(Vec<Span>),
    /// 見出し。`level` は `#` の数（1〜6）。
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Item {
        depth: usize,
        marker: String,
        spans: Vec<Span>,
    },
    Quote(Vec<Span>),
    Rule,
    /// コードブロック。`lang` は開きの ``` のあとの最初の語（無ければ空）。
    Code {
        lang: String,
        code: String,
    },
    /// 表。`aligns` は列ごとの寄せ方で、見出しと行はどれも列の数にそろえます。
    Table {
        aligns: Vec<CellAlign>,
        head: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
}

/// 表の列の寄せ方（区切りの行の `:---`・`:---:`・`---:`）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CellAlign {
    Left,
    Center,
    Right,
}

/// 行の中の `*`・`**` の読み方。
#[derive(Clone, Copy, PartialEq)]
enum Stars {
    /// 会話の画面: 閉じる相手があれば、いつも太字・斜体の印。
    Chat,
    /// 1 行の書き出し: 印の外側が ASCII の英数字か `/` に直に付いていれば、印とみなさず字のまま残す
    /// （「2*3*4」「src/**/*.rs」。書き出しは印を消すので、消すと読めなくなる）。
    Preview,
}

impl Stars {
    /// 印の外側の字（`outer`。行の端なら `None`）から見て、印ではなく字か。
    fn literal(self, outer: Option<char>) -> bool {
        self == Self::Preview && outer.is_some_and(|c| c.is_ascii_alphanumeric() || c == '/')
    }
}

/// 字を、まとまりの並びに分けます。
pub(crate) fn parse(text: &str) -> Vec<Block> {
    parse_as(text, Stars::Chat)
}

/// `parse` に、`*` の読み方を添えたもの。
fn parse_as(text: &str, stars: Stars) -> Vec<Block> {
    let inline = |text: &str| inline_as(text, stars);
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut lines = text.lines();
    let flush = |paragraph: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !paragraph.is_empty() {
            blocks.push(Block::Paragraph(inline(&paragraph.join("\n"))));
            paragraph.clear();
        }
    };
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            flush(&mut paragraph, &mut blocks);
            // 囲いの長さ（3 つ以上の「`」）。閉じるのは、同じ長さ以上の「`」だけの行（CommonMark と同じ。
            // 中身に ``` を含むブロックは、それより長い囲いで包まれる）。
            let fence = trimmed.len() - trimmed.trim_start_matches('`').len();
            let lang = trimmed[fence..]
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            let mut code = Vec::new();
            for line in lines.by_ref() {
                let close = line.trim();
                if close.len() >= fence && close.bytes().all(|byte| byte == b'`') {
                    break;
                }
                code.push(line);
            }
            blocks.push(Block::Code {
                lang,
                code: code.join("\n"),
            });
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut blocks);
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___") {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Rule);
            continue;
        }
        // 表: `|` で区切った見出しの行のすぐ下に、`---` の区切りの行がある。
        if trimmed.contains('|')
            && let Some(aligns) = lines.clone().next().and_then(separator)
        {
            let head = cells(trimmed);
            if head.len() == aligns.len() {
                flush(&mut paragraph, &mut blocks);
                lines.next();
                let columns = aligns.len();
                let mut rows = Vec::new();
                while let Some(line) = lines.clone().next() {
                    let line = line.trim();
                    if line.is_empty() || !line.contains('|') {
                        break;
                    }
                    lines.next();
                    let mut row = cells(line);
                    row.resize(columns, String::new());
                    rows.push(row.iter().map(|cell| inline(cell)).collect());
                }
                blocks.push(Block::Table {
                    aligns,
                    head: head.iter().map(|cell| inline(cell)).collect(),
                    rows,
                });
                continue;
            }
        }
        if let Some((level, rest)) = heading(trimmed) {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading {
                level,
                spans: inline(rest),
            });
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Quote(inline(rest.trim_start())));
            continue;
        }
        if let Some((marker, rest)) = list_item(trimmed) {
            flush(&mut paragraph, &mut blocks);
            let indent = line.len() - trimmed.len();
            blocks.push(Block::Item {
                depth: indent / 2,
                marker,
                spans: inline(rest),
            });
            continue;
        }
        paragraph.push(line);
    }
    flush(&mut paragraph, &mut blocks);
    blocks
}

/// 本文の「画面に出る字」のうち、選べる物（まとまりとセルごとに改行）。箇条書きの印とコードの言語名は、選べないので
/// 入れません。一部だけの引用（`part`）が、選んだ字を探すのと切り出すのに使います。字の作り方は、描くときと同じ `Span::shown`
/// です。
pub(crate) fn shown_text(text: &str) -> String {
    let mut out = String::new();
    let mut push = |spans: &[Span]| {
        spans.iter().for_each(|span| out.push_str(&span.shown()));
        out.push('\n');
    };
    for block in parse(text) {
        match block {
            Block::Paragraph(spans)
            | Block::Quote(spans)
            | Block::Heading { spans, .. }
            | Block::Item { spans, .. } => push(&spans),
            Block::Table { head, rows, .. } => {
                let cells = head.iter().chain(rows.iter().flatten());
                cells.for_each(|cell| push(cell));
            }
            Block::Code { code, .. } => push(&[Span::Code(code)]),
            Block::Rule => {}
        }
    }
    out
}

/// 本文から、コード（コードブロックと行の中のコード）とリンクを除いた字。除いた所には「`」を置き、前後の字を
/// つなげません。太字と斜体の印は残します。
pub(crate) fn without_code(text: &str) -> String {
    let mut out = String::new();
    let mut push = |spans: &[Span]| {
        for span in spans {
            match span {
                Span::Text(text) | Span::Path(PathText { text, .. }) => out.push_str(text),
                Span::Bold(text) => out.push_str(&format!("**{text}**")),
                Span::Italic(text) => out.push_str(&format!("*{text}*")),
                Span::Mention(name) => out.push_str(&format!("@{name}")),
                Span::Code(_) | Span::Link { .. } => out.push('`'),
            }
        }
        out.push('\n');
    };
    for block in parse(text) {
        match &block {
            Block::Paragraph(spans)
            | Block::Quote(spans)
            | Block::Heading { spans, .. }
            | Block::Item { spans, .. } => push(spans),
            Block::Table { head, rows, .. } => {
                for cell in head.iter().chain(rows.iter().flatten()) {
                    push(cell);
                }
            }
            Block::Rule | Block::Code { .. } => {}
        }
    }
    out
}

/// 書き出しを作るのに解く、本文の頭の字数。書き出しの長さ（200 字）より、記号やリンクの URL の分だけ長くする。
const PLAIN_HEAD_CHARS: usize = 2_000;

/// `plain_head` の答えを決める、本文の頭（解く分と、続きがあるかを見る 1 字）。
pub(crate) fn plain_source(text: &str) -> &str {
    let end = text.char_indices().nth(PLAIN_HEAD_CHARS + 1);
    &text[..end.map_or(text.len(), |(at, _)| at)]
}

/// 本文の頭から Markdown の記号を外し、字だけにした物（1 行の書き出しに使う。まとまりの間は改行）と、本文を途中で
/// 切ったか。見出しの `#`・箇条書きの `-`・引用の `>`・コードの囲み・表の `|`・太字などの印・リンクの URL を外します。
/// コードの中身・メンション・リンクの字・番号付きの並びの番号は残します。長い本文は頭の `PLAIN_HEAD_CHARS` 字だけを
/// 解き、切ったせいで閉じなくなった印も外します。
pub(crate) fn plain_head(text: &str) -> (String, bool) {
    let end = text.char_indices().nth(PLAIN_HEAD_CHARS).map(|(at, _)| at);
    let cut = end.is_some();
    let blocks = parse_as(&text[..end.unwrap_or(text.len())], Stars::Preview);
    let count = blocks.len();
    let mut out = String::new();
    for (index, block) in blocks.iter().enumerate() {
        // 切った所にかかるのは、最後のまとまりだけ。
        let torn = cut && index + 1 == count;
        match block {
            Block::Paragraph(spans) | Block::Quote(spans) | Block::Heading { spans, .. } => {
                plain_spans(spans, torn, &mut out);
            }
            Block::Item { marker, spans, .. } => {
                if marker.starts_with(|c: char| c.is_ascii_digit()) {
                    out.push_str(marker);
                    out.push(' ');
                }
                plain_spans(spans, torn, &mut out);
            }
            Block::Code { code, .. } => out.push_str(code),
            Block::Table { head, rows, .. } => {
                for cell in head.iter().chain(rows.iter().flatten()) {
                    plain_spans(cell, torn, &mut out);
                    out.push(' ');
                }
            }
            Block::Rule => {}
        }
        out.push('\n');
    }
    (out, cut)
}

/// 一続きの字から印を外して足します。太字・斜体・リンクの中にも印があれば外します。`torn`（途中で切ったまとまり）
/// なら、閉じる側を切り落として残った開く側の印も外します。
fn plain_spans(spans: &[Span], torn: bool, out: &mut String) {
    for span in spans {
        match span {
            Span::Text(text) if torn => {
                let mut rest = text.as_str();
                let mut before = None;
                while let Some(at) = rest.find("**") {
                    let head = &rest[..at];
                    before = head.chars().next_back().or(before);
                    out.push_str(&head.replace('`', ""));
                    // 字として残した `**`（「src/**/*.rs」）は、切ったせいで閉じなくなった印ではない。
                    if Stars::Preview.literal(before) {
                        out.push_str("**");
                    }
                    before = Some('*');
                    rest = &rest[at + 2..];
                }
                out.push_str(&rest.replace('`', ""));
            }
            Span::Text(text) | Span::Code(text) | Span::Path(PathText { text, .. }) => {
                out.push_str(text)
            }
            // 中の字は外の字より必ず短いので、いつか終わる。
            Span::Bold(text) | Span::Italic(text) => {
                plain_spans(&inline_as(text, Stars::Preview), false, out);
            }
            Span::Link { text, url } if text == url => out.push_str(text),
            Span::Link { text, .. } => {
                plain_spans(&inline_as(text, Stars::Preview), false, out);
            }
            Span::Mention(name) => {
                out.push('@');
                out.push_str(name);
            }
        }
    }
}

/// 表の行を、セルの字に分けます。端の `|` は除き、`\|` とインラインコードの中の `|` では切りません。
fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = if line.ends_with('|') && !line.ends_with("\\|") {
        &line[..line.len() - 1]
    } else {
        line
    };
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut in_code = false;
    let mut chars = line.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('|');
                chars.next();
            }
            '`' => {
                in_code = !in_code;
                cell.push(char);
            }
            '|' if !in_code => cells.push(std::mem::take(&mut cell).trim().to_owned()),
            _ => cell.push(char),
        }
    }
    cells.push(cell.trim().to_owned());
    cells
}

/// 表の区切りの行（`| --- | :-: |`）なら、列ごとの寄せ方を返します。
fn separator(line: &str) -> Option<Vec<CellAlign>> {
    let line = line.trim();
    if !line.contains('-') || !line.contains('|') {
        return None;
    }
    cells(line)
        .iter()
        .map(|cell| {
            let left = cell.starts_with(':');
            let right = cell.ends_with(':');
            let dashes = cell.trim_matches(':');
            if dashes.is_empty() || !dashes.chars().all(|char| char == '-') {
                return None;
            }
            Some(match (left, right) {
                (true, true) => CellAlign::Center,
                (false, true) => CellAlign::Right,
                _ => CellAlign::Left,
            })
        })
        .collect()
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&char| char == '#').count();
    if (1..=6).contains(&hashes) {
        Some((hashes as u8, line[hashes..].strip_prefix(' ')?))
    } else {
        None
    }
}

fn list_item(line: &str) -> Option<(String, &str)> {
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(bullet) {
            return Some(("•".to_owned(), rest));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && digits < 4 {
        let rest = &line[digits..];
        for end in [". ", ") "] {
            if let Some(rest) = rest.strip_prefix(end) {
                return Some((format!("{}.", &line[..digits]), rest));
            }
        }
    }
    None
}

/// 会話の画面の読み方で、行の中を分けます。
#[cfg(test)]
fn inline(text: &str) -> Vec<Span> {
    inline_as(text, Stars::Chat)
}

/// 行の中を、インラインコード・太字・斜体・リンク・メンションに分けます。
fn inline_as(text: &str, stars: Stars) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    let push_plain = |plain: &mut String, spans: &mut Vec<Span>| {
        if !plain.is_empty() {
            spans.push(Span::Text(std::mem::take(plain)));
        }
    };
    let find = |from: usize, pattern: &[char]| -> Option<usize> {
        (from..=chars.len().saturating_sub(pattern.len()))
            .find(|&at| chars[at..at + pattern.len()] == *pattern)
    };
    while index < chars.len() {
        let char = chars[index];
        let previous = index.checked_sub(1).map(|at| chars[at]);
        if char == '`'
            && let Some(end) = find(index + 1, &['`'])
            && end > index + 1
        {
            push_plain(&mut plain, &mut spans);
            spans.push(Span::Code(chars[index + 1..end].iter().collect()));
            index = end + 1;
            continue;
        }
        // 印の外側が英数字か `/` に付いているなら、続く `*` をまとめて字のまま残す。閉じる側だけが付いているときは、
        // 閉じる側も字にする（残すと、あとの印の開く側と組んでしまう）。閉じる相手の無い `**` も、片方の `*` を
        // 斜体の印と読まずに残す（「**/*.rs」）。
        if char == '*' && stars == Stars::Preview {
            let run = |from: usize| chars[from..].iter().take_while(|&&c| c == '*').count();
            let open = run(index);
            // 同じ長さの次の `*` の並び。コードの中（間の「`」が奇数）なら、閉じる側ではない。
            let close = (index + open..chars.len())
                .find(|&at| chars[at] == '*' && chars[at - 1] != '*' && run(at) == open)
                .filter(|&at| {
                    let ticks = chars[index..at].iter().filter(|&&c| c == '`').count();
                    open <= 2 && ticks % 2 == 0
                });
            let literal = stars.literal(previous)
                || close.is_some_and(|at| stars.literal(chars.get(at + open).copied()))
                || open == 2 && find(index + open, &['*', '*']).is_none();
            if literal {
                let mark = "*".repeat(open);
                plain.push_str(&mark);
                index += open;
                // 空白のあとの `*` は、閉じる側ではなく次の開く側なので、ここでは読まない。
                if let Some(end) = close.filter(|&at| !chars[at - 1].is_whitespace()) {
                    let inner: String = chars[index..end].iter().collect();
                    push_plain(&mut plain, &mut spans);
                    spans.extend(inline_as(&inner, stars));
                    plain.push_str(&mark);
                    index = end + open;
                }
                continue;
            }
        }
        if char == '*'
            && chars.get(index + 1) == Some(&'*')
            && let Some(end) = find(index + 2, &['*', '*'])
            && end > index + 2
        {
            push_plain(&mut plain, &mut spans);
            spans.push(Span::Bold(chars[index + 2..end].iter().collect()));
            index = end + 2;
            continue;
        }
        if char == '*'
            && chars
                .get(index + 1)
                .is_some_and(|next| !next.is_whitespace())
            && let Some(end) = find(index + 1, &['*'])
            && end > index + 1
            && !chars[end - 1].is_whitespace()
        {
            push_plain(&mut plain, &mut spans);
            spans.push(Span::Italic(chars[index + 1..end].iter().collect()));
            index = end + 1;
            continue;
        }
        if char == '['
            && let Some(close) = find(index + 1, &[']', '('])
            && let Some(end) = find(close + 2, &[')'])
        {
            let label: String = chars[index + 1..close].iter().collect();
            let url: String = chars[close + 2..end].iter().collect();
            if !label.is_empty() && is_url(&url) {
                push_plain(&mut plain, &mut spans);
                spans.push(Span::Link { text: label, url });
                index = end + 1;
                continue;
            }
        }
        if (char == 'h') && previous.is_none_or(|previous| !previous.is_alphanumeric()) {
            let rest: String = chars[index..].iter().collect();
            if rest.starts_with("http://") || rest.starts_with("https://") {
                let url: String = rest
                    .chars()
                    .take_while(|char| !char.is_whitespace() && !"<>\"'）」、。".contains(*char))
                    .collect();
                let url = url.trim_end_matches(['.', ',', ')', ':', ';']).to_owned();
                push_plain(&mut plain, &mut spans);
                index += url.chars().count();
                spans.push(Span::Link {
                    text: url.clone(),
                    url,
                });
                continue;
            }
        }
        if char == '@'
            && previous.is_none_or(|previous| !channel::is_name_char(previous))
            && chars
                .get(index + 1)
                .is_some_and(|&next| channel::is_name_char(next))
        {
            let name: String = chars[index + 1..]
                .iter()
                .take_while(|&&char| channel::is_name_char(char))
                .collect();
            push_plain(&mut plain, &mut spans);
            index += 1 + name.chars().count();
            spans.push(Span::Mention(name));
            continue;
        }
        plain.push(char);
        index += 1;
    }
    push_plain(&mut plain, &mut spans);
    spans
}

fn is_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !url.contains(char::is_whitespace)
}

/// 本文 `size` より 1 段小さい字の大きさ（本文 15 → 13、小さい本文 13 → 12）。表の字と、本文の中の code と
/// ファイルのパス（等幅）に使います。
fn step_down(size: f32) -> f32 {
    if size >= TextRole::Chat.size() {
        TextRole::Mono.size()
    } else {
        TextRole::MonoSmall.size()
    }
}
/// 行の高さから字の大きさを引いた分（本文 15 で行 22。小さい本文でも同じだけ空ける）。
const LINE_ROOM: f32 = TextRole::Chat.line_height() - TextRole::Chat.size();
/// 引用の左の線の太さ。
const QUOTE_BAR: f32 = 2.0;
/// 乗せたリンクの下線を、字の下の端から上げる量。
const UNDERLINE_RAISE: f32 = 2.0;
/// 下線の始めと終わりが同じ行にあるとみなす、縦の位置の違いの上限（それより離れていれば折り返している）。
const SAME_ROW: f32 = 1.0;
/// メンションのすぐ後に続く字のうち、飛び先を決める口（`MentionOf`）に渡す字数（`channel::continues_name` が見る 2 字）。
const REST_CHARS: usize = 2;
/// 1px の線を画素の真ん中に置くためのずれ。
const HAIRLINE_HALF: f32 = 0.5;

/// 字の組み方。
#[derive(Clone, Copy)]
struct Style<'a> {
    size: f32,
    color: Color32,
    /// 自分の名前。本文の中の自分へのメンションを黄にします（`mention_look`）。
    me: Option<Me<'a>>,
    /// 地が `BG_SURFACE` か（`Options::on_surface`）。
    on_surface: bool,
    /// 本文の中のパスが実在するかを聞く口（`Options::files`）。
    files: Option<&'a dyn Files>,
}

/// 自分へのメンションとして色を付ける名前。
#[derive(Clone, Copy)]
pub(crate) struct Me<'a> {
    /// 今の名前。
    pub name: &'a str,
    /// 前に使った名前（続きのある字は、メンションを拾うときと同じく除く。`channel::continues_name`）。
    pub past: &'a [String],
}

impl Me<'_> {
    /// `@name` が自分か。`next` はすぐ後の一続きの字。
    fn is(&self, name: &str, next: Option<&Span>) -> bool {
        if name == self.name {
            return true;
        }
        let rest = match next {
            Some(
                Span::Text(text) | Span::Link { text, .. } | Span::Path(PathText { text, .. }),
            ) => text.as_str(),
            _ => "",
        };
        self.past.iter().any(|past| past == name) && !channel::continues_name(rest)
    }
}

impl Style<'_> {
    /// 行の高さ（15 の本文で 22、13 で 20）。
    fn line_height(&self) -> f32 {
        self.size + LINE_ROOM
    }
}

/// 押せるメンションの飛び先（`MentionOf` が返す）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MentionLink {
    /// 開くエージェント（保存用 ID）。
    pub agent: String,
    /// 乗せたときのツールチップ。
    pub tip: String,
}

/// 本文の `@名前`（名前と、すぐ後に続く字）が指すエージェントを返す口。押せないなら `None`。
/// メンションにポインタを乗せている間だけ聞きます（描くたびに全部の投稿では聞かない）。
pub(crate) type MentionOf<'a> = &'a dyn Fn(&str, &str) -> Option<MentionLink>;

/// 並べた字の中の `@名前` の範囲（字の位置）と、字の色（下線に使う）。
struct MentionSpan {
    range: std::ops::Range<usize>,
    color: Color32,
}

/// 並べた字の中のリンク。
struct LinkSpan {
    /// 字の位置。
    range: std::ops::Range<usize>,
    url: String,
    /// ツールチップの場所の下に添える文（`file_links::Hit::note`）。
    note: Option<String>,
}

/// 並べた字と、その中のリンクとメンション。
fn layout(spans: &[Span], style: Style) -> (LayoutJob, Vec<LinkSpan>, Vec<MentionSpan>) {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut mentions = Vec::new();
    let mut chars = 0;
    let base = TextFormat {
        font_id: FontId::proportional(style.size),
        color: style.color,
        line_height: Some(style.line_height()),
        valign: Align::Center,
        ..Default::default()
    };
    let bold = TextFormat {
        font_id: FontId::new(style.size, crate::fonts::bold()),
        ..base.clone()
    };
    // 本文の中の code とファイルのパスは、本文より 1 段小さい等幅（15 の本文で 13）。
    let code = TextFormat {
        font_id: FontId::monospace(step_down(style.size)),
        color: theme::CODE_INLINE_FG,
        background: if style.on_surface {
            tokens::WHITE_A08
        } else {
            theme::CODE_INLINE_BG
        },
        ..base.clone()
    };
    for (index, span) in spans.iter().enumerate() {
        let text = span.shown();
        let text = text.as_ref();
        let format = match span {
            Span::Text(_) => base.clone(),
            Span::Bold(_) => bold.clone(),
            Span::Italic(_) => TextFormat {
                italics: true,
                ..base.clone()
            },
            Span::Code(_) => code.clone(),
            Span::Link { url, .. } => {
                links.push(LinkSpan {
                    range: chars..chars + text.chars().count(),
                    url: url.clone(),
                    note: None,
                });
                // 色は `link_color`、下線なし。
                TextFormat {
                    color: link_color(url),
                    ..base.clone()
                }
            }
            Span::Path(found) => {
                let plain = match (found.code, found.bold) {
                    (true, _) => &code,
                    (false, true) => &bold,
                    (false, false) => &base,
                };
                let hit = style
                    .files
                    .and_then(|files| Some((files.find(&found.path)?, files.late())));
                match hit {
                    // エディタで開くファイルのパスは等幅。描いたあとで分かることがある所では、行の折り返しと高さが
                    // 変わらないよう、字はそのままで色だけを替える。
                    Some((hit, late)) => {
                        let url = crate::file_links::url(&hit.path, found.line);
                        let font_id = if late { &plain.font_id } else { &code.font_id };
                        let format = TextFormat {
                            font_id: font_id.clone(),
                            color: link_color(&url),
                            ..base.clone()
                        };
                        links.push(LinkSpan {
                            range: chars..chars + text.chars().count(),
                            url,
                            note: hit.note,
                        });
                        format
                    }
                    None => plain.clone(),
                }
            }
            Span::Mention(name) => {
                let mine = style.me.is_some_and(|me| me.is(name, spans.get(index + 1)));
                let look = mention_look(mine, style.on_surface);
                push_mention(&mut job, &mut mentions, (&mut chars, name, look), &base);
                continue;
            }
        };
        // 太字・斜体の中のメンションは、太さと傾きを残して、ほかと同じ札にする。
        if matches!(span, Span::Bold(_) | Span::Italic(_)) && text.contains('@') {
            let pieces = split_mentions(text);
            for (at, piece) in pieces.iter().enumerate() {
                match piece {
                    Span::Mention(name) => {
                        let mine = style.me.is_some_and(|me| me.is(name, pieces.get(at + 1)));
                        let look = mention_look(mine, style.on_surface);
                        push_mention(&mut job, &mut mentions, (&mut chars, name, look), &format);
                    }
                    Span::Text(text) => {
                        chars += text.chars().count();
                        job.append(text, 0.0, format.clone());
                    }
                    // `split_mentions` は字とメンションだけを返す。
                    _ => {}
                }
            }
            continue;
        }
        chars += text.chars().count();
        job.append(text, 0.0, format);
    }
    (job, links, mentions)
}

/// リンクの字と下線の色。エディタで開くファイルのパスは `IDE`、ブラウザで開く URL は `BLUE`。
fn link_color(url: &str) -> Color32 {
    if url.starts_with(crate::file_links::SCHEME) {
        theme::IDE
    } else {
        theme::BLUE
    }
}

/// メンションの字と地の色。自分へは黄、ほかの人へは青（URL も青なので、地の有り無しで見分ける）。
/// 地が `BG_SURFACE` の所（`on_surface`）では、青の地を薄くして字との差を 4.5:1 に保つ。
fn mention_look(mine: bool, on_surface: bool) -> (Color32, Color32) {
    if mine {
        (theme::MENTION, tokens::MENTION_A20)
    } else if on_surface {
        (theme::BLUE, tokens::BLUE_A10)
    } else {
        (theme::BLUE, tokens::BLUE_A14)
    }
}

/// メンションを札にして並べます（`chars` はここまでの字数、`color` と `background` は `mention_look`、`base` は周りの
/// 字の書式）。
fn push_mention(
    job: &mut LayoutJob,
    mentions: &mut Vec<MentionSpan>,
    (chars, name, (color, background)): (&mut usize, &str, (Color32, Color32)),
    base: &TextFormat,
) {
    let mention = Span::Mention(name.to_owned());
    let text = mention.shown();
    let start = *chars;
    *chars += text.chars().count();
    mentions.push(MentionSpan {
        range: start..*chars,
        color,
    });
    job.append(
        &text,
        0.0,
        TextFormat {
            color,
            background,
            ..base.clone()
        },
    );
}

/// 太字・斜体の中の字を、字とメンションだけに分けます。コードとリンクの中の `@` は、外と同じく分けません。ほかの印は
/// 今までどおり字のまま残すので、つなげると元の字に戻ります。
fn split_mentions(text: &str) -> Vec<Span> {
    fn push(out: &mut Vec<Span>, text: &str) {
        match out.last_mut() {
            Some(Span::Text(last)) => last.push_str(text),
            _ => out.push(Span::Text(text.to_owned())),
        }
    }
    fn walk(text: &str, out: &mut Vec<Span>) {
        for span in inline_as(text, Stars::Chat) {
            match span {
                Span::Text(text) => push(out, &text),
                Span::Code(code) => push(out, &format!("`{code}`")),
                Span::Link { text, url } if text == url => push(out, &url),
                Span::Link { text, url } => push(out, &format!("[{text}]({url})")),
                Span::Bold(text) => {
                    push(out, "**");
                    walk(&text, out);
                    push(out, "**");
                }
                Span::Italic(text) => {
                    push(out, "*");
                    walk(&text, out);
                    push(out, "*");
                }
                mention @ Span::Mention(_) => out.push(mention),
                // `inline_as` は作らない。
                Span::Path(found) => push(out, &found.text),
            }
        }
    }
    let mut out = Vec::new();
    walk(text, &mut out);
    out
}

/// ポインタが乗っているメンションが押せるなら、手の形のカーソル・下線・ツールチップを出し、押されたら返します。
/// `origin` は字の並び（`galley`）を描いた位置です。
fn mention_view(
    ui: &Ui,
    galley: &egui::Galley,
    origin: egui::Pos2,
    response: &egui::Response,
    mentions: &[MentionSpan],
    mention_of: Option<MentionOf>,
) -> Option<Click> {
    let mention_of = mention_of.filter(|_| !mentions.is_empty())?;
    let at = char_under(galley, response.hover_pos()? - origin)?;
    let MentionSpan { range, color } = mentions.iter().find(|span| span.range.contains(&at))?;
    // `@` の次からが名前。
    let mut rest = galley.text().chars().skip(range.start + 1);
    let name: String = rest.by_ref().take(range.len() - 1).collect();
    let rest: String = rest.take(REST_CHARS).collect();
    let link = mention_of(&name, &rest)?;
    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    underline_link(ui, galley, origin, range.clone(), *color);
    response
        .clone()
        .tip(link.tip)
        .clicked()
        .then_some(Click::Mention(link.agent))
}

/// 描いた字の中の、押せる所（リンクとメンション）の四角。集めている間（`watch_spots`）だけ、一時データに持つ。
#[derive(Clone, Default)]
struct Spots(Vec<Rect>);

fn spots_id() -> egui::Id {
    egui::Id::unique("markdown_spots")
}

/// これから描く字の、リンクとメンションの場所を集め始めます（`take_spots` で受け取るまで）。
pub(crate) fn watch_spots(ui: &Ui) {
    ui.data_mut(|data| data.insert_temp(spots_id(), Spots::default()));
}

/// 集めた場所を受け取り、集めるのをやめます。
pub(crate) fn take_spots(ui: &Ui) -> Vec<Rect> {
    ui.data_mut(|data| data.remove_temp::<Spots>(spots_id()))
        .unwrap_or_default()
        .0
}

/// 字の並びの中の `range` の四角（折り返していれば行ごと。字の並びの左上から測る）。
fn range_rects(galley: &egui::Galley, range: &std::ops::Range<usize>) -> Vec<Rect> {
    use egui::text::CCursor;
    let start = galley.pos_from_cursor(CCursor::new(range.start));
    let end = galley.pos_from_cursor(CCursor::new(range.end));
    let rows = galley.rows.iter().map(|row| row.rect());
    rows.filter_map(|row| {
        let middle = row.center().y;
        if middle < start.min.y || middle > end.max.y {
            return None;
        }
        let at = |edge: Rect| edge.y_range().contains(middle);
        let left = if at(start) { start.min.x } else { row.left() };
        let right = if at(end) { end.min.x } else { row.right() };
        (right > left).then(|| Rect::from_x_y_ranges(left..=right, row.y_range()))
    })
    .collect()
}

/// 今、場所を集めているか。
fn watching_spots(ui: &Ui) -> bool {
    ui.is_visible() && ui.data(|data| data.get_temp::<Spots>(spots_id()).is_some())
}

/// `ranges` の字の四角（折り返していれば行ごと）を、集めている物に足します。横に送る表の外へ隠れた分は除きます。
fn note_spots<'a>(
    ui: &Ui,
    galley: &egui::Galley,
    origin: egui::Pos2,
    ranges: impl Iterator<Item = &'a std::ops::Range<usize>>,
) {
    let mut ranges = ranges.peekable();
    if ranges.peek().is_none() || !watching_spots(ui) {
        return;
    }
    let clip = ui.clip_rect();
    let found: Vec<Rect> = ranges
        .flat_map(|range| range_rects(galley, range))
        .map(|rect| rect.translate(origin.to_vec2()).intersect(clip))
        .filter(|rect| rect.is_positive())
        .collect();
    ui.data_mut(|data| {
        data.get_temp_mut_or_default::<Spots>(spots_id())
            .0
            .extend(found);
    });
}

/// 字の並びの中の位置 `pos` の真下にある字の番号。字の上でなければ `None`。
fn char_under(galley: &egui::Galley, pos: Vec2) -> Option<usize> {
    galley
        .rows
        .iter()
        .any(|row| row.rect().contains(pos.to_pos2()))
        .then_some(())?;
    // `cursor_from_pos` は近い方の字の境目を返すので、境目より左にいれば 1 つ前の字。
    let cursor = galley.cursor_from_pos(pos);
    if pos.x < galley.pos_from_cursor(cursor).min.x {
        cursor.index.0.checked_sub(1)
    } else {
        Some(cursor.index.0)
    }
}

/// Markdown にしない字（人の発言・届いた依頼のカード）を幅で折り返して出し、その中のメンションを押せるようにします。
pub(crate) fn plain_view(
    ui: &mut Ui,
    text: impl Into<egui::WidgetText>,
    mention_of: Option<MentionOf>,
) -> Option<Click> {
    let mut job = std::sync::Arc::unwrap_or_clone(text.into().into_layout_job(
        ui.style(),
        egui::FontSelection::Default,
        ui.text_valign(),
    ));
    job.wrap.max_width = ui.available_width();
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let response = ui.add(egui::Label::new(galley.clone()).selectable(true));
    // メンションを探すのは、ポインタが乗っているときだけ。
    response.hover_pos()?;
    let color = galley.job.sections.first()?.format.color;
    let mentions: Vec<MentionSpan> = channel::mention_tokens(galley.text())
        .into_iter()
        .map(|(at, name)| MentionSpan {
            range: at..at + 1 + name.chars().count(),
            color,
        })
        .collect();
    let origin = response.rect.min;
    mention_view(ui, &galley, origin, &response, &mentions, mention_of)
}

/// 行の中の字を出します。リンクは押すと開きます。ファイルへのリンクとメンションは開かずに、押されたら返します。
fn spans_view(
    ui: &mut Ui,
    spans: &[Span],
    style: Style,
    mention_of: Option<MentionOf>,
) -> Option<Click> {
    let (mut job, links, mentions) = layout(spans, style);
    job.wrap.max_width = ui.available_width();
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let response = ui.add(egui::Label::new(galley.clone()).selectable(true));
    let origin = response.rect.min;
    let pressable = links.iter().map(|link| &link.range);
    let pressable = pressable.chain(mentions.iter().map(|mention| &mention.range));
    note_spots(ui, &galley, origin, pressable);
    if let Some(click) = mention_view(ui, &galley, origin, &response, &mentions, mention_of) {
        return Some(click);
    }
    link_view(ui, &galley, origin, response, links)
}

/// ポインタが乗っているリンクに、手の形のカーソル・下線・ツールチップを出します。押されたら、URL はブラウザで開き、
/// ファイルは返します。`origin` は字の並び（`galley`）を描いた位置です。
fn link_view(
    ui: &Ui,
    galley: &egui::Galley,
    origin: egui::Pos2,
    response: egui::Response,
    links: Vec<LinkSpan>,
) -> Option<Click> {
    if links.is_empty() {
        return None;
    }
    let pointer = response.hover_pos()?;
    let at = galley.cursor_from_pos(pointer - origin).index.0;
    // 字の真上にいるときだけ（行の右の空きは除く）。
    let over_text = galley
        .rows
        .iter()
        .any(|row| row.rect().translate(origin.to_vec2()).contains(pointer));
    if let Some(LinkSpan { range, url, note }) = links
        .into_iter()
        .find(|link| over_text && link.range.contains(&at))
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        underline_link(ui, galley, origin, range, link_color(&url));
        if let Some((path, line)) = crate::file_links::parse_url(&url) {
            // 行番号は、本文と同じ `:行` で出す。
            let mut tip = path.display().to_string();
            if let Some(line) = line {
                tip.push_str(&format!(":{line}"));
            }
            if let Some(note) = note {
                tip.push_str(&format!("\n{note}"));
            }
            return response
                .tip(tip)
                .clicked()
                .then_some(Click::File(path, line));
        }
        let response = response.tip(&url);
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
    None
}

/// 乗せたリンクとメンションに、字の色 `color` の下線を引きます（ふだんは下線なし）。
fn underline_link(
    ui: &Ui,
    galley: &egui::Galley,
    origin: egui::Pos2,
    range: std::ops::Range<usize>,
    color: Color32,
) {
    use egui::text::CCursor;
    let start = galley.pos_from_cursor(CCursor::new(range.start));
    let end = galley.pos_from_cursor(CCursor::new(range.end));
    // 折り返したリンクは、最初の行の分だけに引く。
    let right = if (end.min.y - start.min.y).abs() < SAME_ROW {
        end.min.x
    } else {
        galley.rect.right()
    };
    let y = origin.y + start.max.y - UNDERLINE_RAISE;
    ui.painter().hline(
        (origin.x + start.min.x)..=(origin.x + right),
        y,
        Stroke::new(1.0, color),
    );
}

/// 段落・見出し・引用・箇条書き・表のセルの、字とコードの中のファイルのパスらしい所を `Span::Path` に分けます（実在するか
/// は見ない）。
fn mark_files(blocks: &mut [Block]) {
    for block in blocks {
        // 字の並びと、リンクでなければ太字にするか（見出しと、表の見出しの行）。
        let parts: Vec<(&mut Vec<Span>, bool)> = match block {
            Block::Paragraph(spans) | Block::Quote(spans) | Block::Item { spans, .. } => {
                vec![(spans, false)]
            }
            Block::Heading { spans, .. } => vec![(spans, true)],
            Block::Table { head, rows, .. } => {
                let rows = rows.iter_mut().flatten().map(|cell| (cell, false));
                head.iter_mut()
                    .map(|cell| (cell, true))
                    .chain(rows)
                    .collect()
            }
            Block::Rule | Block::Code { .. } => continue,
        };
        for (spans, bold) in parts {
            mark_paths(spans, bold);
        }
    }
}

/// 1 続きの字の並びの中の、ファイルのパスらしい所を分けます（`mark_files`）。
fn mark_paths(spans: &mut Vec<Span>, bold: bool) {
    let mut out = Vec::new();
    for span in std::mem::take(spans) {
        match span {
            Span::Text(text) => {
                let chars: Vec<char> = text.chars().collect();
                let mut at = 0;
                for found in crate::file_links::paths_in(&text) {
                    if found.range.start > at {
                        out.push(Span::Text(chars[at..found.range.start].iter().collect()));
                    }
                    out.push(Span::Path(PathText {
                        text: chars[found.range.clone()].iter().collect(),
                        path: found.path,
                        line: found.line,
                        code: false,
                        bold,
                    }));
                    at = found.range.end;
                }
                if at < chars.len() {
                    out.push(Span::Text(chars[at..].iter().collect()));
                }
            }
            Span::Code(text) => out.push(match crate::file_links::path_of_code(&text) {
                Some((path, line)) => Span::Path(PathText {
                    text,
                    path,
                    line,
                    code: true,
                    bold,
                }),
                None => Span::Code(text),
            }),
            other => out.push(other),
        }
    }
    *spans = out;
}

/// Markdown の字を、幅いっぱいに出します。
pub(crate) fn show(ui: &mut Ui, text: &str, size: f32) {
    show_with(ui, text, size, &Options::default());
}

/// 会話の Markdown の出し方。
#[derive(Clone, Copy, Default)]
pub(crate) struct Options<'a> {
    /// 実在するファイルのパスをリンクにする（押すとエディタで開く）。
    pub files: Option<&'a dyn Files>,
    /// シェルのコードブロックの「ターミナルで実行」の文言。無ければボタンを出しません。
    pub run: Option<&'a str>,
    /// コードブロックの「コピー」の文言。無ければボタンを出しません。
    pub copy: Option<&'a str>,
    /// 自分へのメンションに地を敷くときの、自分の名前。地を敷くかは渡す側がメンションの記録
    /// （`Post::mentions`）で決め、敷かないときは `None` にします。ここでは本文のどの `@名前` かを探すだけです。
    pub me: Option<Me<'a>>,
    /// メンションの飛び先を返す口。無ければメンションは押せません。
    pub mention: Option<MentionOf<'a>>,
    /// mermaid のコードブロックを図にする口（図の文を渡す）。エディタの Markdown のプレビューだけが渡します
    /// （tanacode と同じく、会話では図にせずコードのまま出す）。
    pub diagram: Option<&'a dyn Fn(&str) -> DiagramView>,
    /// 流れて届いている途中の本文か（届くたびに変わるので、解析結果を覚えない。`parsed`）。
    pub streaming: bool,
    /// 本文を置く面の地が `BG_SURFACE` か。文の中のコードの地（ふだんは `BG_SURFACE`）が消えないよう
    /// `WHITE_A08` にし、ほかの人へのメンションの地を `BLUE_A10` にします。
    pub on_surface: bool,
}

/// 図にするコードブロックの言語の名前（大文字と小文字は問わない）。
const DIAGRAM_LANG: &str = "mermaid";

/// mermaid の図の今の様子（`Options::diagram` が返す）。
pub(crate) enum DiagramView {
    /// 描いた絵と、出す大きさ（ポイント。幅に収まらなければ縮める）。
    Ready {
        texture: egui::TextureHandle,
        size: Vec2,
    },
    /// 描いている途中（それまではコードのまま出す。tanacode と同じ）。
    Pending,
    /// 描けなかった（コードのまま出し、その下にわけを出す）。
    Failed(String),
}

/// 会話の Markdown で押されたもの。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Click {
    /// 実在するファイルのリンク（絶対パスと行）。
    File(std::path::PathBuf, Option<usize>),
    /// シェルのコードブロックの「実行」。描くときに控えたコマンド。
    Run(String),
    /// メンション（開くエージェントの保存用 ID）。
    Mention(String),
}

/// 文を、そのまま読めるコードブロックに包みます。中にある「`」の続きより長い囲いにするので、
/// 中身（ページが書いたエラーの文など）に ``` があっても、ブロックから抜けません。
pub(crate) fn fenced(body: &str) -> String {
    fenced_lang(body, "")
}

/// [`fenced`] と同じですが、囲いの頭に言葉（`html` など）を付けます。
pub(crate) fn fenced_lang(body: &str, lang: &str) -> String {
    let fence = "`".repeat(longest_backticks(body).max(2) + 1);
    format!("{fence}{lang}\n{}\n{fence}", body.trim_end_matches('\n'))
}

/// 文を、行の中のコードに包みます（tanacode の inlineCode と同じ）。区切りの「`」は中身の続きより長くし、
/// 中身の端が「`」なら空白を挟みます。
pub(crate) fn inline_code(body: &str) -> String {
    let tick = "`".repeat(longest_backticks(body) + 1);
    let pad = if body.starts_with('`') || body.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{tick}{pad}{body}{pad}{tick}")
}

/// いちばん長い「`」の続きの長さ。
fn longest_backticks(body: &str) -> usize {
    body.split(|c| c != '`').map(str::len).max().unwrap_or(0)
}

/// シェルのコードブロックか（tanacode と同じく bash・sh・zsh・shell）。
pub(crate) fn is_shell(lang: &str) -> bool {
    let word = lang
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default();
    matches!(word, "bash" | "sh" | "zsh" | "shell")
}

/// 実行するコマンド。見えない制御文字（改行とタブは残します）を取り除き（`control_chars::strip`）、空なら `None`。
pub(crate) fn runnable_command(code: &str) -> Option<String> {
    let command = crate::control_chars::strip(code);
    let command = command.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

/// 見出しの段（H1 は本文より 1 段大きく、H2 から下は本文と同じ。どれも太字）と、上の余白。
/// H2 と H3 は、上の余白で分ける。
fn heading_metrics(level: u8, size: f32) -> (f32, f32) {
    let step_up = if size >= TextRole::Chat.size() {
        TextRole::Heading.size()
    } else {
        TextRole::Chat.size()
    };
    match level {
        1 => (step_up, tokens::SP_16),
        2 => (size, tokens::SP_12),
        _ => (size, tokens::SP_8),
    }
}

/// 覚えておく解析結果の数の上限。超えたら全部忘れて覚え直します（描く行は限られるので、すぐ埋まり直す）。
const PARSED_LIMIT: usize = 4096;
/// 覚えておく本文の字数（バイト）の合計の上限。超えたら全部忘れて覚え直します。
const PARSED_BYTES_LIMIT: usize = 8 * 1024 * 1024;

thread_local! {
    /// 本文（のハッシュ）ごとの解析結果。描くたびに同じ本文を解析し直さない（画面は 1 本の糸で描く）。
    static PARSED: std::cell::RefCell<ParsedCache> = Default::default();
}

/// 本文と、その解析結果。
type ParsedText = (String, std::rc::Rc<Vec<Block>>);

/// 解析結果の覚え。
#[derive(Default)]
struct ParsedCache {
    /// 本文のハッシュ（と、ファイルのパスらしい所を分けたか）ごとの、本文そのもの（ハッシュが重なった別の本文を
    /// 取り違えない）と解析結果。
    entries: std::collections::HashMap<(u64, bool), ParsedText>,
    /// 覚えている本文の字数（バイト）の合計。
    bytes: usize,
}

/// `parse` の結果を、本文ごとに覚えて返します。`keep` が偽（流れて届いている途中の本文）なら、覚えずに解析します
/// （届くたびに本文が変わるので、覚えても使われず、覚えが増えるだけ）。`files` なら、ファイルのパスらしい所を分けます
/// （`mark_files`）。
fn parsed_as(text: &str, keep: bool, files: bool) -> std::rc::Rc<Vec<Block>> {
    use std::hash::{Hash, Hasher};
    let parse = |text: &str| {
        let mut blocks = parse(text);
        if files {
            mark_files(&mut blocks);
        }
        std::rc::Rc::new(blocks)
    };
    if !keep {
        return parse(text);
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let key = (hasher.finish(), files);
    PARSED.with(|cache| {
        if let Some((known, blocks)) = cache.borrow().entries.get(&key)
            && known == text
        {
            return blocks.clone();
        }
        let blocks = parse(text);
        let mut cache = cache.borrow_mut();
        if cache.entries.len() >= PARSED_LIMIT || cache.bytes + text.len() > PARSED_BYTES_LIMIT {
            cache.entries.clear();
            cache.bytes = 0;
        }
        // 上限より大きい 1 つの本文は覚えない（覚えると、ほかを全部追い出すため）。
        if text.len() <= PARSED_BYTES_LIMIT {
            cache.bytes += text.len();
            if let Some((old, _)) = cache.entries.insert(key, (text.to_owned(), blocks.clone())) {
                cache.bytes -= old.len();
            }
        }
        blocks
    })
}

/// 覚えている解析結果の数と字数の合計（テスト用）。
#[cfg(test)]
fn parsed_size() -> (usize, usize) {
    PARSED.with(|cache| {
        let cache = cache.borrow();
        (cache.entries.len(), cache.bytes)
    })
}

/// Markdown の字を出し、押されたもの（ファイルか実行）を返します。出し方は `options` で決めます。
pub(crate) fn show_with(ui: &mut Ui, text: &str, size: f32, options: &Options) -> Option<Click> {
    // ファイルのパスらしい所も、解析結果と一緒に覚える（リンクにするかは、描くときに `options.files` に聞く）。
    let blocks = parsed_as(text, !options.streaming, options.files.is_some());
    let mut clicked = None;
    let mut run_clicked: Option<String> = None;
    ui.vertical(|ui| {
        // 要素の間は `SP_8`、箇条書きの項目の間は `SP_2`。
        ui.spacing_mut().item_spacing.y = 0.0;
        let normal = Style {
            size,
            color: theme::TEXT_PRIMARY,
            me: options.me,
            on_surface: options.on_surface,
            files: options.files,
        };
        let mut previous: Option<&Block> = None;
        for (index, block) in blocks.iter().enumerate() {
            if let Some(previous) = previous {
                let items =
                    matches!(previous, Block::Item { .. }) && matches!(block, Block::Item { .. });
                ui.add_space(match block {
                    _ if items => tokens::SP_2,
                    Block::Heading { level, .. } => heading_metrics(*level, size).1,
                    _ => tokens::SP_8,
                });
            }
            previous = Some(block);
            match block {
                Block::Paragraph(spans) => {
                    clicked = clicked
                        .take()
                        .or(spans_view(ui, spans, normal, options.mention))
                }
                Block::Heading { level, spans } => {
                    let spans: Vec<Span> = spans
                        .iter()
                        .map(|span| match span {
                            Span::Text(text) | Span::Italic(text) => Span::Bold(text.clone()),
                            other => other.clone(),
                        })
                        .collect();
                    let style = Style {
                        size: heading_metrics(*level, size).0,
                        color: theme::TEXT_HEADING,
                        ..normal
                    };
                    clicked = clicked
                        .take()
                        .or(spans_view(ui, &spans, style, options.mention));
                }
                Block::Item {
                    depth,
                    marker,
                    spans,
                } => {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        // 字下げ 20（入れ子ごとに 20 ずつ）。印は字下げの中に置く。
                        ui.add_space(*depth as f32 * tokens::SP_20);
                        let width = if marker == "•" {
                            tokens::SP_20
                        } else {
                            tokens::SP_20 + tokens::SP_4
                        };
                        let (rect, _) = ui.allocate_exact_size(
                            Vec2::new(width, normal.line_height()),
                            Sense::hover(),
                        );
                        ui.painter().text(
                            rect.left_center() + Vec2::new(tokens::SP_4, 0.0),
                            egui::Align2::LEFT_CENTER,
                            marker,
                            FontId::proportional(size),
                            theme::TEXT_SECONDARY,
                        );
                        if let Some(click) = ui
                            .vertical(|ui| spans_view(ui, spans, normal, options.mention))
                            .inner
                        {
                            clicked = Some(click);
                        }
                    });
                }
                Block::Quote(spans) => {
                    // 左に 2px の `BORDER_STRONG`、内側 12、字は `TEXT_SECONDARY`。
                    let response = Frame::new()
                        .inner_margin(Margin {
                            left: tokens::SP_12 as i8,
                            ..Margin::ZERO
                        })
                        .show(ui, |ui| {
                            let style = Style {
                                color: theme::TEXT_SECONDARY,
                                ..normal
                            };
                            if let Some(click) = spans_view(ui, spans, style, options.mention) {
                                clicked = Some(click);
                            }
                        })
                        .response;
                    let rect = response.rect;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(
                            rect.min,
                            egui::pos2(rect.min.x + QUOTE_BAR, rect.max.y),
                        ),
                        CornerRadius::ZERO,
                        theme::BORDER_STRONG,
                    );
                }
                Block::Rule => {
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), tokens::SP_8),
                        Sense::hover(),
                    );
                    ui.painter().hline(
                        rect.x_range(),
                        rect.center().y,
                        Stroke::new(1.0, theme::BORDER_STRONG),
                    );
                }
                Block::Table { aligns, head, rows } => {
                    if let Some(click) = table_view(ui, index, size, aligns, (head, rows), options)
                    {
                        clicked = Some(click);
                    }
                }
                Block::Code { lang, code }
                    if lang.eq_ignore_ascii_case(DIAGRAM_LANG) && options.diagram.is_some() =>
                {
                    let view = options.diagram.map(|diagram| diagram(code));
                    match view {
                        Some(DiagramView::Ready { texture, size }) => {
                            diagram_view(ui, &texture, size)
                        }
                        Some(DiagramView::Failed(reason)) => {
                            code_block(ui, index, lang, code, options.copy, None);
                            ui.add_space(tokens::SP_4);
                            // わけは長いことがあるので、幅で折り返す。
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(reason)
                                        .font(tokens::TextRole::Caption.font())
                                        .color(theme::DANGER),
                                )
                                .wrap(),
                            );
                        }
                        _ => {
                            code_block(ui, index, lang, code, options.copy, None);
                        }
                    }
                }
                Block::Code { lang, code } => {
                    let command = options
                        .run
                        .filter(|_| is_shell(lang))
                        .and_then(|label| Some((label, runnable_command(code)?)));
                    if let Some(command) = code_block(ui, index, lang, code, options.copy, command)
                    {
                        run_clicked = Some(command);
                    }
                }
            }
        }
    });
    if let Some(command) = run_clicked {
        return Some(Click::Run(command));
    }
    clicked
}

/// mermaid の図: 地 `BG_SURFACE`・`R_MD`・内側 `SP_12`。絵は真ん中に置き、幅に収まらなければ縮めます（拡大はしない。
/// tanacode と同じ）。
fn diagram_view(ui: &mut Ui, texture: &egui::TextureHandle, size: Vec2) {
    Frame::new()
        .fill(theme::BG_SURFACE)
        .corner_radius(tokens::radius(tokens::R_MD))
        .inner_margin(Margin::same(tokens::SP_12 as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let room = ui.available_width().max(1.0);
            let scale = (room / size.x.max(1.0)).min(1.0);
            ui.vertical_centered(|ui| {
                ui.add(egui::Image::new((texture.id(), size * scale)));
            });
        });
}

/// コードブロック: 地 `BG_INPUT`（枠の線は無し）・`R_MD`。見出しの行 28 に言語名とコピー
/// （シェルなら「ターミナルで実行」も）、本文は等幅 13/20・内側 8×12・横にスクロール（折り返さない）。
/// 実行が押されたら、そのコマンドを返します。
fn code_block(
    ui: &mut Ui,
    index: usize,
    lang: &str,
    code: &str,
    copy: Option<&str>,
    run: Option<(&str, String)>,
) -> Option<String> {
    use crate::icons::{Button, ButtonStyle, icon_button};
    let mut run_clicked = None;
    let has_head = !lang.is_empty() || copy.is_some() || run.is_some();
    Frame::new()
        .fill(theme::BG_INPUT)
        .corner_radius(tokens::radius(tokens::R_MD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            if has_head {
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), tokens::ROW_SM),
                    Sense::hover(),
                );
                let inner = rect.shrink2(Vec2::new(tokens::SP_4, 0.0));
                let mut head = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(egui::Layout::right_to_left(Align::Center)),
                );
                head.spacing_mut().item_spacing.x = tokens::SP_4;
                if let Some(label) = copy
                    && icon_button(&mut head, Icon::Copy, ButtonStyle::Small, label, true).clicked()
                {
                    head.ctx().copy_text(code.to_owned());
                }
                if let Some((label, command)) = &run
                    && Button::new(Icon::Play, label, ButtonTone::Quiet)
                        .small()
                        .show(&mut head)
                        .clicked()
                {
                    run_clicked = Some(command.clone());
                }
                ui.painter().text(
                    rect.left_center() + Vec2::new(tokens::SP_12, 0.0),
                    egui::Align2::LEFT_CENTER,
                    lang,
                    tokens::TextRole::MonoSmall.font(),
                    theme::TEXT_SECONDARY,
                );
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() - HAIRLINE_HALF,
                    Stroke::new(1.0, theme::BORDER_STRONG),
                );
            }
            Frame::new()
                .inner_margin(Margin::symmetric(tokens::SP_12 as i8, tokens::SP_8 as i8))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt(("code", index))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            let mut job = LayoutJob::single_section(
                                code.to_owned(),
                                TextFormat {
                                    font_id: tokens::TextRole::Mono.font(),
                                    color: theme::TEXT_PRIMARY,
                                    line_height: Some(tokens::TextRole::Mono.line_height()),
                                    ..Default::default()
                                },
                            );
                            job.wrap.max_width = f32::INFINITY;
                            ui.add(egui::Label::new(job).extend());
                        });
                });
        });
    run_clicked
}

/// 表のセルに渡す `Files`。1 対 1 の会話でも、リンクになったパスは色だけを替えます（等幅に替えると、列の幅と表の横の送りが
/// 変わるため）。
struct CellFiles<'a>(&'a dyn Files);

impl Files for CellFiles<'_> {
    fn find(&self, path: &str) -> Option<crate::file_links::Hit> {
        self.0.find(path)
    }

    fn late(&self) -> bool {
        true
    }
}

/// 表: 字は本文より 1 段小さく（15 の本文で 13）、枠 `BORDER_STRONG`・セル 4×8・見出しは太字。
/// 幅に収まらない表は横に送れます。セルの中のリンクとメンションは、表の外と同じに押せます（`spans_view`）。
fn table_view(
    ui: &mut Ui,
    index: usize,
    size: f32,
    aligns: &[CellAlign],
    (head, rows): (&[Vec<Span>], &[Vec<Vec<Span>>]),
    options: &Options,
) -> Option<Click> {
    let mut clicked = None;
    let files = options.files.map(CellFiles);
    let size = step_down(size);
    let mut cell = |ui: &mut Ui, spans: &[Span], align: CellAlign, style: Style| {
        let (job, links, mentions) = layout(spans, style);
        let layout = match align {
            CellAlign::Left => egui::Layout::left_to_right(Align::Center),
            CellAlign::Center => egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
            CellAlign::Right => egui::Layout::right_to_left(Align::Center),
        };
        ui.with_layout(layout, |ui| {
            let watching = watching_spots(ui);
            let mentioned = options.mention.is_some() && !mentions.is_empty();
            let placed =
                (mentioned || !links.is_empty()).then(|| (job.clone(), ui.available_width()));
            let response = ui.add(egui::Label::new(job).selectable(true));
            if let Some((job, width)) = placed.filter(|_| watching || response.hovered()) {
                let (galley, origin) = cell_galley(ui, job, width, response.rect);
                let pressable = links.iter().map(|link| &link.range);
                let pressable = pressable.chain(mentions.iter().map(|mention| &mention.range));
                note_spots(ui, &galley, origin, pressable);
                let click =
                    mention_view(ui, &galley, origin, &response, &mentions, options.mention)
                        .or_else(|| link_view(ui, &galley, origin, response, links));
                if click.is_some() {
                    clicked = click;
                }
            }
        });
    };
    Frame::new()
        .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
        .corner_radius(tokens::radius(tokens::R_SM))
        .inner_margin(Margin::symmetric(tokens::SP_8 as i8, tokens::SP_4 as i8))
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt(("table", index))
                .auto_shrink([true, true])
                .show_viewport(ui, |ui, viewport| {
                    // 1 行おきの地は、表の幅が決まったあとで、字の後ろ（ここ）に塗る。`Grid::striped` は、列の幅を最低 40 と
                    // 数えて塗るので、最後の列の字がそれより狭いと、表の右の枠線を越えて塗りつぶす。
                    let stripes = ui.painter().add(egui::Shape::Noop);
                    let mut striped = Vec::new();
                    let grid = egui::Grid::new(("table_grid", index))
                        .striped(false)
                        .spacing(Vec2::new(tokens::SP_16, tokens::SP_8))
                        .show(ui, |ui| {
                            let style = Style {
                                size,
                                color: theme::TEXT_HEADING,
                                me: options.me,
                                on_surface: options.on_surface,
                                files: files.as_ref().map(|files| files as &dyn Files),
                            };
                            for (column, spans) in head.iter().enumerate() {
                                let spans: Vec<Span> = spans
                                    .iter()
                                    .map(|span| match span {
                                        Span::Text(text) => Span::Bold(text.clone()),
                                        other => other.clone(),
                                    })
                                    .collect();
                                cell(ui, &spans, aligns[column], style);
                            }
                            ui.end_row();
                            let style = Style {
                                color: theme::TEXT_PRIMARY,
                                ..style
                            };
                            for (number, row) in rows.iter().enumerate() {
                                let top = ui.cursor().top();
                                for (column, spans) in row.iter().enumerate() {
                                    cell(ui, spans, aligns[column], style);
                                }
                                ui.end_row();
                                // 見出しのすぐ下の行から、1 行おき。
                                if number % 2 == 0 {
                                    striped.push(egui::Rangef::new(top, ui.cursor().top()));
                                }
                            }
                        });
                    let across = grid.response.rect.x_range().expand(tokens::SP_2);
                    let fill = ui.visuals().grid_stripe_fill();
                    let stripe = |row| {
                        let rect = Rect::from_x_y_ranges(across, row);
                        egui::Shape::rect_filled(rect, tokens::SP_2, fill)
                    };
                    let shapes = striped.into_iter().map(stripe).collect();
                    ui.painter().set(stripes, egui::Shape::Vec(shapes));
                    // 横に送るときに出るバーは、表の下の端の内側に浮き、細く見えていても太さの分だけ押す操作を受ける。
                    // 一番下の行に重ならないよう、その分の場所を空ける。出るかは、`ScrollArea` と同じ決まりでこのフレームの
                    // 幅から決める（前のフレームの覚えで決めると、最初のフレームだけ高さが違う）。
                    if viewport.width().ceil() < grid.response.rect.width() {
                        let bar = ui.spacing().scroll;
                        ui.allocate_space(Vec2::new(0.0, bar.bar_width + bar.bar_outer_margin));
                    }
                });
        });
    clicked
}

/// セルの字の並びと、それを描いた位置。`egui::Label` がセルの寄せ方に合わせて並べるのと同じ決まりです
/// （`width` は置く前に使えた幅、`rect` は置いた部品の枠）。
fn cell_galley(
    ui: &Ui,
    mut job: LayoutJob,
    width: f32,
    rect: egui::Rect,
) -> (std::sync::Arc<egui::Galley>, egui::Pos2) {
    job.wrap.max_width = match ui.wrap_mode() {
        egui::TextWrapMode::Extend => f32::INFINITY,
        egui::TextWrapMode::Wrap | egui::TextWrapMode::Truncate => width,
    };
    job.halign = ui.layout().horizontal_placement();
    job.justify = ui.layout().horizontal_justify();
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let rect = ui.layout().align_size_within_rect(galley.size(), rect);
    let origin = match galley.job.halign {
        Align::Min => rect.left_top(),
        Align::Center => rect.center_top(),
        Align::Max => rect.right_top(),
    };
    (galley, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書き出しは記号だけを外し_コードの中身とメンションとリンクの字は残す() {
        let plain = |text: &str| {
            let (plain, cut) = plain_head(text);
            assert!(!cut);
            plain.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        assert_eq!(plain("**太字**と*斜体*と`a * b`"), "太字と斜体とa * b");
        assert_eq!(
            plain("## 見出し\n- 一つ\n- **二つ**\n> 引用"),
            "見出し 一つ 二つ 引用"
        );
        assert_eq!(plain("1. 先に\n2. 後で"), "1. 先に 2. 後で");
        assert_eq!(plain("@coder **`tax.ts`** を"), "@coder tax.ts を");
        assert_eq!(
            plain("```rust\nlet a = \"**x**\";\n```\n終わり"),
            "let a = \"**x**\"; 終わり"
        );
        assert_eq!(plain("[手引き](https://example.com/a) を"), "手引き を");
        assert_eq!(
            plain("https://example.com/a を"),
            "https://example.com/a を"
        );
        assert_eq!(plain("| 名 | 値 |\n|---|---|\n| a | `1` |"), "名 値 a 1");
        assert_eq!(plain("上\n\n---\n\n下"), "上 下");
        // 印でない字は残す
        assert_eq!(
            plain("2 * 3 と #1 と a-b と 閉じない ** も"),
            "2 * 3 と #1 と a-b と 閉じない ** も"
        );
    }

    #[test]
    fn 書き出しは_外側が英数字か斜線に付いた星を字のまま残す() {
        let plain = |text: &str| plain_head(text).0.trim_end().to_owned();
        for text in [
            "2*3*4",
            "2**3**4",
            "src/**/*.rs と tests/**/*.ts",
            "**/*.rs と **/*.ts",
            "**/*.rs を消す",
            "2*3 と 4*5",
            "**太字**abc",
        ] {
            assert_eq!(plain(text), text);
        }
        // 日本語の文に付いた印は外す。前に字として残した `*` があっても、組にしない
        assert_eq!(plain("この**太字**と*斜体*です"), "この太字と斜体です");
        assert_eq!(
            plain("src/**/*.rs は **重要**です"),
            "src/**/*.rs は 重要です"
        );
        assert_eq!(plain("a*b、**太字**です"), "a*b、太字です");
        assert_eq!(plain("**太字**abc と **強調**。"), "**太字**abc と 強調。");
        assert_eq!(plain("2*3 と `a*b`"), "2*3 と a*b");
        // どれが印か決められない組は、消さずに全部残す
        assert_eq!(plain("- **src/**/*.rs**"), "**src/**/*.rs**");
        // 途中で切った長い本文でも残す
        let long = format!("src/**/*.rs {}", "あ".repeat(PLAIN_HEAD_CHARS));
        assert!(plain(&long).starts_with("src/**/*.rs あ"));
        // 会話の画面の読み方は変えない
        assert_eq!(
            inline("2*3*4"),
            vec![
                Span::Text("2".into()),
                Span::Italic("3".into()),
                Span::Text("4".into())
            ]
        );
    }

    #[test]
    fn 長い本文は頭だけを解き_切って閉じなくなった印を残さない() {
        let long = "あ".repeat(PLAIN_HEAD_CHARS * 2);
        for text in [
            format!("**{long}**"),
            format!("前 `{long}`"),
            format!("- 一つ\n- **{long}**"),
            format!("```\n{long}\n```"),
        ] {
            let (plain, cut) = plain_head(plain_source(&text));
            assert!(cut);
            assert!(plain.chars().count() <= PLAIN_HEAD_CHARS + 2);
            assert!(!plain.contains(['*', '`']), "{}", &plain[..30]);
            assert_eq!(plain_head(&text), (plain, cut));
        }
        // 切った所より前の、閉じたまとまりのコードは変えない
        let (plain, _) = plain_head(&format!("`**a**`\n\n{long}"));
        assert!(plain.starts_with("**a**\n"));
        // ちょうどの長さなら、切っていない
        assert!(!plain_head(&"あ".repeat(PLAIN_HEAD_CHARS)).1);
    }

    #[test]
    fn 解析結果は本文ごとに覚え_流れている途中の本文は覚えず_字数の合計に上限がある() {
        let parsed = |text: &str, keep: bool| parsed_as(text, keep, false);
        // 覚えは糸ごとなので、ほかのテストと混ざらない
        let (count, bytes) = parsed_size();
        let first = parsed("**覚える**本文", true);
        assert!(std::rc::Rc::ptr_eq(&first, &parsed("**覚える**本文", true)));
        assert_eq!(parsed_size(), (count + 1, bytes + "**覚える**本文".len()));
        // 流れて届いている途中の本文は覚えない
        parsed("書いている途中の", false);
        parsed("書いている途中の本文", false);
        assert_eq!(parsed_size(), (count + 1, bytes + "**覚える**本文".len()));
        // 字数の合計が上限を超えるなら、忘れてから覚える（合計は上限を超えない）
        let big = "あ".repeat(PARSED_BYTES_LIMIT / 3 / 2);
        for index in 0..4 {
            parsed(&format!("{index}{big}"), true);
            assert!(parsed_size().1 <= PARSED_BYTES_LIMIT);
        }
        // 上限より大きい 1 つの本文は覚えない
        let huge = "x".repeat(PARSED_BYTES_LIMIT + 1);
        parsed(&huge, true);
        assert!(parsed_size().1 <= PARSED_BYTES_LIMIT);
    }

    #[test]
    fn コードブロックの囲いは中の逆引用符の続きより長くし_中身で抜けない() {
        assert_eq!(fenced("TypeError: x\n"), "```\nTypeError: x\n```");
        let tricky = "a ``` b\n````\nc";
        let wrapped = fenced(tricky);
        assert!(wrapped.starts_with("`````\n") && wrapped.ends_with("\n`````"));
        // 読み戻すと 1 つのコードブロックで、中身はそのまま
        match parse(&wrapped).as_slice() {
            [Block::Code { code, .. }] => assert_eq!(code.trim_end(), tricky),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn 言葉付きのコードブロックと行の中のコードも_中身の逆引用符で抜けない() {
        assert_eq!(fenced_lang("<b>x</b>", "html"), "```html\n<b>x</b>\n```");
        match parse(&fenced_lang("a ``` b", "html")).as_slice() {
            [Block::Code { lang, code }] => {
                assert_eq!(lang, "html");
                assert_eq!(code, "a ``` b");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(inline_code("main > a"), "`main > a`");
        assert_eq!(inline_code("a`b"), "``a`b``");
        assert_eq!(inline_code("`x"), "`` `x ``");
    }

    #[test]
    fn コードブロックは囲いと同じ長さ以上の逆引用符だけの行で閉じる() {
        let code = |text: &str| match parse(text).as_slice() {
            [Block::Code { code, .. }, ..] => code.clone(),
            other => panic!("{other:?}"),
        };
        // ```lang の行（字の付いた行）では閉じない
        assert_eq!(code("```\na\n```rust\nb\n```"), "a\n```rust\nb");
        // 囲いより短い ``` では閉じない（長い囲いは同じ長さ以上で閉じる）
        assert_eq!(code("````\na\n```\nb\n````\n後"), "a\n```\nb");
        assert_eq!(code("```\na\n`````"), "a");
        // 閉じない囲いは最後まで
        assert_eq!(code("````md\na\n```\nb"), "a\n```\nb");
        assert_eq!(parse("````md\na\n```\nb").len(), 1);
    }

    #[test]
    fn 表を見出しと寄せ方と行に分ける() {
        let blocks = parse(
            "前の段落\n| 名前 | 数 | 説明 |\n|:---|---:|:-:|\n| `a|b` | 1 | **太い** |\n| c \\| d | 2 |\n\n後",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Paragraph(vec![Span::Text("前の段落".into())]),
                Block::Table {
                    aligns: vec![CellAlign::Left, CellAlign::Right, CellAlign::Center],
                    head: vec![
                        vec![Span::Text("名前".into())],
                        vec![Span::Text("数".into())],
                        vec![Span::Text("説明".into())],
                    ],
                    rows: vec![
                        vec![
                            vec![Span::Code("a|b".into())],
                            vec![Span::Text("1".into())],
                            vec![Span::Bold("太い".into())],
                        ],
                        vec![
                            vec![Span::Text("c | d".into())],
                            vec![Span::Text("2".into())],
                            vec![],
                        ],
                    ],
                },
                Block::Paragraph(vec![Span::Text("後".into())]),
            ]
        );
    }

    #[test]
    fn 区切りの行が無ければ表にしない() {
        let blocks = parse("a | b\nc | d");
        assert_eq!(
            blocks,
            vec![Block::Paragraph(vec![Span::Text("a | b\nc | d".into())])]
        );
    }

    #[test]
    fn 箇条書きとコードブロックと見出しを分ける() {
        let blocks = parse(
            "# 見出し\n\n本文の\n続き\n\n- ひとつ\n  - 入れ子\n2. ふたつ\n\n```rust\nfn main() {}\n```\n> 引用\n---",
        );
        assert_eq!(
            blocks,
            vec![
                Block::Heading {
                    level: 1,
                    spans: vec![Span::Text("見出し".into())]
                },
                Block::Paragraph(vec![Span::Text("本文の\n続き".into())]),
                Block::Item {
                    depth: 0,
                    marker: "•".into(),
                    spans: vec![Span::Text("ひとつ".into())]
                },
                Block::Item {
                    depth: 1,
                    marker: "•".into(),
                    spans: vec![Span::Text("入れ子".into())]
                },
                Block::Item {
                    depth: 0,
                    marker: "2.".into(),
                    spans: vec![Span::Text("ふたつ".into())]
                },
                Block::Code {
                    lang: "rust".into(),
                    code: "fn main() {}".into()
                },
                Block::Quote(vec![Span::Text("引用".into())]),
                Block::Rule,
            ]
        );
    }

    #[test]
    fn シェルのコードブロックだけ実行できる() {
        assert!(is_shell("bash") && is_shell("sh") && is_shell("zsh") && is_shell("shell"));
        assert!(is_shell("bash title=x"));
        assert!(!is_shell("rust") && !is_shell("") && !is_shell("shellscript"));
        assert_eq!(
            runnable_command("  echo hi\u{1b}[31m\n"),
            Some("echo hi[31m".to_owned())
        );
        assert_eq!(runnable_command(" \n "), None);
        // tanacode と同じく、単独の CR は改行にそろえ、双方向の制御文字は除く（見えている字と実行する字をずらさない）
        assert_eq!(
            runnable_command("ls\rpwd\r\necho \u{202e}abc"),
            Some("ls\npwd\necho abc".to_owned())
        );
    }

    #[test]
    fn 自分へのメンションの色は_今の名前と前の名前に付け_前の名前の続きのある字には付けない() {
        let past = ["user".to_owned()];
        let mine = |text: &str| -> Vec<String> {
            let style = Style {
                size: 14.0,
                color: theme::TEXT_PRIMARY,
                me: Some(Me {
                    name: "hanako",
                    past: &past,
                }),
                on_surface: false,
                files: None,
            };
            let (job, _, _) = layout(&inline(text), style);
            job.sections
                .iter()
                .filter(|section| section.format.background == tokens::MENTION_A20)
                .map(|section| {
                    job.text[section.byte_range.start.0..section.byte_range.end.0].to_owned()
                })
                .collect()
        };
        assert_eq!(
            mine("@hanako と @user と @coder"),
            ["@hanako", "@user"].map(str::to_owned)
        );
        assert!(mine("`@user` と @user/pkg と @user.name").is_empty());
        // 今の名前は、今までどおり続きがあっても付ける。
        assert_eq!(mine("@hanako/pkg"), ["@hanako".to_owned()]);
    }

    /// メンションを押す試しの様子（押された物と、飛び先を聞かれた名前）。
    #[derive(Default)]
    struct Pressed {
        clicks: Vec<Click>,
        asked: Vec<String>,
        /// 開くよう頼んだ URL。
        urls: Vec<String>,
    }

    type MentionHarness = egui_kittest::Harness<'static, Pressed>;

    /// `@coder` と `@reviewer` だけが押せる本文。
    fn mention_harness(text: &'static str, dir: &std::path::Path) -> MentionHarness {
        let resolver = crate::file_links::Resolver::new(Some(dir.to_path_buf()), Vec::new(), None);
        egui_kittest::Harness::builder()
            .with_size(Vec2::new(900.0, 300.0))
            .allow_missing_glyphs()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui_state(
                move |ui, pressed: &mut Pressed| {
                    let asked = std::cell::RefCell::new(Vec::new());
                    let mention = |name: &str, rest: &str| {
                        assert!(rest.chars().count() <= REST_CHARS);
                        asked.borrow_mut().push(name.to_owned());
                        ["coder", "reviewer"].contains(&name).then(|| MentionLink {
                            agent: format!("key-{name}"),
                            tip: format!("open {name}"),
                        })
                    };
                    let options = Options {
                        files: Some(&resolver),
                        mention: Some(&mention),
                        ..Options::default()
                    };
                    let click = show_with(ui, text, 14.0, &options);
                    pressed.clicks.extend(click);
                    pressed.asked.append(&mut asked.borrow_mut());
                    ui.output(|output| {
                        for command in &output.commands {
                            if let egui::OutputCommand::OpenUrl(open) = command {
                                pressed.urls.push(open.url.clone());
                            }
                        }
                    });
                },
                Pressed::default(),
            )
    }

    /// 高さ `y` の行を左から右へなぞり、手の形のカーソルになる所を、続きごとにまとめて真ん中を返します。
    fn hands(harness: &mut MentionHarness, y: f32) -> Vec<egui::Pos2> {
        let mut runs: Vec<(f32, f32)> = Vec::new();
        let mut before = false;
        for step in 0..450 {
            let x = step as f32 * 2.0;
            harness.hover_at(egui::pos2(x, y));
            harness.step();
            let hand =
                harness.output().platform_output.cursor_icon == egui::CursorIcon::PointingHand;
            match runs.last_mut() {
                Some(run) if hand && before => run.1 = x,
                _ if hand => runs.push((x, x)),
                _ => {}
            }
            before = hand;
        }
        runs.into_iter()
            .map(|(from, to)| egui::pos2((from + to) / 2.0, y))
            .collect()
    }

    fn press(harness: &mut MentionHarness, from: egui::Pos2, to: egui::Pos2) {
        harness.hover_at(from);
        harness.step();
        harness.drag_at(from);
        harness.step();
        harness.hover_at(to);
        harness.step();
        harness.drop_at(to);
        harness.step();
    }

    #[test]
    fn 一つの行に並んだメンションと_url_とパスは_押した物だけが効く() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/tax.rs"), "").unwrap();
        let mut harness = mention_harness(
            "@coder/@reviewer x @ghost x https://example.com/a x src/tax.rs x `@coder` x @coder",
            dir.path(),
        );
        harness.run_steps(2);
        // 乗せていない間は、飛び先を聞かない
        assert!(harness.state().asked.is_empty());
        let y = 8.0 + 11.0;
        // 居ない @ghost とコードの中の @coder は、手の形にならない
        let spots = hands(&mut harness, y);
        assert_eq!(spots.len(), 5, "{spots:?}");
        for (index, &spot) in spots.iter().enumerate() {
            press(&mut harness, spot, spot);
            // URL を開くのは、3 つ目（URL）を押したときの 1 回だけ
            assert_eq!(harness.state().urls.len(), usize::from(index >= 2));
        }
        assert_eq!(harness.state().urls, ["https://example.com/a"]);
        assert_eq!(
            harness.state().clicks,
            [
                Click::Mention("key-coder".to_owned()),
                Click::Mention("key-reviewer".to_owned()),
                Click::File(dir.path().join("src/tax.rs"), None),
                Click::Mention("key-coder".to_owned()),
            ]
        );
    }

    #[test]
    fn 太字と斜体の中のメンションも_太さを残して札にし_押せる() {
        let dir = tempfile::tempdir().unwrap();
        let text = "**@coder** x *@reviewer done* x **ask `@coder` or a@coder** x **see @coder**";
        let mut harness = mention_harness(text, dir.path());
        harness.run_steps(2);
        let spots = hands(&mut harness, 19.0);
        assert_eq!(spots.len(), 3, "{spots:?}");
        for spot in spots {
            press(&mut harness, spot, spot);
        }
        assert_eq!(
            harness.state().clicks,
            ["key-coder", "key-reviewer", "key-coder"]
                .map(|agent| Click::Mention(agent.to_owned()))
        );
        // 太さは周りと同じ、札の色はほかのメンションと同じ。並べた字は変わらない
        let style = Style {
            size: 14.0,
            color: theme::TEXT_PRIMARY,
            me: Some(Me {
                name: "hanako",
                past: &[],
            }),
            on_surface: false,
            files: None,
        };
        let (job, _, mentions) = layout(&inline("a **@coder と @hanako** *@coder*"), style);
        assert_eq!(job.text, "a @coder と @hanako @coder");
        assert_eq!(mentions.len(), 3);
        let bold = FontId::new(14.0, crate::fonts::bold());
        let marks: Vec<(Color32, bool, bool)> = job
            .sections
            .iter()
            .map(|section| &section.format)
            .filter(|format| format.background != Color32::TRANSPARENT)
            .map(|format| (format.background, format.font_id == bold, format.italics))
            .collect();
        assert_eq!(
            marks,
            [
                (tokens::BLUE_A14, true, false),
                (tokens::MENTION_A20, true, false),
                (tokens::BLUE_A14, false, true),
            ]
        );
    }

    /// `src/tax.ts` だけがあると答える口。
    struct Known {
        late: bool,
    }

    impl Files for Known {
        fn find(&self, path: &str) -> Option<crate::file_links::Hit> {
            (path == "src/tax.ts").then(|| crate::file_links::Hit {
                path: "/w/src/tax.ts".into(),
                note: None,
            })
        }

        fn late(&self) -> bool {
            self.late
        }
    }

    #[test]
    fn 後から分かるパスは色だけを替え_字の形と折り返しを変えない() {
        let blocks = parsed_as(
            "## 見出し src/tax.ts\n\nsrc/tax.ts:12を見て、`src/tax.ts` と src/none.ts と **src/tax.ts** と https://e.com/src/tax.ts",
            false,
            true,
        );
        let harness = egui_kittest::Harness::builder()
            .allow_missing_glyphs()
            .with_context_setup(theme::apply)
            .build_ui(|_| {});
        let ctx = &harness.ctx;
        let mut linked = 0;
        for block in blocks.iter() {
            let (Block::Heading { spans, .. } | Block::Paragraph(spans)) = block else {
                panic!("{block:?}");
            };
            let style = |files| Style {
                size: 15.0,
                color: theme::TEXT_PRIMARY,
                me: None,
                on_surface: false,
                files,
            };
            let (before, none, _) = layout(spans, style(None));
            let (after, links, _) = layout(spans, style(Some(&Known { late: true })));
            assert!(
                none.iter()
                    .all(|link| !link.url.starts_with(crate::file_links::SCHEME))
            );
            assert_eq!(before.text, after.text);
            // どの幅で折り返しても、行と字の位置が同じ。
            for width in (80..700).step_by(7) {
                let place = |job: &LayoutJob| {
                    let mut job = job.clone();
                    job.wrap.max_width = width as f32;
                    let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
                    let rows: Vec<usize> = galley
                        .rows
                        .iter()
                        .map(|row| row.char_count_including_newline().0)
                        .collect();
                    (galley.size(), rows)
                };
                let ((a, before), (b, after)) = (place(&before), place(&after));
                assert_eq!(before, after, "{width}");
                assert!((a - b).length() < 0.5, "{width}: {a:?} {b:?}");
            }
            for link in links {
                if link.url.starts_with(crate::file_links::SCHEME) {
                    linked += 1;
                }
            }
        }
        // 見出し・行番号つき・コード。太字の中と無いファイルと URL の途中は、リンクにしない（1 対 1 と同じ）。
        assert_eq!(linked, 3);
    }

    #[test]
    fn メンションとリンクとコードの色は_種類ごとに決まる() {
        let style = Style {
            size: 14.0,
            color: theme::TEXT_PRIMARY,
            me: Some(Me {
                name: "hanako",
                past: &[],
            }),
            on_surface: false,
            files: Some(&Known { late: false }),
        };
        let blocks = parsed_as(
            "@hanako **@hanako** @coder https://example.com/a `code` src/tax.ts",
            false,
            true,
        );
        let Block::Paragraph(spans) = &blocks[0] else {
            panic!("段落でない: {blocks:?}");
        };
        let (job, _, mentions) = layout(spans, style);
        let look = |text: &str| -> Vec<(Color32, Color32)> {
            job.sections
                .iter()
                .filter(|section| {
                    job.text[section.byte_range.start.0..section.byte_range.end.0] == *text
                })
                .map(|section| (section.format.color, section.format.background))
                .collect()
        };
        let clear = Color32::TRANSPARENT;
        // 太字の中も同じ。自分へは黄、ほかの人へは青で、どちらも地を敷く。
        assert_eq!(look("@hanako"), [(theme::MENTION, tokens::MENTION_A20); 2]);
        assert_eq!(look("@coder"), [(theme::BLUE, tokens::BLUE_A14)]);
        // URL は同じ青でも地が無い。エディタで開くパスは紫。
        assert_eq!(look("https://example.com/a"), [(theme::BLUE, clear)]);
        assert_eq!(look("src/tax.ts"), [(theme::IDE, clear)]);
        assert_eq!(
            look("code"),
            [(theme::CODE_INLINE_FG, theme::CODE_INLINE_BG)]
        );
        // 乗せたときの下線は、字と同じ色。
        let lines: Vec<Color32> = mentions.iter().map(|mention| mention.color).collect();
        assert_eq!(lines, [theme::MENTION, theme::MENTION, theme::BLUE]);
        // 地が `BG_SURFACE` の面では、コードとほかの人へのメンションの地だけが替わる。
        let on_surface = Style {
            on_surface: true,
            ..style
        };
        let changed: Vec<(Color32, Color32)> = layout(spans, on_surface)
            .0
            .sections
            .iter()
            .zip(&job.sections)
            .filter(|(after, before)| after.format != before.format)
            .map(|(after, _)| (after.format.color, after.format.background))
            .collect();
        assert_eq!(
            changed,
            [
                (theme::BLUE, tokens::BLUE_A10),
                (theme::CODE_INLINE_FG, tokens::WHITE_A08),
            ]
        );
    }

    #[test]
    fn 太字の中を分けても元の字に戻り_1_行の書き出しは変わらない() {
        for text in [
            "@coder",
            "a `@coder` b @coder/c",
            "[@coder](https://example.com/@a) https://example.com/@b @c",
            "x *@coder* y `閉じない @d",
            "*@coder",
        ] {
            let mut joined = String::new();
            for piece in split_mentions(text) {
                match piece {
                    Span::Text(text) => joined.push_str(&text),
                    Span::Mention(name) => joined.push_str(&format!("@{name}")),
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(joined, text);
        }
        let names = |text: &str| {
            split_mentions(text)
                .into_iter()
                .filter_map(|piece| match piece {
                    Span::Mention(name) => Some(name),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names("`@a` https://example.com/@b *@c* @d"), ["c", "d"]);
        // 書き出しは、印だけを外して字を残す（前と同じ）
        let plain = |text: &str| plain_head(text).0.trim_end().to_owned();
        assert_eq!(
            plain("**@coder** と *@reviewer* と **`@a` @b**"),
            "@coder と @reviewer と @a @b"
        );
        assert_eq!(plain("x**@coder** と 2*@a*3"), "x**@coder** と 2*@a*3");
    }

    #[test]
    fn 字を選ぶドラッグでは_メンションの上で始めても終えても飛ばない() {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = mention_harness("@coder please look at this @reviewer", dir.path());
        harness.run_steps(2);
        let spots = hands(&mut harness, 19.0);
        let [first, last] = spots[..] else {
            panic!("{spots:?}");
        };
        press(&mut harness, first, last);
        press(&mut harness, last, first);
        press(&mut harness, first, first + Vec2::new(60.0, 0.0));
        assert!(harness.state().clicks.is_empty());
        press(&mut harness, last, last);
        assert_eq!(
            harness.state().clicks,
            [Click::Mention("key-reviewer".to_owned())]
        );
    }

    #[test]
    fn 表の中のメンションも_寄せ方によらず字の上だけで押せる() {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = mention_harness(
            "| a long long heading | another long heading | the last long heading |\n|:---|:-:|---:|\n| @coder | @reviewer | @coder |",
            dir.path(),
        );
        harness.run_steps(3);
        // 見出しの下の行の真ん中（字の置き場所は読み上げの枠から取る）
        use egui_kittest::kittest::Queryable;
        let cells: Vec<egui::Rect> = ["@coder", "@reviewer"]
            .iter()
            .flat_map(|text| {
                harness
                    .query_all_by_value(text)
                    .map(|node| node.rect())
                    .collect::<Vec<_>>()
            })
            .collect();
        let spots = hands(&mut harness, cells[0].center().y);
        assert_eq!(spots.len(), 3, "{spots:?}");
        for spot in spots {
            // 手の形になる所の真ん中が、字の真ん中と合う（寄せた分だけずれていない）
            assert!(
                cells
                    .iter()
                    .any(|cell| cell.contains(spot) && (cell.center().x - spot.x).abs() < 3.0),
                "{spot:?} {cells:?}"
            );
            press(&mut harness, spot, spot);
        }
        let agents: Vec<&Click> = harness.state().clicks.iter().collect();
        assert_eq!(
            agents,
            [
                &Click::Mention("key-coder".to_owned()),
                &Click::Mention("key-reviewer".to_owned()),
                &Click::Mention("key-coder".to_owned()),
            ]
        );
    }

    #[test]
    fn 表の中の_url_とパスも_寄せ方によらず押せ_無いファイルは押せない() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/tax.rs"), "").unwrap();
        // 見出し・字の中・コードの中・行番号つき・印の付いたリンク・メンションと並んだ物。
        let mut harness = mention_harness(
            "| see src/tax.rs in head | another long heading | the last long heading |\n|:---|:-:|---:|\n| src/tax.rs:3 row | https://example.com/a | `src/tax.rs` |\n| src/none.rs gone | [link](https://example.com/b) | @coder and src/tax.rs |",
            dir.path(),
        );
        harness.run_steps(3);
        let line = |harness: &MentionHarness, text: &str| {
            let node = harness.query_all_by_value(text).next();
            node.unwrap_or_else(|| panic!("{text}")).rect().center().y
        };
        let rows = [
            "see src/tax.rs in head",
            "src/tax.rs:3 row",
            "src/none.rs gone",
        ];
        let mut spots = Vec::new();
        for (row, count) in rows.into_iter().zip([1, 3, 3]) {
            let y = line(&harness, row);
            let found = hands(&mut harness, y);
            assert_eq!(found.len(), count, "{row} {found:?}");
            spots.extend(found);
        }
        for spot in spots {
            press(&mut harness, spot, spot);
        }
        let file = dir.path().join("src/tax.rs");
        assert_eq!(
            harness.state().clicks,
            [
                Click::File(file.clone(), None),
                Click::File(file.clone(), Some(3)),
                Click::File(file.clone(), None),
                Click::Mention("key-coder".to_owned()),
                Click::File(file, None),
            ]
        );
        assert_eq!(
            harness.state().urls,
            ["https://example.com/a", "https://example.com/b"]
        );
    }

    /// 名前か値が `text` の部品の枠（初めの 1 つ）。
    fn rect_of(harness: &MentionHarness, text: &str) -> egui::Rect {
        use egui_kittest::kittest::Queryable;
        let node = harness.query_all_by_value(text).next();
        node.unwrap_or_else(|| panic!("{text}")).rect()
    }

    #[test]
    fn 横に送る表でも_一番下の行のリンクとメンションは_下の端まで押せ_バーもつかめる() {
        use egui_kittest::kittest::Queryable;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/tax.rs"), "").unwrap();
        // 枠（900）より広い表。
        let wide = "| a | b | c |\n|---|---|---|\n| src/tax.rs:1 | @coder | mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm |\n\nafter";
        let mut harness = mention_harness(wide, dir.path());
        harness.run_steps(3);
        let (link, mention) = (
            rect_of(&harness, "src/tax.rs:1"),
            rect_of(&harness, "@coder"),
        );
        for (cell, click) in [
            (link, Click::File(dir.path().join("src/tax.rs"), Some(1))),
            (mention, Click::Mention("key-coder".to_owned())),
        ] {
            for y in [cell.top() + 2.0, cell.center().y, cell.bottom() - 2.0] {
                let at = egui::pos2(cell.center().x, y);
                press(&mut harness, at, at);
                let clicks = std::mem::take(&mut harness.state_mut().clicks);
                assert_eq!(clicks, std::slice::from_ref(&click), "{cell:?} {y}");
            }
        }
        // 表の下のバーをつかんで、横に送れる。
        let bars = harness.get_all_by_role(egui::accesskit::Role::ScrollBar);
        let bar = bars.map(|node| node.rect()).next().unwrap();
        assert!(bar.top() >= link.bottom(), "{bar:?} {link:?}");
        let from = bar.left_center() + Vec2::new(20.0, 0.0);
        press(&mut harness, from, from + Vec2::new(100.0, 0.0));
        harness.run_steps(3);
        assert!(rect_of(&harness, "@coder").left() < mention.left() - 50.0);
    }

    #[test]
    fn 表の_1_行おきの地は_枠線の内側だけに塗り_字の後ろに敷く() {
        // 最後の列が狭い表・どの列も狭い表・列が 1 つの表・横に送る表。
        let wide = format!(
            "| a | b |\n|---|---|\n| x | {} |\n| y | z |",
            "m".repeat(200)
        );
        for text in [
            "| a long heading | b |\n|---|---|\n| cell | x |\n| cell | y |\n| cell | z |",
            "| a | b |\n|:-:|--:|\n| x | y |\n| x | y |\n| x | y |",
            "| a |\n|---|\n| x |\n| y |\n| z |",
            wide.as_str(),
        ] {
            let rows = text.lines().count() - 2;
            let text = text.to_owned();
            let mut harness = egui_kittest::Harness::builder()
                .with_size(Vec2::new(400.0, 300.0))
                .allow_missing_glyphs()
                .with_context_setup(theme::apply)
                .build_ui(move |ui| show(ui, &text, 15.0));
            harness.run_steps(3);
            // 描いた順に、枠線・1 行おきの地・字を拾う（地は、切り取る範囲の中だけ）。
            let (mut border, mut stripes, mut first_text) = (None, Vec::new(), None);
            fn walk<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
                    other => out.push(other),
                }
            }
            let mut order = 0;
            for clipped in &harness.output().shapes {
                let mut shapes = Vec::new();
                walk(&clipped.shape, &mut shapes);
                for shape in shapes {
                    order += 1;
                    match shape {
                        egui::Shape::Rect(rect) if rect.stroke.color == theme::BORDER_STRONG => {
                            border = Some(rect.rect);
                        }
                        egui::Shape::Rect(rect) if rect.fill == theme::BG_HOVER => {
                            stripes.push((rect.rect.intersect(clipped.clip_rect), order));
                        }
                        egui::Shape::Text(_) => first_text = first_text.or(Some(order)),
                        _ => {}
                    }
                }
            }
            let border = border.expect("枠線");
            assert_eq!(stripes.len(), rows.div_ceil(2), "{stripes:?}");
            for (stripe, order) in &stripes {
                assert!(border.contains_rect(*stripe), "{border:?} {stripe:?}");
                assert!(
                    stripe.width() > border.width() - 20.0,
                    "{border:?} {stripe:?}"
                );
                assert!(Some(*order) < first_text, "字の後ろに敷く");
            }
        }
    }

    #[test]
    fn 表の下にバーの場所を空けるのは横に送る表だけで_最初のフレームから高さが変わらない() {
        // 表のすぐ下の段落の場所を、フレームごとに見る。
        let below = |cell: usize, frames: usize| -> Vec<f32> {
            let text = format!("| a |\n|---|\n| {} |\n\nafter", "m".repeat(cell));
            let mut harness = egui_kittest::Harness::builder()
                .with_size(Vec2::new(400.0, 300.0))
                .allow_missing_glyphs()
                .with_context_setup(theme::apply)
                .build_ui(move |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let top = ui.cursor().top();
                    show(ui, &text, 15.0);
                    let id = egui::Id::unique("below");
                    let below = ui.cursor().top() - top;
                    ui.data_mut(|data| {
                        data.get_temp_mut_or_default::<Vec<f32>>(id).push(below);
                    });
                });
            harness.run_steps(frames);
            let id = egui::Id::unique("below");
            harness.ctx.data(|data| data.get_temp(id)).unwrap()
        };
        let (short, long) = (below(5, 10), below(200, 10));
        for heights in [&short, &long] {
            assert!(
                heights
                    .iter()
                    .all(|height| (height - heights[0]).abs() < 0.1),
                "{heights:?}"
            );
        }
        let scroll = egui::Style::default().spacing.scroll;
        let bar = scroll.bar_width + scroll.bar_outer_margin;
        assert!((long[0] - short[0] - bar).abs() < 1.0, "{short:?} {long:?}");
        // 横に送らない表は、見出しと 1 行と、枠の内側と線だけ。
        let line = step_down(15.0) + LINE_ROOM;
        let table = line * 2.0 + tokens::SP_8 + tokens::SP_4 * 2.0 + 2.0;
        let after = tokens::SP_8 + 15.0 + LINE_ROOM;
        assert!((short[0] - table - after).abs() < 1.0, "{short:?}");
    }

    /// セルの字は折り返さない（長ければ、表を横に送る）。
    #[test]
    fn 表の中のパスがリンクになっても_色だけが替わり_列の幅は変わらない() {
        use egui_kittest::kittest::Queryable;
        const TABLE: &str = "| 見出し src/tax.ts です | 中身 |\n|---|---|\n| 直したのは src/tax.ts:12 と `src/tax.ts` です。長い文を続けて、狭い幅では収まらないようにします。 | src/tax.ts |\n| https://example.com/a | src/none.ts |";
        let cells = |files: Option<bool>, width: f32| {
            let harness = egui_kittest::Harness::builder()
                .with_size(Vec2::new(width, 300.0))
                .allow_missing_glyphs()
                .with_context_setup(theme::apply)
                .build_ui(move |ui| {
                    let known = files.map(|late| Known { late });
                    let options = Options {
                        files: known.as_ref().map(|known| known as &dyn Files),
                        ..Options::default()
                    };
                    show_with(ui, TABLE, 15.0, &options);
                });
            let texts = [
                "見出し src/tax.ts です",
                "中身",
                "直したのは src/tax.ts:12 と src/tax.ts です。長い文を続けて、狭い幅では収まらないようにします。",
                "src/tax.ts",
                "https://example.com/a",
                "src/none.ts",
            ];
            texts.map(|text| harness.query_all_by_value(text).next().unwrap().rect())
        };
        for width in [900.0, 260.0] {
            let plain = cells(None, width);
            // 狭い幅でも、長いセルは 1 行のまま。
            assert!((plain[2].height() - plain[0].height()).abs() < 1.0);
            for late in [false, true] {
                for (before, after) in plain.iter().zip(cells(Some(late), width)) {
                    let moved =
                        (before.min - after.min).length() + (before.max - after.max).length();
                    assert!(moved < 0.5, "{width} {late} {before:?} {after:?}");
                }
            }
        }
        // 色は、表の外と同じ。
        let blocks = parsed_as(TABLE, false, true);
        let Block::Table { head, rows, .. } = &blocks[0] else {
            panic!("{blocks:?}");
        };
        let colors = |spans: &[Span]| -> Vec<(String, Color32)> {
            let style = Style {
                size: 13.0,
                color: theme::TEXT_PRIMARY,
                me: None,
                on_surface: false,
                files: Some(&CellFiles(&Known { late: false })),
            };
            let (job, links, _) = layout(spans, style);
            let chars: Vec<char> = job.text.chars().collect();
            let text = |link: &LinkSpan| chars[link.range.clone()].iter().collect::<String>();
            links
                .iter()
                .map(|link| (text(link), link_color(&link.url)))
                .collect()
        };
        let path = |text: &str| (text.to_owned(), theme::IDE);
        assert_eq!(colors(&head[0]), [path("src/tax.ts")]);
        assert_eq!(
            colors(&rows[0][0]),
            [path("src/tax.ts:12"), path("src/tax.ts")]
        );
        assert_eq!(
            colors(&rows[1][0]),
            [("https://example.com/a".to_owned(), theme::BLUE)]
        );
        assert!(colors(&rows[1][1]).is_empty());
    }

    #[test]
    fn 行の中の書式とリンクとメンションを分ける() {
        assert_eq!(
            inline(
                "`cargo test` は **必ず** *通す*。[手順](https://example.com/a) と https://example.com/b. @front へ"
            ),
            vec![
                Span::Code("cargo test".into()),
                Span::Text(" は ".into()),
                Span::Bold("必ず".into()),
                Span::Text(" ".into()),
                Span::Italic("通す".into()),
                Span::Text("。".into()),
                Span::Link {
                    text: "手順".into(),
                    url: "https://example.com/a".into()
                },
                Span::Text(" と ".into()),
                Span::Link {
                    text: "https://example.com/b".into(),
                    url: "https://example.com/b".into()
                },
                Span::Text(". ".into()),
                Span::Mention("front".into()),
                Span::Text(" へ".into()),
            ]
        );
        // 閉じていない記号や、掛け算の * はそのまま。
        assert_eq!(
            inline("2 * 3 と a_b と `閉じない"),
            vec![Span::Text("2 * 3 と a_b と `閉じない".into())]
        );
        // メールアドレスの @ はメンションにしない。
        assert_eq!(inline("a@b.c"), vec![Span::Text("a@b.c".into())]);
    }

    #[test]
    fn mermaid_のコードブロックは_図の口を渡したときだけ図に聞き_ほかの言語は聞かない() {
        let text = "# 図\n\n```mermaid\ngraph TD; A-->B\n```\n\n```Mermaid\ngraph LR; C\n```\n\n```rust\nfn main() {}\n```\n";
        let asked = std::cell::RefCell::new(Vec::new());
        let diagram = |source: &str| {
            asked.borrow_mut().push(source.to_owned());
            DiagramView::Failed("描けません".into())
        };
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let options = Options {
                diagram: Some(&diagram),
                ..Options::default()
            };
            show_with(ui, text, 14.0, &options);
            // 会話（口を渡さない）では聞かない
            show(ui, text, 14.0);
        });
        output.textures_delta.clear();
        assert_eq!(
            asked.into_inner(),
            vec!["graph TD; A-->B".to_owned(), "graph LR; C".to_owned()]
        );
    }
}
