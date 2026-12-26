//! Runtime から届いた出来事の反映。

use crate::runtime::UiEvent;

/// 会話の中身を使わずに答えられる頼み（答えの口を持ち、会話の行にも履歴にも触れない）。会話を読めない間も先に答える。
/// 途中の依頼が届いた知らせは会話に行を足すので、入らない。
pub(crate) fn answers_without_conversation(event: &UiEvent) -> bool {
    matches!(
        event,
        UiEvent::React(_)
            | UiEvent::PostsRead(_)
            | UiEvent::Undelivered(..)
            | UiEvent::Steer(
                crate::steer::News::Next(_)
                    | crate::steer::News::Returned { .. }
                    | crate::steer::News::Later
            )
            | UiEvent::Change(_)
            | UiEvent::Read(_)
            | UiEvent::Manage(_)
            | UiEvent::Configure(_)
    )
}
