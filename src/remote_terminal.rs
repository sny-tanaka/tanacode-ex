//! 遠隔操作のスマホの画面の「ターミナル」。tanacode の ShellCreate・ShellAttach・PtySnapshot・PtyData・PtyWrite・
//! ShellKill に当たります。
//!
//! 決めたこと:
//! - 本人確認を通ったスマホは本人と同じに扱う（tanacode と同じ）。Mac のターミナルのタブと同じターミナル（チャンネルの
//!   もの）を見て、打って、新しく開いて、閉じられる。開ける場所は Mac のタブと同じ一覧（`terminal_view::Place`）
//! - 桁数と行数は Mac のまま（tanacode と同じ。はみ出す分はスマホで横に送る）。スマホからは大きさを変えない
//! - 中身は色とカーソル付きの行（`terminal::tail_styled`。tanacode のスマホと同じく色とカーソルを出す。色の決めは
//!   Mac のターミナルの画面と同じ `terminal::CellStyle`）。見た目の無い行は字だけで送る。開いたときに、画面と、
//!   その上へ流れた行の終わりの `BACK_LINES` 行を送る（tanacode と同じ 300 行。全部を送らない）。そのあとは、
//!   見ている間だけ、中身が変わった知らせ（`Terminals::changes`）を受けたら変わった所を送る（`Update`。カーソルが
//!   動いた行も送り直す。続けて変わる間は `TICK` に 1 回までにまとめる。時計では見回らない）
//! - 打つのは、tanacode のスマホと同じく、画面に直に打った字・1 行の入力（Enter を付けるか選べる）・補助キー
//!   （`PHONE_KEYS`）・Ctrl のトグル（スマホの画面で Ctrl 付きの字にする）。スマホからの字は、エージェントの
//!   `type_in_terminal` と違い、長さの上限も制御文字の取り除きも無い（tanacode と同じ）。名前の付いたキーは、
//!   エージェントのツールと同じ `terminal::KEY_TABLE`（6 個）と、スマホだけの ← →（バイトは `terminal::ARROW_*`）
//! - 打つ頼みは、待ち受けが受けた順に 1 本の列で渡す（続けて押したキーの順を変えない）。伝文の数の上限には数えず、
//!   積む量の上限で守る。書くのはターミナルごとの書き込みの糸（`Terminals::write` は積むだけ）
//! - 持ち主（チャンネル）の違うターミナルは、見ることも打つこともしない（Mac のタブに出ないもの）

use crate::remote_contents::Failure;
use crate::terminal::{self, Terminals};
use crate::terminal_view::Place;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// 開いたときに送る、画面の上へ流れた行の数（tanacode のスマホと同じ）。
pub(crate) const BACK_LINES: usize = 300;
/// 見ている間に、変わった所を送るいちばん短い間（中身が続けて変わっても、多くても 1 秒に 4 回）。
pub(crate) const TICK: Duration = Duration::from_millis(250);
/// スマホが示すターミナルの ID の長さの上限（バイト）。
pub(crate) const MAX_TERMINAL_ID: usize = 128;

/// スマホの画面の補助キー（tanacode のスマホの `MobileKeys` と同じ並び）。
enum PhoneKey {
    /// エージェントのツールと同じ、名前の付いたキー（`terminal::KEY_TABLE` の ID）。
    Named(&'static str),
    /// スマホだけの、名前の付いたキー（ID・出す名前・送るバイト）。
    Phone(&'static str, &'static str, &'static [u8]),
    /// そのまま打つ字。
    Text(&'static str),
}

const PHONE_KEYS: [PhoneKey; 11] = [
    PhoneKey::Named("escape"),
    PhoneKey::Named("tab"),
    PhoneKey::Phone("left", "←", terminal::ARROW_LEFT),
    PhoneKey::Named("up"),
    PhoneKey::Named("down"),
    PhoneKey::Phone("right", "→", terminal::ARROW_RIGHT),
    PhoneKey::Text("|"),
    PhoneKey::Text("~"),
    PhoneKey::Text("/"),
    PhoneKey::Text("-"),
    PhoneKey::Named("ctrl-c"),
];

/// エージェントのターミナルの持ち主と、新しく開ける場所（Mac の `terminal_places` と同じもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalPlaces {
    pub owner: String,
    pub places: Vec<Place>,
}

/// 頼みの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TermKind {
    /// タブの一覧と、開ける場所。
    List,
    /// 新しく開く。
    Open,
    /// 閉じる（シェルを止める）。
    Close,
    /// 打つ。
    Write,
}

impl TermKind {
    /// 頼みの `kind` がターミナルの頼みなら、その種類。
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        match id {
            "term_list" => Some(Self::List),
            "term_open" => Some(Self::Open),
            "term_close" => Some(Self::Close),
            "term_write" => Some(Self::Write),
            _ => None,
        }
    }
}

