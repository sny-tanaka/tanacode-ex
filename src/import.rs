//! 既存の会話の取り込みの窓の状態と、画面から離せる決め。
//!
//! 会話ログの読み方は Provider の側（`provider::ConversationSource`）にあり、ここは窓の状態（どの接続・どのチャンネル・
//! 何を選んでいるか）と、候補の絞り込み・もう取り込んだかの判定だけを持ちます。ダイアログを描くのは `app.rs`（`import_dialog`）、
//! エージェントを作るのは `core/imports.rs`（`finish_imports`）です。読むのはどれも裏の糸で、結果は `ImportEvent` で届きます。

use crate::core::ShownSpot;
use crate::provider::{FoundConversation, ImportError, ImportedConversation};
use std::collections::HashSet;

/// 取り込みの窓の状態。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ImportDialog {
    /// 探す Claude の接続の ID。
    pub connection: String,
    /// 入れる先のチャンネルの ID（並びが変わっても同じチャンネルを指す）。
    pub channel: String,
    /// 絞り込みの語（題と作業フォルダで探す）。
    pub query: String,
    /// 候補（`None` は探している途中）。
    pub found: Option<Vec<FoundConversation>>,
    /// 選んでいる候補の会話 ID。
    pub selected: Option<String>,
    /// 取り込んでいる途中（読み終わるまで、もう一度は押せない）。
    pub reading: bool,
    /// 窓と接続の世代（アプリ全体で 1 つずつ増える番号。窓を開き直したり接続を変えたりしたら新しくなり、前の窓や
    /// 接続から届いた結果は、この窓に当てない）。
    pub generation: u64,
    /// 窓の中に出す、取り込めなかったわけ。
    pub error: Option<String>,
}

impl ImportDialog {
    /// 絞り込みの語に合う候補。
    pub(crate) fn shown(&self) -> Vec<&FoundConversation> {
        let found = self.found.as_deref().unwrap_or_default();
        matching(found, &self.query).collect()
    }

    /// 選んでいる候補（絞り込みで隠れていれば `None`。見えない物は取り込まない）。
    pub(crate) fn chosen(&self) -> Option<&FoundConversation> {
        let selected = self.selected.as_deref()?;
        self.shown().into_iter().find(|found| found.id == selected)
    }

    /// 接続 `connection` の候補を、新しい世代 `generation` で探し直す（前の結果と選択は捨てる）。
    pub(crate) fn restart(&mut self, connection: String, generation: u64) {
        self.connection = connection;
        self.found = None;
        self.selected = None;
        self.error = None;
        self.reading = false;
        self.generation = generation;
    }
}

/// ダイアログの入力。文字の入力が遅れないよう、画面が持ちます。
pub(crate) struct ImportInput {
    /// 入力した相手のダイアログ（`ImportDialog::generation`）。
    pub generation: u64,
    pub channel: String,
    pub query: String,
    /// 選んでいる候補の会話 ID。
    pub selected: Option<String>,
    /// 選び直したときに出ていた、もう出さない失敗の理由。後から届いた理由は出す。
    pub hidden_error: Option<String>,
}

impl ImportInput {
    /// 開いたか、接続を替えたダイアログの入力。接続を替えただけなら、絞り込みの語は残します。
    pub(crate) fn of(dialog: &ImportDialog, previous: Option<Self>) -> Self {
        Self {
            generation: dialog.generation,
            channel: dialog.channel.clone(),
            query: previous.map_or_else(|| dialog.query.clone(), |input| input.query),
            selected: dialog.selected.clone(),
            hidden_error: None,
        }
    }
}

/// 絞り込みの語に合う候補（題か作業フォルダに、大文字と小文字を区別せずに含む物）。
pub(crate) fn matching<'a>(
    found: &'a [FoundConversation],
    query: &str,
) -> impl Iterator<Item = &'a FoundConversation> {
    let query = query.trim().to_lowercase();
    found.iter().filter(move |found| {
        query.is_empty()
            || found.title.to_lowercase().contains(&query)
            || found.cwd.to_string_lossy().to_lowercase().contains(&query)
    })
}

