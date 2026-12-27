//! 自分（人）の名前とアイコンを決める画面の部品（`app` の子のモジュール）。
//!
//! 入れる欄と投稿の見本（`profile_fields`）は 1 つで、初めての起動の案内の 1 番目のステップ・設定の「プロフィール」・
//! 左下のメニューのプロフィールの窓が同じ物を使います。保存先も同じ `user_profile`（`Settings::user_name`・
//! `user_icon`）で、名前を確かめて変えるのは `TanacodeApp::rename_user`、アイコンは `set_avatar` だけです。
//!
//! 名前は、エージェントへの依頼の文（「The user is @名前」）に入り、つないだモデルに渡ります。だから OS の氏名は
//! 欄のはじめの値に出すだけで、人が決めるまで保存せず、どこにも渡しません。

use super::*;
use crate::tokens::TextRole;

/// 初めての起動の案内の「あなたの名前とアイコン」のステップ。
#[derive(Default)]
pub(super) struct ProfileStep {
    /// 書きかけの名前。
    draft: String,
    /// はじめに欄に出した名前（OS の氏名から。無ければ空）。人が触ったかを見分ける。
    suggested: String,
    /// 欄を開いているか。決めたら閉じて、見本だけにする。
    open: bool,
}

impl ProfileStep {
    /// まだ名前を決めていなければ欄を開いて始めます。
    pub(super) fn new(user_name: &str) -> Self {
        Self {
            open: user_name == settings::DEFAULT_USER_NAME,
            ..Self::default()
        }
    }

    /// 欄のはじめの値を入れます（まだ決めていないときだけ）。
    pub(super) fn suggest(&mut self, name: String) {
        if self.open {
            self.draft.clone_from(&name);
            self.suggested = name;
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// 名前が決まったので欄を閉じ、書きかけと候補を捨てます。
    pub(super) fn close(&mut self) {
        *self = Self::default();
    }

    /// 人が欄の名前を書き換えたか。
    fn touched(&self) -> bool {
        self.draft != self.suggested
    }
}

/// 案内のステップで押されたもの。
#[derive(Default)]
pub(super) struct ProfileStepAction {
    input: ProfileInput,
    decide: bool,
    /// 名前を決めずに先へ進む（既定の名前のまま）。
    skip: bool,
    pub(super) reopen: bool,
}

/// 名前とアイコンの欄に添える説明。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProfileNotes<'a> {
    /// 初めての起動の案内。欄だけにし、使えない名前の理由だけを出す。
    Welcome,
    /// プロフィールのダイアログ（使える文字の説明と投稿の見本）。
    Dialog,
    /// 設定のページ。上に加えて、名前がいつ保存されるかの説明。
    Settings(&'a str),
}

/// 名前とアイコンの欄で起きたこと。
#[derive(Default)]
pub(super) struct ProfileInput {
    /// 選んだアイコン（`Some(None)` は既定に戻す）。
    avatar: Option<Option<Avatar>>,
    /// 画像のファイルから選ぶ。
    import: bool,
    /// 名前の欄で Enter を押した。
    pub(super) entered: bool,
    /// 名前の欄にフォーカスがある。
    focused: bool,
    /// 名前の欄で Esc を押した。
    escaped: bool,
}

/// 氏名を空白で区切らずに書く字か（かな・漢字・ハングル）。
fn is_unspaced(char: char) -> bool {
    matches!(u32::from(char),
        0x3005..=0x3007 // 々・〆・〇
        | 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F // かな
        | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF // 漢字
        | 0xAC00..=0xD7AF) // ハングル
}

/// OS の氏名から、名前（メンションに使える字だけ）の候補を作ります。使える字が無ければ `None`。
/// 空白の区切りは、英字（é などアクセントの付いた字も）どうしならハイフンでつなぎ、日本語などが入っていれば詰めます。
fn name_from_full(full: &str) -> Option<String> {
    use unicode_normalization::UnicodeNormalization as _;
    // 字とアクセントが分かれた形なら 1 字にまとめる（分かれたままだと、アクセントが名前の字から外れて落ちる）。
    let full: String = full.nfc().collect();
    let words: Vec<String> = full
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|&char| channel::is_name_char(char))
                .collect::<String>()
        })
        .filter(|word| !word.is_empty())
        .collect();
    let joint = if words.iter().any(|word| word.chars().any(is_unspaced)) {
        ""
    } else {
        "-"
    };
    let name: String = words
        .join(joint)
        .chars()
        .take(channel::MAX_NAME_CHARS)
        .collect();
    channel::valid_name(&name).then_some(name)
}

