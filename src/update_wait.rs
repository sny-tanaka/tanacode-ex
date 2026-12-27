//! 止めずにアップデートするための待ち合わせ。
//!
//! 「アップデート」を押したとき作業中のエージェントがいれば、すぐには閉じず、全員に区切りで止める合図
//! （`CancelHandle::pause`）を出して、動いているツールを終えた所で止まるのを待ちます。
//! 全員の手が空いたら、止まったエージェントに「アップデートのあとに続ける」予約（`scheduled::By::Update`）を入れてから
//! 閉じ、入れ替えて起動し直したアプリがその予約を送って、止めた所から続けます。
//! ここには、だれに合図を出し、だれが止まったかの控えと、待ち合わせの上限だけを置きます（画面と予約は `app.rs`）。

use crate::permission::PermissionDetail;
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

/// 待ち合わせの上限（秒）。過ぎても勝手には止めず、ダイアログの文を変えて利用者に選ばせます。
/// 長めのビルドやテストが 1 つ終わるくらいの長さです。
pub(crate) const UPDATE_WAIT_LIMIT_SECS: f64 = 10.0 * 60.0;
/// 続きの予約を入れる時刻（今から何秒あとか）。予約は未来の時刻しか受けないので、いちばん近い 1 秒あと。
pub(crate) const RESUME_AFTER_SECS: u64 = 1;

/// 待ち合わせが終わったあとにすること。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterWait {
    /// 入れ替えて起動し直す（「再起動して更新」）。
    Relaunch,
    /// 入れ替えて閉じる（閉じるときに更新する設定 `update_on_quit` で閉じた）。続きは次に開いたとき。
    Quit,
    /// 入れ替えずに起動し直す（エージェントの `restart_app` で、新しい版が無いとき）。
    Restart,
}

/// 待ち合わせの帯と続きの予約の文（言語の表の名前）。
pub(crate) struct WaitTexts {
    pub note: &'static str,
    pub overdue: &'static str,
    pub cancel: &'static str,
    pub stop_now: &'static str,
    pub resume_prompt: &'static str,
    /// 待つ間（と閉じるまで）、入力欄の上に出す「送った依頼はあとで送る」。
    pub send_later: &'static str,
    /// 取っておいた依頼の一覧の見出しと、送るときの見出し。
    pub queue_title: &'static str,
    pub queued_header: &'static str,
    /// 圧縮は取っておけない、の知らせ。
    pub compact_later: &'static str,
}

impl AfterWait {
    /// 待ち終わったあとに起動し直すか。
    pub(crate) fn relaunches(self) -> bool {
        matches!(self, Self::Relaunch | Self::Restart)
    }

    /// この待ち合わせの文。
    pub(crate) fn texts(self) -> WaitTexts {
        match self {
            Self::Relaunch => WaitTexts {
                note: "update_wait_note",
                overdue: "update_wait_overdue",
                cancel: "update_wait_cancel",
                stop_now: "update_wait_now",
                resume_prompt: "update_resume_prompt",
                send_later: "update_send_later",
                queue_title: "update_queue_title",
                queued_header: "update_queued_header",
                compact_later: "update_compact_later",
            },
            Self::Quit => WaitTexts {
                note: "update_wait_note_quit",
                overdue: "update_wait_overdue_quit",
                cancel: "update_wait_cancel_quit",
                stop_now: "update_wait_now_quit",
                resume_prompt: "update_resume_prompt",
                send_later: "update_send_later_quit",
                queue_title: "update_queue_title_quit",
                queued_header: "update_queued_header",
                compact_later: "update_compact_later",
            },
            Self::Restart => WaitTexts {
                note: "restart_wait_note",
                overdue: "restart_wait_overdue",
                cancel: "restart_wait_cancel",
                stop_now: "restart_wait_now",
                resume_prompt: "restart_resume_prompt",
                send_later: "restart_send_later",
                queue_title: "restart_queue_title",
                queued_header: "restart_queued_header",
                compact_later: "restart_compact_later",
            },
        }
    }
}

