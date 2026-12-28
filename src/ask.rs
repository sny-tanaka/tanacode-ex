//! 人に回す質問・実行許可を、待たずに返すための決まり。
//!
//! エージェントとのやり取りはチャンネルが基本なので、人の答えをツールの中で待つと、答えるまで
//! そのエージェントがほかのメンションに応えなくなります。そこでツールは、カードを出したらすぐ返し、
//! エージェントはそのターンを終えます（答えに頼らない作業は先に進めてよい）。人の答えは、あとで
//! メンションと同じ受け箱の先頭に、新しい依頼として届きます。
//!
//! 実行許可は「出した」だけでは何も実行しません。許されたら、その中身と全く同じ呼び出しに 1 回だけ
//! 使える許可を残し（`PermissionEngine::grant`）、エージェントが同じ呼び出しをし直したときに実行します。
//! ここには、そのときモデルに返す文と、答えを届けるときの依頼の文を置きます。

use crate::permission::GRANT_TTL;

/// 答えを待つ間にどうするか（ツールの結果に添える）。
const WAIT_RULE: &str = "When this request came from a channel post, tanacode-ex posts this card in that thread and notifies the user, so you do not need to post about it or mention them yourself. When it came from your own chat with the user, say briefly in your reply what you need from them. If the rest of your work depends on the answer, end your turn without doing more. If some of your work does not depend on the answer, you may finish that first, then end your turn. Do not guess the answer.";

/// 質問のカードを出したとき。
pub(crate) fn question_pending() -> String {
    format!(
        "The question card is now shown to the user. This call does not wait: their answer will arrive later as a new message. Do not ask the same question again. {WAIT_RULE}"
    )
}

/// ほかの質問がまだ答えを待っているとき。
pub(crate) const QUESTION_BUSY: &str = "An earlier question is still waiting for the user's answer, so this one was not shown. Its answer will arrive later as a new message. Ask this one after that, or ask in the channel with post_message.";

/// 実行許可のカードを出したとき（同じ中身のカードがすでに出ていたときも）。
pub(crate) fn permission_pending() -> String {
    format!(
        "This needs the user's permission, so it did not run. The permission request is now shown to the user; this call does not wait, and their answer will arrive later as a new message. If they allow it, call this tool again with exactly the same arguments and it will run once. Do not look for another way to do the same thing. Meanwhile you may continue with work that does not need it. {WAIT_RULE}"
    )
}

/// チャンネルマスターの回答を待つ確認のとき（`own` はマスター自身の操作）。人には聞かないので、人への案内は書かない。
pub(crate) fn master_pending(own: bool) -> String {
    let who = if own {
        "This needs a permission check, so it did not run. You are the channel master, so tanacode-ex asks you to check it yourself in a new message after your turn ends"
    } else {
        "This needs the channel master's permission, so it did not run. The request now waits for the channel master, who answers when free"
    };
    format!(
        "{who}; this call does not wait, and the answer will arrive later as a new message. If it is allowed, call this tool again with exactly the same arguments and it will run once. The user is not asked, so do not ask them to allow it, and do not look for another way to do the same thing. {MASTER_WAIT_RULE}"
    )
}

/// マスターの回答を待つ間にどうするか。
const MASTER_WAIT_RULE: &str = "If some of your work does not depend on the answer, you may finish that first, then end your turn. Do not guess the answer.";

/// チャンネルマスターの回答を待つ、ほかの確認があるとき。
pub(crate) const MASTER_BUSY: &str = "This needs the channel master's permission, so it did not run. Another request of yours is still waiting for the channel master's answer, so this one was not sent. That answer will arrive later as a new message; call this tool again after that. Do not look for another way to do the same thing.";

/// ほかの確認がまだ答えを待っているとき。
pub(crate) const PERMISSION_BUSY: &str = "This needs the user's permission, so it did not run. Another permission request is still waiting for the user's answer, so this one was not shown. Its answer will arrive later as a new message; call this tool again after that. Do not look for another way to do the same thing.";

/// 届けた答えのあとに添える、返す場所の案内。
pub(crate) fn place_hint(channel: &str, thread: &str) -> String {
    format!(
        "\n\n[The work that was waiting came from a channel post. To answer in that place, call post_message with channel \"{channel}\" and thread \"{thread}\". Your normal reply stays in your own chat and is not posted.]"
    )
}