/// この Mac のユーザーの氏名から作った名前の候補。端末の中のユーザーの情報を読むだけで、通信はしません。
/// 本物の起動（`TanacodeApp::new`）からだけ呼び、テストと写真では読みません。
#[cfg(unix)]
pub(super) fn suggested_name() -> Option<String> {
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: 渡す領域はどれもこの関数の間は生きていて、長さも正しい。
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    // SAFETY: 成功したので `found` は埋まった `entry` を指し、字は `buffer` の中にある。
    let gecos = unsafe { (*found).pw_gecos };
    if gecos.is_null() {
        return None;
    }
    // SAFETY: `pw_gecos` は 0 で終わる字。
    let text = unsafe { std::ffi::CStr::from_ptr(gecos) }.to_string_lossy();
    // Linux などでは、氏名のあとに「,部屋,電話」が続く。
    name_from_full(text.split(',').next().unwrap_or_default())
}

#[cfg(not(unix))]
pub(super) fn suggested_name() -> Option<String> {
    None
}

impl TanacodeApp {
    /// 自分の名前として使えるか確かめ、そろえた名前（前後の空白と頭の `@` を除き、空なら既定の名前）を返します。
    /// どのチャンネルのエージェント（アーカイブしたものも含む）とも、大文字と小文字・全角と半角の違いを除いて重ならない
    /// ようにします（`channel::same_name`。今の名前のままなら確かめない）。メンションの相手は
    /// 投稿するときに名前から決めるので、同じ名前だと、どちらに宛てたのか決められないためです。
    pub(super) fn check_user_name(&self, name: &str) -> Result<String, String> {
        let name = name.trim().trim_start_matches('@');
        let name = if name.is_empty() {
            settings::DEFAULT_USER_NAME
        } else {
            name
        };
        if name == self.core.user_name() {
            return Ok(name.to_owned());
        }
        if !channel::valid_name(name) {
            return Err(self.core.l.t("name_invalid"));
        }
        let taken = self
            .core
            .agents
            .iter()
            .any(|agent| channel::same_name(&agent.name, name))
            || self
                .core
                .archived_agents
                .values()
                .any(|agent| !agent.departed && channel::same_name(&agent.name, name));
        if taken {
            return Err(self.core.l.t("name_taken_by_agent").replace("{name}", name));
        }
        Ok(name.to_owned())
    }

