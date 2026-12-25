//! macOS のメニューバー。アプリのメニューに「設定…」（⌘,）、「ファイル」に「新規チャンネル」（⌘N）、
//! 「編集」に「文字のまま貼り付け」（⌘⇧V）、「表示」に画面全体の拡大・縮小、
//! 「移動」にフォーカスの移動・会話とタブの切り替えなどを置きます（tanacode と同じく、設定はメイン画面ではなく
//! OS のメニューから開く）。項目とキーは `shortcuts::SHORTCUTS` の表から並べ、ここでは持ちません。
//! ほかの OS ではメニューバーを作らず、画面の左下の「設定」と Ctrl のショートカットで操作します。
//!
//! macOS では、キーの組み合わせがメニューにあると、OS がウインドウより先にメニューで受けます。
//! そのため Mac ではショートカットはメニューの項目として届き、[`MenuQueue`] に積んで、画面がキーで押したときと
//! 同じ `run_shortcut` に流します。待ち行列と、くり返しを捨てる決まりは OS に依らないので、どの OS でもテストします。

use crate::shortcuts::{self, Shortcut};
use std::sync::{Arc, Mutex};

/// メニューの文字（画面の言語で作ります）。
// メニューバーを作るのは macOS だけなので、ほかの OS では読みません。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct MenuTexts {
    pub about: String,
    pub services: String,
    pub hide: String,
    pub hide_others: String,
    pub show_all: String,
    pub quit: String,
    pub file: String,
    pub edit: String,
    pub view: String,
    pub go: String,
    pub window: String,
    pub minimize: String,
    pub zoom: String,
    pub fullscreen: String,
    pub help: String,
    pub guide: String,
    /// 使い方のページ（画面の言語の物）。
    pub guide_url: String,
    /// 表の各ショートカットの項目名（表の `text` のキーを訳したもの）。
    pub shortcuts: Vec<(Shortcut, String)>,
}

impl MenuTexts {
    // メニューバーを作るのは macOS だけなので、ほかの OS では読みません。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn shortcut(&self, id: Shortcut) -> &str {
        self.shortcuts
            .iter()
            .find(|(item, _)| *item == id)
            .map(|(_, text)| text.as_str())
            .unwrap_or_default()
    }
}

/// 画面から見たメニューバー（テストでは偽物に差し替える）。
pub(crate) trait MenuBar {
    /// メニューの文言を差し替えます（画面の言語を変えたとき）。
    fn set_texts(&self, texts: &MenuTexts);

    /// 画面とキーのある所に合わせて、行き先の無い項目を押せなくします（押せない項目はキーでも選ばれず、
    /// キーはメニューに取られずにウィンドウへ届く。⌘⇧V は入力欄の外ではターミナルやページに残す）。
    fn set_scene(&mut self, scene: shortcuts::Scene);
}

/// メニューから届いたショートカットの待ち行列。画面は毎フレーム [`MenuQueue::take`] で取り出します。
#[derive(Clone, Default)]
pub(crate) struct MenuQueue(Arc<Mutex<Vec<Shortcut>>>);

impl MenuQueue {
    /// メニューの項目が選ばれた。`repeated` は、押し続けて OS がくり返し送ってきたキーか。
    /// くり返さないショートカットのくり返しは捨て、積んだときだけ `true`。
    pub(crate) fn push(&self, id: Shortcut, repeated: bool) -> bool {
        if !shortcuts::accepts(id, repeated) {
            return false;
        }
        if let Ok(mut queue) = self.0.lock() {
            queue.push(id);
        }
        true
    }

