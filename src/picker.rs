//! ファイルやフォルダの選択。`app` の子のモジュールです。
//!
//! 選択のシートは、画面のスレッドを止めずに開きます（`rfd::AsyncFileDialog`）。選択中もスマホへの応答、エージェントの
//! 作業、予約が進むので、結果が届くまでに対象が変わることがあります。
//!
//! 1. ボタンを押した所は、何のために選ぶか（[`Purpose`]）を `pick` に渡すだけです。
//! 2. 描き終わったあとに `open_picker` が 1 か所からシートを開きます。同時に開くのは 1 つだけです。
//! 3. 結果は `advance` から呼ぶ `settle_picker` が受け取り、対象を ID で探し直して反映します。

use super::composer::ComposerKey;
use super::*;

/// 選んだ物を入れる欄のあるダイアログや画面。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Form {
    /// 接続の設定フォルダ。
    Connection,
    /// チャンネルを編集するダイアログの作業フォルダ。
    ChannelEdit,
    /// チャンネルを編集するダイアログに足す、2 つ目以降の作業フォルダ。
    ChannelEditMore,
    /// チャンネルを作成するダイアログの作業フォルダ。
    ChannelDraft,
    /// チャンネルを作成するダイアログに足す、2 つ目以降の作業フォルダ。
    ChannelDraftMore,
    /// エージェント定義のアイコン。
    Definition,
    /// 自作のスタンプの画像。
    Stamp,
    /// 会話の書き出し。
    Export,
    /// プロフィールのダイアログのアイコン。
    ProfileDialog,
    /// 設定の「プロフィール」のアイコン。
    ProfilePage,
    /// 初回の案内のアイコン。
    ProfileStep,
}

/// 何のために選ぶか。対象は並びの位置ではなく ID で控えます。
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Purpose {
    /// エージェントの作業フォルダ。`run` は選び始めたときの最後の作業の ID。
    AgentFolder { agent: String, run: String },
    /// エージェントの追加フォルダ。
    AddedFolder { agent: String },
    /// チャンネルの作業フォルダ。
    ChannelFolder { channel: String },
    /// 初回の案内で選ぶ、最初のチャンネルの作業フォルダ。
    WelcomeFolder,
    /// 編集中の欄。`opening` が同じダイアログにだけ入れます。
    Field { form: Form, opening: u64 },
    /// 入力欄への添付。`channel` はその入力欄のあるチャンネル（エージェントの入力欄なら `None`）。
    Attach {
        key: ComposerKey,
        channel: Option<String>,
    },
    /// 会話の書き出し。中身は開く前に作っておきます。
    Export {
        opening: u64,
        name: String,
        html: String,
    },
    /// 添付ファイルの保存（元のファイルのパス）。
    SaveAttached { from: PathBuf },
}

/// 選び方。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Folder,
    File,
    Files,
    Save,
}

/// シートに渡す設定。
#[derive(PartialEq, Eq, Debug)]
struct Options {
    mode: Mode,
    title: Option<String>,
    /// 保存するファイルの最初の名前。
    name: Option<String>,
    /// 選べるファイルの種類（表示名と拡張子）。
    filter: Option<(String, Vec<&'static str>)>,
    directory: Option<PathBuf>,
}

impl Purpose {
    fn options(&self, l: &L10n) -> Options {
        let plain = |mode| Options {
            mode,
            title: None,
            name: None,
            filter: None,
            directory: None,
        };
        match self {
            Self::AgentFolder { .. }
            | Self::AddedFolder { .. }
            | Self::ChannelFolder { .. }
            | Self::WelcomeFolder => plain(Mode::Folder),
            Self::Field { form, .. } => match form {
                Form::Connection
                | Form::ChannelEdit
                | Form::ChannelEditMore
                | Form::ChannelDraft
                | Form::ChannelDraftMore
                | Form::Export => plain(Mode::Folder),
                Form::Definition
                | Form::Stamp
                | Form::ProfileDialog
                | Form::ProfilePage
                | Form::ProfileStep => Options {
                    filter: Some((l.t("avatar_images"), avatar::EXTENSIONS.to_vec())),
                    ..plain(Mode::File)
                },
            },
            Self::Attach { .. } => plain(Mode::Files),
            Self::Export { name, .. } => Options {
                title: Some(l.t("export_title")),
                name: Some(name.clone()),
                filter: Some(("HTML".to_owned(), vec!["html"])),
                directory: std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join("Downloads")),
                ..plain(Mode::Save)
            },
            Self::SaveAttached { from } => Options {
                name: from
                    .file_name()
                    .map(|name| crate::post_file::display_name(&name.to_string_lossy()).to_owned()),
                ..plain(Mode::Save)
            },
        }
    }
}

