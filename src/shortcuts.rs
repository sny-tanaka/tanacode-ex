//! アプリ全体のキーボードショートカット（tanacode の shared/shortcuts.ts に当たるもの）。
//!
//! 表は macOS の書き方（⌘・⌃）で持ち、ほかの OS では ⌘ を Ctrl、⌃⌘ を Ctrl+Alt に読み替えます。
//! 修飾キーは表のものと過不足なく同じときだけ当たります（⌥ を足したものなどは、ほかの操作に残します）。
//! キーは英字・数字・矢印・Tab だけにします（記号のキーは配列で場所が違うため）。ただし設定の ⌘, は
//! macOS の決まりなので、どの配列でも同じ場所にあるカンマを使います。表示の倍率の ⌘+・⌘-・⌘0 も macOS の決まりです。
//! どれも ⌘ か ⌃ と組み合わせ、字の欄の標準のキー（⌘C・⌘Z・⌘←・⌃A など）とは重ねません。
//! 入力欄の「文字のまま貼り付け」（⌘⇧V）も、メニューに並べるためここに置きます。
//! 表はメニューバー（`app_menu`）の正本でもあり、各行がどのメニューに、どの文言で並ぶかも持ちます。

use eframe::egui::{Event, ImeEvent, Key, Modifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Shortcut {
    /// 左の一覧（チャンネルとエージェント）の、選んでいる行に移る。
    FocusList,
    /// 入力欄に移る。
    FocusInput,
    /// 横のパネル（エクスプローラー・検索・ソース管理など、開いているもの）に移る。
    FocusSide,
    /// 広い所の中身（エディタ・ターミナル・ブラウザの、開いているもの）に移る。
    FocusContent,
    /// チャンネルを作る窓を開く。
    NewChannel,
    /// ターミナルのタブを開く・閉じる。
    ToggleTerminal,
    /// 左の一覧の 1 つ上の会話へ。
    PreviousConversation,
    /// 左の一覧の 1 つ下の会話へ。
    NextConversation,
    /// 右のタブを次へ。
    NextTab,
    /// 右のタブを前へ。
    PreviousTab,
    /// エディタのタブを閉じる。
    CloseTab,
    /// 答えを待っている会話へ。
    FocusQuestion,
    /// 名前を打って、チャンネル・エージェント・受信箱へ移る窓を開く（⌘K。ターミナルにキーがあるときは譲る）。
    QuickSwitch,
    /// 次の未読のあるチャンネルへ（メンションのある所を先に）。
    NextUnread,
    /// 設定の窓を開く。
    OpenSettings,
    /// 入力欄に、クリップボードの文を文字のまま貼る（長くてもチップにしない）。
    PastePlain,
    /// 画面全体の表示の倍率を上げる。
    ZoomIn,
    /// 画面全体の表示の倍率を下げる。
    ZoomOut,
    /// 画面全体の表示の倍率を 100% に戻す。
    ZoomReset,
}

/// メニューバーのどこに置くか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MenuPlace {
    /// アプリのメニュー（「設定…」）。
    App,
    /// 「ファイル」のメニュー。
    File,
    /// 「編集」のメニュー。
    Edit,
    /// 「表示」のメニュー。
    View,
    /// 「移動」のメニュー。違う組の間に区切り線を引きます。
    Go(GoGroup),
}

/// 「移動」のメニューの組（区切り線で分けるまとまり）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GoGroup {
    /// 欄の間の移動（⌘1〜⌘4）。
    Panes,
    /// 会話の送り。
    Conversations,
    /// タブ。
    Tabs,
    /// ターミナル。
    Terminal,
    /// 答えを待っている会話。
    Question,
}

/// 表のキーに添える修飾キー（macOS の書き方）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Mods {
    pub cmd: bool,
    pub ctrl: bool,
    pub shift: bool,
}

const CMD: Mods = Mods {
    cmd: true,
    ctrl: false,
    shift: false,
};
const SHIFT_CMD: Mods = Mods { shift: true, ..CMD };
const CTRL_CMD: Mods = Mods { ctrl: true, ..CMD };
const CTRL: Mods = Mods {
    cmd: false,
    ctrl: true,
    shift: false,
};
const CTRL_SHIFT: Mods = Mods {
    shift: true,
    ..CTRL
};