    /// 前に見てから積まれたものを、選ばれた順に取ります。
    pub(crate) fn take(&self) -> Vec<Shortcut> {
        self.0
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{MenuBar, MenuQueue, MenuTexts};
    use crate::shortcuts::{self, Def, MenuPlace, Scene, Shortcut};
    use eframe::egui;
    use muda::{
        Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::{Accelerator, Code, Modifiers},
    };
    use std::sync::{Arc, Mutex};

    /// 表のキー（egui）と、メニューのキーの場所（muda）の対応。表で使うキーはみなここに置きます。
    pub(super) const KEY_CODES: &[(egui::Key, Code)] = &[
        (egui::Key::Num1, Code::Digit1),
        (egui::Key::Num2, Code::Digit2),
        (egui::Key::Num3, Code::Digit3),
        (egui::Key::Num4, Code::Digit4),
        (egui::Key::Num0, Code::Digit0),
        // muda は「+」のキーをテンキーの名前で受け取り、メニューには「⌘+」と出す。
        (egui::Key::Plus, Code::NumpadAdd),
        (egui::Key::Minus, Code::Minus),
        (egui::Key::A, Code::KeyA),
        (egui::Key::J, Code::KeyJ),
        (egui::Key::K, Code::KeyK),
        (egui::Key::N, Code::KeyN),
        (egui::Key::U, Code::KeyU),
        (egui::Key::V, Code::KeyV),
        (egui::Key::W, Code::KeyW),
        (egui::Key::Comma, Code::Comma),
        (egui::Key::Tab, Code::Tab),
        (egui::Key::ArrowUp, Code::ArrowUp),
        (egui::Key::ArrowDown, Code::ArrowDown),
    ];

    /// 表のキーを、メニューのキーの組み合わせに直したもの。対応に無いキーなら `None`。
    pub(super) fn accelerator(def: &Def) -> Option<Accelerator> {
        let &(_, code) = KEY_CODES.iter().find(|(key, _)| *key == def.key)?;
        let mut modifiers = Modifiers::empty();
        modifiers.set(Modifiers::META, def.mods.cmd);
        modifiers.set(Modifiers::CONTROL, def.mods.ctrl);
        modifiers.set(Modifiers::SHIFT, def.mods.shift);
        Some(Accelerator::new(modifiers, code))
    }

    /// 文言を書き換えられる物。
    enum Label {
        Menu(Submenu),
        Item(PredefinedMenuItem),
        Plain(MenuItem),
    }

    /// 文言のうち、その物に出す物。
    type TextOf = fn(&MenuTexts) -> &str;

    pub(crate) struct AppMenu {
        // 消すとメニューも消えるので持っておく。
        menu: Menu,
        window: Submenu,
        /// 表に無い項目とメニューの名前（言語を変えたときに書き換える）。
        labels: Vec<(Label, TextOf)>,
        /// 表から作った項目（画面に合わせて押せる・押せないを切り替える）。
        items: Vec<(Shortcut, MenuItem)>,
        /// 押せる・押せないを最後に合わせた画面。
        scene: Option<Scene>,
        /// 「使い方」の項目と、押したときに開くページ。
        guide: MenuItem,
        guide_url: Arc<Mutex<String>>,
    }

    /// 押し続けて OS がくり返し送ってきたキーで選ばれたか（メニューの知らせは、そのキーの出来事の中で届く）。
    fn repeated_key() -> bool {
        use objc2_app_kit::{NSApplication, NSEventType};
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return false;
        };
        NSApplication::sharedApplication(mtm)
            .currentEvent()
            .is_some_and(|event| event.r#type() == NSEventType::KeyDown && event.isARepeat())
    }

    impl AppMenu {
        /// メニューバーを作ります。アプリを作るとき（メインスレッド）に呼びます。
        pub(crate) fn install(
            texts: &MenuTexts,
            ctx: &egui::Context,
            queue: MenuQueue,
        ) -> Option<Self> {
            let this = Self::build(texts)?;
            this.menu.init_for_nsapp();
            this.window.set_as_windows_menu_for_nsapp();
            let ids: Vec<_> = this
                .items
                .iter()
                .map(|(id, item)| (item.id().clone(), *id))
                .collect();
            let ctx = ctx.clone();
            let (guide, guide_url) = (this.guide.id().clone(), this.guide_url.clone());
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                if event.id == guide {
                    let url = guide_url
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    ctx.open_url(egui::OpenUrl::new_tab(url));
                    ctx.request_repaint();
                    return;
                }
                let Some(&(_, id)) = ids.iter().find(|(menu_id, _)| *menu_id == event.id) else {
                    return;
                };
                if queue.push(id, repeated_key()) {
                    ctx.request_repaint();
                }
            })));
            Some(this)
        }

        /// メニューを組み立てます（まだメニューバーには出さない）。メインスレッドで呼びます。
        pub(crate) fn build(texts: &MenuTexts) -> Option<Self> {
            let items: Vec<(Shortcut, MenuItem)> = shortcuts::SHORTCUTS
                .iter()
                .map(|def| {
                    let item = MenuItem::new(texts.shortcut(def.id), true, accelerator(def));
                    (def.id, item)
                })
                .collect();
            let item_of = |def: &Def| {
                items
                    .iter()
                    .find(|(id, _)| *id == def.id)
                    .map(|(_, item)| item)
            };
            let separator = PredefinedMenuItem::separator;
            let app = Submenu::new("tanacode-ex", true);
            let mut labels: Vec<(Label, TextOf)> = Vec::new();
            let mut keep = |item: PredefinedMenuItem, text: TextOf| {
                labels.push((Label::Item(item.clone()), text));
                item
            };
            app.append(&keep(
                PredefinedMenuItem::about(Some(&texts.about), None),
                |texts| &texts.about,
            ))
            .ok()?;
            app.append(&separator()).ok()?;
            let file = Submenu::new(&texts.file, true);
            let edit = Submenu::new(&texts.edit, true);
            let view = Submenu::new(&texts.view, true);
            let go = Submenu::new(&texts.go, true);
            // 表の順に、置き場所のメニューへ足す。「移動」は組が変わるところに区切り線を引く。
            let mut group = None;
            for def in shortcuts::SHORTCUTS {
                let item = item_of(def)?;
                match def.place {
                    MenuPlace::App => app.append(item).ok()?,
                    MenuPlace::File => file.append(item).ok()?,
                    MenuPlace::Edit => edit.append(item).ok()?,
                    MenuPlace::View => view.append(item).ok()?,
                    MenuPlace::Go(this) => {
                        if group.is_some_and(|group| group != this) {
                            go.append(&separator()).ok()?;
                        }
                        group = Some(this);
                        go.append(item).ok()?;
                    }
                }
            }
            app.append(&separator()).ok()?;
            app.append(&keep(
                PredefinedMenuItem::services(Some(&texts.services)),
                |texts| &texts.services,
            ))
            .ok()?;
            app.append(&separator()).ok()?;
            app.append(&keep(
                PredefinedMenuItem::hide(Some(&texts.hide)),
                |texts| &texts.hide,
            ))
            .ok()?;
            app.append(&keep(
                PredefinedMenuItem::hide_others(Some(&texts.hide_others)),
                |texts| &texts.hide_others,
            ))
            .ok()?;
            app.append(&keep(
                PredefinedMenuItem::show_all(Some(&texts.show_all)),
                |texts| &texts.show_all,
            ))
            .ok()?;
            app.append(&separator()).ok()?;
            app.append(&keep(
                PredefinedMenuItem::quit(Some(&texts.quit)),
                |texts| &texts.quit,
            ))
            .ok()?;
            let window = Submenu::with_items(
                &texts.window,
                true,
                &[
                    &keep(
                        PredefinedMenuItem::minimize(Some(&texts.minimize)),
                        |texts| &texts.minimize,
                    ),
                    &keep(PredefinedMenuItem::maximize(Some(&texts.zoom)), |texts| {
                        &texts.zoom
                    }),
                    &separator(),
                    &keep(
                        PredefinedMenuItem::fullscreen(Some(&texts.fullscreen)),
                        |texts| &texts.fullscreen,
                    ),
                ],
            )
            .ok()?;
            let guide = MenuItem::new(&texts.guide, true, None);
            let help = Submenu::with_items(&texts.help, true, &[&guide]).ok()?;
            let menu = Menu::with_items(&[&app, &file, &edit, &view, &go, &window, &help]).ok()?;
            labels.extend([
                (Label::Menu(file), (|texts| &texts.file) as TextOf),
                (Label::Menu(edit), |texts| &texts.edit),
                (Label::Menu(view), |texts| &texts.view),
                (Label::Menu(go), |texts| &texts.go),
                (Label::Menu(window.clone()), |texts| &texts.window),
                (Label::Menu(help), |texts| &texts.help),
                (Label::Plain(guide.clone()), |texts| &texts.guide),
            ]);
            Some(Self {
                menu,
                window,
                labels,
                items,
                scene: None,
                guide,
                guide_url: Arc::new(Mutex::new(texts.guide_url.clone())),
            })
        }

        /// いまメニューに出している文言（`examples/app_menu.rs` で確かめる）。
        #[cfg(test)]
        #[allow(dead_code, reason = "examples/app_menu.rs だけが使う")]
        pub(crate) fn shown(&self) -> Vec<String> {
            let labels = self.labels.iter().map(|(label, _)| match label {
                Label::Menu(menu) => menu.text(),
                Label::Item(item) => item.text(),
                Label::Plain(item) => item.text(),
            });
            labels
                .chain(self.items.iter().map(|(_, item)| item.text()))
                .collect()
        }
    }

    impl MenuBar for AppMenu {
        fn set_texts(&self, texts: &MenuTexts) {
            for (label, text) in &self.labels {
                match label {
                    Label::Menu(menu) => menu.set_text(text(texts)),
                    Label::Item(item) => item.set_text(text(texts)),
                    Label::Plain(item) => item.set_text(text(texts)),
                }
            }
            *self
                .guide_url
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = texts.guide_url.clone();
            for (id, item) in &self.items {
                item.set_text(texts.shortcut(*id));
            }
        }

        fn set_scene(&mut self, scene: Scene) {
            if self.scene == Some(scene) {
                return;
            }
            self.scene = Some(scene);
            for (id, item) in &self.items {
                item.set_enabled(shortcuts::available(*id, scene));
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{MenuBar, MenuQueue, MenuTexts};
    use crate::shortcuts::Scene;
    use eframe::egui;

    pub(crate) struct AppMenu;

    impl AppMenu {
        pub(crate) fn install(
            _texts: &MenuTexts,
            _ctx: &egui::Context,
            _queue: MenuQueue,
        ) -> Option<Self> {
            None
        }
    }

    impl MenuBar for AppMenu {
        fn set_texts(&self, _texts: &MenuTexts) {}

        fn set_scene(&mut self, _scene: Scene) {}
    }
}

pub(crate) use imp::AppMenu;

#[cfg(test)]
mod tests {
    use super::MenuQueue;
    use crate::shortcuts::Shortcut;

    #[test]
    fn くり返しはくり返すものだけ積み_取り出すと空になる() {
        let queue = MenuQueue::default();
        assert!(queue.push(Shortcut::ToggleTerminal, false));
        // ⌘J を押し続けても、開け閉めはくり返さない。
        assert!(!queue.push(Shortcut::ToggleTerminal, true));
        assert!(!queue.push(Shortcut::FocusList, true));
        // タブの送りはくり返す。
        assert!(queue.push(Shortcut::NextTab, true));
        assert_eq!(
            queue.take(),
            vec![Shortcut::ToggleTerminal, Shortcut::NextTab]
        );
        assert!(queue.take().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn メニューのキーは表のキーと同じ() {
        use super::imp::{KEY_CODES, accelerator};
        use crate::shortcuts::{self, SHORTCUTS};
        use eframe::egui::Modifiers;
        use muda::accelerator::{Accelerator, Code, Modifiers as MenuModifiers};
        // 対応は 1 対 1。
        for (i, (key, code)) in KEY_CODES.iter().enumerate() {
            for (other_key, other_code) in &KEY_CODES[i + 1..] {
                assert!(key != other_key && code != other_code, "{key:?}");
            }
        }
        for def in SHORTCUTS {
            let accelerator = accelerator(def)
                .unwrap_or_else(|| panic!("{:?} のキーをメニューに出せない", def.id));
            let code = KEY_CODES
                .iter()
                .find(|(key, _)| *key == def.key)
                .map(|(_, code)| *code);
            assert_eq!(Some(accelerator.key()), code, "{:?}", def.id);
            // 修飾キー: メニューの組み合わせを押したとき、画面の判定でも同じ項目に当たる。
            let menu = accelerator.modifiers();
            let modifiers = Modifiers {
                alt: menu.contains(MenuModifiers::ALT),
                ctrl: menu.contains(MenuModifiers::CONTROL),
                shift: menu.contains(MenuModifiers::SHIFT),
                mac_cmd: menu.contains(MenuModifiers::META),
                command: menu.contains(MenuModifiers::META),
            };
            assert_eq!(
                shortcuts::matching(def.key, modifiers, true),
                Some(def.id),
                "{:?}",
                def.id
            );
        }
        // 表の各行のメニューのキーを、期待する場所（型）で書いて確かめる。
        let expected = [
            (Shortcut::FocusList, Code::Digit1),
            (Shortcut::FocusInput, Code::Digit2),
            (Shortcut::FocusSide, Code::Digit3),
            (Shortcut::FocusContent, Code::Digit4),
            (Shortcut::PreviousConversation, Code::ArrowUp),
            (Shortcut::NextConversation, Code::ArrowDown),
            (Shortcut::QuickSwitch, Code::KeyK),
            (Shortcut::NextUnread, Code::KeyU),
            (Shortcut::NextTab, Code::Tab),
            (Shortcut::PreviousTab, Code::Tab),
            (Shortcut::CloseTab, Code::KeyW),
            (Shortcut::ToggleTerminal, Code::KeyJ),
            (Shortcut::FocusQuestion, Code::KeyA),
            (Shortcut::NewChannel, Code::KeyN),
            (Shortcut::PastePlain, Code::KeyV),
            (Shortcut::ZoomReset, Code::Digit0),
            (Shortcut::ZoomIn, Code::NumpadAdd),
            (Shortcut::ZoomOut, Code::Minus),
            (Shortcut::OpenSettings, Code::Comma),
        ];
        assert_eq!(expected.len(), SHORTCUTS.len());
        for (id, code) in expected {
            let def = shortcuts::def_of(id).unwrap();
            assert_eq!(
                accelerator(def).map(|accelerator| accelerator.key()),
                Some(code),
                "{id:?}"
            );
        }
        let def = |id| shortcuts::def_of(id).unwrap();
        assert_eq!(
            accelerator(def(Shortcut::FocusList)),
            Some(Accelerator::new(MenuModifiers::META, Code::Digit1))
        );
        assert_eq!(
            accelerator(def(Shortcut::NextConversation)),
            Some(Accelerator::new(
                MenuModifiers::META | MenuModifiers::CONTROL,
                Code::ArrowDown
            ))
        );
    }
}
