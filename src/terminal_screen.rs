//! ターミナルの画面のうち、`vt100` に無い部分を補います。
//!
//! - プログラムからの問い合わせへの返事・タブの名前・ベル・コピー・リンク（[`Side`]。`vt100` が知らせる命令から作る）
//! - 古い方式の罫線（[`LineDrawing`]。`vt100` に渡す前に罫線の字に直す）
//! - 幅を変えたときの折り返し直し（[`resize`]。`vt100` は、はみ出した文字を捨てる）
//! - 貼り付ける文の整え方（[`paste_bytes`]。Mac とスマホで同じ）

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU16;

/// 流れた行を持つ数の上限。
pub(crate) const SCROLLBACK: usize = 5_000;
/// プログラムが決めるタブの名前の長さ（字）と、控えておく数の上限。
const MAX_TITLE: usize = 80;
const MAX_TITLES: usize = 10;
/// プログラムからのコピーの大きさの上限（base64 の字の数）。
const MAX_COPIED: usize = 1024 * 1024;
/// 覚えておくリンクの数・URL の長さ・1 つのリンクがまたぐ行の数の上限。
const MAX_LINKS: usize = 1_000;
const MAX_URL: usize = 2_048;
const MAX_LINK_ROWS: usize = 20;

/// 出力を画面に直す読み手。
pub(crate) type ScreenParser = vt100::Parser<Side>;

/// 行と桁の数を `vt100` に渡す形にします（0 は受け取れないので、1 にします）。
fn at_least_one(count: u16) -> NonZeroU16 {
    NonZeroU16::new(count).unwrap_or(NonZeroU16::MIN)
}

/// 行・桁・流れた行の上限を決めて、画面の読み手を作ります。
pub(crate) fn new_parser(rows: u16, cols: u16, scrollback: usize) -> ScreenParser {
    vt100::Parser::new_with_callbacks(
        at_least_one(rows),
        at_least_one(cols),
        scrollback,
        Side::default(),
    )
}

/// 画面の行と桁の数。
pub(crate) fn screen_size(screen: &vt100::Screen) -> (u16, u16) {
    let (rows, cols) = screen.size();
    (rows.get(), cols.get())
}

/// 画面の中身のほかに、出力から読み取る物。
///
/// 問い合わせへの返事: `gh` の確認の質問などは、返事が届くまでキー入力を読まずに待つ。問い合わせを読んだ時点で作るので、
/// カーソルの位置は続きの出力で変わらない。答えるのは tanacode のターミナル（xterm.js）と同じ基本の物だけで、内容も同じに
/// する。ほかの問い合わせ（背景色など）には答えない。プログラムは、一緒に送った基本の問い合わせの返事が先に届くことで、
/// 未対応と判断できる。クリップボードの読み取り（OSC 52 の `?`）にも、中身が外へ出るので答えない。
#[derive(Default)]
pub(crate) struct Side {
    /// まだ送っていない返事。
    answers: Vec<u8>,
    /// プログラムが決めたタブの名前と、控えた名前（CSI 22 t で控え、CSI 23 t で戻す）。
    title: String,
    titles: Vec<String>,
    bell: bool,
    /// プログラムがクリップボードに書こうとしている文。
    copied: Option<String>,
    links: VecDeque<Link>,
    /// 始まったまま終わっていないリンク。
    open: Option<(String, Place)>,
    /// 流れた行の上限を超えて捨てた行の数（リンクの行を、流れても変わらない番号で覚えるため）。
    dropped: u64,
}

/// 画面の中の位置。`row` は、はじめの出力から数えた行の番号（別の画面では、画面の上から数えた行）。
#[derive(Clone, Copy)]
struct Place {
    alternate: bool,
    row: u64,
    col: u16,
}

/// 文字に付いたリンク（OSC 8）。書かれている字も覚え、あとで違う字に変わっていたらリンクとみなさない。
struct Link {
    url: String,
    alternate: bool,
    /// 行の番号・始めの桁・終わりの桁（含まない）・書かれている字。
    parts: Vec<(u64, u16, u16, String)>,
}

/// 画面の上の URL 1 つ。`cells` は行ごとの（行・始めの桁・終わりの桁（含まない））で、折り返した URL は 2 行以上になります。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScreenLink {
    pub url: String,
    pub cells: Vec<(u16, u16, u16)>,
}

impl ScreenLink {
    /// そのます目に乗っているか。
    pub(crate) fn contains(&self, row: u16, col: u16) -> bool {
        self.cells
            .iter()
            .any(|(at, start, end)| *at == row && (*start..*end).contains(&col))
    }
}

