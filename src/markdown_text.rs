//! Markdown の本文を、段落や表などのまとまりに分ける処理と、記号を外した字を作る処理。描くのは `markdown` です。

use crate::channel;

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
    pub(crate) fn shown(&self) -> std::borrow::Cow<'_, str> {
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
    pub path: String,
    pub line: Option<usize>,
    /// 文の中のコードだったか。
    pub code: bool,
    /// 見出しの中か（リンクでなければ太字にする）。
    pub bold: bool,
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
pub(crate) enum Stars {
    /// 会話の画面: 閉じる相手があれば、いつも太字・斜体の印。
    Chat,
    /// 1 行の書き出し: 印の外側が ASCII の英数字か `/` に直に付いていれば、印とみなさず字のまま残す
    /// （「2*3*4」「src/**/*.rs」。書き出しは印を消すので、消すと読めなくなる）。
    Preview,
}

impl Stars {
    /// 印の外側の字（`outer`。行の端なら `None`）から見て、印ではなく字か。
    pub(crate) fn literal(self, outer: Option<char>) -> bool {
        self == Self::Preview && outer.is_some_and(|c| c.is_ascii_alphanumeric() || c == '/')
    }
}

/// 字を、まとまりの並びに分けます。
pub(crate) fn parse(text: &str) -> Vec<Block> {
    parse_as(text, Stars::Chat)
}

/// `parse` に、`*` の読み方を添えたもの。
pub(crate) fn parse_as(text: &str, stars: Stars) -> Vec<Block> {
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
pub(crate) const PLAIN_HEAD_CHARS: usize = 2_000;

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
pub(crate) fn plain_spans(spans: &[Span], torn: bool, out: &mut String) {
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
pub(crate) fn cells(line: &str) -> Vec<String> {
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
pub(crate) fn separator(line: &str) -> Option<Vec<CellAlign>> {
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

pub(crate) fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&char| char == '#').count();
    if (1..=6).contains(&hashes) {
        Some((hashes as u8, line[hashes..].strip_prefix(' ')?))
    } else {
        None
    }
}

pub(crate) fn list_item(line: &str) -> Option<(String, &str)> {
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
pub(crate) fn inline(text: &str) -> Vec<Span> {
    inline_as(text, Stars::Chat)
}

/// 行の中を、インラインコード・太字・斜体・リンク・メンションに分けます。
pub(crate) fn inline_as(text: &str, stars: Stars) -> Vec<Span> {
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

pub(crate) fn is_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !url.contains(char::is_whitespace)
}

/// 太字・斜体の中の字を、字とメンションだけに分けます。コードとリンクの中の `@` は、外と同じく分けません。ほかの印は
/// 今までどおり字のまま残すので、つなげると元の字に戻ります。
pub(crate) fn split_mentions(text: &str) -> Vec<Span> {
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
