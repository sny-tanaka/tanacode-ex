//! 人への報告（tanacode の report_result の移植）。
//!
//! 人の依頼で作業したターンの終わりに、エージェントがどう終わったかを 1〜2 文で残します。アプリはターンが終わったときの
//! 通知の本文に使います（無ければ「作業が完了しました」）。チャンネルで始まったターンは、終わりを通知しないので使いません
//! （スレッドへの投稿が報告になる）。

use serde_json::{Value, json};

pub(crate) const TOOL: &str = "report_result";

/// チャンネルのエージェントに足す、投稿と報告の決まり（`INSTRUCTIONS` の代わり）。
pub(crate) const CHANNEL_INSTRUCTIONS: &str = "
- Posting in a channel. Posts are for what somebody has to read or act on: a result, a question, a handover to another agent, or the reason you stopped. Do not post that you understood, that you are starting, or how far you are; keep your progress card in the channel memo true instead.
- Mention the user in a post only when what they asked for is done, when you need their decision, or when you are stuck. When it is done, do mention them: it is the only notice they get.
- @name in a post makes that agent start working. When you only refer to an agent, write its name without the @.
- When the message that started your turn came from a channel, your post in that thread is the report: do not call report_result. Call report_result (one or two sentences on how it ended, as your last tool call) only for a task the user gave you directly in your own chat, and skip it when you end the turn only to wait.
";

/// 報告の文字数の上限（tanacode と同じ）。
pub(crate) const MAX_CHARS: usize = 300;

pub(crate) const INSTRUCTIONS: &str = "\n- At the end of a turn in which you worked on a task for the user (not for a quick answer), call report_result as your last tool call with one or two sentences on how it ended. Skip it when you end the turn only to wait.\n";

pub(crate) fn definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL,
            "description": "Saves a short report for the user on how the work of this turn ended. tanacode-ex shows it in the notification when this turn ends, instead of the plain \"finished\" notification. Call it as your last tool call in a turn in which you worked on a task for the user, with one or two sentences: what was done, or what is blocking and what you need from the user. Write it in the language the user is using. Skip it when you end the turn only to wait (for a wake-up or background tasks), and when the task came from a channel (your post in the thread is the report). Calling it again in the same turn replaces the report.",
            "parameters": {
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "maxLength": MAX_CHARS,
                        "description": format!("The report: one or two sentences, up to {MAX_CHARS} characters (line breaks are joined into one line)")
                    }
                },
                "required": ["message"],
                "additionalProperties": false
            }
        }
    })
}

/// ツールの入力から報告の文を取り出します（改行はつなぎ、長すぎれば切ります）。空ならエラーの文。
pub(crate) fn message(args: &Value) -> Result<String, String> {
    let text = args["message"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return Err("message を指定してください。".to_owned());
    }
    Ok(text.chars().take(MAX_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 報告は改行をつないで長さを切る() {
        assert_eq!(
            message(&json!({"message": "直しました。\n  テストも通りました。"})).unwrap(),
            "直しました。 テストも通りました。"
        );
        assert!(message(&json!({"message": "  "})).is_err());
        let long = "あ".repeat(MAX_CHARS + 10);
        assert_eq!(
            message(&json!({ "message": long }))
                .unwrap()
                .chars()
                .count(),
            MAX_CHARS
        );
    }
}