/// 画面の行 `row` の、桁 `start` から `end` の手前までの字。
fn cells_text(screen: &vt100::Screen, row: u16, start: u16, end: u16) -> String {
    (start..end)
        .filter_map(|col| screen.cell(row, col))
        .filter(|cell| !cell.is_wide_continuation())
        .map(|cell| match cell.contents() {
            "" => " ",
            text => text,
        })
        .collect()
}

impl Side {
    /// まだ送っていない返事を取り出します。
    pub(crate) fn take_answers(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.answers)
    }

    /// プログラムが決めたタブの名前（決めていなければ空）。
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// 前に見てからベルが鳴ったか。
    pub(crate) fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }

    /// プログラムがクリップボードに書こうとしている文を取り出します。
    pub(crate) fn take_copied(&mut self) -> Option<String> {
        self.copied.take()
    }

    /// 画面を消したとき・作り直したときに、覚えたリンクを捨てます。
    pub(crate) fn forget_links(&mut self) {
        self.links.clear();
        self.open = None;
        self.dropped = 0;
    }

    fn place(&self, screen: &vt100::Screen) -> Place {
        let (_, cols) = screen_size(screen);
        let (row, col) = screen.cursor_position();
        let alternate = screen.alternate_screen();
        let above = if alternate {
            0
        } else {
            self.dropped + screen.scrollback_len() as u64
        };
        // 右端まで埋まった後は、次の行の頭とみなす
        let (row, col) = if col >= cols {
            (row + 1, 0)
        } else {
            (row, col)
        };
        Place {
            alternate,
            row: above + u64::from(row),
            col,
        }
    }

    /// 開いているリンクを、今の位置で終えて覚えます。
    fn finish_link(&mut self, screen: &mut vt100::Screen) {
        let Some((url, start)) = self.open.take() else {
            return;
        };
        let end = self.place(screen);
        let (rows, cols) = screen_size(screen);
        let above = if end.alternate {
            0
        } else {
            self.dropped + screen.scrollback_len() as u64
        };
        // 途中で画面が切り替わった・始まりが流れて画面の外に出た・長すぎる物は覚えない
        if start.alternate != end.alternate
            || (start.row, start.col) >= (end.row, end.col)
            || start.row < above
            || end.row - start.row >= MAX_LINK_ROWS as u64
        {
            return;
        }
        // 人が上へ送って読んでいても、今の画面の字を読む
        let offset = screen.scrollback();
        screen.set_scrollback(0);
        let mut parts = Vec::new();
        for row in start.row..=end.row {
            let from = if row == start.row { start.col } else { 0 };
            let to = if row == end.row { end.col } else { cols };
            let shown = (row - above) as u16;
            if from < to && shown < rows {
                parts.push((row, from, to, cells_text(screen, shown, from, to)));
            }
        }
        screen.set_scrollback(offset);
        if self.links.len() >= MAX_LINKS {
            self.links.pop_front();
        }
        self.links.push_back(Link {
            url,
            alternate: end.alternate,
            parts,
        });
    }

    /// 今見えている画面にあるリンク（字が書き換わった物は除く。新しい物が先）。
    fn shown_links(&self, screen: &vt100::Screen) -> Vec<ScreenLink> {
        let alternate = screen.alternate_screen();
        let (rows, cols) = screen_size(screen);
        let top = if alternate {
            0
        } else {
            self.dropped + (screen.scrollback_len() - screen.scrollback()) as u64
        };
        self.links
            .iter()
            .rev()
            .filter(|link| link.alternate == alternate)
            .filter_map(|link| {
                let cells: Vec<(u16, u16, u16)> = link
                    .parts
                    .iter()
                    .filter_map(|(row, start, end, text)| {
                        let shown = u16::try_from(row.checked_sub(top)?).ok()?;
                        (shown < rows
                            && *end <= cols
                            && cells_text(screen, shown, *start, *end) == *text)
                            .then_some((shown, *start, *end))
                    })
                    .collect();
                (!cells.is_empty()).then(|| ScreenLink {
                    url: link.url.clone(),
                    cells,
                })
            })
            .collect()
    }
}

/// 今見えている画面のリンク。文字に付いたリンク（OSC 8）を先に見て、重ならない所の URL を足します。
pub(crate) fn screen_links(parser: &mut ScreenParser) -> Vec<ScreenLink> {
    let mut found = {
        let (screen, side) = parser.screen_and_callbacks_mut();
        side.shown_links(screen)
    };
    for link in crate::terminal::written_links(parser.screen()) {
        let covered = link.cells.iter().any(|&(row, start, end)| {
            found.iter().any(|other| {
                other
                    .cells
                    .iter()
                    .any(|&(at, from, to)| at == row && start < to && from < end)
            })
        });
        if !covered {
            found.push(link);
        }
    }
    found
}

