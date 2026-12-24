//! キー・貼り付け・マウスの出来事を、ターミナルに送るバイトに直します。送る形は tanacode のターミナル（xterm.js）と同じです。

use eframe::egui::{self, Key, Modifiers};
use vt100::{MouseProtocolEncoding, MouseProtocolMode};

/// 動いているプログラムが頼んでいる、入力の受け取り方。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct InputMode {
    /// 矢印などを別の形（`ESC O A`）で受け取るか。
    pub application_cursor: bool,
    /// 貼り付けを囲んで受け取るか。
    pub bracketed: bool,
    /// vim や less などの、別の画面を出しているか。
    pub alternate: bool,
    pub mouse: MouseProtocolMode,
    pub encoding: MouseProtocolEncoding,
}

impl InputMode {
    pub(crate) fn of(screen: &vt100::Screen) -> Self {
        Self {
            application_cursor: screen.application_cursor(),
            bracketed: screen.bracketed_paste(),
            alternate: screen.alternate_screen(),
            mouse: screen.mouse_protocol_mode(),
            encoding: screen.mouse_protocol_encoding(),
        }
    }

    /// マウスの操作をプログラムに送るか。Shift か Option を押していれば文字の選択に、⌘ を押していればリンクに使う。
    pub(crate) fn takes_mouse(&self, modifiers: Modifiers) -> bool {
        self.mouse != MouseProtocolMode::None
            && !modifiers.shift
            && !modifiers.alt
            && !modifiers.mac_cmd
    }
}

/// 画面の出来事を、ターミナルに送るバイトに直します。
pub(crate) fn input_bytes(event: &egui::Event, mode: InputMode, bytes: &mut Vec<u8>) {
    match event {
        // 変換して確定した文も、打った字と同じく送る
        egui::Event::Text(text) | egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
            bytes.extend_from_slice(text.as_bytes());
        }
        egui::Event::Paste(text) => {
            bytes.extend(crate::terminal_screen::paste_bytes(text, mode.bracketed));
        }
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => bytes.extend(key_bytes(*key, *modifiers, mode.application_cursor)),
        _ => {}
    }
}

