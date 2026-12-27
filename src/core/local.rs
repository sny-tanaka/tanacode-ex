//! コアを画面と同じスレッドで動かすときの受け渡し。
//!
//! 画面が使うのは、送る側の [`Core::request`]、[`Core::close`]、[`Core::look`] と、受け取る側の [`Core::take`] です。
//! 名前と役目は [`super::thread::CoreThread`] と同じなので、専用のスレッドに替えても画面の書き方は変わりません。
//! こちらは、頼まれたその場で行います。

use super::{
    Command, Core, Screen, Shown, Unsaved, public::Public, thread::LastSave, thread::Update,
};
use std::sync::Arc;

/// 画面が持つコア。上の 4 つだけを使えるので、画面が状態を直接読み書きするとコンパイルが通りません。
#[cfg(not(test))]
pub(crate) struct ScreenCore(Core);

/// テストは、用意と確認のためにコアを直接使います。
#[cfg(test)]
pub(crate) type ScreenCore = Core;

#[cfg(not(test))]
impl ScreenCore {
    pub(crate) fn request(&mut self, command: Command, shown: Shown) {
        self.0.request(command, shown);
    }

    pub(crate) fn close(&mut self, unsaved: Unsaved, last_save: LastSave) {
        self.0.close(unsaved, last_save);
    }

    pub(crate) fn look(&mut self, screen: Screen) {
        self.0.look(screen);
    }

    pub(crate) fn take(&mut self, shown: &Arc<Public>) -> Update {
        self.0.take(shown)
    }
}

/// 画面がまだ受け取っていない答えと、次の [`Core::look`] で判定する閉じる要求。
#[derive(Default)]
pub(super) struct Local {
    close: Option<(Unsaved, LastSave)>,
    update: Update,
}

impl Core {
    /// 起動の準備を終えたコアを、画面に渡します。
    pub(crate) fn for_screen(self) -> ScreenCore {
        #[cfg(not(test))]
        return ScreenCore(self);
        #[cfg(test)]
        self
    }

    /// 操作を頼みます。失敗は `Effect` で届きます。
    pub(crate) fn request(&mut self, command: Command, mut shown: Shown) {
        let _ = self.run(command, &mut shown);
    }

    /// 閉じてよいかを聞きます。続けて `look` を呼ぶと判定し、答えは [`Update::quit`] で届きます。
    pub(crate) fn close(&mut self, unsaved: Unsaved, last_save: LastSave) {
        self.local.close = Some((unsaved, last_save));
    }

    /// 画面の今の様子を伝え、処理を 1 回進めます。
    pub(crate) fn look(&mut self, mut screen: Screen) {
        let last_save = self.local.close.take().map(|(unsaved, last_save)| {
            screen.close = Some(unsaved);
            last_save
        });
        let stepped = self.step_and_close(screen, last_save, crate::store::now_secs());
        self.local.update.files_changed |= stepped.files_changed;
        self.local.update.quit = stepped.quit;
    }

    /// 前に受け取った後に届いた物を、まとめて受け取ります。`shown` は、画面が持っている公開した状態です。
    pub(crate) fn take(&mut self, shown: &Arc<Public>) -> Update {
        let mut public = Arc::clone(shown);
        self.update_public(&mut public);
        Update {
            public: (!Arc::ptr_eq(shown, &public)).then_some(public),
            effects: self.take_effects(),
            wait: self.take_wait(),
            ..std::mem::take(&mut self.local.update)
        }
    }
}