impl vt100::Callbacks for Side {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        last: char,
    ) {
        if second.is_some() {
            return;
        }
        let param = |at: usize| {
            params
                .get(at)
                .and_then(|param| param.first())
                .copied()
                .unwrap_or(0)
        };
        // タブの名前の控え（22）と戻し（23）。アイコンの名前だけの物（1）は扱わない
        if first.is_none() && last == 't' && matches!(param(1), 0 | 2) {
            match param(0) {
                22 if self.titles.len() < MAX_TITLES => self.titles.push(self.title.clone()),
                23 => self.title = self.titles.pop().unwrap_or_default(),
                _ => {}
            }
            return;
        }
        if params.len() > 1 {
            return;
        }
        let answer = match (first, last, param(0)) {
            // 端末の状態（異常なし）
            (None, 'n', 5) => "\x1b[0n".to_owned(),
            // カーソルの位置（1 から数える）。右端まで埋まった行では、最後の桁を答える
            (None | Some(b'?'), 'n', 6) => {
                let (row, col) = screen.cursor_position();
                let (_, cols) = screen_size(screen);
                let mark = if first.is_some() { "?" } else { "" };
                format!("\x1b[{mark}{};{}R", row + 1, (col + 1).min(cols))
            }
            // 端末の種類（VT100 相当）と、そのバージョン
            (None, 'c', 0) => "\x1b[?1;2c".to_owned(),
            (Some(b'>'), 'c', 0) => "\x1b[>0;276;0c".to_owned(),
            _ => return,
        };
        self.answers.extend_from_slice(answer.as_bytes());
    }

    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        // 文字に付いたリンク: OSC 8 ; 印 ; URL。URL が空なら、そこまでのリンクの終わり
        let [b"8", _, url @ ..] = params else {
            return;
        };
        self.finish_link(screen);
        let url = url.join(&b';');
        // http と https だけを開けるようにする（`file:` やほかのアプリを起動する物は、リンクにしない）
        let url = std::str::from_utf8(&url)
            .ok()
            .filter(|url| url.len() <= MAX_URL)
            .and_then(crate::browser::external_url);
        if let Some(url) = url {
            self.open = Some((url, self.place(screen)));
        }
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = crate::control_chars::strip(&String::from_utf8_lossy(title));
        self.title = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_TITLE)
            .collect();
    }

    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell = true;
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _: &[u8], data: &[u8]) {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD_NO_PAD;
        if data.len() > MAX_COPIED {
            return;
        }
        let end = data
            .iter()
            .rposition(|byte| *byte != b'=')
            .map_or(0, |at| at + 1);
        // 見えない制御文字は除く（貼り付けた先で、見えている字と違う動きをさせないため）
        self.copied = STANDARD_NO_PAD
            .decode(&data[..end])
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|text| crate::control_chars::strip(&text))
            .filter(|text| !text.is_empty())
            .or(self.copied.take());
    }

    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, alternate: bool) {
        if !alternate {
            self.dropped += 1;
        }
    }
}

/// 古い方式の罫線（`ESC ( 0` のあとの `lqqk` など）を、`vt100` に渡す前に罫線の字に直します。`vt100` は字の種類の
/// 切り替えを扱わないため。制御の並びの中の字は変えません。
#[derive(Default)]
pub(crate) struct LineDrawing {
    state: Reading,
    /// G0 と G1 が罫線か。
    lines: [bool; 2],
    /// G1 を使っているか（SO で切り替え、SI で戻す）。
    shifted: bool,
}

/// 出力のどこを読んでいるか。
#[derive(Clone, Copy, Default, PartialEq)]
enum Reading {
    #[default]
    Text,
    Escape,
    /// 字の種類の指定（G0 か G1）。
    Set(usize),
    /// ほかの、途中の字がある並び。
    Other,
    Csi,
    /// OSC などの文字列と、その中の ESC。
    String,
    StringEscape,
}

/// `` ` `` から `~` までに当たる罫線の字。
const LINES: [char; 31] = [
    '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─', '⎼',
    '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
];

