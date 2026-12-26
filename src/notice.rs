//! 右下に出す知らせの種類。何を知らせるかはコアが決め、見た目は `status_ui` が決めます。

/// 右下の知らせの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationKind {
    /// あなたへのメンション（At）。
    Mention,
    /// あなたの確認待ち（Warning）。
    Await,
    /// 予約した投稿の時刻を大きく過ぎていたので、投稿していない（AlertCircle・`DANGER`）。
    ScheduleMissed,
    /// 「後で見る」の投稿の、知らせる時刻が来た（Bell・`BLUE`）。
    Reminder,
}