pub(crate) struct Def {
    pub id: Shortcut,
    pub key: Key,
    pub mods: Mods,
    /// メニューに出す文言のキー（`assets/locales` の）。
    pub text: &'static str,
    pub place: MenuPlace,
}

const fn def(id: Shortcut, key: Key, mods: Mods, text: &'static str, place: MenuPlace) -> Def {
    Def {
        id,
        key,
        mods,
        text,
        place,
    }
}

use GoGroup::{Conversations, Panes, Question, Tabs, Terminal};
use MenuPlace::{App, Edit, File, Go, View};

/// ショートカットの正本。キーの判定・画面の書き方・メニューバーの項目は、みなこの表から作ります。
/// 並びはメニューに並べる順です（「移動」の同じ組は続けて並べます）。
pub(crate) const SHORTCUTS: &[Def] = &[
    def(
        Shortcut::FocusList,
        Key::Num1,
        CMD,
        "shortcut_focus_list",
        Go(Panes),
    ),
    def(
        Shortcut::FocusInput,
        Key::Num2,
        CMD,
        "shortcut_focus_input",
        Go(Panes),
    ),
    def(
        Shortcut::FocusSide,
        Key::Num3,
        CMD,
        "shortcut_focus_side",
        Go(Panes),
    ),
    def(
        Shortcut::FocusContent,
        Key::Num4,
        CMD,
        "shortcut_focus_content",
        Go(Panes),
    ),
    def(
        Shortcut::PreviousConversation,
        Key::ArrowUp,
        CTRL_CMD,
        "shortcut_previous_conversation",
        Go(Conversations),
    ),
    def(
        Shortcut::NextConversation,
        Key::ArrowDown,
        CTRL_CMD,
        "shortcut_next_conversation",
        Go(Conversations),
    ),
    def(
        Shortcut::QuickSwitch,
        Key::K,
        CMD,
        "shortcut_quick_switch",
        Go(Conversations),
    ),
    def(
        Shortcut::NextUnread,
        Key::U,
        SHIFT_CMD,
        "shortcut_next_unread",
        Go(Conversations),
    ),
    def(
        Shortcut::NextTab,
        Key::Tab,
        CTRL,
        "shortcut_next_tab",
        Go(Tabs),
    ),
    def(
        Shortcut::PreviousTab,
        Key::Tab,
        CTRL_SHIFT,
        "shortcut_previous_tab",
        Go(Tabs),
    ),
    def(
        Shortcut::CloseTab,
        Key::W,
        CMD,
        "shortcut_close_tab",
        Go(Tabs),
    ),
    def(
        Shortcut::ToggleTerminal,
        Key::J,
        CMD,
        "shortcut_toggle_terminal",
        Go(Terminal),
    ),
    def(
        Shortcut::FocusQuestion,
        Key::A,
        SHIFT_CMD,
        "shortcut_focus_question",
        Go(Question),
    ),
    def(
        Shortcut::NewChannel,
        Key::N,
        CMD,
        "shortcut_new_channel",
        File,
    ),
    def(
        Shortcut::PastePlain,
        Key::V,
        SHIFT_CMD,
        "shortcut_paste_plain",
        Edit,
    ),
    def(
        Shortcut::ZoomReset,
        Key::Num0,
        CMD,
        "shortcut_zoom_reset",
        View,
    ),
    def(Shortcut::ZoomIn, Key::Plus, CMD, "shortcut_zoom_in", View),
    def(
        Shortcut::ZoomOut,
        Key::Minus,
        CMD,
        "shortcut_zoom_out",
        View,
    ),
    def(
        Shortcut::OpenSettings,
        Key::Comma,
        CMD,
        "settings_open",
        App,
    ),
];

/// 表の行。
pub(crate) fn def_of(id: Shortcut) -> Option<&'static Def> {
    SHORTCUTS.iter().find(|def| def.id == id)
}

/// 押し続けたときにくり返すもの（順に送るものだけ。開け閉めや閉じるものはくり返しません）。
pub(crate) fn repeats(id: Shortcut) -> bool {
    matches!(
        id,
        Shortcut::NextTab
            | Shortcut::PreviousTab
            | Shortcut::PreviousConversation
            | Shortcut::NextConversation
            | Shortcut::ZoomIn
            | Shortcut::ZoomOut
    )
}