/// 頼みに応えます（ターミナルの鍵を短く持つだけなので、待ち受けの糸のままで呼べます）。
pub(crate) fn run(
    terminals: &Terminals,
    places: Option<&TerminalPlaces>,
    kind: TermKind,
    message: &Value,
) -> Result<Value, Failure> {
    let places = places.ok_or(Failure::NoWorkspace)?;
    let owned = |id: Option<&str>| -> Result<String, Failure> {
        let id = id.ok_or(Failure::BadRequest)?;
        terminals
            .tabs(&places.owner)
            .into_iter()
            .any(|(known, _, _)| known == id)
            .then(|| id.to_owned())
            .ok_or(Failure::NotFound)
    };
    match kind {
        TermKind::List => Ok(list(terminals, places)),
        TermKind::Open => {
            // 一覧の番号に加えて、そのときのフォルダも照らし合わせる（スマホが前に受けた一覧から、場所が変わっていたら断る）
            let index = message["place"].as_u64().ok_or(Failure::BadRequest)? as usize;
            let cwd = message["cwd"].as_str().ok_or(Failure::BadRequest)?;
            let place = places
                .places
                .get(index)
                .filter(|place| place.cwd == Path::new(cwd))
                .ok_or(Failure::NotFound)?;
            let id = terminals
                .open_tagged(
                    &places.owner,
                    &place.cwd,
                    place.tag.as_deref(),
                    terminal::NEW_ROWS,
                    terminal::NEW_COLS,
                )
                .map_err(|_| Failure::Failed)?;
            Ok(json!({ "id": id }))
        }
        TermKind::Close => {
            let id = owned(message["terminal"].as_str())?;
            terminals.close(&id);
            Ok(json!({}))
        }
        TermKind::Write => {
            let id = owned(message["terminal"].as_str())?;
            // まだ書けていない量がターミナルごとの上限を超えるなら、切らずに断る（書けて減ったら、また受ける）
            let bracketed = terminals
                .with(&id, |terminal| terminal.parser.screen().bracketed_paste())
                .unwrap_or(false);
            terminals
                .write_limited(&id, &written(message, bracketed)?)
                .map_err(|refused| match refused {
                    terminal::WriteRefused::NotFound => Failure::NotFound,
                    terminal::WriteRefused::Full => Failure::Busy,
                })?;
            Ok(json!({}))
        }
    }
}

/// スマホだけの名前の付いたキーの送るバイト。
fn phone_key_bytes(key: &str) -> Option<&'static [u8]> {
    PHONE_KEYS.iter().find_map(|phone| match phone {
        PhoneKey::Phone(id, _, bytes) if *id == key => Some(*bytes),
        _ => None,
    })
}

/// スマホが打った物のバイト: 名前の付いたキー（`key`）か、字（`data`。`enter` なら Enter を足す）。
/// 字はそのまま送る（tanacode と同じく、長さの上限も制御文字の取り除きも無い。Ctrl 付きの字もここで届く）。貼り付けた文
/// （`paste`）は、Mac の貼り付けと同じに整える（`bracketed` は、プログラムが貼り付けの囲みを頼んでいるか）。
fn written(message: &Value, bracketed: bool) -> Result<Vec<u8>, Failure> {
    if let Some(key) = message["key"].as_str() {
        return phone_key_bytes(key)
            .or_else(|| terminal::key_bytes(key))
            .map(<[u8]>::to_vec)
            .ok_or(Failure::BadRequest);
    }
    let data = message["data"].as_str().ok_or(Failure::BadRequest)?;
    if message["paste"].as_bool().unwrap_or(false) {
        return Ok(crate::terminal_screen::paste_bytes(data, bracketed));
    }
    let mut bytes = data.as_bytes().to_vec();
    if message["enter"].as_bool().unwrap_or(false) {
        bytes.push(b'\r');
    }
    Ok(bytes)
}

