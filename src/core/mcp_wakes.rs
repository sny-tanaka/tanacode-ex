//! MCP サーバーのログインとキーの入力を待っているエージェントを、済んだら起こす処理。

/// MCP サーバーのログインが済んで、エージェントを起こすときに渡す依頼の文（モデル向けの英語）。
pub(crate) fn mcp_wake_prompt(done: &[(String, crate::mcp_tools::WaitKind)]) -> String {
    use crate::mcp_tools::WaitKind;
    let lines: Vec<String> = done
        .iter()
        .map(|(server, kind)| {
            let what = match kind {
                WaitKind::Login => "signed in to",
                WaitKind::Secret => "entered the keys for",
            };
            format!(
                "The user {what} the MCP server \"{server}\"; it connects on this request and its tools are named mcp__{server}__<tool>."
            )
        })
        .collect();
    format!(
        "[tanacode-ex] {} You were waiting for this: continue the user's earlier request.",
        lines.join(" ")
    )
}