/// 選択の進み具合。
enum Stage {
    /// 押されたので、このフレームを描き終わったら開く。
    Asked,
    /// 開いていて、結果を待っている。キャンセルなら空の一覧が届く。
    Open(Receiver<Vec<PathBuf>>),
}

/// 進行中の選択と、ダイアログを開いた回数。
#[derive(Default)]
pub(super) struct Picker {
    current: Option<(Purpose, Stage)>,
    openings: HashMap<Form, u64>,
}

impl Picker {
    /// ダイアログを開いたことを記録します。前に開いたときの選択の結果は、もう入りません。
    pub(super) fn opened(&mut self, form: Form) {
        *self.openings.entry(form).or_default() += 1;
    }

    fn opening(&self, form: Form) -> u64 {
        self.openings.get(&form).copied().unwrap_or_default()
    }

    /// 選択中か（開く直前も含む）。
    pub(super) fn active(&self) -> bool {
        self.current.is_some()
    }

    /// シートを開いた代わりに、結果を届ける送り口を返します。
    #[cfg(test)]
    pub(super) fn open_for_test(&mut self) -> Sender<Vec<PathBuf>> {
        let (tx, rx) = mpsc::channel();
        let (_, stage) = self.current.as_mut().expect("選択を始めていない");
        *stage = Stage::Open(rx);
        tx
    }

    #[cfg(test)]
    pub(super) fn purpose_for_test(&self) -> Option<&Purpose> {
        self.current.as_ref().map(|(purpose, _)| purpose)
    }
}

/// 親にするウィンドウがあるか。無いまま開くと、`rfd` は画面のスレッドを止める開き方に戻ることがある。
#[cfg(target_os = "macos")]
fn has_window(frame: &eframe::Frame) -> bool {
    use raw_window_handle::HasWindowHandle as _;
    frame.window_handle().is_ok()
}

#[cfg(not(target_os = "macos"))]
fn has_window(_frame: &eframe::Frame) -> bool {
    true
}

impl TanacodeApp {
    /// 選択を始めます。既に選択中なら何もしません。
    pub(super) fn pick(&mut self, purpose: Purpose) {
        if self.picker.active() {
            return;
        }
        self.picker.current = Some((purpose, Stage::Asked));
        self.ctx.request_repaint();
    }

    /// 開いているダイアログ（`form`）の欄に入れる物を選びます。
    pub(super) fn pick_field(&mut self, form: Form) {
        let opening = self.picker.opening(form);
        self.pick(Purpose::Field { form, opening });
    }

    /// 入力欄（`key`）に添えるファイルを選びます。
    pub(super) fn pick_attachments(&mut self, key: ComposerKey) {
        let channel = self.draft_channel(&key);
        self.pick(Purpose::Attach { key, channel });
    }

    /// 作った HTML の保存先を選びます。
    pub(super) fn pick_export(&mut self, name: String, html: String) {
        let opening = self.picker.opening(Form::Export);
        self.pick(Purpose::Export {
            opening,
            name,
            html,
        });
    }

    /// 頼まれた選択のシートを、アプリのウィンドウに付けて開きます。開いたらすぐ戻ります。
    pub(super) fn open_picker(&mut self, frame: &eframe::Frame) {
        let Some((purpose, Stage::Asked)) = &self.picker.current else {
            return;
        };
        if !has_window(frame) {
            self.picker.current = None;
            self.notify_error(self.public.l.t("picker_failed"));
            return;
        }
        let options = purpose.options(&self.public.l);
        let mut dialog = rfd::AsyncFileDialog::new().set_parent(frame);
        if let Some(title) = options.title {
            dialog = dialog.set_title(title);
        }
        if let Some(name) = options.name {
            dialog = dialog.set_file_name(name);
        }
        if let Some((name, extensions)) = options.filter {
            dialog = dialog.add_filter(name, &extensions);
        }
        if let Some(directory) = options.directory {
            dialog = dialog.set_directory(directory);
        }
        // シートは、ここで呼んだ時点で画面のスレッドから開く。実行環境では結果だけを待つ。
        let (tx, rx) = crate::wake::channel();
        let public = self.snapshot();
        let one = |picked: Option<rfd::FileHandle>| -> Vec<PathBuf> {
            picked
                .into_iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        };
        match options.mode {
            Mode::Folder => {
                let picked = dialog.pick_folder();
                public.runtime.spawn(async move {
                    let _ = tx.send(one(picked.await));
                });
            }
            Mode::File => {
                let picked = dialog.pick_file();
                public.runtime.spawn(async move {
                    let _ = tx.send(one(picked.await));
                });
            }
            Mode::Save => {
                let picked = dialog.save_file();
                public.runtime.spawn(async move {
                    let _ = tx.send(one(picked.await));
                });
            }
            Mode::Files => {
                let picked = dialog.pick_files();
                public.runtime.spawn(async move {
                    let files = picked.await.unwrap_or_default();
                    let _ = tx.send(files.iter().map(|file| file.path().to_path_buf()).collect());
                });
            }
        }
        if let Some((_, stage)) = &mut self.picker.current {
            *stage = Stage::Open(rx);
        }
        // メニューの項目を、選択中の状態に合わせる。
        self.ctx.request_repaint();
    }