/// 裏の糸から届く結果。
#[derive(Debug)]
pub(crate) enum ImportEvent {
    /// 候補を探し終えた（`generation` が今の窓と違えば捨てる）。
    Found {
        generation: u64,
        found: Vec<FoundConversation>,
    },
    /// 会話を読み終えた（取り込む直前。ここでもう一度、重なりを確かめる）。`generation` は「取り込む」を押した窓の
    /// 世代で、今の窓と同じときだけ窓の中に結果（わけ）を出す。
    Read {
        generation: u64,
        connection: String,
        channel: String,
        found: FoundConversation,
        /// 「取り込む」を押したときに見ていた場所。移っていたら、作った会話を開かない。スマホで始めたなら `None`。
        from: Option<Box<ShownSpot>>,
        /// 写した会話は大きいので、箱に入れて送る（ほかの結果と大きさをそろえる）。
        result: Box<Result<ImportedConversation, ImportError>>,
    },
}

/// もう取り込んだか・tanacode-ex が動かした会話か（会話 ID で見る）。`recorded` は DB に控えた会話 ID
/// （`claude_sessions`）、`live` は今のエージェントが持つ Claude Code の会話 ID（まだ保存していない物も入る）です。
pub(crate) fn known_sessions<'a>(
    recorded: HashSet<String>,
    live: impl IntoIterator<Item = &'a str>,
) -> HashSet<String> {
    let mut known = recorded;
    known.extend(live.into_iter().map(str::to_owned));
    known
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn found(id: &str, title: &str, cwd: &str) -> FoundConversation {
        FoundConversation {
            id: id.to_owned(),
            cwd: PathBuf::from(cwd),
            title: title.to_owned(),
            updated_at: 0,
            path: PathBuf::from(format!("/c/{id}.jsonl")),
        }
    }

    #[test]
    fn 候補は題と作業フォルダで絞り込み_隠れた候補は選んでいても取り込まない() {
        let mut dialog = ImportDialog {
            found: Some(vec![
                found("a", "README を直す", "/work/app"),
                found("b", "テストを足す", "/work/Lib"),
            ]),
            selected: Some("a".to_owned()),
            ..ImportDialog::default()
        };
        assert_eq!(dialog.shown().len(), 2);
        assert_eq!(dialog.chosen().map(|found| found.id.as_str()), Some("a"));
        // 作業フォルダでも探せる（大文字と小文字を区別しない）
        dialog.query = "lib".to_owned();
        let ids: Vec<&str> = dialog
            .shown()
            .iter()
            .map(|found| found.id.as_str())
            .collect();
        assert_eq!(ids, ["b"]);
        assert_eq!(dialog.chosen(), None);
        // 題でも探せる
        dialog.query = " readme ".to_owned();
        assert_eq!(dialog.chosen().map(|found| found.id.as_str()), Some("a"));
    }

    #[test]
    fn 接続を変えると候補と選択を捨てて世代を替える() {
        let mut dialog = ImportDialog {
            connection: "home".to_owned(),
            found: Some(vec![found("a", "x", "/w")]),
            selected: Some("a".to_owned()),
            reading: true,
            generation: 3,
            error: Some("前の失敗".to_owned()),
            ..ImportDialog::default()
        };
        dialog.restart("work".to_owned(), 4);
        assert_eq!(dialog.generation, 4);
        assert_eq!(dialog.connection, "work");
        assert!(dialog.found.is_none() && dialog.selected.is_none() && dialog.error.is_none());
        assert!(!dialog.reading);
    }

    #[test]
    fn 取り込み済みの会話_id_は控えた物と今のエージェントの物を合わせる() {
        let known = known_sessions(HashSet::from(["old".to_owned()]), ["live", "old"]);
        let mut known: Vec<String> = known.into_iter().collect();
        known.sort();
        assert_eq!(known, ["live", "old"]);
    }
}
