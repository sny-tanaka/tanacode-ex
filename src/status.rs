//! 人のステータス（Slack の「アクティブ」「取り込み中」「離席」のようなもの）。tanacode の離席モードを置き換えます。
//!
//! ステータスは人 1 人のもので、すべてのエージェントに効きます。
//! - アクティブ: 普段どおり。迷ったら聞き、答えが無いと進めないなら人にメンションしてターンを終えます。
//! - 取り込み中: 小さな迷いは聞かずに決めてメモに記録し、本当に要るときだけ聞きます。OS の通知を止めます。
//!   終わりの時間を付けられ、時間が来たらアクティブに戻ります。
//! - 離席: 聞かずに決めて記録し、取り消せない操作や外に出る操作はチャンネルのメモの「あなたに頼むこと」に回します。OS の通知を止めます。
//!
//! アクティブに戻ると、チャンネルでは概要の「あなたへの依頼」に増えた物を 1 回知らせ、チャンネルに入っていない
//! エージェントには、決めたことと保留したことを報告させます（`app.rs`）。
//! 確認と質問のカードは時間で取り下げず、戻ってから答えられるように残します。
//! ステータスは保存しません（起動し直したら、アクティブから始める）。

use crate::tools::ToolResult;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub(crate) const TOOL: &str = "set_user_status";

/// 離席中に人に回った確認・質問を返すときの文に入る印。
pub(crate) const AWAY_MARK: &str = "the user's status is away";

/// アクティブに戻ったときに頼むこと。
pub(crate) const ENDED: &str = "The user's status is active again: they are back. Report to the user, in one message and in the language the user is using, what you put on hold for them while they were busy or away (the list of things only the user can do) and the decisions you made yourself (the list for review), so that they can check them. If there was nothing, say so in one line.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UserStatus {
    #[default]
    Active,
    Busy,
    Away,
}

impl UserStatus {
    pub(crate) const ALL: [UserStatus; 3] = [Self::Active, Self::Busy, Self::Away];

    /// ツールとスマホで使う名前。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Busy => "busy",
            Self::Away => "away",
        }
    }

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Active => "status_active",
            Self::Busy => "status_busy",
            Self::Away => "status_away",
        }
    }

    pub(crate) fn hint_key(self) -> &'static str {
        match self {
            Self::Active => "status_active_hint",
            Self::Busy => "status_busy_hint",
            Self::Away => "status_away_hint",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "busy" => Some(Self::Busy),
            "away" => Some(Self::Away),
            _ => None,
        }
    }

    /// OS の通知を出すか。
    pub(crate) fn notifies(self) -> bool {
        self == Self::Active
    }

    /// スマホへプッシュ通知を送るか。取り込み中は送らず、離席は送る（Mac から離れているときこそ要る）。
    pub(crate) fn pushes(self) -> bool {
        match self {
            Self::Active | Self::Away => true,
            Self::Busy => false,
        }
    }
}

#[derive(Default)]
struct Inner {
    status: UserStatus,
    /// 取り込み中の終わり（UNIX 秒）。
    until: Option<u64>,
}

/// 人のステータス。アプリとエージェントのループで共有します。
#[derive(Clone, Default)]
pub(crate) struct Presence(Arc<Mutex<Inner>>);

/// 中身ではなく、同じ物を指しているかを比べます。
impl PartialEq for Presence {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Presence {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn status(&self) -> UserStatus {
        self.lock().status
    }

    /// 取り込み中の終わり。
    pub(crate) fn until(&self) -> Option<u64> {
        self.lock().until
    }

    /// ステータスを変えます。終わりの時間は取り込み中のときだけ持ちます。
    pub(crate) fn set(&self, status: UserStatus, until: Option<u64>) {
        {
            let mut inner = self.lock();
            inner.status = status;
            inner.until = until.filter(|_| status == UserStatus::Busy);
        }
        // エージェントの糸から変えたときも、画面を起こして左下の印と期限の待ちを直す（画面は見回りをしない）。
        crate::wake::wake();
    }

    /// 取り込み中の終わりが来ていたら、アクティブに戻します。戻したら真。
    pub(crate) fn expire(&self, now: u64) -> bool {
        let mut inner = self.lock();
        if inner.status == UserStatus::Busy && inner.until.is_some_and(|until| until <= now) {
            *inner = Inner::default();
            true
        } else {
            false
        }
    }

    /// エージェントが `set_user_status` で変えます（人に頼まれたとき）。
    pub(crate) fn call(&self, args: &Value, now: u64) -> ToolResult {
        let Some(status) = args["status"].as_str().and_then(UserStatus::parse) else {
            return ToolResult::error("Pass status: \"active\", \"busy\" or \"away\".");
        };
        let until = args["minutes"]
            .as_u64()
            .filter(|minutes| *minutes > 0)
            .map(|minutes| now + minutes * 60);
        self.set(status, until);
        match rules(status) {
            Some(rules) => ToolResult::ok(format!(
                "The user's status is now {}.\n{rules}",
                name(status)
            )),
            None => ToolResult::ok(
                "The user's status is now active. What was added to the for_user section of each channel memo meanwhile stays in the channel overview; tanacode-ex does not notify the user about it. It asks each agent outside a channel that worked meanwhile to report.",
            ),
        }
    }
}

fn name(status: UserStatus) -> &'static str {
    match status {
        UserStatus::Active => "active",
        UserStatus::Busy => "busy",
        UserStatus::Away => "away",
    }
}