impl LineDrawing {
    pub(crate) fn apply<'a>(&mut self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        let mut out: Option<Vec<u8>> = None;
        for (at, &byte) in bytes.iter().enumerate() {
            let line = (self.state == Reading::Text
                && self.lines[usize::from(self.shifted)]
                && (b'`'..=b'~').contains(&byte))
            .then(|| LINES[usize::from(byte - b'`')]);
            self.read(byte);
            match (line, &mut out) {
                (Some(line), _) => {
                    let out = out.get_or_insert_with(|| bytes[..at].to_vec());
                    out.extend_from_slice(line.encode_utf8(&mut [0; 4]).as_bytes());
                }
                (None, Some(out)) => out.push(byte),
                (None, None) => {}
            }
        }
        out.map_or(Cow::Borrowed(bytes), Cow::Owned)
    }

    fn read(&mut self, byte: u8) {
        const ESC: u8 = 0x1b;
        self.state = match (self.state, byte) {
            // CAN と SUB は、どの並びも途中でやめる
            (_, 0x18 | 0x1a) => Reading::Text,
            (Reading::String, ESC) => Reading::StringEscape,
            (Reading::String, 0x07) => Reading::Text,
            (Reading::String, _) => Reading::String,
            (_, ESC) => Reading::Escape,
            (Reading::Text, _) => {
                match byte {
                    0x0e => self.shifted = true,
                    0x0f => self.shifted = false,
                    _ => {}
                }
                Reading::Text
            }
            (Reading::Escape | Reading::StringEscape, _) => match byte {
                b'[' => Reading::Csi,
                b']' | b'P' | b'X' | b'^' | b'_' => Reading::String,
                b'(' => Reading::Set(0),
                b')' => Reading::Set(1),
                b'c' => return *self = Self::default(),
                0x20..=0x2f => Reading::Other,
                _ => Reading::Text,
            },
            (Reading::Set(_), 0x20..=0x2f) => Reading::Other,
            (Reading::Set(at), _) => {
                self.lines[at] = byte == b'0';
                Reading::Text
            }
            (Reading::Other, 0x30..=0x7e) | (Reading::Csi, 0x40..=0x7e) => Reading::Text,
            (state, _) => state,
        };
    }
}

/// 貼り付ける文を、ターミナルに送るバイトにします。改行は Enter と同じ CR にし、見えない制御文字は除きます（囲みの終わり
/// `ESC [201~` が混じっていると、続きが打った字として扱われ、コマンドが動いてしまうため）。`bracketed` なら、貼り付けの
/// 囲みを付けます（プログラムが、打った字と見分けられる）。
pub(crate) fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = crate::control_chars::strip(text).replace('\n', "\r");
    if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

/// ます目の見た目（字の色・地の色と、太字・薄い・斜体・下線・反転）。
#[derive(Clone, Copy, Default, PartialEq)]
struct Look {
    colors: [vt100::Color; 2],
    marks: [bool; 5],
}

impl Look {
    fn of(cell: &vt100::Cell) -> Self {
        Self {
            colors: [cell.fgcolor(), cell.bgcolor()],
            marks: [
                cell.bold(),
                cell.dim(),
                cell.italic(),
                cell.underline(),
                cell.inverse(),
            ],
        }
    }
}

/// 見た目を変える命令（前の見た目に関係なく、この見た目にする）。
fn style_code(look: Look) -> String {
    let mut code = "\x1b[0".to_owned();
    for (on, number) in look.marks.into_iter().zip([1, 2, 3, 4, 7]) {
        if on {
            code.push_str(&format!(";{number}"));
        }
    }
    for (color, kind) in look.colors.into_iter().zip([38, 48]) {
        match color {
            vt100::Color::Default => {}
            vt100::Color::Idx(index) => code.push_str(&format!(";{kind};5;{index}")),
            vt100::Color::Rgb(red, green, blue) => {
                code.push_str(&format!(";{kind};2;{red};{green};{blue}"));
            }
        }
    }
    code.push('m');
    code
}

/// 画面の大きさを変えます。幅が変わったら、流れた行も含めて折り返し直します（`vt100` は、狭めるとはみ出した字を
/// 捨てる）。vim などの別の画面は折り返し直さず、そのプログラムの描き直しに任せます（下にある、もとの画面は折り返し直す）。
pub(crate) fn resize(parser: &mut ScreenParser, rows: u16, cols: u16) {
    let (old_rows, old_cols) = screen_size(parser.screen());
    if old_cols == cols {
        parser.set_size(at_least_one(rows), at_least_one(cols));
        return;
    }
    let mut next = new_parser(old_rows, cols, SCROLLBACK);
    // 画面を取り出す（流れた行が多いので、写さない）
    let mut old = new_parser(1, 1, 0);
    std::mem::swap(old.screen_mut(), parser.screen_mut());
    old.screen_mut().set_scrollback(0);
    let alternate = old.screen().alternate_screen().then(|| {
        let shown = old.screen().clone();
        old.process(b"\x1b[?47l");
        shown
    });
    let edges = link_edges(parser.callbacks_mut(), old.screen_mut());
    rewrap(
        old.screen_mut(),
        parser.callbacks_mut().dropped,
        &edges,
        &mut next,
    );
    let screen = old.screen();
    next.process(screen.attributes_formatted().as_bytes());
    next.set_size(at_least_one(rows), at_least_one(cols));
    if let Some(mut shown) = alternate {
        shown.set_size(at_least_one(rows), at_least_one(cols));
        next.process(b"\x1b[?1049h");
        next.process(shown.contents_formatted().as_bytes());
        next.process(shown.attributes_formatted().as_bytes());
    }
    next.process(screen.input_mode_formatted().as_bytes());
    if screen.hide_cursor() {
        next.process(b"\x1b[?25l");
    }
    std::mem::swap(parser.screen_mut(), next.screen_mut());
    let (side, next) = (parser.callbacks_mut(), next.callbacks_mut());
    side.links = std::mem::take(&mut next.links);
    side.dropped = next.dropped;
    side.open = None;
}

