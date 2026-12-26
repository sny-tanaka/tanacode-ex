//! エージェントが人に頼む確認、質問、入力。きっかけの投稿があればスレッドにカードを出し、無ければ会話に出します。

use super::PendingElicitation;
use crate::store;

/// スマホの画面からカードに答えるときの ID。内容だけで作ると、同じ内容のカードが続いたときに、前のカードへ遅れて届いた回答が
/// 次のカードに効いてしまうので、カードの通し番号も入れます。番号は起動のたびに最初へ戻るので、起動ごとの値 `run` も入れます。
/// 出している間は変わりません。
pub(crate) fn remote_card_id(run: &str, number: u64, content: &[&str]) -> String {
    let number = number.to_string();
    let mut parts = vec![run, number.as_str()];
    parts.extend(content);
    crate::remote_app::fingerprint(&parts)
}

/// 起動ごとに違う値（`remote_card_id`）。
pub(crate) fn this_run() -> &'static str {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(store::new_id)
}

/// スマホで MCP サーバーの質問に答えるときの印。
pub(crate) fn elicitation_id(pending: &PendingElicitation) -> String {
    let request = &pending.request;
    let content = [
        request.server.as_str(),
        &request.message,
        &format!("{:?}", request.mode),
    ];
    remote_card_id(this_run(), pending.number, &content)
}
