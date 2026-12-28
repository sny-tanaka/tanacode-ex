//! 画面が [`crate::core::Core`] に頼む操作。
//!
//! 画面のまとまりごとにファイルを分け、それぞれの担当が自分のファイルに操作を加えます。スマホからの操作
//! （`crate::core::phone`）も、同じことをするならコアの同じ関数を呼びます。

mod channels;
mod input;
mod lists;
mod quit;
mod settings;
mod talk;
mod undo;
mod window;

pub(crate) use channels::{ChannelsCommand, ChannelsEffect};
pub(crate) use input::{
    CLICK_SHIELD_SECS, InputCommand, InputEffect, InputPlace, Returned, ReturnedFiles,
    ReturnedInput,
};
pub(crate) use lists::{ListsCommand, ListsEffect};
pub(crate) use quit::QuitCommand;
pub(crate) use settings::{
    ConnectionDraft, NewMember, SaveRefusal, Secret, SettingChange, SettingList, SettingsCommand,
    SettingsEffect,
};
pub(crate) use talk::{TalkCommand, TalkEffect};
pub(crate) use undo::{UndoAction, UndoCommand};
pub(crate) use window::WindowCommand;

use super::{Core, Failure, Shown};

/// 画面からの操作。
///
/// 相手は、番号ではなく ID で指します。コアが受け取るまでに、アーカイブや削除で相手が変わっていることがあるので、
/// 受け取った側でまだあるかを確かめます。返す物があるときは [`super::Effect`] で返します。
#[derive(Debug)]
pub(crate) enum Command {
    /// 一覧と受信箱、エディタ、ターミナル、ブラウザ。
    Lists(ListsCommand),
    /// チャンネルとスレッド。
    Channels(ChannelsCommand),
    /// 会話を読む側。
    Talk(TalkCommand),
    /// 入力欄から送る側。
    Input(InputCommand),
    /// 設定とダイアログ。
    Settings(SettingsCommand),
    /// 終了とアップデート。
    Quit(QuitCommand),
    /// 「元に戻す」のトースト。
    Undo(UndoCommand),
    /// ウィンドウ全体。
    Window(WindowCommand),
}

impl Command {
    /// 終了してよいと決めた後にも行うか。
    fn runs_while_leaving(&self) -> bool {
        matches!(
            self,
            Self::Quit(_)
                | Self::Input(InputCommand::SaveDrafts { .. })
                | Self::Settings(SettingsCommand::RenameUser { .. })
        )
    }
}

impl Core {
    /// 操作を行います。`shown` は、頼んだときの画面の様子。失敗は [`super::Effect`] でも知らせます。
    ///
    /// 終了してよいと決めた後は、保存と停止のほかは行いません（もう保存を済ませているので、始めた作業が残らない）。
    pub(crate) fn run(&mut self, command: Command, shown: &mut Shown) -> Result<(), Failure> {
        if self.quit.leaving && !command.runs_while_leaving() {
            return Ok(());
        }
        match command {
            Command::Lists(command) => self.run_lists(command, shown),
            Command::Channels(command) => self.run_channels(command, shown),
            Command::Talk(command) => self.run_talk(command, shown),
            Command::Input(command) => self.run_input(command, shown),
            Command::Settings(command) => self.run_settings(command, shown),
            Command::Quit(command) => {
                self.run_quit(command);
                Ok(())
            }
            Command::Undo(command) => self.run_undo(command, shown),
            Command::Window(command) => {
                self.run_window(command);
                Ok(())
            }
        }
    }
}