/// タブの一覧と、開ける場所の名前。
fn list(terminals: &Terminals, places: &TerminalPlaces) -> Value {
    let tabs: Vec<Value> = terminals
        .tab_parts(&places.owner)
        .into_iter()
        .map(|tab| {
            json!({
                "id": tab.id,
                "title": tab.title,
                "tag": tab.tag,
                "exit_code": tab.exit_code,
            })
        })
        .collect();
    let places: Vec<Value> = places
        .places
        .iter()
        .map(|place| json!({ "label": place.label, "cwd": place.cwd }))
        .collect();
    // 補助キーは tanacode のスマホと同じ並び。名前の付いたキーの名前は、エージェントのツールと同じ表から
    let keys: Vec<Value> = PHONE_KEYS
        .iter()
        .map(|key| match key {
            PhoneKey::Named(id) => {
                let label = terminal::KEY_TABLE
                    .iter()
                    .find(|(known, _, _)| known == id)
                    .map_or(*id, |(_, label, _)| *label);
                json!({ "key": id, "label": label })
            }
            PhoneKey::Phone(id, label, _) => json!({ "key": id, "label": label }),
            PhoneKey::Text(text) => json!({ "data": text, "label": text }),
        })
        .collect();
    json!({ "tabs": tabs, "places": places, "keys": keys })
}

/// 見ているターミナルの、今の中身（色とカーソルの付いた行と、終わっていれば終わりのコード）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Screen {
    pub lines: Vec<terminal::StyledLine>,
    pub exit_code: Option<u32>,
    pub cols: u16,
}

/// 見ているターミナルの今の中身（持ち主が違う・閉じたなら `None`）。
pub(crate) fn screen(terminals: &Terminals, owner: &str, id: &str) -> Option<Screen> {
    terminals
        .with(id, |terminal| {
            (terminal.agent == owner).then(|| Screen {
                lines: terminal::tail_styled(&mut terminal.parser, BACK_LINES),
                exit_code: terminal.exit_code,
                cols: terminal::screen_size(terminal.parser.screen()).1,
            })
        })
        .flatten()
}

/// 前に送った行から今の行へ移る、いちばん少ない送り方: 前の行の先頭から `drop` 行を捨て、続く `keep` 行を残し、
/// 今の行の `keep` 行目から後ろを足す（出力が流れて上の行が消えても、残る行は送り直さない）。
pub(crate) fn update<T: PartialEq>(old: &[T], new: &[T]) -> (usize, usize) {
    let mut best = (old.len(), 0);
    for drop in 0..=old.len() {
        let keep = old[drop..]
            .iter()
            .zip(new)
            .take_while(|(old, new)| old == new)
            .count();
        // いちばん多く残せる位置（同じなら、捨てる行の少ない方）
        if keep > best.1 {
            best = (drop, keep);
        }
    }
    best
}

/// 見ているターミナルの中身の伝文（`old` は前に送った行。初めてなら空）。変わっていなければ `None`。
pub(crate) fn screen_message(id: &str, old: Option<&Screen>, new: &Screen) -> Option<String> {
    if old == Some(new) {
        return None;
    }
    let empty = Screen::default();
    let old = old.unwrap_or(&empty);
    let (drop, keep) = update(&old.lines, &new.lines);
    Some(
        json!({
            "type": "term_screen",
            "terminal": id,
            "drop": drop,
            "keep": keep,
            "lines": new.lines[keep..].iter().map(line_value).collect::<Vec<_>>(),
            "exit_code": new.exit_code,
            "cols": new.cols,
        })
        .to_string(),
    )
}