    /// アイコンと名前の欄。自分のときは、使えない名前の理由も出します。欄の下の説明と投稿の見本は `notes` で選びます。
    pub(super) fn profile_fields(
        &self,
        ui: &mut Ui,
        member: &Member,
        draft: &mut String,
        notes: ProfileNotes<'_>,
    ) -> ProfileInput {
        let mut input = ProfileInput::default();
        let (current, _) = self.core.avatar_of(member);
        widgets::form_label(ui, &self.core.l.t("profile_icon"), None);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(tokens::AV_64), Sense::hover());
            self.paint_avatar(ui, rect, member);
            ui.vertical(|ui| {
                if icon_text_button(ui, Icon::Folder, &self.core.l.t("avatar_import")).clicked() {
                    input.import = true;
                }
                if icon_text_button(ui, Icon::Undo, &self.core.l.t("avatar_reset")).clicked() {
                    input.avatar = Some(None);
                }
            });
        });
        ui.add_space(tokens::SP_8);
        let shape = avatar::Shape::of(member);
        if let Some(picked) = self.avatar_grid(ui, "profile_avatars", shape, Some(&current)) {
            input.avatar = Some(Some(picked));
        }
        ui.add_space(tokens::SP_12);
        widgets::form_label(ui, &self.core.l.t("profile_name"), None);
        let is_user = *member == Member::User;
        let error = is_user.then(|| self.check_user_name(draft).err()).flatten();
        let width = ui.available_width();
        let mut field = TextField::single(draft)
            .id_salt("profile_name")
            .width(width)
            .error(error.is_some());
        if is_user {
            field = field.hint(settings::DEFAULT_USER_NAME);
        }
        let edit = field.show(ui);
        input.focused = edit.has_focus();
        input.entered = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        input.escaped = edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape));
        match error {
            Some(error) => widgets::form_error(ui, &error),
            None if notes == ProfileNotes::Welcome => {}
            None if is_user => widgets::form_help(
                ui,
                &self
                    .core
                    .l
                    .t("profile_name_note_user")
                    .replace("{name}", settings::DEFAULT_USER_NAME),
            ),
            None => widgets::form_help(ui, &self.core.l.t("profile_name_note")),
        }
        if let ProfileNotes::Settings(saved_when) = notes {
            widgets::form_help(ui, saved_when);
        }
        if is_user && notes != ProfileNotes::Welcome {
            widgets::form_label(ui, &self.core.l.t("profile_preview"), None);
            self.profile_preview(ui, draft);
        }
        input
    }

    /// 同梱のアイコンの格子。`current` と同じものを選んだ形にし、押したものを返します。
    fn avatar_grid(
        &self,
        ui: &mut Ui,
        id_salt: &str,
        shape: avatar::Shape,
        current: Option<&Avatar>,
    ) -> Option<Avatar> {
        let label = self.core.l.t("avatar_template");
        widgets::grid_picker(
            ui,
            id_salt,
            GridKind::Avatar,
            avatar::TEMPLATES,
            |template| current == Some(&Avatar::Template(template)),
            |template| label.replace("{n}", &(template + 1).to_string()),
            |ui, rect, template| {
                avatar::paint(
                    ui,
                    rect,
                    (&Avatar::Template(template), shape),
                    template,
                    &self.avatar_textures,
                    None,
                );
            },
        )
        .clicked
        .map(Avatar::Template)
    }

    /// テンプレを作る・直す窓の、アイコンを選ぶ欄。`icon`（`Avatar::id` の形）を書き換え、画像を取り込む
    /// ボタンが押されたかを返します。選んでいない間は、どれも選んだ形にしません（チャンネルに追加したエージェントは、それぞれの ID から
    /// 決まる別の顔になるので、窓の見本と同じ顔を選んだように見せないため）。
    pub(super) fn template_icon_field(&self, ui: &mut Ui, icon: &mut Option<String>) -> bool {
        let current = icon.as_deref().and_then(Avatar::from_id);
        widgets::form_label(ui, &self.core.l.t("profile_icon"), None);
        let shape = avatar::Shape::Square;
        if let Some(picked) = self.avatar_grid(ui, "template_avatars", shape, current.as_ref()) {
            *icon = Some(picked.id());
        }
        let mut import = false;
        ui.horizontal(|ui| {
            import = icon_text_button(ui, Icon::Folder, &self.core.l.t("avatar_import")).clicked();
            // 選んでいなければ、戻す物が無い。
            let reset = ui
                .add_enabled_ui(current.is_some(), |ui| {
                    icon_text_button(ui, Icon::Undo, &self.core.l.t("avatar_reset"))
                })
                .inner;
            if reset.clicked() {
                *icon = None;
            }
        });
        widgets::form_help(ui, &self.core.l.t("template_icon_note"));
        import
    }

    /// 自分の投稿の見え方の見本（投稿の行と同じ、アバター 36・名前・時刻・本文）。使えない名前の間は、今の名前で出します。
    fn profile_preview(&self, ui: &mut Ui, draft: &str) {
        let name = self
            .check_user_name(draft)
            .unwrap_or_else(|_| self.core.user_name().to_owned());
        let label = |role: TextRole, text: String, color| {
            egui::Label::new(RichText::new(text).font(role.font()).color(color)).selectable(false)
        };
        Frame::new()
            .fill(theme::BG_PANEL)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .corner_radius(tokens::radius(tokens::R_MD))
            .inner_margin(Margin::same(tokens::SP_12 as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_12;
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::splat(tokens::AV_36), Sense::hover());
                    self.paint_avatar(ui, rect, &Member::User);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = tokens::SP_2;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = tokens::SP_8;
                            ui.add(label(
                                TextRole::ChatStrong,
                                format!("@{name}"),
                                theme::TEXT_HEADING,
                            ));
                            let now = store::now_secs();
                            ui.add(label(
                                TextRole::Caption,
                                post_clock(now, now),
                                theme::TEXT_SECONDARY,
                            ));
                        });
                        ui.add(wrapped(
                            TextRole::Chat,
                            self.core.l.t("profile_preview_body"),
                            theme::TEXT_PRIMARY,
                        ));
                    });
                });
            });
    }

    /// 欄で選んだアイコンを保存します（選んだらすぐ）。画像のファイルは、欄のある `form` に結び付けて選びます。
    pub(super) fn apply_profile_avatar(
        &mut self,
        member: &Member,
        input: &ProfileInput,
        form: picker::Form,
    ) {
        if let Some(avatar) = input.avatar.clone() {
            self.set_avatar(member, avatar);
        }
        if input.import {
            self.pick_field(form);
        }
    }

    /// 案内の「あなたの名前とアイコン」のステップの中身。
    pub(super) fn profile_step_body(
        &self,
        ui: &mut Ui,
        step: &mut ProfileStep,
    ) -> ProfileStepAction {
        let input = self.profile_fields(ui, &Member::User, &mut step.draft, ProfileNotes::Welcome);
        let mut action = ProfileStepAction {
            input,
            ..ProfileStepAction::default()
        };
        ui.add_space(tokens::SP_8);
        let ready = self.check_user_name(&step.draft).is_ok();
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), tokens::CTL_MD),
            Layout::right_to_left(Align::Center),
            |ui| {
                action.decide = ui
                    .add_enabled_ui(ready, |ui| {
                        text_button(
                            ui,
                            Icon::Check,
                            &self.core.l.t("welcome_profile_decide"),
                            ButtonTone::Primary,
                        )
                    })
                    .inner
                    .clicked();
                action.skip = text_button(
                    ui,
                    Icon::ArrowRight,
                    &self.core.l.t("welcome_profile_skip"),
                    ButtonTone::Quiet,
                )
                .clicked();
            },
        );
        action.decide |= ready && action.input.entered;
        action
    }

    pub(super) fn apply_profile_step(&mut self, action: &ProfileStepAction) {
        self.apply_profile_avatar(&Member::User, &action.input, picker::Form::ProfileStep);
        if action.decide {
            self.decide_profile_step();
        }
        if action.skip {
            self.profile_step.close();
        }
        if action.reopen {
            self.profile_step.draft = self.core.user_name().to_owned();
            self.profile_step.suggested = self.profile_step.draft.clone();
            self.profile_step.open = true;
            self.picker.opened(picker::Form::ProfileStep);
        }
    }

    /// 案内の欄の名前を決めます。使えない名前なら理由を出して偽を返します。
    fn decide_profile_step(&mut self) -> bool {
        let name = self.profile_step.draft.clone();
        let decided = self.rename_user(&name);
        if decided {
            // 今の名前のまま決めたときも閉じる。
            self.profile_step.close();
        }
        decided
    }

    /// 案内からチャンネルを作る前に、人が書いたまま決めていない名前を決めます。触っていなければ飛ばしたとみなし、
    /// 既定の名前のままにします（OS の氏名の候補を、人が決めないうちに使わない）。先へ進めないなら偽。
    pub(super) fn settle_profile_step(&mut self) -> bool {
        !self.profile_step.open || !self.profile_step.touched() || self.decide_profile_step()
    }

    /// 設定の「プロフィール」。アイコンは選んだら、名前は欄を離れたら保存します。
    pub(super) fn profile_page(&mut self, ui: &mut Ui) {
        let mut draft = match self.settings_profile.take() {
            Some(draft) => draft,
            None => {
                self.picker.opened(picker::Form::ProfilePage);
                self.core.user_name().to_owned()
            }
        };
        ui.add_space(tokens::SP_4);
        section_title(ui, self.core.l.t("profile_title"));
        let saved_when = self.core.l.t("profile_saved_when");
        let input = self.profile_fields(
            ui,
            &Member::User,
            &mut draft,
            ProfileNotes::Settings(&saved_when),
        );
        self.apply_profile_avatar(&Member::User, &input, picker::Form::ProfilePage);
        if input.escaped {
            // 打ちかけだけを捨てる。同じ Esc で窓まで閉じないよう、ここで使い切る。
            draft = self.core.user_name().to_owned();
            ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        }
        // 使えない名前は、欄の下に理由を出したまま残す（毎フレームのトーストにしない）。
        if !input.focused && draft != self.core.user_name() && self.check_user_name(&draft).is_ok()
        {
            self.rename_user(&draft);
            draft = self.core.user_name().to_owned();
        }
        self.settings_profile = Some(draft);
    }

    /// 設定の「プロフィール」を離れるとき（ほかのページ・窓を閉じる）に、書きかけの名前を保存します。
    /// 使えない名前なら理由をトーストで出して、変えません。
    pub(super) fn leave_profile_page(&mut self) {
        if let Some(draft) = self.settings_profile.take() {
            self.rename_user(&draft);
        }
    }

    /// アプリを終えるとき、設定の「プロフィール」で打ちかけの名前が使えるなら保存します（案内の書きかけは、決めていない
    /// ので保存しない）。
    pub(super) fn save_profile_on_exit(&mut self) {
        if let Some(draft) = self.settings_profile.take()
            && self.check_user_name(&draft).is_ok()
        {
            self.rename_user(&draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 氏名から_メンションに使える名前の候補を作る() {
        for (full, name) in [
            ("山田 花子", Some("山田花子")),
            ("山田　花子", Some("山田花子")),
            ("Hanako Yamada", Some("Hanako-Yamada")),
            ("Sean O'Brien Jr.", Some("Sean-OBrien-Jr")),
            ("hanako", Some("hanako")),
            ("José García", Some("José-García")),
            // 字とアクセントが分かれた形でも同じ。
            ("Jose\u{301} Garci\u{301}a", Some("José-García")),
            ("Zoë 花子", Some("Zoë花子")),
            ("@ ! ?", None),
            ("  ", None),
            ("", None),
        ] {
            assert_eq!(name_from_full(full).as_deref(), name, "{full}");
        }
        let long = name_from_full(&"あ".repeat(80)).unwrap();
        assert_eq!(long.chars().count(), channel::MAX_NAME_CHARS);
    }

    #[test]
    fn 候補は_もう名前を決めた人には入れない() {
        let mut fresh = ProfileStep::new(settings::DEFAULT_USER_NAME);
        fresh.suggest("hanako".to_owned());
        assert!(fresh.is_open() && !fresh.touched());
        assert_eq!(fresh.draft, "hanako");
        let mut decided = ProfileStep::new("taro");
        decided.suggest("hanako".to_owned());
        assert!(!decided.is_open());
        assert_eq!(decided.draft, "");
    }
}