/// リンクの始まり（URL）と終わり（`None`）を出す位置。
type Edges = HashMap<(u64, u16), Option<String>>;

/// もとの画面のリンクのうち、字が変わっていない物の始まりと終わり。
fn link_edges(side: &Side, screen: &mut vt100::Screen) -> Edges {
    let (rows, cols) = screen_size(screen);
    let held = screen.scrollback_len();
    let mut edges = Edges::new();
    for link in side.links.iter().filter(|link| !link.alternate) {
        let same = link.parts.iter().all(|(row, start, end, text)| {
            let Some(at) = row
                .checked_sub(side.dropped)
                .and_then(|at| usize::try_from(at).ok())
                .filter(|at| *at < held + usize::from(rows))
            else {
                return false;
            };
            let offset = held.saturating_sub(at);
            screen.set_scrollback(offset);
            let shown = (at + offset - held) as u16;
            *end <= cols && cells_text(screen, shown, *start, *end) == *text
        });
        let (Some(first), Some(last)) = (link.parts.first(), link.parts.last()) else {
            continue;
        };
        if same {
            // 続けて次のリンクが始まる位置なら、始まりを残す
            edges.entry((last.0, last.2)).or_insert(None);
            edges.insert((first.0, first.1), Some(link.url.clone()));
        }
    }
    screen.set_scrollback(0);
    edges
}