/// アップデートの前の待ち合わせ。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UpdateWait {
    /// 待ち合わせが終わったあとにすること。
    pub(crate) after: AfterWait,
    /// 待ち始めた画面の時刻（秒）。
    started: f64,
    /// 区切りで止める合図を出したエージェント（保存用の ID）。
    asked: BTreeSet<String>,
    /// 合図のあとに止まった（区切りで止まったか、すぐ止めた）エージェント。アップデートのあとに続けます。
    stopped: BTreeSet<String>,
    /// 上限を過ぎたことをウインドウで知らせたか。
    alerted: bool,
}

impl UpdateWait {
    pub(crate) fn new(now: f64, after: AfterWait) -> Self {
        Self {
            after,
            started: now,
            asked: BTreeSet::new(),
            stopped: BTreeSet::new(),
            alerted: false,
        }
    }

    /// 合図を出したことを控えます。初めてなら真。
    pub(crate) fn ask(&mut self, key: &str) -> bool {
        self.asked.insert(key.to_owned())
    }

    /// 合図を出したエージェント。
    pub(crate) fn asked_keys(&self) -> Vec<String> {
        self.asked.iter().cloned().collect()
    }

    /// 合図を出したエージェントか。
    pub(crate) fn asked(&self, key: &str) -> bool {
        self.asked.contains(key)
    }

    /// 合図を出したエージェントが止まった（区切りで止まったか、すぐ止めた）。合図を出していなければ何もせず偽を返します。
    pub(crate) fn note_stopped(&mut self, key: &str) -> bool {
        let asked = self.asked.contains(key);
        if asked {
            self.stopped.insert(key.to_owned());
        }
        asked
    }

    /// 合図のあと、止まらずにターンを終えた（終わったか失敗した）。続ける必要は無いので外します。
    pub(crate) fn note_ended(&mut self, key: &str) {
        self.stopped.remove(key);
    }

    /// 人が自分で止めた（止めるボタン）。人の止める意思を優先し、アップデートのあとに続けません。
    pub(crate) fn withdraw(&mut self, key: &str) {
        self.asked.remove(key);
        self.stopped.remove(key);
    }

    /// 上限を過ぎたか。
    pub(crate) fn overdue(&self, now: f64) -> bool {
        now - self.started >= UPDATE_WAIT_LIMIT_SECS
    }

    /// 上限を過ぎたことを、まだ知らせていなければ真（1 度だけ）。
    pub(crate) fn take_alert(&mut self, now: f64) -> bool {
        let alert = self.overdue(now) && !self.alerted;
        self.alerted |= alert;
        alert
    }

    /// 待ち始めてからの分（切り上げない）。
    pub(crate) fn minutes(&self, now: f64) -> u64 {
        ((now - self.started).max(0.0) / 60.0) as u64
    }

    /// 続けるエージェント（止まったもの）。
    pub(crate) fn into_stopped(self) -> Vec<String> {
        self.stopped.into_iter().collect()
    }
}

/// 続きの予約に持ち越す、1 回だけの許可（中身と、許してからの時間）を JSON の配列にします。
/// 待つ間に確認のカードへ「許可」で答えても、許可はメモリにしかないので、起動し直すと消えてしまう。
/// 予約と一緒に保存し、起動し直したあとにそのエージェントの Permission Engine へ戻します。
/// 許した時刻は壊れない壁時計（UNIX 秒）で残し、閉じていた間も期限（`GRANT_TTL`）に数えます。
/// `grants` は（中身、許してからの時間）、`now` は今の UNIX 秒。
pub(crate) fn grants_to_json(grants: &[(PermissionDetail, Duration)], now: u64) -> String {
    Value::Array(
        grants
            .iter()
            .map(|(detail, age)| {
                json!({
                    "detail": crate::card::detail_to_value(detail),
                    "granted_at": now.saturating_sub(age.as_secs()),
                })
            })
            .collect(),
    )
    .to_string()
}

