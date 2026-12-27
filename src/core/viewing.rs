//! 画面が伝える「閲覧の状態」。既読を進めるかと、通知を出すかの判定に使います。

use std::collections::HashSet;

/// 開いている場所は画面側にあり、判定のたびに [`ViewedPlace`] で受け取ります（同じ状態を 2 か所に持たないため）。
pub(crate) struct Viewing {
    /// ウィンドウが前面にあるか（無ければ、人へのメンションを OS の通知でも知らせる）。
    pub focused: bool,
    /// 投稿の一覧が、前の描画で一番下まで表示されていたか（既読を進めてよいか）。
    pub bottom: ReadBottom,
}

/// ユーザーがいま見ている場所。画面が、判定のたびに今の表示とフォーカスから作ります。コアには控えません。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ViewedPlace {
    /// チャンネルの ID。
    pub channel: String,
    /// 開いているスレッドの根の ID。
    pub thread: Option<String>,
}

impl ViewedPlace {
    /// チャンネル `channel`（`root` があれば、そのスレッド）を見ているか。
    pub(crate) fn shows(&self, channel: &str, root: Option<&str>) -> bool {
        self.channel == channel && root.is_none_or(|root| self.thread.as_deref() == Some(root))
    }
}

/// 中央に出している、チャンネルでも会話でもない一覧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShownList {
    Inbox,
    Threads,
    Drafts,
}

/// 中央に出している場所。頼んだ後にユーザーがほかの場所へ移ったかを、比べて確かめます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ShownSpot {
    screen: Option<ViewedPlace>,
    conversation: Option<String>,
    list: Option<ShownList>,
}

/// 画面の今の様子のうち、投稿、配達、作業の開始に使う物。画面が、呼ぶたびに作って渡します（コアには控えません）。
#[derive(Clone, Debug, Default)]
pub(crate) struct Shown {
    /// 画面の時計の、今の時刻。
    pub now: f64,
    /// 人が見ている場所（既読と、人への通知を決める）。ウィンドウが前面に無ければ `None`。
    pub place: Option<ViewedPlace>,
    /// 中央に出しているチャンネルとスレッド（フォーカスに関わらない）。
    pub screen: Option<ViewedPlace>,
    /// 中央に出している会話（エージェントの ID）。未読の印を付けるかを決める。フォーカスは条件にしない。
    pub conversation: Option<String>,
    /// 中央に出している一覧。
    pub list: Option<ShownList>,
    /// 選んでいるエージェント（ID）。チャンネルを出している間は、そのマスター。
    pub selected: Option<String>,
}

impl Shown {
    /// チャンネル `channel`（マスターは `master`）の直下を出したことにします。
    pub(super) fn show_channel(&mut self, channel: &str, master: &str, focused: bool) {
        self.conversation = None;
        self.list = None;
        self.selected = Some(master.to_owned());
        self.screen = Some(ViewedPlace {
            channel: channel.to_owned(),
            thread: None,
        });
        self.focus(focused);
    }

    /// エージェント `agent` の会話を出したことにします。
    pub(super) fn show_agent(&mut self, agent: &str) {
        self.conversation = Some(agent.to_owned());
        self.list = None;
        self.selected = Some(agent.to_owned());
        self.screen = None;
        self.place = None;
    }

    pub(crate) fn spot(&self) -> ShownSpot {
        ShownSpot {
            screen: self.screen.clone(),
            conversation: self.conversation.clone(),
            list: self.list,
        }
    }

    /// ウィンドウのフォーカスに合わせて、見ている場所を決めます。
    pub(super) fn focus(&mut self, focused: bool) {
        self.place = self.screen.clone().filter(|_| focused);
    }
}

/// `Core::step` の 1 回ごとに、画面が渡す様子。
#[derive(Clone)]
pub(crate) struct Screen {
    pub shown: Shown,
    /// ウィンドウが前面にあるか。
    pub focused: bool,
    /// 投稿の一覧が、前の描画で一番下まで表示されていたか。
    pub bottom: ReadBottom,
    pub open: OpenConversations,
    /// 投稿の範囲を縮めても残す物。
    pub ranges: super::ShownRanges,
    /// ウィンドウを閉じる要求が届いていれば、エディタで保存していないファイル。
    pub close: Option<super::quit::Unsaved>,
}

/// 画面が使っている会話（エージェントの ID）。メモリから外さないよう、見回るたびに画面が作って渡します。
/// ウィンドウが前面にあるかは条件にしません。
#[derive(Clone, Debug, Default)]
pub(crate) struct OpenConversations {
    /// 出している会話（書き出すダイアログの会話も入る）。メモリに無ければ読む。
    pub shown: Vec<String>,
    /// 出してはいないが使っている会話。スマホが開いている会話を、コアが加える。
    pub used: HashSet<String>,
}

impl OpenConversations {
    pub(crate) fn shows(&self, agent: &str) -> bool {
        self.shown.iter().any(|key| key == agent)
    }
}

impl Default for Viewing {
    fn default() -> Self {
        Self {
            focused: true,
            bottom: ReadBottom::default(),
        }
    }
}

/// 投稿の一覧が、前の描画で一番下（最新の投稿）まで出ていたか（`JumpToLatest` の `at_bottom`）。チャンネル直下は
/// チャンネルの ID、スレッドは根の ID と組にして、ほかの場所の値を使わないようにします（開いたばかりで、まだ
/// 描いていない場所は進めない）。
#[derive(Clone, Default)]
pub(crate) struct ReadBottom {
    pub top: Option<(String, bool)>,
    pub thread: Option<(String, bool)>,
}

impl ReadBottom {
    /// `seen` が `key` の場所で、一番下まで出ていたか。
    pub(crate) fn shows_end(&self, seen: &Option<(String, bool)>, key: &str) -> bool {
        matches!(seen, Some((place, true)) if place == key)
    }
}