    /// 届いた結果を反映します。キャンセルなら何も変えません。
    pub(super) fn settle_picker(&mut self) {
        let Some((_, Stage::Open(rx))) = &self.picker.current else {
            return;
        };
        let paths = match rx.try_recv() {
            Ok(paths) => paths,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Vec::new(),
        };
        if let Some((purpose, _)) = self.picker.current.take()
            && !paths.is_empty()
        {
            self.apply_picked(purpose, paths);
        }
    }

    fn apply_picked(&mut self, purpose: Purpose, mut paths: Vec<PathBuf>) {
        if let Purpose::Attach { key, channel } = purpose {
            self.attach_picked(key, channel, paths);
            return;
        }
        let path = paths.swap_remove(0);
        match purpose {
            Purpose::AgentFolder { agent, run } => match self.present_agent(&agent) {
                None => self.notify_error(self.public.l.t("picker_agent_gone")),
                Some((_, agent)) if agent.busy || agent.input.run_id != run => {
                    self.notify_error(self.public.l.t("picker_agent_started"));
                }
                Some((index, _)) => self.set_agent_folder(index, path),
            },
            Purpose::AddedFolder { agent } => match self.present_agent(&agent) {
                None => self.notify_error(self.public.l.t("picker_agent_gone")),
                Some((_, target)) if target.workspace.is_none() => {
                    self.notify_error(self.public.l.t("added_folder_no_workspace"));
                }
                Some(_) => {
                    self.request(Command::Talk(TalkCommand::AddFolder { agent, path }));
                }
            },
            Purpose::ChannelFolder { channel } => match self.present_channel(&channel) {
                None => self.notify_error(self.public.l.t("picker_channel_gone")),
                Some(index) => {
                    self.set_channel_folder(index, path.clone());
                    // 「エージェントを追加」を開いていれば、新しいフォルダの定義を読み直す。
                    if let Some(adding) = &mut self.add_agents
                        && adding.channel == channel
                    {
                        adding.personas = persona::load(&path);
                        adding.error = None;
                    }
                }
            },
            Purpose::WelcomeFolder => {
                self.request(Command::Input(InputCommand::SetFirstFolder(path)));
            }
            Purpose::Field { form, opening } => {
                if self.picker.opening(form) == opening {
                    self.fill_field(form, path);
                }
            }
            Purpose::Export { opening, html, .. } => match crate::export::save(&path, &html) {
                Ok(()) => {
                    let text = self
                        .public
                        .l
                        .t("export_saved")
                        .replace("{path}", &path.to_string_lossy());
                    self.notify_ok(text);
                    if self.picker.opening(Form::Export) == opening {
                        self.exporting = None;
                    }
                }
                Err(error) => self.notify_failure("save_failed", error),
            },
            Purpose::SaveAttached { from } => self.save_attached(from, path),
            // 上で処理した。
            Purpose::Attach { .. } => {}
        }
    }

