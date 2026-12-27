//! 画面が持つコア。
//!
//! 製品では専用のスレッドで動かします（[`CoreThread`]）。起動の処理が済むまでと、多くのテストでは、画面と同じスレッドで
//! 動かします（`local.rs`）。画面が使うメソッドはどちらも同じです。

use super::{
    Command, Core, Screen, Shown, Unsaved,
    public::Public,
    thread::{CoreThread, LastSave, Stopped, Update},
};
use crate::wake::Repaint;
use std::{sync::Arc, time::Duration};

pub(crate) enum CoreSide {
    /// 画面と同じスレッドで動く。
    Here(Box<Core>),
    Thread(Box<CoreThread>),
    /// 停止した。
    Gone,
}

impl From<Core> for CoreSide {
    fn from(core: Core) -> Self {
        Self::Here(Box::new(core))
    }
}

impl CoreSide {
    /// 専用のスレッドで動かし始めます。`public` には、公開したばかりのコアの状態を渡します。スレッドを作れなければ、理由を
    /// 返します（コアは残らないので、呼ぶ側は起動をやめる）。
    pub(crate) fn run_on_thread(
        &mut self,
        public: Arc<Public>,
        screen: Screen,
        repaint: Repaint,
        stop_groups: fn(),
    ) -> std::io::Result<()> {
        *self = match std::mem::replace(self, Self::Gone) {
            Self::Here(core) => {
                let thread = CoreThread::start(*core, public, screen, repaint, stop_groups)?;
                Self::Thread(Box::new(thread))
            }
            other => other,
        };
        Ok(())
    }

    fn thread(&self) -> Option<&CoreThread> {
        match self {
            Self::Thread(thread) => Some(thread),
            Self::Here(_) | Self::Gone => None,
        }
    }

    /// 操作を頼みます。コアが止まっていて頼めなければ偽を返します。
    pub(crate) fn request(&mut self, command: Command, shown: Shown) -> bool {
        match self {
            Self::Here(core) => {
                core.request(command, shown);
                true
            }
            Self::Thread(thread) => thread.request(command, shown),
            Self::Gone => false,
        }
    }

    /// 閉じてよいかを聞きます。続けて `look` を呼びます。答えは [`Update::quit`] で届きます。
    pub(crate) fn close(&mut self, unsaved: Unsaved, last_save: LastSave) {
        match self {
            Self::Here(core) => core.close(unsaved, last_save),
            Self::Thread(thread) => thread.close(unsaved, last_save),
            Self::Gone => {}
        }
    }

    /// 画面の今の様子を伝えます。
    pub(crate) fn look(&mut self, screen: Screen) {
        match self {
            Self::Here(core) => core.look(screen),
            Self::Thread(thread) => thread.look(screen),
            Self::Gone => {}
        }
    }

    /// 前に受け取った後に届いた物をまとめて受け取ります。`shown` には、画面が持っている公開した状態を渡します。
    pub(crate) fn take(&mut self, shown: &Arc<Public>) -> Update {
        match self {
            Self::Here(core) => core.take(shown),
            Self::Thread(thread) => thread.take(),
            Self::Gone => Update::default(),
        }
    }

    /// 閉じる要求の答えを待っているか。
    pub(crate) fn closing(&self) -> bool {
        self.thread().is_some_and(CoreThread::closing)
    }

    /// 閉じる要求の答えが `limit` を過ぎても来ないか。
    pub(crate) fn close_overdue(&self, limit: Duration) -> bool {
        self.thread()
            .is_some_and(|thread| thread.close_overdue(limit))
    }

    /// 答えをもう少し待つことにします。
    pub(crate) fn wait_more(&mut self) {
        if let Self::Thread(thread) = self {
            thread.wait_more();
        }
    }

    /// 画面に頼んだことが、受け取られずに残っているか。
    #[cfg(test)]
    pub(crate) fn has_effects(&self) -> bool {
        self.thread().is_some_and(CoreThread::has_effects)
    }

    /// 閉じる要求の答えが、受け取られずに残っているか。
    #[cfg(test)]
    pub(crate) fn answered(&self) -> bool {
        self.thread().is_some_and(CoreThread::answered)
    }

    /// 閉じる要求の答えを、`waited` だけ長く待ったことにします。
    #[cfg(test)]
    pub(crate) fn pretend_waited(&mut self, waited: Duration) {
        if let Self::Thread(thread) = self {
            thread.pretend_waited(waited);
        }
    }

    /// コアが panic で止まったか。
    pub(crate) fn crashed(&self) -> bool {
        self.thread().is_some_and(CoreThread::crashed)
    }

    /// 動いている物をすべて止めます。スレッドで動いていれば、終わりを `limit` まで待ちます。
    pub(crate) fn stop(&mut self, limit: Duration) -> Stopped {
        match std::mem::replace(self, Self::Gone) {
            Self::Here(mut core) => {
                core.shutdown();
                Stopped::Done
            }
            Self::Thread(thread) => thread.stop(limit),
            Self::Gone => Stopped::Done,
        }
    }
}

/// テストは、用意と確認のためにコアを直接使う。製品では使えず、画面が直接読み書きするとコンパイルが通らない。
#[cfg(test)]
impl std::ops::Deref for CoreSide {
    type Target = Core;

    fn deref(&self) -> &Core {
        match self {
            Self::Here(core) => core,
            Self::Thread(_) | Self::Gone => panic!("コアは、画面から直接使えない所で動いています"),
        }
    }
}

#[cfg(test)]
impl std::ops::DerefMut for CoreSide {
    fn deref_mut(&mut self) -> &mut Core {
        match self {
            Self::Here(core) => core,
            Self::Thread(_) | Self::Gone => panic!("コアは、画面から直接使えない所で動いています"),
        }
    }
}