/// `grants_to_json` の逆で、（中身、許してからの時間）を返します。許してから `now` までが期限を超えたもの
/// （閉じていた間も数える）と、読めない許可は捨てます（許可が無くても、確認がもう一度出るだけで安全な側に倒れる）。
pub(crate) fn grants_from_json(text: &str, now: u64) -> Vec<(PermissionDetail, Duration)> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let detail = crate::card::detail_from_value(&item["detail"])?;
            let granted_at = item["granted_at"].as_u64()?;
            // 今より未来に許した（時計が戻った・壊れた値）なら、経過を数えられないので戻さない。
            let age = Duration::from_secs(now.checked_sub(granted_at)?);
            (age < crate::permission::GRANT_TTL).then_some((detail, age))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 持ち越す許可は中身と時間を保ったまま読み戻し_読めないものは捨てる() {
        let grants = vec![
            (
                PermissionDetail::Command {
                    command: "cargo test".to_owned(),
                    timeout_secs: 120,
                    background: false,
                },
                Duration::from_secs(30),
            ),
            (
                PermissionDetail::Edit {
                    path: "src/a.rs".to_owned(),
                    old: "a".to_owned(),
                    new: "b".to_owned(),
                    occurrences: 1,
                },
                Duration::from_secs(5),
            ),
        ];
        let saved = grants_to_json(&grants, 1_000_000);
        assert_eq!(grants_from_json(&saved, 1_000_000), grants);
        // 閉じていた間も数える: 100 秒あとに戻すと、許してからの時間は 100 秒延びる。
        assert_eq!(
            grants_from_json(&saved, 1_000_100)[0].1,
            Duration::from_secs(130)
        );
        // 期限を超えたもの（何日もあとに開いた）は戻さない。古い方（30 秒前に許した）から先に切れる。
        let ttl = crate::permission::GRANT_TTL.as_secs();
        assert_eq!(grants_from_json(&saved, 1_000_000 + ttl - 29).len(), 1);
        assert!(grants_from_json(&saved, 1_000_000 + ttl + 3 * 86_400).is_empty());
        // 許した時刻が今より未来（時計が戻った）なら戻さない。
        assert!(grants_from_json(&saved, 1_000_000 - 31).is_empty());
        assert!(grants_from_json("[]", 0).is_empty());
        assert!(grants_from_json("壊れた", 0).is_empty());
        assert!(grants_from_json(r#"[{"detail":{"type":"?"},"granted_at":1}]"#, 1).is_empty());
    }

    #[test]
    fn 合図を出したエージェントが止まったものだけを続ける() {
        let mut wait = UpdateWait::new(0.0, AfterWait::Relaunch);
        assert!(wait.ask("a"));
        assert!(!wait.ask("a"));
        wait.ask("b");
        wait.ask("c");
        wait.note_stopped("a");
        wait.note_stopped("b");
        // 合図を出していないエージェントは続けない。
        wait.note_stopped("x");
        // 止まらずに終えたものは続けない（止まったあとに別の依頼で終えたときも）。
        wait.note_ended("b");
        wait.note_ended("c");
        assert!(wait.asked("c"));
        assert!(!wait.asked("x"));
        assert_eq!(wait.into_stopped(), vec!["a".to_owned()]);
    }

    #[test]
    fn 人が自分で止めたエージェントは続けない() {
        let mut wait = UpdateWait::new(0.0, AfterWait::Relaunch);
        wait.ask("a");
        wait.ask("b");
        wait.withdraw("a");
        // 止めたあとに届く中止の知らせは、止まったに数えない。
        wait.note_stopped("a");
        wait.note_stopped("b");
        // 区切りで止まったあとに人が止めても（止まったあとの止めるボタン）、続けない。
        wait.withdraw("b");
        assert!(wait.into_stopped().is_empty());
    }

    #[test]
    fn 上限を過ぎたら一度だけ知らせる() {
        let mut wait = UpdateWait::new(100.0, AfterWait::Relaunch);
        assert!(!wait.overdue(100.0 + UPDATE_WAIT_LIMIT_SECS - 1.0));
        assert!(!wait.take_alert(100.0 + UPDATE_WAIT_LIMIT_SECS - 1.0));
        assert!(wait.overdue(100.0 + UPDATE_WAIT_LIMIT_SECS));
        assert!(wait.take_alert(100.0 + UPDATE_WAIT_LIMIT_SECS));
        assert!(!wait.take_alert(100.0 + UPDATE_WAIT_LIMIT_SECS + 5.0));
        assert_eq!(wait.minutes(100.0 + 150.0), 2);
    }
}