    /// ダイアログの欄に入れます。既に閉じていれば何もしません。
    fn fill_field(&mut self, form: Form, path: PathBuf) {
        match form {
            Form::Connection => {
                if let Some(form) = &mut self.connection_form {
                    form.claude_dir = path.to_string_lossy().into_owned();
                }
            }
            Form::ChannelEdit => {
                if let Some(editing) = &mut self.channel_edit {
                    editing.workspace = Some(path);
                }
            }
            Form::ChannelEditMore => {
                if let Some(editing) = &mut self.channel_edit {
                    editing.problem = None;
                    editing.folders.push(path);
                }
            }
            Form::ChannelDraft => {
                if let Some(draft) = &mut self.channel_draft {
                    draft.workspace = Some(path);
                }
            }
            Form::ChannelDraftMore => {
                if let Some(draft) = &mut self.channel_draft {
                    draft.problem = None;
                    draft.folders.push(path);
                }
            }
            Form::Definition => {
                if self.agent_profile.is_some()
                    && let Some(avatar) = self.import_avatar_image(&path)
                {
                    self.definition_icon = Some(avatar.id());
                }
            }
            Form::Stamp => {
                if let Some(mut draft) = self.stamp_window.take() {
                    self.import_stamp_image(&mut draft, &path);
                    self.stamp_window = Some(draft);
                }
            }
            Form::ProfileDialog => {
                if let Some(member) = self.profile.as_ref().map(|(member, _)| member.clone()) {
                    self.import_avatar(&member, &path);
                }
            }
            Form::ProfilePage => {
                if self.settings_page == Some(SettingsPage::Profile) {
                    self.import_avatar(&Member::User, &path);
                }
            }
            Form::ProfileStep => {
                if self.snapshot().channels.is_empty() && self.profile_step.is_open() {
                    self.import_avatar(&Member::User, &path);
                }
            }
            // 書き出しは `Purpose::Export` で扱う。
            Form::Export => {}
        }
    }

    /// 選んだファイルを、選び始めた入力欄に添えます。ほかの場所を表示していても、その場所の下書きに入れます。
    fn attach_picked(&mut self, key: ComposerKey, channel: Option<String>, paths: Vec<PathBuf>) {
        let present = match &key {
            ComposerKey::Agent(agent) => self.present_agent(agent).is_some(),
            ComposerKey::Channel(id) => self.present_channel(id).is_some(),
            ComposerKey::Thread(root) => channel
                .as_deref()
                .and_then(|id| self.present_channel(id))
                .is_some_and(|index| self.snapshot().channels[index].find_any(root).is_some()),
        };
        if !present {
            self.notify_error(self.public.l.t("picker_place_gone"));
            return;
        }
        let (shown, thread) = self.drafts.shown();
        let on_screen =
            matches!(key, ComposerKey::Agent(_)) || shown == Some(&key) || thread == Some(&key);
        if on_screen {
            self.attach_files(key, &paths);
            return;
        }
        // `attach_files` はフォルダのパスを表示中の入力欄に書くので、表示していない場所の分は下書きに入れる。
        let (folders, files): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.into_iter().partition(|path| path.is_dir());
        if !folders.is_empty() {
            let text = folders
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let fresh = self.drafts.add(&key, channel, &text);
            let quote = crate::judge::TextPart::quote(&text);
            self.note_inserted(&key, fresh, Some(vec![quote]));
            self.save_drafts();
        }
        self.attach_files(key, &files);
    }

    /// アーカイブしていないエージェント（ID）の、いまの位置と見出し。
    fn present_agent(&self, key: &str) -> Option<(usize, Arc<AgentHead>)> {
        let public = self.snapshot();
        let index = public.agents.iter().position(|agent| agent.key == key)?;
        let agent = Arc::clone(&public.agents[index]);
        (!agent.archived).then_some((index, agent))
    }

    /// アーカイブしていないチャンネル（ID）の、いまの位置。
    fn present_channel(&self, id: &str) -> Option<usize> {
        let public = self.snapshot();
        let index = public
            .channels
            .iter()
            .position(|channel| channel.id == id)?;
        (!public.channels[index].archived).then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 用途ごとに_選べる物と最初の名前を決める() {
        let l = L10n::load(false);
        let image = Purpose::Field {
            form: Form::Stamp,
            opening: 0,
        }
        .options(&l);
        assert_eq!(image.mode, Mode::File);
        assert_eq!(image.filter.unwrap().1, avatar::EXTENSIONS);
        let export = Purpose::Export {
            opening: 0,
            name: "work.html".to_owned(),
            html: String::new(),
        }
        .options(&l);
        assert_eq!(export.mode, Mode::Save);
        assert_eq!(export.name.as_deref(), Some("work.html"));
        assert_eq!(export.filter.unwrap().1, ["html"]);
        let folder = Purpose::WelcomeFolder.options(&l);
        assert_eq!((folder.mode, folder.filter), (Mode::Folder, None));
        let files = Purpose::Attach {
            key: ComposerKey::Agent(String::new()),
            channel: None,
        }
        .options(&l);
        assert_eq!((files.mode, files.filter), (Mode::Files, None));
    }
}
