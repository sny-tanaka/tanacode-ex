//! ダイアログの入力の保存。結果が届くまで、ダイアログと入力を残し、同じ欄から二重に保存しません。

/// 入力を保存する欄。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveForm {
    /// 接続。
    Connection,
    /// エージェント定義。
    Definition,
    /// チャンネルのエージェントの設定。
    Agent,
    /// チャンネルの作成。
    ChannelDraft,
    /// チャンネルの名前と作業フォルダ。
    ChannelEdit,
    /// 名前とアイコンのダイアログ。
    Profile,
    /// 設定の「プロフィール」の名前（欄を離れたら保存する）。
    ProfilePage,
}

/// 結果を待っている保存。
#[derive(Default)]
pub(crate) struct Saves {
    last: u64,
    waiting: Vec<(SaveForm, u64)>,
}

impl Saves {
    /// 保存を始め、結果を見分ける番号を返します。
    pub(crate) fn begin(&mut self, form: SaveForm) -> u64 {
        self.last += 1;
        self.waiting.retain(|(waiting, _)| *waiting != form);
        self.waiting.push((form, self.last));
        self.last
    }

    pub(crate) fn waits(&self, form: SaveForm) -> bool {
        self.waiting.iter().any(|(waiting, _)| *waiting == form)
    }

    /// 欄を開き直したので、前の保存の結果で閉じないようにします。
    pub(crate) fn forget(&mut self, form: SaveForm) {
        self.waiting.retain(|(waiting, _)| *waiting != form);
    }

    /// 結果が届いた欄。待っていない（始め直した）番号なら `None`。
    pub(crate) fn finish(&mut self, ticket: u64) -> Option<SaveForm> {
        let position = self.waiting.iter().position(|(_, id)| *id == ticket)?;
        Some(self.waiting.remove(position).0)
    }
}
