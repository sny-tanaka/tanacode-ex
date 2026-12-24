//! tanacode-ex が自分で出すツールのうち、設定で群ごとに入り・切りできるもの（tanacode の「MCP の設定」の
//! サーバーごとの入り・切りにあたる）。
//!
//! tanacode は内蔵ブラウザ・ターミナル・ウォークスルーなどを別々の MCP サーバーにしていましたが、tanacode-ex は
//! 1 つの `tanacode` サーバー（と API の tools）にまとめて出すので、その中の群を切ります。切った群は、ツールの定義も
//! システムプロンプトの説明も渡しません（エージェントには、はじめから無いものとして見えます）。
//! チャンネル・ほかのエージェント・メモ（最適化圧縮が使う）は、このアプリの土台なので切れません。
//!
//! 設定はアプリ全体で 1 つで、切った群の ID をデータベースの `tool_groups_off` に持ちます（既定はすべて入）。
//! 次の依頼から効きます（動いている依頼はそのまま）。
//!
//! どのツールがどの群か（群の所属）の正本は、各モジュールの判定（`browser::is_browser_tool`・
//! `terminal::is_terminal_tool`・`walkthrough::is_walkthrough_tool` と `walkthrough::POST_TOOL`）と、
//! それを動かす `runtime::AgentEnv` の欄（`browser`・`terminals`・`walkthroughs`）です。群を外すのは
//! `AgentEnv::without_tool_groups` の 1 か所で、その欄を空にすると、定義・説明・実行がそろって消えます。
//! `permission::BUILTIN_TOOLS` の群は、設定の「確認なしで通す」の行を選べなくするためだけのものです。
//! 群の ID（`browser`・`terminal`）と「確認なしで通す」の ID（`permission::tool_id`）は同じ字のものがありますが、
//! 別の設定で、別の表に持ちます。

use std::collections::BTreeSet;

/// 入り・切りできるツールの群。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolGroup {
    /// 内蔵ブラウザ（`browser::definitions`）。
    Browser,
    /// 利用者のターミナル（`terminal::definitions`）。
    Terminal,
    /// ウォークスルー（`walkthrough::definitions`）。
    Walkthrough,
}

impl ToolGroup {
    /// 設定の画面に並べる順。
    pub(crate) const ALL: [Self; 3] = [Self::Browser, Self::Terminal, Self::Walkthrough];

    /// データベースに書く ID。変えると、前に切った設定が読めなくなります。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Terminal => "terminal",
            Self::Walkthrough => "walkthrough",
        }
    }

    /// 設定の画面の名前の文言のキー。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Browser => "tool_group_browser",
            Self::Terminal => "tool_group_terminal",
            Self::Walkthrough => "tool_group_walkthrough",
        }
    }

    /// 設定の画面の説明の文言のキー。
    pub(crate) fn detail_key(self) -> &'static str {
        match self {
            Self::Browser => "tool_group_browser_detail",
            Self::Terminal => "tool_group_terminal_detail",
            Self::Walkthrough => "tool_group_walkthrough_detail",
        }
    }

    /// 外した群のツールが呼ばれたときに、モデルへ返す断りの文（ほかのツールの断りの文と同じく日本語）。
    pub(crate) fn off_message(self) -> &'static str {
        match self {
            Self::Browser => {
                "ユーザーが設定で内蔵ブラウザのツールをオフにしているため、使えません。ほかの方法で進めるか、ユーザーに依頼してください。"
            }
            Self::Terminal => {
                "ユーザーが設定でターミナルのツールをオフにしているため、使えません。ほかの方法で進めるか、ユーザーに依頼してください。"
            }
            Self::Walkthrough => {
                "ユーザーが設定でウォークスルーのツールをオフにしているため、使えません。ほかの方法で進めるか、ユーザーに依頼してください。"
            }
        }
    }

    /// 切った群の ID の集まりで、この群が入っているか。
    pub(crate) fn is_on(self, off: &BTreeSet<String>) -> bool {
        !off.contains(self.id())
    }
}

/// 群の入り・切りを、切った群の ID の集まりに書きます。この版の知らない ID（後の版が足した群）はそのまま残します。
pub(crate) fn set(off: &mut BTreeSet<String>, group: ToolGroup, on: bool) -> bool {
    if on {
        off.remove(group.id())
    } else {
        off.insert(group.id().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 既定はすべて入で_切った群だけが切になる() {
        let mut off = BTreeSet::new();
        assert!(ToolGroup::ALL.iter().all(|group| group.is_on(&off)));
        assert!(set(&mut off, ToolGroup::Browser, false));
        assert!(!ToolGroup::Browser.is_on(&off));
        assert!(ToolGroup::Terminal.is_on(&off));
        // 同じ値をもう一度入れても、変わらない
        assert!(!set(&mut off, ToolGroup::Browser, false));
        assert!(set(&mut off, ToolGroup::Browser, true));
        assert!(ToolGroup::Browser.is_on(&off));
    }

    #[test]
    fn 知らない群のidは_ほかの群を変えても残る() {
        let mut off = BTreeSet::from(["later_group".to_owned()]);
        set(&mut off, ToolGroup::Terminal, false);
        set(&mut off, ToolGroup::Terminal, true);
        assert_eq!(off, BTreeSet::from(["later_group".to_owned()]));
    }

    #[test]
    fn allはすべての群を一度ずつ含む() {
        // 群を足すと、この match がコンパイルで止まる。足した群は ALL にも足すこと。
        let position = |group: ToolGroup| match group {
            ToolGroup::Browser => 0,
            ToolGroup::Terminal => 1,
            ToolGroup::Walkthrough => 2,
        };
        let count = 3;
        assert_eq!(ToolGroup::ALL.len(), count);
        for (index, group) in ToolGroup::ALL.iter().enumerate() {
            assert_eq!(position(*group), index);
        }
    }

    #[test]
    fn idは群ごとに違う() {
        let ids: BTreeSet<&str> = ToolGroup::ALL.iter().map(|group| group.id()).collect();
        assert_eq!(ids.len(), ToolGroup::ALL.len());
    }
}
