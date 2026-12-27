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
    cell::{Cell, RefCell},
    ops::{Deref, DerefMut, Index, IndexMut},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

thread_local! {
    /// このスレッドの番号（アプリの中で重ならず、0 にならない）。
    static THREAD: u64 = {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    };
    /// このスレッドが持っているロックの数。
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// 複製しても同じ中身を指すハンドル。
#[derive(Default)]
pub(crate) struct Shared<T>(Arc<Slot<T>>);

#[derive(Default)]
struct Slot<T> {
    value: Mutex<T>,
    /// ロックを持っているスレッドの番号（だれも持っていなければ 0）。自分の番号になるのは、自分が持っている間だけ。
    owner: AtomicU64,
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// 中身ではなく、同じ物を指しているかを比べます。
impl<T> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Shared<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(Slot {
            value: Mutex::new(value),
            owner: AtomicU64::new(0),
        }))
    }

    /// 中身を使います。返した物を持っている間は描かず、使い終わったらすぐに手放します。
    pub(crate) fn lock(&self) -> Locked<'_, T> {
        let me = THREAD.with(|thread| *thread);
        assert!(
            self.0.owner.load(Ordering::Relaxed) != me,
            "同じロックを持ったまま、もう一度取りました"
        );
        debug_assert!(HELD.get() == 0, "別のロックを持ったまま取りました");
        let guard = self.0.value.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.owner.store(me, Ordering::Relaxed);
        HELD.set(HELD.get() + 1);
        Locked {
            guard,
            owner: &self.0.owner,
        }
    }
}

/// 使っている間の中身。
pub(crate) struct Locked<'a, T> {
    guard: MutexGuard<'a, T>,
    owner: &'a AtomicU64,
}

impl<T> Drop for Locked<'_, T> {
    fn drop(&mut self) {
        // `guard` を手放す（この後）より先に、持っていないことにする。
        self.owner.store(0, Ordering::Relaxed);
        HELD.set(HELD.get() - 1);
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

/// コアだけが書き換え、画面には読むだけの `Arc` を渡す物。
///
/// 書き換えようとした時点で、画面に渡した分と分かれます（`Arc::make_mut`）。渡した分と同じ `Arc` のままなら変わって
/// いないので、変えたことを知らせ忘れることがありません。書き換えなくても `&mut` で使うと中身を複製するので、
/// 毎フレーム通る所では、変えると分かってから使います。
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Kept<T>(Arc<T>);

impl<T> Kept<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// 画面に渡す分。
    pub(crate) fn share(&self) -> Arc<T> {
        Arc::clone(&self.0)
    }

    /// `shared` を渡した後に、書き換えていないか。
    pub(crate) fn is(&self, shared: &Arc<T>) -> bool {
        Arc::ptr_eq(&self.0, shared)
    }
}

impl<T> Deref for Kept<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Kept<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

/// 書き換えたかもしれない位置を覚える並び。公開するときに、変わっていない物を比べずに済ませます。
///
/// 1 件を書き換えられる形で借りると（`list[index].name = …`、`&mut list[index]`）、その位置を覚えます。並び全体を借りると
/// （`push`、`iter_mut` など）、全部が変わったかもしれないとします。借りるだけで覚えるので、**毎フレーム通る所では、先に
/// 読んで、変えると分かってから借ります。**
#[derive(Debug)]
pub(crate) struct Tracked<T> {
    items: Vec<T>,
    touched: RefCell<Touched>,
}

/// 前に取り出した後に、書き換えたかもしれない位置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Touched {
    All,
    /// 重なりは無く、多くても `TOUCHED_MAX` 件。
    Some(Vec<usize>),
}

/// これより多く触ったら、位置を覚えるのをやめて全部を比べる。
const TOUCHED_MAX: usize = 16;

impl Default for Touched {
    fn default() -> Self {
        Self::Some(Vec::new())
    }
}

impl Touched {
    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Self::Some(places) if places.is_empty())
    }

    fn add(&mut self, place: usize) {
        if let Self::Some(places) = self
            && !places.contains(&place)
        {
            if places.len() < TOUCHED_MAX {
                places.push(place);
            } else {
                *self = Self::All;
            }
        }
    }
}

impl<T> Tracked<T> {
    /// 書き換えたかもしれない位置を取り出し、覚えを空にします。
    pub(crate) fn take_touched(&self) -> Touched {
        self.touched.take()
    }
}

impl<T> From<Vec<T>> for Tracked<T> {
    fn from(items: Vec<T>) -> Self {
        Self {
            items,
            touched: RefCell::new(Touched::All),
        }
    }
}

/// 並びを丸ごと取り出した（`std::mem::take`）後の空の並びも、変わった物として扱います。
impl<T> Default for Tracked<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T> Deref for Tracked<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.items
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        *self.touched.get_mut() = Touched::All;
        &mut self.items
    }
}

impl<T> Index<usize> for Tracked<T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        &self.items[index]
    }
}

impl<T> IndexMut<usize> for Tracked<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.touched.get_mut().add(index);
        &mut self.items[index]
    }
}

impl<'a, T> IntoIterator for &'a Tracked<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Tracked<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// 書き換えられる形で借りた回数を数える入れ物。複製できない物が変わったかを、中身を比べずに見分けます。
#[derive(Default)]
pub(crate) struct Counted<T> {
    value: T,
    revision: u64,
}

impl<T> Counted<T> {
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
}

impl<T> Deref for Counted<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Counted<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.revision += 1;
        &mut self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 書き換えられる形で借りた位置だけを覚え_並びを変えると全部とする() {
        let mut list = Tracked::from(vec![1; 40]);
        assert_eq!(list.take_touched(), Touched::All);
        assert_eq!(list[3] + list.iter().sum::<i32>(), 41);
        assert!(list.take_touched().is_none());
        list[3] = 2;
        list[1] += 1;
        list[3] += 1;
        assert_eq!(list.take_touched(), Touched::Some(vec![3, 1]));
        assert!(list.take_touched().is_none());
        for index in 0..=TOUCHED_MAX {
            list[index] = 0;
        }
        assert_eq!(list.take_touched(), Touched::All);
        list.push(1);
        assert_eq!(list.take_touched(), Touched::All);
        assert_eq!(std::mem::take(&mut list).len(), 41);
        assert_eq!(list.take_touched(), Touched::All);
    }

    #[test]
    fn 書き換えると_渡した分と分かれ_渡した分は変わらない() {
        let mut kept = Kept::new(vec![1]);
        let shared = kept.share();
        assert!(kept.is(&shared));
        kept.push(2);
        assert!(!kept.is(&shared));
        assert_eq!((&*kept, &*shared), (&vec![1, 2], &vec![1]));
    }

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
    fn 別のスレッドが持っている間は_待ってから取る() {
        let shared = Shared::new(1);
        let held = shared.lock();
        let waiting = std::thread::spawn({
            let shared = shared.clone();
            move || *shared.lock()
        });
        drop(held);
        assert_eq!(waiting.join().unwrap(), 1);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "別のロックを持ったまま")]
    fn 二つのロックを同時に取ると失敗する() {
        let (first, second) = (Shared::new(1), Shared::new(2));
        let _held = first.lock();
        let _other = second.lock();
    }
}