/// 届いたショートカットを動かすか。押し続けて OS がくり返し送ってきたもの（`repeated`）は、
/// くり返すものだけ通します（キーで押したときも、Mac でメニューに届いたときも同じ決まり）。
pub(crate) fn accepts(id: Shortcut, repeated: bool) -> bool {
    !repeated || repeats(id)
}

/// 欄の移動（⌘1〜⌘4）。IME で変換している間は動かさず（変換中の字を置いて欄から出ないように）、
/// 内蔵ブラウザのページにキーがあるときは、ページより先に拾います（ページから出られなくならないように）。
pub(crate) fn moves_focus(id: Shortcut) -> bool {
    matches!(
        id,
        Shortcut::FocusList | Shortcut::FocusInput | Shortcut::FocusSide | Shortcut::FocusContent
    )
}

/// 内蔵ブラウザのページにキーがあるとき、ページに渡す前に拾うショートカット（macOS の書き方で照らす）。
/// ページがキーを使ってしまっても、⌘1〜⌘4 でほかの欄へ出られるようにします。
pub(crate) fn page_shortcut(key: Key, modifiers: Modifiers) -> Option<Shortcut> {
    matching(key, modifiers, true).filter(|&id| moves_focus(id))
}

/// 出来事を見て、IME で変換している途中かを更新します（変換中の字が出ている間だけ `true`）。
pub(crate) fn ime_composing(mut composing: bool, events: &[Event]) -> bool {
    for event in events {
        if let Event::Ime(ime) = event {
            composing = match ime {
                ImeEvent::Preedit { text, .. } => !text.is_empty(),
                ImeEvent::Commit(_) => false,
                // egui はもう送らないが、送る統合もあるので、IME が切れたら変換も終わったとみなす。
                #[allow(
                    deprecated,
                    reason = "古い統合が送る Disabled も、変換の終わりとして受ける"
                )]
                ImeEvent::Disabled => false,
                _ => composing,
            };
        }
    }
    composing
}

/// いま出ている画面。画面によって、行き先の無いショートカットは効かせません（メニューでも灰色にする）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Screen {
    /// 初めての起動の案内（チャンネルがまだ無い）。
    Welcome,
    /// ふだんの画面。
    Main,
}

/// いまの画面と、キーのある所。どのショートカットが効くか（メニューで押せるか）を決めます。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Scene {
    pub screen: Screen,
    /// 入力欄（Composer の本文）にキーがあるか。
    pub in_composer: bool,
    /// ターミナルの画面にキーがあるか。
    pub in_terminal: bool,
    /// 窓（egui のモーダル。ダイアログ・設定・⌘P・⌘K の窓など）が開いているか。
    pub modal: bool,
    /// エディタの画像のタブが ⌘+ と ⌘- を画像の拡大・縮小に使うか。
    pub image_zoom: bool,
    /// ファイルやフォルダを選ぶシートを開いているか。
    pub picking: bool,
}

impl Scene {
    /// `composer_focused`: egui の入力欄にフォーカスがあるか。`page_has_keys`: 内蔵ブラウザのページがキーを
    /// 受け取っているか（このときは egui のフォーカスが残っていても、キーは入力欄に入らないので入力欄の外とみなす）。
    pub(crate) fn new(screen: Screen, composer_focused: bool, page_has_keys: bool) -> Self {
        Self {
            screen,
            in_composer: composer_focused && !page_has_keys,
            in_terminal: false,
            modal: false,
            image_zoom: false,
            picking: false,
        }
    }

    /// ファイルやフォルダを選んでいるかを足します。
    pub(crate) fn picking(mut self, open: bool) -> Self {
        self.picking = open;
        self
    }

    /// ターミナルの画面にキーがあるか（`terminal_view::has_focus`）を足します。
    pub(crate) fn terminal(mut self, focused: bool) -> Self {
        self.in_terminal = focused;
        self
    }

    /// 窓（モーダル）が開いているかを足します（egui の前のフレームのモーダルの層）。
    pub(crate) fn modal(mut self, open: bool) -> Self {
        self.modal = open;
        self
    }

    /// 画像のタブが ⌘+ と ⌘- を使うか（`Editor::image_takes_zoom`）を足します。
    pub(crate) fn image_zoom(mut self, takes: bool) -> Self {
        self.image_zoom = takes;
        self
    }
}

