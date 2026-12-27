//! コアと画面が一緒に使う物の、ロックを持つハンドル。
//!
//! 描きながら頼む物（訳文、ファイルの確認、保存したファイルの中身）に使います。決まりは 2 つです。
//!
//! - ロックを持ったまま描かない。コアを別のスレッドで動かすと、描き終わるまでスマホへの返事が止まるため。
//! - 2 つのロックを同時に取らない。取る順番が食い違うと、両方が止まったままになるため。
//!
//! 同じスレッドが同じロックをもう一度取ると、待ったまま動かなくなります。気づけるよう、待たずに panic します。
//! デバッグビルドでは、別のロックを持ったまま取ったときも panic します。

use std::{
    cell::Cell,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

thread_local! {
    /// このスレッドが持っているロックの場所（持っていなければ 0）。
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// 複製しても同じ中身を指すハンドル。
#[derive(Default)]
pub(crate) struct Shared<T>(Arc<Mutex<T>>);

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Shared<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(value)))
    }

    /// 中身を使います。返した物を持っている間は描かず、使い終わったらすぐに手放します。
    pub(crate) fn lock(&self) -> Locked<'_, T> {
        let place = Arc::as_ptr(&self.0) as usize;
        let held = HELD.get();
        assert!(held != place, "同じロックを持ったまま、もう一度取りました");
        debug_assert!(held == 0, "別のロックを持ったまま取りました");
        let guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        HELD.set(place);
        Locked { guard, held }
    }
}

/// 使っている間の中身。
pub(crate) struct Locked<'a, T> {
    guard: MutexGuard<'a, T>,
    /// 取る前に持っていたロック（手放すときに戻す）。
    held: usize,
}

impl<T> Drop for Locked<'_, T> {
    fn drop(&mut self) {
        HELD.set(self.held);
    }
}

impl<T> Deref for Locked<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for Locked<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 複製しても同じ中身を使い_手放せばまた取れる() {
        let first = Shared::new(1);
        let second = first.clone();
        *first.lock() += 1;
        assert_eq!(*second.lock(), 2);
    }

    #[test]
    #[should_panic(expected = "同じロックを持ったまま")]
    fn 同じロックを二重に取ると_待たずに失敗する() {
        let shared = Shared::new(1);
        let _held = shared.lock();
        let _again = shared.clone().lock().to_string();
    }

    #[test]
    #[should_panic(expected = "別のロックを持ったまま")]
    fn 二つのロックを同時に取ると失敗する() {
        let (first, second) = (Shared::new(1), Shared::new(2));
        let _held = first.lock();
        let _other = second.lock();
    }
}