/// 質問への答えを届けるときの依頼。
pub(crate) fn answered_question(header: &str, reply: &str) -> String {
    format!(
        "[{header}]\nThe user answered the question you asked earlier:\n{reply}\n\nContinue the work that was waiting for this answer."
    )
}

/// 実行許可への答え。
pub(crate) enum PermissionOutcome<'a> {
    Allow,
    /// MCP サーバーの起動を許した（ツールの呼び出しではないので、し直しを頼まない）。
    AllowLaunch,
    AllowForSession,
    Deny(Option<&'a str>),
    /// チャンネルマスターの答えを得られなかったので、確認を取り下げた（理由）。
    Withdrawn(&'a str),
}

/// 実行許可の答えを届けるときの依頼。`agent` は確認を出したエージェント（子エージェントのこともある）。`by_master` は、
/// 人の代わりにチャンネルマスターが答えたか。
pub(crate) fn answered_permission(
    header: &str,
    agent: &str,
    summary: &str,
    outcome: PermissionOutcome<'_>,
    by_master: bool,
) -> String {
    let who = if by_master {
        "The channel master, answering for the user,"
    } else {
        "The user"
    };
    let minutes = GRANT_TTL.as_secs() / 60;
    let body = match outcome {
        PermissionOutcome::Allow => format!(
            "{who} allowed the operation that was waiting for permission. It has not run yet. Call the same tool again with exactly the same arguments to run it; the permission is for that exact call only, once, and lasts {minutes} minutes. Then continue the work that was waiting for it."
        ),
        PermissionOutcome::AllowLaunch => format!("{who} allowed starting this MCP server. tanacode-ex starts it with this request, so you do not need to call anything to start it: if it is listed as connected, continue the work that was waiting for it."),
        PermissionOutcome::AllowForSession => "The user allowed the operation that was waiting for permission, and will not be asked again in this session for the same kind of operation. It has not run yet. Call the same tool again with exactly the same arguments to run it, then continue the work that was waiting for it.".to_owned(),
        PermissionOutcome::Deny(Some(reason)) => format!(
            "{who} did not allow the operation, so it did not run. Their reason: {reason}\nDo not look for another way to do the same thing. Continue without it, or tell the user what you cannot do without it."
        ),
        PermissionOutcome::Deny(None) => format!("{who} did not allow the operation, so it did not run. Do not look for another way to do the same thing. Continue without it, or tell the user what you cannot do without it."),
        PermissionOutcome::Withdrawn(reason) => format!("The request was closed without an answer from the channel master. The operation did not run. Reason: {reason}\nIf the work still needs it, call the same tool again; the channel master is asked again. Do not look for another way to do the same thing."),
    };
    format!(
        "[{header}]\nThe permission request from {agent}:\n{summary}\n\n{body} If it was your sub-agent that asked, give it the task again so that it can make the same call."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 待たずに返す文は人へのメンションとターンの終わりを頼む() {
        for text in [question_pending(), permission_pending()] {
            assert!(text.contains("does not wait"), "{text}");
            assert!(text.contains("posts this card in that thread"), "{text}");
            assert!(text.contains("end your turn"), "{text}");
        }
        assert!(permission_pending().contains("exactly the same arguments"));
        assert!(permission_pending().contains("did not run"));
        assert!(PERMISSION_BUSY.contains("did not run"));
    }

    #[test]
    fn 許可の答えは同じ呼び出しのし直しか_別の手を探さないことを伝える() {
        let allowed = answered_permission(
            "許可の返事",
            "Claude · sonnet",
            "cargo test",
            PermissionOutcome::Allow,
            false,
        );
        assert!(allowed.starts_with("[許可の返事]"));
        assert!(allowed.contains("cargo test") && allowed.contains("exactly the same arguments"));
        assert!(allowed.contains("60 minutes"));
        let denied = answered_permission(
            "許可の返事",
            "Claude · sonnet",
            "rm -rf build",
            PermissionOutcome::Deny(Some("消さないで")),
            false,
        );
        assert!(denied.contains("did not run") && denied.contains("消さないで"));
        assert!(denied.contains("Do not look for another way"));
        // マスターが答えたときは、人が答えたとは書かない。
        for outcome in [
            PermissionOutcome::Allow,
            PermissionOutcome::AllowLaunch,
            PermissionOutcome::Deny(Some("main は触らない")),
        ] {
            let text = answered_permission("許可の返事", "Codex", "git push -f", outcome, true);
            assert!(text.contains("The channel master, answering for the user,"));
            assert!(!text.contains("The user "), "{text}");
        }
    }
}
