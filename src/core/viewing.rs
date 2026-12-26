//! 画面が伝える「閲覧の状態」。既読を進めるかと、通知を出すかの判定に使います。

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
#[derive(Default)]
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
