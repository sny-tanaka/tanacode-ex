//! スレッドの名前。人かエージェントがスレッドに付けた名前を、スレッドの根の投稿の ID で引けるように持ちます。
//! 人が付けた名前は、エージェントには変更も削除もできません（`Core::agent_name_thread`）。
//!
//! 名前はデータベースの `thread_names` に 1 スレッド 1 行で置き、起動し直しても残します（チャンネルを消すと一緒に
//! 消える）。起動したときに全部を手元に読むので、根の投稿が読み込んだ範囲（窓）より前でも、投稿を読まずに出せます。
//! 名前の無いスレッドを何と呼ぶか（根の投稿の書き出し）は画面が決めます（`Core::thread_label`）。

use std::collections::BTreeMap;
use unicode_segmentation::UnicodeSegmentation;

/// 名前の長さの上限（字）。見出しや行の 1 行に収まる長さにする。
const MAX_CHARS: usize = 80;

/// 名前を付けたスレッド 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThreadName {
    /// スレッドのあるチャンネルの ID。
    pub channel: String,
    /// スレッドの根の投稿の ID。
    pub root: String,
    pub name: String,
    /// エージェントが付けた名前なら真、人が付けた名前なら偽。
    pub by_agent: bool,
}

/// 付けた名前の一覧（根の投稿の ID で引く）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ThreadNames {
    items: BTreeMap<String, ThreadName>,
}

impl ThreadNames {
    /// 保存から読んだ物で始めます。
    pub(crate) fn with(items: Vec<ThreadName>) -> Self {
        Self {
            items: items
                .into_iter()
                .map(|item| (item.root.clone(), item))
                .collect(),
        }
    }

    /// スレッド（根の ID）の名前。付いていなければ `None`。
    pub(crate) fn get(&self, root: &str) -> Option<&str> {
        self.items.get(root).map(|item| item.name.as_str())
    }

    /// スレッド（根の ID）に、人が付けた名前があるか。
    pub(crate) fn named_by_user(&self, root: &str) -> bool {
        self.items.get(root).is_some_and(|item| !item.by_agent)
    }

    /// チャンネルの中の、名前の付いたスレッド（名前の順）。
    pub(crate) fn in_channel(&self, channel: &str) -> Vec<&ThreadName> {
        let mut items: Vec<&ThreadName> = self
            .items
            .values()
            .filter(|item| item.channel == channel)
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name).then(a.root.cmp(&b.root)));
        items
    }

    /// 名前を付けます（`None` なら消す）。名前か、付けたのが人かエージェントか（`by_agent`）が変わったら真。
    pub(crate) fn set(
        &mut self,
        channel: &str,
        root: &str,
        name: Option<String>,
        by_agent: bool,
    ) -> bool {
        let same = match (self.items.get(root), &name) {
            (Some(item), Some(name)) => item.name == *name && item.by_agent == by_agent,
            (None, None) => true,
            _ => false,
        };
        if same {
            return false;
        }
        match name {
            Some(name) => {
                self.items.insert(
                    root.to_owned(),
                    ThreadName {
                        channel: channel.to_owned(),
                        root: root.to_owned(),
                        name,
                        by_agent,
                    },
                );
            }
            None => {
                self.items.remove(root);
            }
        }
        true
    }

    /// チャンネル（ID）を本当に消したので、その中のスレッドの名前を忘れます（保存した行はチャンネルと一緒に消える）。
    pub(crate) fn forget_channel(&mut self, channel: &str) {
        self.items.retain(|_, item| item.channel != channel);
    }
}

