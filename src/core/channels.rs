//! チャンネルの作成と編集。

use std::path::PathBuf;

/// チャンネルを作るダイアログの書きかけ。
#[derive(Clone, Debug, Default)]
pub(crate) struct ChannelDraft {
    pub name: String,
    /// チャンネルの作業フォルダ（必須）。
    pub workspace: Option<PathBuf>,
    /// チャンネルマスターを作るテンプレの ID（必須。選ぶまでダイアログの次へ進めない）。
    pub master: Option<String>,
    /// ほかに参加させるエージェント。テンプレの ID ごとの人数（同じテンプレから何人でも）。
    pub members: Vec<(String, usize)>,
    /// 作れなかった理由（文言のキー）。
    pub problem: Option<&'static str>,
    /// Slack と同じく 2 段で作る。false は名前・フォルダ・マスター、true はエージェントの追加。
    pub adding: bool,
}