/// 入力欄にキーがあるときだけ効くもの（ほかの欄・ターミナル・ページでは、キーをそのまま残す）。
pub(crate) fn needs_composer(id: Shortcut) -> bool {
    matches!(id, Shortcut::PastePlain)
}

/// ターミナルにキーがあるときは、ターミナルに譲るもの（⌘K はターミナルの「画面を消す」と同じキー）。
pub(crate) fn yields_to_terminal(id: Shortcut) -> bool {
    matches!(id, Shortcut::QuickSwitch)
}

/// 画像のタブに譲るもの（画像の拡大・縮小と同じキー）。
fn yields_to_image(id: Shortcut) -> bool {
    matches!(id, Shortcut::ZoomIn | Shortcut::ZoomOut)
}

/// IME で変換している間は動かさないもの（変換中の字を置いて欄から出ない・変換中の字に貼り付けを混ぜない）。
pub(crate) fn waits_for_ime(id: Shortcut) -> bool {
    // ⌘K の窓は検索欄にキーを取るので、変換中の字を置いて開かない。
    moves_focus(id) || needs_composer(id) || id == Shortcut::QuickSwitch
}

/// 窓（モーダル）が開いているときは効かないもの（窓の後ろで行き先を変えない。⌘N の「窓は重ねない」と同じ）。
pub(crate) fn blocked_by_modal(id: Shortcut) -> bool {
    matches!(id, Shortcut::QuickSwitch | Shortcut::NextUnread)
}

/// この画面で効くショートカットか。案内の画面では、チャンネルを作るのと設定と表示の倍率だけ。
/// 入力欄で使うもの（⌘⇧V）は、入力欄にキーがあるときだけ。
pub(crate) fn available(id: Shortcut, scene: Scene) -> bool {
    // シートの後ろで画面を動かさず、キーもシートに譲る。
    if scene.picking {
        return false;
    }
    if needs_composer(id) && !scene.in_composer {
        return false;
    }
    if yields_to_terminal(id) && scene.in_terminal {
        return false;
    }
    if blocked_by_modal(id) && scene.modal {
        return false;
    }
    if yields_to_image(id) && scene.image_zoom {
        return false;
    }
    match scene.screen {
        Screen::Main => true,
        Screen::Welcome => matches!(
            id,
            Shortcut::NewChannel
                | Shortcut::OpenSettings
                | Shortcut::ZoomIn
                | Shortcut::ZoomOut
                | Shortcut::ZoomReset
        ),
    }
}

/// 押したキーに当たるショートカット。`mac` は macOS かどうか。
pub(crate) fn matching(key: Key, modifiers: Modifiers, mac: bool) -> Option<Shortcut> {
    // macOS は ⌘ と ⌃ を別々に見る。ほかは ⌘ を Ctrl に、⌃⌘ を Ctrl+Alt に読み替える。
    let (cmd, ctrl, alt) = if mac {
        (modifiers.mac_cmd, modifiers.ctrl, modifiers.alt)
    } else {
        (modifiers.ctrl, false, modifiers.alt)
    };
    SHORTCUTS
        .iter()
        .find(|s| {
            if s.key != key || s.mods.shift != modifiers.shift {
                return false;
            }
            if mac {
                !alt && s.mods.cmd == cmd && s.mods.ctrl == ctrl
            } else {
                // ⌃⌘ は Ctrl+Alt、⌘ と ⌃ だけのものは Ctrl。
                let wants_alt = s.mods.cmd && s.mods.ctrl;
                cmd && alt == wants_alt
            }
        })
        .map(|s| s.id)
}

