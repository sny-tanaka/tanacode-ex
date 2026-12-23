//! 見えない制御文字を除く決まり（tanacode の `shared/paste.ts` の `stripControlChars` と同じ）。
//!
//! ESC が残ると貼り付けの囲みを途中で終わらせたりキーとして届いたりし、^U・^H や双方向の制御文字（U+202E など）は、
//! 見えている字と実際に送る字をずらせます。チャットの入力欄に入れる文・シェルで実行するコマンド・画面に出す名前で使います。

/// 双方向の制御文字（字の並ぶ向きを変え、見えている字と中身をずらせるもの）。
pub(crate) fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// それだけでは何も見えない字（制御文字・双方向の制御文字・幅の無い空白とつなぐ字・異体字の選び・字の埋め草・タグ）。
/// 絵文字をつなぐなど、ほかの字と一緒なら意味があるので `strip` では除かず、「見える字があるか」を見るのに使います。
pub(crate) fn is_invisible(ch: char) -> bool {
    ch.is_control()
        || is_bidi_control(ch)
        || matches!(
            ch,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200d}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

/// 文から見えない制御文字を除きます。改行とタブだけを残し、CR（`\r\n`・`\r`）は改行にそろえます。
pub(crate) fn strip(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&ch| (!ch.is_control() || matches!(ch, '\n' | '\t')) && !is_bidi_control(ch))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 改行とタブだけを残し_cr_は改行にそろえ_双方向の制御文字も除く() {
        assert_eq!(
            strip("a\x1b[31mb\x07\tc\r\nd\re\u{202e}f\u{2066}g\u{061c}h\u{85}i"),
            "a[31mb\tc\nd\nefghi"
        );
        assert!(is_bidi_control('\u{200f}'));
        assert!(!is_bidi_control('あ'));
        assert!(is_invisible('\u{200d}') && is_invisible('\u{1b}') && is_invisible('\u{202e}'));
        assert!(!is_invisible('あ') && !is_invisible('👍') && !is_invisible('🇯'));
    }
}