/// 押したキーのバイト（字を打つキーは空。字は `Event::Text` で届く）。
fn key_bytes(key: Key, modifiers: Modifiers, application_cursor: bool) -> Vec<u8> {
    let Modifiers {
        alt, ctrl, shift, ..
    } = modifiers;
    // 押している修飾キーの番号（1 なら無し）
    let held = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let escaped = |byte: u8| if alt { vec![0x1b, byte] } else { vec![byte] };
    // 矢印・Home・End・F1〜F4 は、修飾キーがあれば `ESC [ 1 ; 番号 字`、無ければ `ESC [ 字` か `ESC O 字`
    let letter = |last: char, plain: char| {
        if held > 1 {
            format!("\x1b[1;{held}{last}").into_bytes()
        } else {
            format!("\x1b{plain}{last}").into_bytes()
        }
    };
    let cursor = |last: char| letter(last, if application_cursor { 'O' } else { '[' });
    let number = |code: u8| {
        if held > 1 {
            format!("\x1b[{code};{held}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    match key {
        Key::Enter => return escaped(b'\r'),
        Key::Backspace => return escaped(if ctrl { 0x08 } else { 0x7f }),
        Key::Tab if shift => return b"\x1b[Z".to_vec(),
        Key::Tab => return vec![b'\t'],
        Key::Escape => return escaped(0x1b),
        // ⌘ を押したほかのキーは、アプリの操作なので送らない
        _ if modifiers.mac_cmd => return Vec::new(),
        _ => {}
    }
    match key {
        // Option+← と Option+→ は、macOS のシェルで 1 語ずつ動くキー
        Key::ArrowLeft if held == 3 => b"\x1bb".to_vec(),
        Key::ArrowRight if held == 3 => b"\x1bf".to_vec(),
        Key::ArrowUp => cursor('A'),
        Key::ArrowDown => cursor('B'),
        Key::ArrowRight => cursor('C'),
        Key::ArrowLeft => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => number(2),
        Key::Delete => number(3),
        Key::PageUp => number(5),
        Key::PageDown => number(6),
        Key::F1 => letter('P', 'O'),
        Key::F2 => letter('Q', 'O'),
        Key::F3 => letter('R', 'O'),
        Key::F4 => letter('S', 'O'),
        Key::F5 => number(15),
        Key::F6 => number(17),
        Key::F7 => number(18),
        Key::F8 => number(19),
        Key::F9 => number(20),
        Key::F10 => number(21),
        Key::F11 => number(23),
        Key::F12 => number(24),
        _ if ctrl && !alt => control(key).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Ctrl と一緒に押したキーの制御コード（Ctrl+C は 0x03）。
fn control(key: Key) -> Option<u8> {
    Some(match key {
        Key::Space | Key::Num2 => 0x00,
        Key::OpenBracket | Key::OpenCurlyBracket | Key::Num3 => 0x1b,
        Key::Backslash | Key::Pipe | Key::Num4 => 0x1c,
        Key::CloseBracket | Key::CloseCurlyBracket | Key::Num5 => 0x1d,
        Key::Num6 => 0x1e,
        Key::Slash | Key::Questionmark | Key::Minus | Key::Num7 => 0x1f,
        Key::Num8 => 0x7f,
        _ => match key.name().as_bytes() {
            [letter] if letter.is_ascii_alphabetic() => letter.to_ascii_lowercase() & 0x1f,
            _ => return None,
        },
    })
}

/// マウスの操作の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mouse {
    Press(u8),
    Release(u8),
    /// 動かした（押しているボタンがあれば、その番号）。
    Move(Option<u8>),
    /// ホイールの 1 行分（上なら `true`）。
    Wheel(bool),
}

/// ボタンの番号（左 0・中 1・右 2）。
pub(crate) fn button(button: egui::PointerButton) -> Option<u8> {
    match button {
        egui::PointerButton::Primary => Some(0),
        egui::PointerButton::Middle => Some(1),
        egui::PointerButton::Secondary => Some(2),
        _ => None,
    }
}

/// マウスの操作を、プログラムが頼んだ形のバイトにします（頼まれていない操作は空）。`cell` は、ます目の行と桁（0 から）。
pub(crate) fn mouse_bytes(mode: InputMode, mouse: Mouse, cell: (u16, u16), ctrl: bool) -> Vec<u8> {
    use MouseProtocolMode as Mode;
    let wanted = match mouse {
        Mouse::Press(_) => mode.mouse != Mode::None,
        Mouse::Release(_) | Mouse::Wheel(_) => !matches!(mode.mouse, Mode::None | Mode::Press),
        Mouse::Move(Some(_)) => matches!(mode.mouse, Mode::ButtonMotion | Mode::AnyMotion),
        Mouse::Move(None) => mode.mouse == Mode::AnyMotion,
    };
    if !wanted {
        return Vec::new();
    }
    let sgr = mode.encoding == MouseProtocolEncoding::Sgr;
    let mut code = match mouse {
        Mouse::Press(button) => button,
        // SGR のほかは、どのボタンを離したかを伝えられない
        Mouse::Release(button) => {
            if sgr {
                button
            } else {
                3
            }
        }
        Mouse::Move(button) => 32 + button.unwrap_or(3),
        Mouse::Wheel(up) => 64 + u8::from(!up),
    };
    if ctrl && mode.mouse != Mode::Press {
        code += 16;
    }
    let (row, col) = (u32::from(cell.0) + 1, u32::from(cell.1) + 1);
    if sgr {
        let last = if matches!(mouse, Mouse::Release(_)) {
            'm'
        } else {
            'M'
        };
        return format!("\x1b[<{code};{col};{row}{last}").into_bytes();
    }
    // 古い形は、32 を足した 1 字ずつ。位置が表せる大きさを超えたら送らない
    let mut bytes = vec![0x1b, b'[', b'M', code + 32];
    for place in [col + 32, row + 32] {
        if mode.encoding == MouseProtocolEncoding::Utf8 {
            let Some(ch) = char::from_u32(place).filter(|_| place < 2048) else {
                return Vec::new();
            };
            bytes.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            let Ok(byte) = u8::try_from(place) else {
                return Vec::new();
            };
            bytes.push(byte);
        }
    }
    bytes
}

/// ホイールで `lines` 行（上なら正）動かしたときに、プログラムに送るバイト。マウスを頼んでいればホイールの操作、
/// vim や less などの別の画面なら矢印キー。流れた行を読むときは `None`。
pub(crate) fn wheel_bytes(
    mode: InputMode,
    lines: isize,
    cell: (u16, u16),
    modifiers: Modifiers,
) -> Option<Vec<u8>> {
    let one = if mode.takes_mouse(modifiers) && mode.mouse != MouseProtocolMode::Press {
        mouse_bytes(mode, Mouse::Wheel(lines > 0), cell, modifiers.ctrl)
    } else if mode.alternate {
        let key = if lines > 0 {
            Key::ArrowUp
        } else {
            Key::ArrowDown
        };
        key_bytes(key, Modifiers::NONE, mode.application_cursor)
    } else {
        return None;
    };
    Some(one.repeat(lines.unsigned_abs().min(200)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: Modifiers = Modifiers::CTRL;
    const ALT: Modifiers = Modifiers::ALT;
    const SHIFT: Modifiers = Modifiers::SHIFT;

    #[test]
    fn 打った字と確定した文と貼り付けを送る() {
        let mode = InputMode {
            bracketed: true,
            ..Default::default()
        };
        let sent = |event: egui::Event| {
            let mut bytes = Vec::new();
            input_bytes(&event, mode, &mut bytes);
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(sent(egui::Event::Text("ls".into())), "ls");
        assert_eq!(
            sent(egui::Event::Ime(egui::ImeEvent::Commit("日本語".into()))),
            "日本語"
        );
        // 変換している途中の字は送らない
        let preedit = egui::ImeEvent::Preedit {
            text: "にほんご".into(),
            active_range_chars: None,
        };
        assert_eq!(sent(egui::Event::Ime(preedit)), "");
        // 囲みの終わりを混ぜた文を貼っても、囲みから抜けない
        assert_eq!(
            sent(egui::Event::Paste("a\nb\x1b[201~\nrm".into())),
            "\x1b[200~a\rb[201~\rrm\x1b[201~"
        );
    }

    #[test]
    fn 特別なキーは_xterm_と同じ形で送る() {
        let sent = |key, modifiers| String::from_utf8(key_bytes(key, modifiers, false)).unwrap();
        let none = Modifiers::NONE;
        for (key, modifiers, bytes) in [
            (Key::Enter, none, "\r"),
            (Key::Enter, ALT, "\x1b\r"),
            (Key::Backspace, none, "\x7f"),
            (Key::Backspace, ALT, "\x1b\x7f"),
            (Key::Backspace, CTRL, "\x08"),
            (Key::Tab, SHIFT, "\x1b[Z"),
            (Key::ArrowUp, none, "\x1b[A"),
            (Key::ArrowUp, SHIFT, "\x1b[1;2A"),
            (Key::ArrowLeft, ALT, "\x1bb"),
            (Key::ArrowRight, ALT, "\x1bf"),
            (Key::ArrowRight, CTRL, "\x1b[1;5C"),
            (Key::ArrowLeft, CTRL | SHIFT, "\x1b[1;6D"),
            (Key::Home, none, "\x1b[H"),
            (Key::End, SHIFT, "\x1b[1;2F"),
            (Key::Delete, none, "\x1b[3~"),
            (Key::Delete, CTRL, "\x1b[3;5~"),
            (Key::PageUp, none, "\x1b[5~"),
            (Key::F1, none, "\x1bOP"),
            (Key::F4, SHIFT, "\x1b[1;2S"),
            (Key::F5, none, "\x1b[15~"),
            (Key::F12, CTRL, "\x1b[24;5~"),
            (Key::C, CTRL, "\x03"),
            (Key::Space, CTRL, "\0"),
            (Key::OpenBracket, CTRL, "\x1b"),
            (Key::Backslash, CTRL, "\x1c"),
            (Key::CloseBracket, CTRL, "\x1d"),
            (Key::Slash, CTRL, "\x1f"),
            (Key::Minus, CTRL | SHIFT, "\x1f"),
            // 字のキーは、字の出来事で送る
            (Key::A, none, ""),
            (Key::A, ALT, ""),
        ] {
            assert_eq!(sent(key, modifiers), bytes, "{key:?} {modifiers:?}");
        }
        // 別の形で受け取るプログラムには、修飾キーが無いときだけ `ESC O`
        let app = |key, modifiers| String::from_utf8(key_bytes(key, modifiers, true)).unwrap();
        assert_eq!(app(Key::ArrowUp, none), "\x1bOA");
        assert_eq!(app(Key::Home, none), "\x1bOH");
        assert_eq!(app(Key::ArrowUp, CTRL), "\x1b[1;5A");
        // ⌘ と一緒の矢印は、アプリの操作なので送らない
        assert_eq!(sent(Key::ArrowLeft, Modifiers::MAC_CMD), "");
    }

    #[test]
    fn マウスは_プログラムが頼んだ操作だけを_頼まれた形で送る() {
        let mode = |mouse, encoding| InputMode {
            mouse,
            encoding,
            ..Default::default()
        };
        let sent = |mode, mouse, cell| mouse_bytes(mode, mouse, cell, false);
        use MouseProtocolEncoding as Encoding;
        use MouseProtocolMode as Mode;
        let sgr = mode(Mode::ButtonMotion, Encoding::Sgr);
        assert_eq!(sent(sgr, Mouse::Press(0), (4, 9)), b"\x1b[<0;10;5M");
        assert_eq!(sent(sgr, Mouse::Release(0), (4, 9)), b"\x1b[<0;10;5m");
        assert_eq!(sent(sgr, Mouse::Move(Some(0)), (4, 9)), b"\x1b[<32;10;5M");
        assert_eq!(sent(sgr, Mouse::Move(None), (4, 9)), b"");
        assert_eq!(sent(sgr, Mouse::Wheel(true), (0, 0)), b"\x1b[<64;1;1M");
        assert_eq!(
            mouse_bytes(sgr, Mouse::Press(2), (0, 0), true),
            b"\x1b[<18;1;1M"
        );
        let any = mode(Mode::AnyMotion, Encoding::Sgr);
        assert_eq!(sent(any, Mouse::Move(None), (0, 0)), b"\x1b[<35;1;1M");
        // 古い形。離したボタンは伝わらず、広すぎる位置は送らない
        let old = mode(Mode::PressRelease, Encoding::Default);
        assert_eq!(sent(old, Mouse::Press(0), (0, 0)), b"\x1b[M !!");
        assert_eq!(sent(old, Mouse::Release(0), (0, 0)), b"\x1b[M#!!");
        assert_eq!(sent(old, Mouse::Press(0), (0, 300)), b"");
        let wide = mode(Mode::PressRelease, Encoding::Utf8);
        assert_eq!(
            sent(wide, Mouse::Press(0), (0, 300)),
            "\x1b[M \u{14d}!".as_bytes()
        );
        // 押した操作だけを頼む古い形
        let press = mode(Mode::Press, Encoding::Default);
        assert_eq!(sent(press, Mouse::Release(0), (0, 0)), b"");
        assert!(sent(InputMode::default(), Mouse::Press(0), (0, 0)).is_empty());
        // Shift・Option・⌘ は、選択とリンクに使う
        assert!(sgr.takes_mouse(CTRL) && !sgr.takes_mouse(SHIFT) && !sgr.takes_mouse(ALT));
        assert!(!sgr.takes_mouse(Modifiers::MAC_CMD));
    }

    #[test]
    fn ホイールは_別の画面では矢印を_マウスを頼むプログラムにはホイールを送る() {
        let sent = |mode, lines| wheel_bytes(mode, lines, (0, 0), Modifiers::NONE);
        assert_eq!(sent(InputMode::default(), 2), None);
        let less = InputMode {
            alternate: true,
            application_cursor: true,
            ..Default::default()
        };
        assert_eq!(sent(less, 2).unwrap(), b"\x1bOA\x1bOA");
        assert_eq!(sent(less, -1).unwrap(), b"\x1bOB");
        let htop = InputMode {
            mouse: MouseProtocolMode::PressRelease,
            encoding: MouseProtocolEncoding::Sgr,
            ..less
        };
        assert_eq!(sent(htop, -1).unwrap(), b"\x1b[<65;1;1M");
    }
}