/// 打った文を名前にします。見えない制御文字と、字の向きを変える字を除き（`control_chars`。絵文字をつなぐ字は残す）、
/// 改行と続く空白は 1 つの空白にし、長ければ見た目の 1 字（書記素）の境で切ります（絵文字や濁点を途中で分けない）。
/// 見える字が 1 つも無ければ `None`（名前を消す）。
pub(crate) fn normalize(input: &str) -> Option<String> {
    let flat = crate::control_chars::strip(input)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut end = 0;
    let mut count = 0;
    for part in flat.graphemes(true) {
        count += part.chars().count();
        if count > MAX_CHARS {
            break;
        }
        end += part.len();
    }
    let name = flat[..end].trim_end();
    name.chars()
        .any(|c| !c.is_whitespace() && !crate::control_chars::is_invisible(c))
        .then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 名前は付け替えと消しができ_変わったときだけ真() {
        let mut names = ThreadNames::default();
        assert!(names.set("c1", "p1", Some("税率".to_owned()), false));
        assert!(!names.set("c1", "p1", Some("税率".to_owned()), false));
        assert!(names.set("c1", "p1", Some("税率の設定".to_owned()), false));
        assert_eq!(names.get("p1"), Some("税率の設定"));
        assert!(names.set("c1", "p1", None, false));
        assert!(!names.set("c1", "p1", None, false));
        assert_eq!(names.get("p1"), None);
    }

    #[test]
    fn 付けたのが人かエージェントかを覚え_同じ名前でも付けた側が変われば真() {
        let mut names = ThreadNames::default();
        assert!(!names.named_by_user("p1"));
        assert!(names.set("c1", "p1", Some("税率".to_owned()), true));
        assert!(!names.named_by_user("p1"));
        assert!(!names.set("c1", "p1", Some("税率".to_owned()), true));
        assert!(names.set("c1", "p1", Some("税率".to_owned()), false));
        assert!(names.named_by_user("p1"));
        assert!(names.set("c1", "p1", None, false));
        assert!(!names.named_by_user("p1"));
    }

    #[test]
    fn チャンネルごとに名前の順で並べ_消したチャンネルの物は忘れる() {
        let mut names = ThreadNames::default();
        names.set("c1", "p1", Some("い".to_owned()), false);
        names.set("c1", "p2", Some("あ".to_owned()), false);
        names.set("c2", "p3", Some("う".to_owned()), false);
        let roots: Vec<&str> = names
            .in_channel("c1")
            .iter()
            .map(|item| item.root.as_str())
            .collect();
        assert_eq!(roots, ["p2", "p1"]);
        names.forget_channel("c1");
        assert!(names.in_channel("c1").is_empty());
        assert_eq!(names.get("p3"), Some("う"));
    }

    #[test]
    fn 打った文は_1_行にして上限で切り_空なら名前なし() {
        assert_eq!(
            normalize("  税率\n の  設定 ").as_deref(),
            Some("税率 の 設定")
        );
        assert_eq!(normalize(" \n "), None);
        // 制御文字と、字の向きを変える字は落とす。絵文字をつなぐ字（ZWJ）は残す
        assert_eq!(
            normalize("a\u{1b}b\u{202e}c\u{2066}d\u{2069}\u{7f}").as_deref(),
            Some("abcd")
        );
        assert_eq!(normalize("\u{1b}\u{202e} \u{2067}"), None);
        let family = "👨\u{200d}👩\u{200d}👧 家族";
        assert_eq!(normalize(family).as_deref(), Some(family));
        let long = "あ".repeat(MAX_CHARS + 5);
        assert_eq!(normalize(&long).unwrap().chars().count(), MAX_CHARS);
    }

    #[test]
    fn 見える字が無ければ名前なし() {
        for blank in [
            "\u{200b}",
            "\u{200d}",
            "\u{200b} \u{200d}\u{2060}\u{feff}",
            "\u{fe0f}",
            "\u{3164}",
        ] {
            assert_eq!(normalize(blank), None, "{blank:?}");
        }
        assert_eq!(normalize("\u{200b}a").as_deref(), Some("\u{200b}a"));
    }

    #[test]
    fn 長い名前は見た目の_1_字の途中で切らない() {
        // 肌の色・国旗・分かれた濁点・つないだ絵文字は、どれも 2 字以上で見た目の 1 字
        for part in ["👍\u{1f3fd}", "🇯🇵", "か\u{3099}", "👨\u{200d}👩\u{200d}👧"] {
            let size = part.chars().count();
            let fits = "あ".repeat(MAX_CHARS - size);
            assert_eq!(
                normalize(&format!("{fits}{part}い")),
                Some(format!("{fits}{part}")),
                "{part}"
            );
            // 1 字でも入りきらなければ、まとまりごと落とす
            let over = "あ".repeat(MAX_CHARS - size + 1);
            assert_eq!(normalize(&format!("{over}{part}")), Some(over), "{part}");
        }
    }
}
