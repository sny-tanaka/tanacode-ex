//! 列の幅を、画面の外に出ないように決めます（`app` の子のモジュール）。
//!
//! ウィンドウに全部が収まる間は、egui が覚えている幅をそのまま使います。収まらないときだけ、左の一覧と会話の列を最小の
//! 幅まで縮めます。それでも右のパネルとエディタを並べる幅が無ければ、後から選んだ方だけを出します。縮めた幅は保存せず、
//! ウィンドウを広げると元の幅に戻ります。

use super::*;

/// アイコンバーから右に残す最小の幅（右のパネルの最小の幅があれば、どちらか 1 つは出せる）。
const WORKBENCH_MIN: f32 = ACTIVITY_WIDTH + tokens::COL_SIDE_MIN;

/// egui が覚えているパネルの幅。まだ描いていなければ既定の幅。
pub(super) fn saved_width(ui: &Ui, salt: &'static str, usual: f32) -> f32 {
    saved(ui, salt).map_or(usual, |state| state.size().x)
}

/// 左の一覧の幅の上限。`room` はウィンドウの幅、`chat` は会話の列の覚えている幅。
pub(super) fn sessions_max(room: f32, sessions: f32, chat: f32) -> f32 {
    let chat = chat.min(chat_max(room - sessions));
    (room - WORKBENCH_MIN - chat).clamp(SESSIONS_WIDTH.1, SESSIONS_WIDTH.2)
}

/// 会話の列の幅の上限。`room` は左の一覧を除いた幅。
pub(super) fn chat_max(room: f32) -> f32 {
    (room - WORKBENCH_MIN).clamp(tokens::COL_CHAT_MIN, CHAT_WIDTH.1)
}

/// 右のパネルとエディタを並べて出せるか。`room` はアイコンバーを除いた幅、`side` は右のパネルの覚えている幅。
pub(super) fn fits_both(room: f32, side: f32) -> bool {
    room - side >= tokens::COL_CENTER_MIN
}

/// パネルを描き、画面に収めるために縮めた幅を覚えさせません（人が動かした幅を書き換えない）。`shrunk` は縮めたか。
/// 人が境界をつまんで動かしたときは、その幅を覚えさせます。
pub(super) fn keep_saved<R>(
    ui: &mut Ui,
    salt: &'static str,
    shrunk: bool,
    show: impl FnOnce(&mut Ui) -> R,
) -> R {
    let before = saved(ui, salt).filter(|_| shrunk);
    let result = show(ui);
    // 境界の部品の ID は、egui の `Panel` と同じ作り方にする。
    let edge = panel_id(ui, salt).with("__resize");
    let moved = ui
        .ctx()
        .read_response(edge)
        .is_some_and(|edge| edge.drag_stopped());
    if let Some(before) = before
        && !moved
    {
        let id = panel_id(ui, salt);
        ui.ctx().data_mut(|data| data.insert_persisted(id, before));
    }
    result
}

fn panel_id(ui: &Ui, salt: &'static str) -> egui::Id {
    ui.scope_id().with(salt)
}

fn saved(ui: &Ui, salt: &'static str) -> Option<egui::PanelState> {
    egui::PanelState::load(ui.ctx(), panel_id(ui, salt))
}
