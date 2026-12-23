//! 利用枠の上限で止まったエージェントを、枠が戻る時刻に自動で再開する決まり（tanacode の usage-limit-resume の移植）。
//!
//! 上限に当たったことは Provider のアダプターが型（`usage_limit::LimitHit`）で知らせ、ここでは時刻の計算だけを持ちます。
//! 再開は予約（`scheduled`、送り手は `By::UsageLimit`）として入れるので、データベースに残り、アプリを開き直しても読み戻します。
//! 時刻を待つ・手が空くのを待って送る・取り消す・今すぐ送る・時刻を過ぎていたら人に任せる、は予約の決まりのままです。

/// 枠が戻る時刻のこれだけあとに再開する（秒）。ちょうどの時刻では、まだ戻っていないことがあります。
pub(crate) const RESUME_DELAY_SECS: u64 = 60;
/// 戻る時刻が分からないとき、最初に待つ時間（秒）。続けて当たるたびに倍にします。
pub(crate) const UNKNOWN_WAIT_SECS: u64 = 30 * 60;
/// 戻る時刻が分からないときに待つ時間の上限（秒）。5 時間枠の長さ。
pub(crate) const MAX_UNKNOWN_WAIT_SECS: u64 = 5 * 60 * 60;
/// 戻る時刻がこれより先なら予約しません（秒）。週の枠（7 日）に余裕を足したもの。これより先の時刻は読み違いとみなします。
pub(crate) const MAX_RESUME_WAIT_SECS: u64 = 8 * 24 * 60 * 60;
/// 同じ時刻に再開するエージェントを、これだけずつずらす（秒）。戻った瞬間に一斉に動かないように、親（チャンネルマスター）を先にします。
pub(crate) const RESUME_STAGGER_SECS: u64 = 60;
/// 待つ時間を倍にする回数の上限（桁あふれを避けるため。`MAX_UNKNOWN_WAIT_SECS` にはこれより前に届きます）。
const MAX_DOUBLINGS: u32 = 16;

/// 再開する時刻（UNIX 秒）。`resets_at` は枠が戻る時刻、`retries` はこのエージェントが進まないまま続けて当たった回数
/// （初めてなら 0）。予約しないなら `None`。
///
/// - 戻る時刻が分かれば、その `RESUME_DELAY_SECS` あと。
/// - 分からない、またはもう過ぎている（それでも断られた）なら、`UNKNOWN_WAIT_SECS` から倍にしながら `MAX_UNKNOWN_WAIT_SECS` まで待つ。
/// - `MAX_RESUME_WAIT_SECS` より先なら予約しない。
pub(crate) fn resume_at(resets_at: Option<u64>, retries: u32, now: u64) -> Option<u64> {
    match resets_at.filter(|at| *at > now) {
        Some(at) if at - now > MAX_RESUME_WAIT_SECS => None,
        Some(at) => Some(at + RESUME_DELAY_SECS),
        None => {
            let wait = UNKNOWN_WAIT_SECS
                .saturating_mul(1u64 << retries.min(MAX_DOUBLINGS))
                .min(MAX_UNKNOWN_WAIT_SECS);
            Some(now + wait)
        }
    }
}

/// 同じ時刻（`base`）に再開する予約を並べ、それぞれの時刻を返します。`entries` は（予約の ID・親子の深さ・止まった順）。
/// 深さの浅い方（親）を先に、深さが同じなら先に止まった方を先にして、`RESUME_STAGGER_SECS` ずつずらします。
pub(crate) fn arrange(base: u64, mut entries: Vec<(String, u32, u64)>) -> Vec<(String, u64)> {
    entries.sort_by_key(|(_, depth, order)| (*depth, *order));
    entries
        .into_iter()
        .enumerate()
        .map(|(i, (id, ..))| (id, base + i as u64 * RESUME_STAGGER_SECS))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同じ時刻の再開は親を先に1分ずつずらす() {
        let entries = vec![
            ("child-1".to_owned(), 1, 1),
            ("parent".to_owned(), 0, 3),
            ("child-2".to_owned(), 1, 2),
        ];
        assert_eq!(
            arrange(NOW, entries),
            vec![
                ("parent".to_owned(), NOW),
                ("child-1".to_owned(), NOW + RESUME_STAGGER_SECS),
                ("child-2".to_owned(), NOW + 2 * RESUME_STAGGER_SECS),
            ]
        );
    }
    const NOW: u64 = 1_800_000_000;

    #[test]
    fn 戻る時刻が分かればその少しあとに再開する() {
        assert_eq!(
            resume_at(Some(NOW + 3_600), 0, NOW),
            Some(NOW + 3_600 + RESUME_DELAY_SECS)
        );
        // 続けて当たっても、時刻が分かればその時刻。
        assert_eq!(
            resume_at(Some(NOW + 3_600), 3, NOW),
            Some(NOW + 3_600 + RESUME_DELAY_SECS)
        );
    }

    #[test]
    fn 戻る時刻が分からなければ倍にしながら上限まで待つ() {
        assert_eq!(resume_at(None, 0, NOW), Some(NOW + UNKNOWN_WAIT_SECS));
        assert_eq!(resume_at(None, 1, NOW), Some(NOW + 2 * UNKNOWN_WAIT_SECS));
        assert_eq!(resume_at(None, 3, NOW), Some(NOW + 8 * UNKNOWN_WAIT_SECS));
        assert_eq!(resume_at(None, 4, NOW), Some(NOW + MAX_UNKNOWN_WAIT_SECS));
        assert_eq!(resume_at(None, 99, NOW), Some(NOW + MAX_UNKNOWN_WAIT_SECS));
        // もう過ぎた時刻は、分からないのと同じに扱う。
        assert_eq!(
            resume_at(Some(NOW - 10), 0, NOW),
            Some(NOW + UNKNOWN_WAIT_SECS)
        );
    }

    #[test]
    fn 先すぎる時刻は予約しない() {
        assert_eq!(
            resume_at(Some(NOW + MAX_RESUME_WAIT_SECS + 1), 0, NOW),
            None
        );
        assert!(resume_at(Some(NOW + MAX_RESUME_WAIT_SECS), 0, NOW).is_some());
    }
}
