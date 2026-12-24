//! テストで、裏の仕事が終わるのを待つ所。決めた回数や時間が過ぎたら終わったとみなすと、混んでいるときに落ちるので、終わった
//! ことそのもの（`done`）を見ます。`LIMIT` は、いつまでも終わらないテストを止めるためだけの上限で、テストの結果を決める
//! 物ではありません。

use std::time::{Duration, Instant};

pub(crate) const LIMIT: Duration = Duration::from_secs(60);

/// `done` が真になるまで、少しずつ待ちます。画面のテストでは、`done` の中で描き直します。
#[track_caller]
pub(crate) fn until(what: &str, mut done: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !done() {
        assert!(begun.elapsed() < LIMIT, "待っても終わらない: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 終わったら抜ける繰り返しに使う、上限までの回数（`for _ in tries()`）。`until` の形に書けない所（await する・見た物を
/// 返す）で、決めた回数の代わりに使います。抜けたあとに、終わったことを確かめます。
pub(crate) fn tries() -> impl Iterator<Item = ()> {
    let begun = Instant::now();
    std::iter::from_fn(move || (begun.elapsed() < LIMIT).then_some(()))
}