/// ステータスごとの決まり（システムプロンプトに足す）。アクティブなら無し。
pub(crate) fn rules(status: UserStatus) -> Option<&'static str> {
    match status {
        UserStatus::Active => None,
        UserStatus::Busy => Some(
            "The user's status is busy: they are focused on something else and want few interruptions. Until it changes:\n\
             - For small or reversible choices, do not ask: decide yourself with the option you would recommend, record each decision with its reason for the user to review (in the for_user section of the channel memo; outside a channel, on a list in your memo) so that the user can check it later, and keep working.\n\
             - Ask the user (ask_user_question, or a mention) only when you really cannot go on without their answer.\n\
             - Permission prompts still go to the user as usual.",
        ),
        UserStatus::Away => Some(
            "The user's status is away: they are away from the computer and are not answering. Until it changes:\n\
             - Do not ask the user and do not wait for them. Decide yourself with the option you would recommend, and record each decision with its reason for the user to review (in the for_user section of the channel memo; outside a channel, on a list in your memo), so that the user can approve or correct it later. Then keep working.\n\
             - Do not do operations that cannot be undone or that reach outside the machine (deleting, force-pushing, merging, publishing, sending, paying, reading secrets), even if they are part of the work. Put them in the for_user section of the channel memo (outside a channel, on a todo list in your memo for the user) with the exact command or action and why it is needed, and go on with other work.\n\
             - A permission prompt or question that still reaches the user does not run and does not wait: it stays shown to the user until they come back. Do not retry it and do not look for a way around it.",
        ),
    }
}

/// 離席中に、人に回った確認を返すときの文。
pub(crate) fn permission_pending() -> String {
    format!(
        "This needs the user's permission, so it did not run: {AWAY_MARK}. The request stays shown to the user; if they allow it when they are back, their answer arrives later as a new message, and then you can call this tool again with exactly the same arguments. Do not retry it now and do not look for a way around it. Put it in the for_user section of the channel memo (outside a channel, on a todo list in your memo for the user) with the exact command or edit and why it is needed, then continue with other work that does not need it."
    )
}

/// 離席中に、人に回った質問を返すときの文。
pub(crate) fn question_pending() -> String {
    format!(
        "The user is not answering now: {AWAY_MARK}. The question stays shown to them, and an answer, if any, arrives later as a new message. Do not ask it again and do not wait. Decide yourself: take the option you recommend, record the decision and the reason for the user to review (in the for_user section of the channel memo; outside a channel, on a list in your memo), and continue. If the choice would lead to something that cannot be undone or that reaches outside the machine, do not do it: put it in the for_user section of the channel memo instead (outside a channel, on a todo list in your memo for the user)."
    )
}

pub(crate) fn definition() -> Value {
    json!({"type":"function","function":{
        "name": TOOL,
        "description": "Change the user's status, only when the user asks you to. \"busy\": they want few interruptions (you decide small things yourself and record them). \"away\": they are leaving and want you to keep working without them (for example \"I'm going to bed, carry on\"). \"active\": they are back (for example \"good morning\" or \"I'm back\"); then every agent outside a channel that worked meanwhile reports what it decided and put on hold. What was added to the for_user section of each channel memo meanwhile only stays in the channel overview, without a notification. A message from the user alone does not change it. The user can also change it from their own icon at the bottom left.",
        "parameters":{"type":"object","properties":{
            "status":{"type":"string","enum":["active","busy","away"]},
            "minutes":{"type":"integer","description":"For busy: how many minutes until it goes back to active. Leave it out for no end."}
        },"required":["status"]}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 画面は見回りで待たないので、エージェントの糸から変えたときも画面を起こす（左下の印と期限の待ちを直す）。
    #[test]
    fn 変えたら画面を起こす() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let woken = Arc::new(AtomicUsize::new(0));
        let count = woken.clone();
        let _installed = crate::wake::install(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let presence = Presence::default();
        let before = woken.load(Ordering::SeqCst);
        presence.set(UserStatus::Busy, Some(60));
        assert!(woken.load(Ordering::SeqCst) > before);
        let before = woken.load(Ordering::SeqCst);
        assert!(!presence.call(&json!({"status": "away"}), 0).is_error);
        assert!(woken.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn エージェントが変えられ_取り込み中は時間で戻る() {
        let presence = Presence::default();
        assert_eq!(presence.status(), UserStatus::Active);
        let result = presence.call(&json!({"status": "busy", "minutes": 30}), 1000);
        assert!(result.content.contains("busy"));
        assert_eq!(presence.status(), UserStatus::Busy);
        assert_eq!(presence.until(), Some(1000 + 30 * 60));
        assert!(!presence.expire(1000 + 30 * 60 - 1));
        assert!(presence.expire(1000 + 30 * 60));
        assert_eq!(presence.status(), UserStatus::Active);
        // 概要に増えた依頼は知らせないので、伝わると約束しない。
        let back = presence.call(&json!({"status": "active"}), 0).content;
        let described = definition()["function"]["description"].to_string();
        for text in [back, described] {
            assert!(
                !text.contains("tells them") && !text.contains("is told"),
                "{text}"
            );
            assert!(
                text.contains("channel overview") && text.contains("notif"),
                "{text}"
            );
        }
        presence.call(&json!({"status": "away", "minutes": 5}), 0);
        assert_eq!(presence.until(), None, "離席には終わりを付けない");
        assert!(rules(UserStatus::Away).unwrap().contains("for_user"));
        assert!(rules(UserStatus::Active).is_none());
        assert!(presence.call(&json!({"status": "sleep"}), 0).is_error);
        assert!(permission_pending().contains(AWAY_MARK));
    }
}
