//! コードへのレビューコメント（tanacode の renderer/review の移植）。
//!
//! エディタの行番号を押して、行や範囲に「直してほしいこと・気になること」を付けておき、
//! 次にエージェントへ送る指示に、引用したコードと一緒に添えます。送ったら空にします。

/// 引用するコードの行の上限。
const MAX_QUOTE_LINES: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReviewComment {
    /// ワークスペースからの相対パス（`/` 区切り）。
    pub path: String,
    /// 行（1 から、両端を含む）。
    pub start: usize,
    pub end: usize,
    pub quote: String,
    pub text: String,
}

impl ReviewComment {
    /// `path:12` か `path:12-14`。
    pub(crate) fn place(&self) -> String {
        if self.start == self.end {
            format!("{}:{}", self.path, self.start)
        } else {
            format!("{}:{}-{}", self.path, self.start, self.end)
        }
    }

    /// 送る本文のうち、引用したコードの分（人が書いた文ではない）。
    pub(crate) fn part(&self) -> crate::judge::TextPart {
        crate::judge::TextPart::Quote(self.quoted())
    }

    fn quoted(&self) -> String {
        format!("```\n{}\n```\n", self.quote)
    }
}

/// 文の、`start` 行目から `end` 行目まで（多ければ先頭の 12 行と、省いた印）。
pub(crate) fn quote(text: &str, start: usize, end: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .skip(start.saturating_sub(1))
        .take(end + 1 - start.min(end + 1))
        .collect();
    let mut quoted = lines
        .iter()
        .take(MAX_QUOTE_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > MAX_QUOTE_LINES {
        quoted.push_str("\n…");
    }
    quoted
}

/// 送る本文に付ける、コメントの一覧。`template` の `{comments}` に入れます。
pub(crate) fn format(comments: &[ReviewComment], template: &str) -> String {
    let blocks = comments
        .iter()
        .enumerate()
        .map(|(index, comment)| {
            format!(
                "[{}] {}\n{}{}",
                index + 1,
                comment.place(),
                comment.quoted(),
                comment.text.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    template.replace("{comments}", &blocks)
}

/// 入力した文にコメントを添えた、送る本文。
pub(crate) fn compose(input: &str, comments: &[ReviewComment], template: &str) -> String {
    if comments.is_empty() {
        return input.trim().to_owned();
    }
    [input.trim().to_owned(), format(comments, template)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// ディスクの今の中身（文字として読めるときだけ）。
pub(crate) fn read_text(path: &std::path::Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 範囲を引用して_指示に添える() {
        let text = (1..=20)
            .map(|n| format!("l{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(quote(&text, 2, 3), "l2\nl3");
        assert!(quote(&text, 1, 20).ends_with("l12\n…"));
        let comment = ReviewComment {
            path: "src/a.rs".to_owned(),
            start: 2,
            end: 3,
            quote: quote(&text, 2, 3),
            text: "名前を直して".to_owned(),
        };
        assert_eq!(comment.place(), "src/a.rs:2-3");
        let body = compose(
            "お願い",
            std::slice::from_ref(&comment),
            "見て:\n\n{comments}",
        );
        assert_eq!(
            body,
            "お願い\n\n見て:\n\n[1] src/a.rs:2-3\n```\nl2\nl3\n```\n名前を直して"
        );
        assert_eq!(compose(" だけ ", &[], "{comments}"), "だけ");
        assert!(compose("", &[comment], "{comments}").starts_with("[1]"));
    }
}
