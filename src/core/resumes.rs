//! 利用枠の上限とアップデートで止まった作業の、続きの予約。

use super::post_clock;
use crate::l10n::L10n;

pub(crate) fn usage_limit_notice(
    l: &L10n,
    resume: Option<u64>,
    resets_at: Option<u64>,
    now: u64,
) -> String {
    match (resume, resets_at.filter(|at| *at > now)) {
        (Some(at), _) => l
            .t("usage_limit_resume_at")
            .replace("{time}", &post_clock(at, now)),
        (None, Some(at)) => l
            .t("usage_limit_resets_at")
            .replace("{time}", &post_clock(at, now)),
        (None, None) => l.t("usage_limit_stopped"),
    }
}
