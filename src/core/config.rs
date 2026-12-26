//! 設定のツール（チャンネルマスターが、アプリの設定を確認・変更する）。

/// エージェントの `restart_app` の結果（エージェントに返す文は `text`）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartReply {
    /// 待ち合わせを始めた。`busy` は区切りで止める、アプリ全体の作業中のエージェントの数（頼んだエージェントも含む）。
    Started { busy: usize, update: bool },
    /// もう待ち合わせの途中だった（二重に始めない）。
    AlreadyWaiting(crate::update_wait::AfterWait),
}

impl RestartReply {
    /// エージェントに返す文。
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Started { busy, update } => {
                let what = if *update {
                    "新しいバージョンに更新し、アプリを再起動します。"
                } else {
                    "アプリを再起動します。"
                };
                format!(
                    "{what}アプリのすべての（ほかのチャンネルも含む）作業中のエージェント {busy} 人（あなたも）は、実行中のツールが終わったところで停止し、再起動後に続きから再開します。このターンはここで終了してください。"
                )
            }
            Self::AlreadyWaiting(crate::update_wait::AfterWait::Quit) => "アプリは更新して終了するため、実行中の作業が一段落するのを待っています。このターンを終了してください。".to_owned(),
            Self::AlreadyWaiting(_) => "アプリは再起動するため、実行中の作業が一段落するのを待っています。このターンを終了してください。".to_owned(),
        }
    }
}