/// スマホへ送る 1 行（見た目の無い行は字だけで、送る量を増やさない）。送る形とキー（t f b bo d it u r c w x）は
/// `docs/architecture.md` の `src/remote_terminal.rs` の所が正本（スマホの画面 `assets/remote/app.js` の
/// `fillTermScreen` も同じ所を指す）。
fn line_value(line: &terminal::StyledLine) -> Value {
    let plain = |run: &terminal::Run| {
        !run.cursor
            && run.style == terminal::CellStyle::default()
            && run.fit == terminal::Fit::Plain
    };
    match line.runs.as_slice() {
        [] => json!(""),
        [run] if plain(run) => json!(run.text),
        runs => runs
            .iter()
            .map(|run| {
                if plain(run) {
                    return json!(run.text);
                }
                let mut value = serde_json::Map::new();
                value.insert("t".into(), json!(run.text));
                let style = &run.style;
                let hex =
                    |(red, green, blue): terminal::Rgb| format!("#{red:02x}{green:02x}{blue:02x}");
                if let Some(fg) = style.fg {
                    value.insert("f".into(), json!(hex(fg)));
                }
                if let Some(bg) = style.bg {
                    value.insert("b".into(), json!(hex(bg)));
                }
                for (key, on) in [
                    ("bo", style.bold),
                    ("d", style.dim),
                    ("it", style.italic),
                    ("u", style.underline),
                    ("r", style.inverse),
                    ("c", run.cursor),
                    ("w", run.fit == terminal::Fit::Full),
                ] {
                    if on {
                        value.insert(key.into(), json!(true));
                    }
                }
                if let terminal::Fit::Cells(cells) = run.fit {
                    value.insert("x".into(), json!(cells));
                }
                Value::Object(value)
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 見た目の無い字だけの行。
    fn lines(text: &str) -> Vec<terminal::StyledLine> {
        text.split(' ')
            .map(|text| terminal::StyledLine {
                runs: vec![terminal::Run {
                    text: text.to_owned(),
                    style: terminal::CellStyle::default(),
                    cursor: false,
                    fit: terminal::Fit::Plain,
                }],
            })
            .collect()
    }

    /// 前の行に `drop`・`keep`・足す行を当てると、今の行になる（スマホの画面と同じ当て方。行は送る形で比べる）。
    fn apply(old: &[terminal::StyledLine], message: &str) -> Vec<Value> {
        let message: Value = serde_json::from_str(message).unwrap();
        let drop = message["drop"].as_u64().unwrap() as usize;
        let keep = message["keep"].as_u64().unwrap() as usize;
        let mut out: Vec<Value> = old[drop..drop + keep].iter().map(line_value).collect();
        out.extend(message["lines"].as_array().unwrap().iter().cloned());
        out
    }

    #[test]
    fn 見た目の無い行は字だけで送り_ある行はひと続きの並びで送る() {
        let mut parser = terminal::new_parser(3, 30, 0);
        parser.process(b"plain\r\n\x1b[1;31merr\x1b[0m \x1b[7mrev\x1b[0m\r\n$ ");
        let styled = terminal::tail_styled(&mut parser, BACK_LINES);
        let sent: Vec<Value> = styled.iter().map(line_value).collect();
        assert_eq!(
            sent,
            [
                json!("plain"),
                json!([{ "t": "err", "f": "#eea098", "bo": true }, " ", { "t": "rev", "r": true }]),
                json!(["$ ", { "t": " ", "c": true }]),
            ]
        );
        assert_eq!(line_value(&terminal::StyledLine::default()), json!(""));
    }

    #[test]
    fn 幅がます目と合わない字には_そろえるための印を付けて送る() {
        let mut parser = terminal::new_parser(1, 30, 0);
        parser.process("a日本😀①\x1b[?25l".as_bytes());
        let styled = terminal::tail_styled(&mut parser, 0);
        assert_eq!(
            line_value(&styled[0]),
            json!([
                "a",
                { "t": "日本", "w": true },
                { "t": "😀", "x": 2 },
                { "t": "①", "x": 1 },
            ])
        );
    }

    #[test]
    fn 貼り付けは囲んで送り_打った字はそのまま送る() {
        let paste = json!({ "data": "a\nb\u{1b}[201~", "paste": true });
        assert_eq!(
            written(&paste, true).unwrap(),
            b"\x1b[200~a\rb[201~\x1b[201~"
        );
        assert_eq!(written(&paste, false).unwrap(), b"a\rb[201~");
        let typed = json!({ "data": "\u{1b}x", "enter": true });
        assert_eq!(written(&typed, true).unwrap(), b"\x1bx\r");
    }

    #[test]
    fn 流れた分だけ捨てて残りは送り直さず_書き換わったら送り直す() {
        // 下に足しただけ
        assert_eq!(update(&lines("a b c"), &lines("a b c d")), (0, 3));
        // 上が流れて下に足した
        assert_eq!(update(&lines("a b c"), &lines("b c d e")), (1, 2));
        // 最後の行（プロンプト）が書き換わった
        assert_eq!(update(&lines("a b $"), &lines("a b $ls")), (0, 2));
        // 全部書き換わった（全画面のアプリなど）
        assert_eq!(update(&lines("a b c"), &lines("x y z")), (3, 0));
        // どの形でも、当てると今の行になる
        for (old, new) in [
            ("a b c", "a b c d"),
            ("a b c", "b c d e"),
            ("a b $", "a b $ls"),
            ("a b c", "x y z"),
            ("a b c", "a"),
        ] {
            let (old, new) = (lines(old), lines(new));
            let screen = |lines: Vec<terminal::StyledLine>| Screen {
                lines,
                exit_code: None,
                cols: 80,
            };
            let message =
                screen_message("t", Some(&screen(old.clone())), &screen(new.clone())).unwrap();
            assert_eq!(
                apply(&old, &message),
                new.iter().map(line_value).collect::<Vec<_>>()
            );
        }
        // 変わっていなければ送らない
        let same = Screen::default();
        assert_eq!(screen_message("t", Some(&same), &same), None);
    }

    /// ターミナルの中身に、条件に合う行が出るまで待つ。
    #[track_caller]
    fn wait_for(terminals: &Terminals, id: &str, what: &str, found: impl Fn(&str) -> bool) {
        crate::test_wait::until(what, || {
            screen(terminals, "ch", id)
                .is_some_and(|screen| screen.lines.iter().any(|line| found(&line.text())))
        });
    }

    /// 画面の行（字だけ）。
    fn shown(terminals: &Terminals, id: &str) -> Vec<String> {
        screen(terminals, "ch", id)
            .map(|screen| {
                screen
                    .lines
                    .iter()
                    .map(terminal::StyledLine::text)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `after` 行より下に、シェルが入力を待つ印（プロンプト）だけの行が出るまで待ち、その印と画面の行の数を返す。
    #[track_caller]
    fn wait_prompt(terminals: &Terminals, id: &str, mark: &str, after: usize) -> (String, usize) {
        let mut found = (String::new(), 0);
        crate::test_wait::until("プロンプト", || {
            let lines = shown(terminals, id);
            let last = lines.last().map(|line| line.trim().to_owned());
            found = (last.unwrap_or_default(), lines.len());
            lines.len() > after && !found.0.is_empty() && (mark.is_empty() || found.0 == mark)
        });
        found
    }

    fn places(dir: &std::path::Path) -> TerminalPlaces {
        TerminalPlaces {
            owner: "ch".into(),
            places: vec![Place {
                tag: None,
                label: "チャンネル".into(),
                cwd: dir.to_path_buf(),
            }],
        }
    }

    #[test]
    fn 開いて一覧に出し_打った字が画面に出て_閉じられる_持ち主の違うものは触らない() {
        let dir = tempfile::tempdir().unwrap();
        let terminals = Terminals::default();
        let places = places(dir.path());
        let ask = |kind: &str, message: Value| {
            run(
                &terminals,
                Some(&places),
                TermKind::from_id(kind).unwrap(),
                &message,
            )
        };
        assert_eq!(
            run(&terminals, None, TermKind::List, &json!({})),
            Err(Failure::NoWorkspace)
        );
        let cwd = dir.path().to_str().unwrap();
        let opened = ask("term_open", json!({ "place": 0, "cwd": cwd })).unwrap();
        let id = opened["id"].as_str().unwrap().to_owned();
        let list = ask("term_list", json!({})).unwrap();
        assert_eq!(list["tabs"][0]["id"], id);
        assert_eq!(
            list["places"],
            json!([{ "label": "チャンネル", "cwd": cwd }])
        );
        // 補助キーは tanacode のスマホと同じ並び（Esc・Tab・←↑↓→・| ~ / -・^C）
        let labels: Vec<&str> = list["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| key["label"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            [
                "Esc", "Tab", "←", "↑", "↓", "→", "|", "~", "/", "-", "Ctrl+C"
            ]
        );
        assert_eq!(list["keys"][6], json!({ "data": "|", "label": "|" }));
        // 番号が一覧の外・フォルダが一覧と違う（スマホの一覧が古い）なら断る
        assert_eq!(
            ask("term_open", json!({ "place": 5, "cwd": cwd })),
            Err(Failure::NotFound)
        );
        assert_eq!(
            ask("term_open", json!({ "place": 0, "cwd": "/elsewhere" })),
            Err(Failure::NotFound)
        );
        assert_eq!(
            ask("term_open", json!({ "place": 0 })),
            Err(Failure::BadRequest)
        );
        // シェルが入力を待つ印（プロンプト）を出してから打つ。先に打つと、印が出力の行の頭に付いて `# remote-42` になる
        let (mark, _) = wait_prompt(&terminals, &id, "", 0);
        ask(
            "term_write",
            json!({ "terminal": id, "data": "echo remote-$((40+2))", "enter": true }),
        )
        .unwrap();
        wait_for(&terminals, &id, "打った字の出力", |line| {
            line.trim() == "remote-42"
        });
        // スマホからの字は長さの上限も制御文字の取り除きも無い（tanacode と同じ）。Ctrl+U（行を消す）がそのまま届く
        let long = "x".repeat(terminal::TYPE_MAX_CHARS + 10);
        ask("term_write", json!({ "terminal": id, "data": long })).unwrap();
        ask(
            "term_write",
            json!({ "terminal": id, "data": "\u{15}echo cleared", "enter": true }),
        )
        .unwrap();
        wait_for(&terminals, &id, "行を消したあとの出力", |line| {
            line.trim() == "cleared"
        });
        let (_, rows) = wait_prompt(&terminals, &id, &mark, 0);
        // 補助キー（エージェントのツールと同じ表のバイト）と、知らないキー
        ask("term_write", json!({ "terminal": id, "key": "ctrl-c" })).unwrap();
        // 止める知らせを受けたシェルは、そのとき届いていた字を捨てる。次の印が出てから打つ
        wait_prompt(&terminals, &id, &mark, rows);
        ask("term_write", json!({ "terminal": id, "key": "left" })).unwrap();
        assert_eq!(
            ask("term_write", json!({ "terminal": id, "key": "f13" })),
            Err(Failure::BadRequest)
        );
        // 入力を読まないプログラムの前で書けていない量が上限を超えると、スマホからの書き込みは busy で断る
        // （前の ← は、行を編集しない sh では字として行に残るので、行を消してから打つ）
        ask(
            "term_write",
            json!({ "terminal": id, "data": "\u{15}exec sh -c 'echo READY$((1+1)); exec sleep 60'", "enter": true }),
        )
        .unwrap();
        wait_for(
            &terminals,
            &id,
            "入力を読まないプログラム",
            |line| line.trim() == "READY2",
        );
        let big = "y".repeat(terminal::MAX_PENDING_INPUT / 4 * 3);
        ask("term_write", json!({ "terminal": id, "data": big })).unwrap();
        assert_eq!(
            ask("term_write", json!({ "terminal": id, "data": big })),
            Err(Failure::Busy)
        );
        // 持ち主の違うターミナルは見ない・打たない・閉じない
        let other = terminals.open("other", dir.path(), 24, 80).unwrap();
        assert_eq!(screen(&terminals, "ch", &other), None);
        assert_eq!(
            ask("term_write", json!({ "terminal": other, "data": "x" })),
            Err(Failure::NotFound)
        );
        assert_eq!(
            ask("term_close", json!({ "terminal": other })),
            Err(Failure::NotFound)
        );
        ask("term_close", json!({ "terminal": id })).unwrap();
        assert_eq!(ask("term_list", json!({})).unwrap()["tabs"], json!([]));
        assert_eq!(screen(&terminals, "ch", &id), None);
        terminals.close(&other);
    }

    #[test]
    fn 画面の上へ流れた行は終わりの_300_行だけを読む() {
        let mut parser = terminal::new_parser(5, 20, 1_000);
        for index in 0..600 {
            parser.process(format!("line{index}\r\n").as_bytes());
        }
        let tail = terminal::tail_lines(&mut parser, BACK_LINES);
        // 画面の 5 行（最後は空の行で、除く）と、その上の 300 行
        assert_eq!(tail.len(), BACK_LINES + 4);
        assert_eq!(tail.last().unwrap(), "line599");
        assert_eq!(tail[0], format!("line{}", 600 - 4 - BACK_LINES));
        // 人が上へ送って読んでいる位置は変えない
        parser.screen_mut().set_scrollback(7);
        terminal::tail_lines(&mut parser, BACK_LINES);
        assert_eq!(parser.screen().scrollback(), 7);
    }
}