/// `screen`（別の画面でない方）の行を、流れた行も含めて `next` に書き直します。カーソルは同じ字の所に置き、画面のいちばん
/// 上の行は、下に空きがある限り上に残します（消した画面に、流れた行が戻ってこないように）。
fn rewrap(screen: &mut vt100::Screen, dropped: u64, edges: &Edges, next: &mut ScreenParser) {
    let (rows, cols) = screen_size(screen);
    let held = screen.scrollback_len();
    let cursor = screen.cursor_position();
    let place = |next: &ScreenParser| {
        next.callbacks().dropped
            + next.screen().scrollback_len() as u64
            + u64::from(next.screen().cursor_position().0)
    };
    let blank = |cell: &vt100::Cell| {
        !cell.has_contents()
            && !cell.is_wide_continuation()
            && cell.bgcolor() == vt100::Color::Default
            && !cell.inverse()
            && !cell.underline()
    };
    // 終わりの空の行は書かない（カーソルのある行までは書く）
    let last = (0..rows)
        .rev()
        .find(|&row| {
            row == cursor.0
                || (0..cols).any(|col| screen.cell(row, col).is_some_and(|cell| !blank(cell)))
        })
        .unwrap_or(0);
    let total = held + usize::from(last) + 1;
    let (mut out, mut top, mut cut) = (String::new(), 0, None);
    let mut look = Look::default();
    for at in 0..total {
        let offset = held.saturating_sub(at);
        screen.set_scrollback(offset);
        let row = (at + offset - held) as u16;
        if at == held {
            next.process(std::mem::take(&mut out).as_bytes());
            top = place(next);
        }
        let on_cursor = at >= held && row == cursor.0;
        let wrapped = screen.row_wrapped(row);
        let end = if wrapped {
            cols
        } else {
            let filled = |test: &dyn Fn(&vt100::Cell) -> bool| {
                (0..cols)
                    .rev()
                    .find(|&col| screen.cell(row, col).is_some_and(test))
                    .map_or(0, |col| col + 1)
            };
            let text = filled(&|cell| cell.has_contents() || cell.is_wide_continuation());
            // 背景だけの続きは、新しい幅に収まる分だけ残す（色を付けた空白が、次の行へ折り返さないように）
            let (_, room) = screen_size(next.screen());
            filled(&|cell| !blank(cell)).min(room.max(text))
        };
        let mut write = |out: &mut String, cell: Option<&vt100::Cell>| {
            let new = cell.map(Look::of).unwrap_or_default();
            if new != look {
                out.push_str(&style_code(new));
                look = new;
            }
            out.push_str(
                cell.map(vt100::Cell::contents)
                    .filter(|text| !text.is_empty())
                    .unwrap_or(" "),
            );
        };
        // カーソルが字より右にあれば、そこまで空白で埋める
        let reach = if on_cursor {
            end.max(cursor.1.min(cols))
        } else {
            end
        };
        for col in 0..=reach {
            if let Some(edge) = edges.get(&(dropped + at as u64, col)) {
                out.push_str(&format!(
                    "\x1b]8;;{}\x1b\\",
                    edge.as_deref().unwrap_or_default()
                ));
            }
            if on_cursor && col == cursor.1.min(cols) {
                next.process(std::mem::take(&mut out).as_bytes());
                let (_, room) = screen_size(next.screen());
                let (row, at) = (place(next), next.screen().cursor_position().1);
                // 右端まで埋まっていて、続きの字があるなら、次の行の頭
                cut = Some(if at >= room && (col < end || wrapped) {
                    (row + 1, 0)
                } else {
                    (row, at)
                });
            }
            if col == reach {
                break;
            }
            let cell = screen.cell(row, col).filter(|_| col < end);
            if cell.is_none_or(|cell| !cell.is_wide_continuation()) {
                write(&mut out, cell);
            }
        }
        if !wrapped && at + 1 < total {
            out.push_str("\x1b[0m\r\n");
            look = Look::default();
        }
    }
    screen.set_scrollback(0);
    next.process(out.as_bytes());
    next.process(b"\x1b[0m");
    // 画面のいちばん上の行が上に残るよう、下の空きを足す
    let used = place(next) + 1 - top.min(place(next));
    for _ in used..u64::from(rows) {
        next.process(b"\r\n");
    }
    if let Some((row, col)) = cut {
        let above = next.callbacks().dropped + next.screen().scrollback_len() as u64;
        let row = row.saturating_sub(above).min(u64::from(rows) - 1) + 1;
        let (_, room) = screen_size(next.screen());
        next.process(format!("\x1b[{row};{}H", col.min(room - 1) + 1).as_bytes());
        if col >= room {
            // 右端まで埋まった直後なら、最後の字を書き直して、次の字が折り返すようにする
            let screen = next.screen();
            let at = |col| {
                screen
                    .cell(row as u16 - 1, col)
                    .filter(|cell| cell.has_contents())
            };
            let again = [(1, room - 1), (2, room.saturating_sub(2))]
                .into_iter()
                .find_map(|(back, col)| at(col).map(|cell| (back, cell)))
                .map(|(back, cell)| {
                    let left = if back == 2 { "\x1b[D" } else { "" };
                    format!("{left}{}{}", style_code(Look::of(cell)), cell.contents())
                });
            next.process(again.unwrap_or_default().as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 流れた行も含めた、すべての行（終わりの空の行は除く）。
    fn lines(parser: &mut ScreenParser) -> Vec<String> {
        crate::terminal::tail_lines(parser, SCROLLBACK)
    }

    /// 1 行の字を、書かれた順に取り出します（折り返しをつなぐ）。
    fn joined(parser: &mut ScreenParser) -> String {
        parser.screen().contents()
    }

    #[test]
    fn 古い方式の罫線を_罫線の字に直す() {
        let mut lines = LineDrawing::default();
        let mut shown = |bytes: &[u8]| String::from_utf8(lines.apply(bytes).into_owned()).unwrap();
        assert_eq!(shown(b"plain lqk"), "plain lqk");
        assert_eq!(shown(b"\x1b(0lqk\x1b(Bx"), "\x1b(0┌─┐\x1b(Bx");
        // 届く所が切れても続きとして読み、制御の並びの中の字は変えない
        assert_eq!(shown(b"\x1b("), "\x1b(");
        assert_eq!(
            shown(b"0x\x1b[1mx\x1b]0;title x\x07x"),
            "0│\x1b[1m│\x1b]0;title x\x07│"
        );
        assert_eq!(shown(b"\x1b(B\x1b)0x\x0ex\x0fx"), "\x1b(B\x1b)0x\x0e│\x0fx");
        // 罫線の字ではない字と、日本語はそのまま
        assert_eq!(shown("\x0eABC日本".as_bytes()), "\x0eABC日本");
        // 端末を初期の状態に戻す命令で、ふつうの字に戻る
        assert_eq!(shown(b"\x1bcx"), "\x1bcx");
    }

    #[test]
    fn 幅を狭めても字を捨てず_広げると元の行に戻る() {
        let mut parser = new_parser(5, 20, SCROLLBACK);
        parser.process("abcdefghijklmno\r\n日本語の長い行です\r\n$ ".as_bytes());
        let before = lines(&mut parser);
        resize(&mut parser, 5, 10);
        assert_eq!(
            lines(&mut parser),
            ["abcdefghij", "klmno", "日本語の長", "い行です", "$ "]
        );
        // カーソルは同じ字の所
        assert_eq!(parser.screen().cursor_position(), (4, 2));
        assert_eq!(
            joined(&mut parser),
            "abcdefghijklmno\n日本語の長い行です\n$ "
        );
        resize(&mut parser, 5, 20);
        assert_eq!(lines(&mut parser), before);
        assert_eq!(parser.screen().cursor_position().1, 2);
        // 続きを打っても、同じ行に出る
        parser.process(b"ls");
        assert_eq!(lines(&mut parser).last().unwrap(), "$ ls");
    }

    #[test]
    fn 流れた行も折り返し直し_見た目を保つ() {
        let mut parser = new_parser(3, 12, SCROLLBACK);
        for n in 0..10 {
            parser.process(format!("\x1b[31mred {n}\x1b[0m 12345\r\n").as_bytes());
        }
        parser.process(b"\x1b[1mend");
        resize(&mut parser, 4, 8);
        let all = lines(&mut parser);
        assert_eq!(all.len(), 21);
        assert_eq!(&all[..3], ["red 0 12", "345", "red 1 12"]);
        assert_eq!(all.last().unwrap(), "end");
        parser.screen_mut().set_scrollback(usize::MAX);
        let red = parser.screen().cell(0, 0).unwrap().clone();
        assert_eq!(red.fgcolor(), vt100::Color::Idx(1));
        assert_eq!(
            parser.screen().cell(0, 6).unwrap().fgcolor(),
            vt100::Color::Default
        );
        parser.screen_mut().set_scrollback(0);
        // 続きの字の見た目も変わらない
        parser.process(b"!");
        let (row, _) = parser.screen().cursor_position();
        assert!(parser.screen().cell(row, 3).unwrap().bold());
        resize(&mut parser, 3, 12);
        assert_eq!(lines(&mut parser).len(), 11);
    }

    #[test]
    fn 消した画面に_流れた行が戻ってこない() {
        let mut parser = new_parser(4, 10, SCROLLBACK);
        for n in 0..8 {
            parser.process(format!("line {n}\r\n").as_bytes());
        }
        parser.process(b"\x1b[2J\x1b[H$ ");
        for cols in [14, 9, 10] {
            resize(&mut parser, 4, cols);
            assert_eq!(parser.screen().contents(), "$ ");
            assert_eq!(parser.screen().cursor_position(), (0, 2));
        }
        // 流れた行は残る
        assert_eq!(lines(&mut parser)[0], "line 0");
    }

    #[test]
    fn 別の画面を出している間に幅を変えても_もとの画面を折り返し直す() {
        let mut parser = new_parser(4, 20, SCROLLBACK);
        parser.process(b"$ echo 0123456789\r\n0123456789\r\n$ vim\x1b[?1h\x1b[?1000h\x1b[?1006h");
        parser.process(b"\x1b[?1049h\x1b[H\x1b[2J~ vim ~\x1b[?25l");
        resize(&mut parser, 4, 10);
        let screen = parser.screen();
        assert!(screen.alternate_screen() && screen.hide_cursor());
        assert!(screen.application_cursor());
        assert_eq!(
            screen.mouse_protocol_mode(),
            vt100::MouseProtocolMode::PressRelease
        );
        assert_eq!(screen.contents(), "~ vim ~");
        parser.process(b"\x1b[?1049l\x1b[?25h");
        assert_eq!(
            lines(&mut parser),
            ["$ echo 012", "3456789", "0123456789", "$ vim"]
        );
        assert_eq!(parser.screen().cursor_position().1, 5);
        parser.process(b"!");
        assert_eq!(lines(&mut parser).last().unwrap(), "$ vim!");
    }

    #[test]
    fn どの幅に変えても_字を失わず_カーソルは同じ字の所にある() {
        let text = "ab漢字cd\r\n\r\n  indent 日本語abcdefg漢\r\nx\r\n$ 入力input";
        for (rows, from) in [(3, 7), (6, 13), (10, 30)] {
            for to in 2..40 {
                let mut parser = new_parser(rows, from, SCROLLBACK);
                parser.process(text.as_bytes());
                parser.process(b"\x1b[2D");
                resize(&mut parser, rows, to);
                let all: String = lines(&mut parser).concat().replace(' ', "");
                assert_eq!(
                    all,
                    text.replace([' ', '\r', '\n'], ""),
                    "{rows} 行 {from} → {to}"
                );
                let (row, col) = parser.screen().cursor_position();
                let on = parser.screen().cell(row, col).unwrap().contents();
                assert_eq!(on, "u", "{rows} 行 {from} → {to}");
            }
        }
    }

    #[test]
    fn 右端まで埋まった直後のカーソルは_続きの字を次の行に出す() {
        for (text, all) in [("$ abcd", "$ abcdX"), ("$ 漢字", "$ 漢字X")] {
            let mut parser = new_parser(4, 20, SCROLLBACK);
            parser.process(text.as_bytes());
            resize(&mut parser, 4, 6);
            parser.process(b"X");
            assert_eq!(parser.screen().contents(), all);
            resize(&mut parser, 4, 20);
            assert_eq!(parser.screen().contents(), all);
        }
    }

    #[test]
    fn 文字に付いたリンクは_行き先が_http_のときだけ開ける() {
        let mut parser = new_parser(4, 20, SCROLLBACK);
        parser.process(b"see \x1b]8;id=1;https://example.com/a;b\x1b\\here\x1b]8;;\x1b\\ ok\r\n");
        parser.process(b"\x1b]8;;file:///etc/passwd\x07file\x1b]8;;\x07 ");
        parser.process(b"\x1b]8;;javascript:x\x07js\x1b]8;;\x07");
        let links = screen_links(&mut parser);
        assert_eq!(
            links,
            [ScreenLink {
                url: "https://example.com/a;b".into(),
                cells: vec![(0, 4, 8)],
            }]
        );
        // 書いてある URL と行き先が違えば、行き先の方だけにする
        parser.process(b"\r\n\x1b]8;;https://evil.example/\x07https://good.example\x1b]8;;\x07");
        let urls: Vec<String> = screen_links(&mut parser)
            .into_iter()
            .map(|link| link.url)
            .collect();
        assert_eq!(urls, ["https://evil.example/", "https://example.com/a;b"]);
        // 流れても付いていき、書き換わったら消える
        parser.process(b"\x1b[4;1H\n\n\x1b[3;1H");
        assert!(
            screen_links(&mut parser)
                .iter()
                .all(|link| link.cells[0].0 == 0)
        );
        parser.process(b"\x1b[H\x1b[2J");
        assert!(screen_links(&mut parser).is_empty());
        parser.screen_mut().set_scrollback(usize::MAX);
        assert!(!screen_links(&mut parser).is_empty());
    }

    #[test]
    fn リンクは_幅を変えても付いていく() {
        let mut parser = new_parser(4, 20, SCROLLBACK);
        parser.process(b"a \x1b]8;;https://example.com/\x07link text\x1b]8;;\x07 b\r\n$ ");
        resize(&mut parser, 4, 10);
        assert_eq!(
            screen_links(&mut parser),
            [ScreenLink {
                url: "https://example.com/".into(),
                cells: vec![(0, 2, 10), (1, 0, 1)],
            }]
        );
        resize(&mut parser, 4, 30);
        assert_eq!(screen_links(&mut parser)[0].cells, [(0, 2, 11)]);
    }

    #[test]
    fn タブの名前とベルとコピーを受け取り_読み取りには答えない() {
        let mut parser = new_parser(2, 20, 0);
        parser.process("\x1b]0;build \x1b\\".as_bytes());
        assert_eq!(parser.callbacks().title(), "build");
        // 控えて、戻す
        parser.process("\x1b[22;0t\x1b]2;編集\u{202e}中\x07".as_bytes());
        assert_eq!(parser.callbacks().title(), "編集中");
        parser.process(b"\x1b[23;0t");
        assert_eq!(parser.callbacks().title(), "build");
        assert!(!parser.callbacks_mut().take_bell());
        parser.process(b"\x07");
        assert!(parser.callbacks_mut().take_bell());
        assert!(!parser.callbacks_mut().take_bell());
        // コピー（「日本」）。見えない制御文字は除く。壊れた物は使わない
        parser.process(b"\x1b]52;c;5pel5pys\x07");
        parser.process(b"\x1b]52;c;***\x07");
        assert_eq!(
            parser.callbacks_mut().take_copied().as_deref(),
            Some("日本")
        );
        assert_eq!(parser.callbacks_mut().take_copied(), None);
        // クリップボードの中身は渡さない
        parser.process(b"\x1b]52;c;?\x07");
        assert!(parser.callbacks_mut().take_answers().is_empty());
        assert_eq!(parser.callbacks_mut().take_copied(), None);
    }

    #[test]
    fn 貼り付けは改行を_enter_にし_囲みから抜ける字を除く() {
        assert_eq!(paste_bytes("a\r\nb\tc", false), b"a\rb\tc");
        assert_eq!(
            paste_bytes("a\x1b[201~\nb", true),
            b"\x1b[200~a[201~\rb\x1b[201~"
        );
    }
}