/// 画面に出すときの書き方（macOS の書き方。修飾キーは ⌃⇧⌘ の順、続けてキー）。表のキーの欄から組みます。
pub(crate) fn label(id: Shortcut) -> String {
    let Some(def) = def_of(id) else {
        return String::new();
    };
    let key = match def.key {
        Key::ArrowUp => "↑",
        Key::ArrowDown => "↓",
        Key::Comma => ",",
        Key::Plus => "+",
        Key::Minus => "-",
        key => key.name(),
    };
    [
        (def.mods.ctrl, "⌃"),
        (def.mods.shift, "⇧"),
        (def.mods.cmd, "⌘"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, mark)| *mark)
    .chain([key])
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(cmd: bool, ctrl: bool, shift: bool, alt: bool) -> Modifiers {
        Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd: cmd,
            command: cmd,
        }
    }

    #[test]
    fn mac_keys_match_exactly() {
        let m = |c, t, s, a| mods(c, t, s, a);
        assert_eq!(
            matching(Key::J, m(true, false, false, false), true),
            Some(Shortcut::ToggleTerminal)
        );
        assert_eq!(matching(Key::J, m(true, false, false, true), true), None);
        assert_eq!(matching(Key::J, m(true, true, false, false), true), None);
        assert_eq!(
            matching(Key::ArrowDown, m(true, true, false, false), true),
            Some(Shortcut::NextConversation)
        );
        assert_eq!(
            matching(Key::ArrowDown, m(true, false, false, false), true),
            None
        );
        assert_eq!(
            matching(Key::Tab, m(false, true, false, false), true),
            Some(Shortcut::NextTab)
        );
        assert_eq!(
            matching(Key::Tab, m(false, true, true, false), true),
            Some(Shortcut::PreviousTab)
        );
        assert_eq!(
            matching(Key::A, m(true, false, true, false), true),
            Some(Shortcut::FocusQuestion)
        );
        assert_eq!(matching(Key::A, m(true, false, false, false), true), None);
    }

    #[test]
    fn other_systems_read_command_as_ctrl() {
        let ctrl = |shift, alt| Modifiers {
            alt,
            ctrl: true,
            shift,
            mac_cmd: false,
            command: true,
        };
        assert_eq!(
            matching(Key::W, ctrl(false, false), false),
            Some(Shortcut::CloseTab)
        );
        assert_eq!(
            matching(Key::Tab, ctrl(false, false), false),
            Some(Shortcut::NextTab)
        );
        assert_eq!(
            matching(Key::Tab, ctrl(true, false), false),
            Some(Shortcut::PreviousTab)
        );
        assert_eq!(
            matching(Key::ArrowUp, ctrl(false, true), false),
            Some(Shortcut::PreviousConversation)
        );
        assert_eq!(matching(Key::ArrowUp, ctrl(false, false), false), None);
        assert_eq!(matching(Key::W, ctrl(false, true), false), None);
        assert_eq!(label(Shortcut::ToggleTerminal), "⌘J");
        assert!(repeats(Shortcut::NextTab) && !repeats(Shortcut::CloseTab));
    }

    #[test]
    fn 数字とnのショートカットは表どおりに当たる() {
        let cmd = mods(true, false, false, false);
        for (key, id) in [
            (Key::Num1, Shortcut::FocusList),
            (Key::Num2, Shortcut::FocusInput),
            (Key::Num3, Shortcut::FocusSide),
            (Key::Num4, Shortcut::FocusContent),
            (Key::N, Shortcut::NewChannel),
        ] {
            assert_eq!(matching(key, cmd, true), Some(id), "{key:?}");
            // ほかの OS は Ctrl で同じものに当たる。
            let ctrl = Modifiers {
                ctrl: true,
                command: true,
                ..Modifiers::NONE
            };
            assert_eq!(matching(key, ctrl, false), Some(id), "{key:?}");
            // 修飾キーが多いもの・少ないものは当たらない。
            assert_eq!(matching(key, Modifiers::NONE, true), None);
            assert_eq!(matching(key, mods(true, false, true, false), true), None);
            assert_eq!(matching(key, mods(true, false, false, true), true), None);
        }
        assert_eq!(label(Shortcut::FocusList), "⌘1");
        assert_eq!(label(Shortcut::NewChannel), "⌘N");
        // 移る・開くものはくり返さない。
        assert!(!repeats(Shortcut::FocusList) && !repeats(Shortcut::NewChannel));
    }

    #[test]
    fn 字の欄で使うキーは奪わない() {
        // macOS の字の欄の標準のキー（⌘ の編集、⌘・⌥ の矢印、⌃ の Emacs 風の移動）と、修飾なし・⇧ だけの字。
        let mac = [
            (Key::A, mods(true, false, false, false)),
            (Key::C, mods(true, false, false, false)),
            (Key::V, mods(true, false, false, false)),
            (Key::X, mods(true, false, false, false)),
            (Key::Z, mods(true, false, false, false)),
            (Key::Z, mods(true, false, true, false)),
            (Key::ArrowUp, mods(true, false, false, false)),
            (Key::ArrowDown, mods(true, false, true, false)),
            (Key::ArrowLeft, mods(true, false, false, false)),
            (Key::ArrowRight, mods(false, false, false, true)),
            (Key::Backspace, mods(true, false, false, false)),
            (Key::A, mods(false, true, false, false)),
            (Key::E, mods(false, true, false, false)),
            (Key::K, mods(false, true, false, false)),
            (Key::N, mods(false, true, false, false)),
            (Key::P, mods(false, true, false, false)),
            (Key::Num1, mods(false, false, true, false)),
            (Key::Num1, mods(false, false, false, true)),
            (Key::N, Modifiers::NONE),
            (Key::Tab, Modifiers::NONE),
            (Key::Tab, mods(false, false, true, false)),
        ];
        for (key, modifiers) in mac {
            assert_eq!(
                matching(key, modifiers, true),
                None,
                "{key:?} {modifiers:?}"
            );
        }
        // ほかの OS の字の欄の標準のキー（Ctrl の編集と単語の移動）。
        let ctrl = |shift| Modifiers {
            ctrl: true,
            shift,
            command: true,
            ..Modifiers::NONE
        };
        for (key, shift) in [
            (Key::A, false),
            (Key::C, false),
            (Key::V, false),
            (Key::X, false),
            (Key::Y, false),
            (Key::Z, false),
            (Key::Z, true),
            (Key::ArrowLeft, false),
            (Key::ArrowRight, true),
            (Key::Backspace, false),
            (Key::Home, false),
            (Key::End, true),
        ] {
            assert_eq!(matching(key, ctrl(shift), false), None, "{key:?}");
        }
    }

    #[test]
    fn 表はidもキーも重ならず_メニューの組は続けて並ぶ() {
        for (i, a) in SHORTCUTS.iter().enumerate() {
            for b in &SHORTCUTS[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(label(a.id), label(b.id));
                assert!(
                    (a.key, a.mods) != (b.key, b.mods),
                    "{:?} と {:?} が同じキー",
                    a.id,
                    b.id
                );
            }
            // 表のキーを押すと、その行に当たる。
            let modifiers = mods(a.mods.cmd, a.mods.ctrl, a.mods.shift, false);
            assert_eq!(matching(a.key, modifiers, true), Some(a.id));
        }
        // 「移動」の同じ組は表の中で続けて並べる（区切り線が組ごとに 1 本になるように）。
        let groups: Vec<GoGroup> = SHORTCUTS
            .iter()
            .filter_map(|def| match def.place {
                MenuPlace::Go(group) => Some(group),
                _ => None,
            })
            .collect();
        for (at, group) in groups.iter().enumerate() {
            let last = groups.iter().rposition(|other| other == group).unwrap();
            assert!(
                groups[at..=last].iter().all(|other| other == group),
                "{group:?}"
            );
        }
        // 設定はアプリのメニュー、新規チャンネルはファイルのメニュー、文字のまま貼るは「編集」、倍率は「表示」、ほかは「移動」。
        for def in SHORTCUTS {
            let expected_go = !matches!(
                def.id,
                Shortcut::OpenSettings
                    | Shortcut::NewChannel
                    | Shortcut::PastePlain
                    | Shortcut::ZoomIn
                    | Shortcut::ZoomOut
                    | Shortcut::ZoomReset
            );
            assert_eq!(
                matches!(def.place, MenuPlace::Go(_)),
                expected_go,
                "{:?}",
                def.id
            );
        }
        let place = |id| def_of(id).unwrap().place;
        assert_eq!(place(Shortcut::OpenSettings), MenuPlace::App);
        assert_eq!(place(Shortcut::NewChannel), MenuPlace::File);
        assert_eq!(place(Shortcut::PastePlain), MenuPlace::Edit);
    }

    #[test]
    fn 文字のまま貼るのは入力欄にキーがあるときだけで_変換中は動かさない() {
        let main = |in_composer| Scene {
            screen: Screen::Main,
            in_composer,
            in_terminal: false,
            modal: false,
            image_zoom: false,
            picking: false,
        };
        assert!(available(Shortcut::PastePlain, main(true)));
        // ページがキーを持っていれば、egui の入力欄にフォーカスが残っていても入力欄の外とみなす。
        assert!(Scene::new(Screen::Main, true, false).in_composer);
        assert!(!Scene::new(Screen::Main, true, true).in_composer);
        assert!(!Scene::new(Screen::Main, false, false).in_composer);
        assert!(!available(
            Shortcut::PastePlain,
            Scene::new(Screen::Main, true, true)
        ));
        assert!(!available(Shortcut::PastePlain, main(false)));
        // ほかのショートカットは、入力欄の外でも効く。
        assert!(available(Shortcut::ToggleTerminal, main(false)));
        assert!(waits_for_ime(Shortcut::PastePlain) && waits_for_ime(Shortcut::FocusList));
        assert!(!waits_for_ime(Shortcut::NewChannel));
    }

    #[test]
    fn 文字のまま貼るのは_シフトを足した貼り付けのキーだけ() {
        assert_eq!(
            matching(Key::V, mods(true, false, true, false), true),
            Some(Shortcut::PastePlain)
        );
        // ほかの OS は Ctrl+Shift+V。
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            command: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            matching(Key::V, ctrl_shift, false),
            Some(Shortcut::PastePlain)
        );
        // ふつうの貼り付け（⌘V）と ⌥ を足したものは取らない。
        assert_eq!(
            matching(Key::V, mods(true, false, false, false), true),
            None
        );
        assert_eq!(matching(Key::V, mods(true, false, true, true), true), None);
        assert_eq!(label(Shortcut::PastePlain), "⇧⌘V");
        assert!(!repeats(Shortcut::PastePlain));
    }

    #[test]
    fn 表記はキーと修飾キーの欄から組む() {
        assert_eq!(label(Shortcut::FocusList), "⌘1");
        assert_eq!(label(Shortcut::NextConversation), "⌃⌘↓");
        assert_eq!(label(Shortcut::PreviousTab), "⌃⇧Tab");
        assert_eq!(label(Shortcut::FocusQuestion), "⇧⌘A");
        assert_eq!(label(Shortcut::OpenSettings), "⌘,");
    }

    #[test]
    fn 押し続けたくり返しは送るものだけ通す() {
        assert!(accepts(Shortcut::ToggleTerminal, false));
        assert!(!accepts(Shortcut::ToggleTerminal, true));
        assert!(!accepts(Shortcut::FocusContent, true));
        assert!(accepts(Shortcut::NextConversation, true));
    }

    #[test]
    fn 名前で移る窓の_cmd_k_はターミナルにキーがあるときは譲る() {
        let k = Modifiers {
            mac_cmd: true,
            command: true,
            ..Default::default()
        };
        assert_eq!(matching(Key::K, k, true), Some(Shortcut::QuickSwitch));
        let main = Scene::new(Screen::Main, false, false);
        assert!(available(Shortcut::QuickSwitch, main));
        // ターミナルの「画面を消す」（⌘K）を残す
        assert!(!available(Shortcut::QuickSwitch, main.terminal(true)));
        // ほかのショートカットは、ターミナルにキーがあっても効く
        assert!(available(Shortcut::NextUnread, main.terminal(true)));
        assert_eq!(label(Shortcut::NextUnread), "⇧⌘U");
    }

    #[test]
    fn 名前で移る窓と次の未読は_窓が開いているときは効かず_名前で移る窓は変換中も開かない() {
        let main = Scene::new(Screen::Main, false, false);
        for id in [Shortcut::QuickSwitch, Shortcut::NextUnread] {
            assert!(available(id, main));
            // 窓（モーダル）の後ろで行き先を変えない（メニューもこの決まりで灰色になる）
            assert!(!available(id, main.modal(true)), "{id:?}");
        }
        // ほかのショートカットは、窓が開いていても今までどおり
        assert!(available(Shortcut::FocusList, main.modal(true)));
        // ⌘K の窓は検索欄にキーを取るので、IME の変換中は開かない
        assert!(waits_for_ime(Shortcut::QuickSwitch));
        assert!(!waits_for_ime(Shortcut::NextUnread));
    }

    #[test]
    fn 表示の倍率はメニューと同じキーで変わり_画像のタブには拡大と縮小を譲る() {
        let cmd = mods(true, false, false, false);
        for (key, id, text) in [
            (Key::Plus, Shortcut::ZoomIn, "⌘+"),
            (Key::Minus, Shortcut::ZoomOut, "⌘-"),
            (Key::Num0, Shortcut::ZoomReset, "⌘0"),
        ] {
            assert_eq!(matching(key, cmd, true), Some(id));
            assert_eq!(label(id), text);
            assert_eq!(def_of(id).unwrap().place, MenuPlace::View);
        }
        let main = Scene::new(Screen::Main, false, false);
        let image = main.image_zoom(true);
        for id in [Shortcut::ZoomIn, Shortcut::ZoomOut] {
            assert!(available(id, main) && repeats(id));
            assert!(!available(id, image), "{id:?}");
        }
        assert!(available(Shortcut::ZoomReset, image));
        assert!(!repeats(Shortcut::ZoomReset));
    }

    #[test]
    fn 案内の画面ではチャンネルを作るのと設定と表示の倍率だけ効く() {
        let scene = |screen| Scene {
            screen,
            in_composer: true,
            in_terminal: false,
            modal: false,
            image_zoom: false,
            picking: false,
        };
        for def in SHORTCUTS {
            assert!(available(def.id, scene(Screen::Main)));
            // ファイルやフォルダの選択中は、どれも効かない。
            assert!(!available(def.id, scene(Screen::Main).picking(true)));
            assert_eq!(
                available(def.id, scene(Screen::Welcome)),
                matches!(def.id, Shortcut::NewChannel | Shortcut::OpenSettings)
                    || def.place == MenuPlace::View,
                "{:?}",
                def.id
            );
        }
    }

    #[test]
    fn ページより先に拾うのは欄の移動だけ() {
        let cmd = mods(true, false, false, false);
        assert_eq!(page_shortcut(Key::Num1, cmd), Some(Shortcut::FocusList));
        assert_eq!(page_shortcut(Key::Num4, cmd), Some(Shortcut::FocusContent));
        // ページで使うかもしれないほかのキー（⌘W・⌘N・⌘J・⌃Tab）はページに任せる。
        assert_eq!(page_shortcut(Key::W, cmd), None);
        assert_eq!(page_shortcut(Key::N, cmd), None);
        assert_eq!(page_shortcut(Key::J, cmd), None);
        assert_eq!(
            page_shortcut(Key::Tab, mods(false, true, false, false)),
            None
        );
        assert_eq!(page_shortcut(Key::Num1, Modifiers::NONE), None);
    }

    #[test]
    fn imeで変換中かを出来事から追う() {
        let preedit = |text: &str| {
            Event::Ime(ImeEvent::Preedit {
                text: text.to_owned(),
                active_range_chars: None,
            })
        };
        assert!(ime_composing(false, &[preedit("か")]));
        assert!(ime_composing(true, &[Event::Text("x".to_owned())]));
        assert!(!ime_composing(true, &[preedit("")]));
        assert!(!ime_composing(
            true,
            &[
                preedit("かな"),
                Event::Ime(ImeEvent::Commit("仮名".to_owned()))
            ]
        ));
        #[allow(deprecated, reason = "古い統合が送る Disabled を確かめる")]
        let disabled = Event::Ime(ImeEvent::Disabled);
        assert!(!ime_composing(true, &[disabled]));
        // 変換中に止めるのは、欄の移動だけ。
        assert!(moves_focus(Shortcut::FocusList) && moves_focus(Shortcut::FocusContent));
        assert!(!moves_focus(Shortcut::NextTab) && !moves_focus(Shortcut::NewChannel));
    }

    #[test]
    fn メニューの文言は日本語と英語の両方にある() {
        for (lang, json) in [
            ("ja", include_str!("../assets/locales/ja.json")),
            ("en", include_str!("../assets/locales/en.json")),
        ] {
            let texts: serde_json::Value = serde_json::from_str(json).unwrap();
            for key in
                SHORTCUTS
                    .iter()
                    .map(|def| def.text)
                    .chain(["menu_file", "menu_view", "menu_go"])
            {
                assert!(
                    texts[key].as_str().is_some_and(|text| !text.is_empty()),
                    "{lang} に {key} が無い"
                );
            }
        }
    }
}
