//! デザインシステムの段（トークン）。正本は `docs/design/system/`（`api/tokens.md` と `README.md`）です。
//!
//! 色の元の値は `theme.rs` にあり、ここには、元の色に透明度をかけた色と、余白・角丸・高さ・幅・
//! 文字・影・動きの段を置きます。画面の数字は、ここの段から選び、場所ごとに数字を書きません。
//! 線と枠はすべて 1px で、2px はフォーカスの輪・選んでいるタブの上の辺・アイコンバーの選んでいる印だけです。

// 部品を置き換えるあいだは、まだ使わない段がある。置き換えが済んで使わない段が残ったら、段ごと消す。
#![allow(dead_code)]

use crate::theme;
use eframe::egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow};

// ---- 透明度をかけた色（名前の後ろの数は割合） ----

/// 元の色を、`alpha`（0〜255）の透明度で重ねる色にします。
const fn tint(color: Color32, alpha: u8) -> Color32 {
    const fn mul(channel: u8, alpha: u8) -> u8 {
        ((channel as u16 * alpha as u16 + 127) / 255) as u8
    }
    Color32::from_rgba_premultiplied(
        mul(color.r(), alpha),
        mul(color.g(), alpha),
        mul(color.b(), alpha),
        alpha,
    )
}

/// 自分が付けたスタンプのチップの地・主ボタンを押したときに `SEND_BG` に重ねる色。
pub(crate) const IDE_A16: Color32 = tint(theme::IDE, 0x29);
/// 自分が付けたスタンプのチップの枠・セグメントの選んでいる面の枠。
pub(crate) const IDE_A40: Color32 = tint(theme::IDE, 0x66);
/// エージェントの印の地・作業中のタグの地（tanacode の --claude-tint）。
pub(crate) const AGENT_A14: Color32 = tint(theme::AGENT, 0x24);
/// 答えを待つカードの見出しの行の地・帯の対応待ちのアイコンの地（tanacode の --warn-tint）。
pub(crate) const WARN_A12: Color32 = tint(theme::WARN, 0x1f);
/// 答えたあと畳んだカードの印。
pub(crate) const WARN_A50: Color32 = tint(theme::WARN, 0x80);
/// 危ないボタンの枠（乗せると `DANGER`）。
pub(crate) const DANGER_A40: Color32 = tint(theme::DANGER, 0x66);
/// あなたへのメンションを含む投稿の行の地。中の確認のカード（枠 `WARN`）が埋もれないよう、ごく薄くする。
pub(crate) const MENTION_A05: Color32 = tint(theme::MENTION, 0x0d);
/// 本文の中の、あなたへのメンションの地。
pub(crate) const MENTION_A20: Color32 = tint(theme::MENTION, 0x33);
/// 本文の中の、ほかの人へのメンションの地。同じ `BLUE` の URL とは、この地で見分ける。
pub(crate) const BLUE_A14: Color32 = tint(theme::BLUE, 0x24);
/// `BLUE_A14` の代わりに `BG_SURFACE` の上で敷く地（14% では字との差が 4.5:1 に届かない）。
pub(crate) const BLUE_A10: Color32 = tint(theme::BLUE, 0x1a);
/// 成功のトーストのアイコンの地。
pub(crate) const OK_A14: Color32 = tint(theme::OK, 0x24);
/// `BG_SURFACE` の上での乗せた行（メニューの行・カードの中の行）。
pub(crate) const WHITE_A04: Color32 = tint(Color32::WHITE, 0x0a);
/// `BG_SURFACE` の上で押した行・控えめのボタンを押したとき・`BG_SURFACE` の上の本文の中の code の地。
pub(crate) const WHITE_A08: Color32 = tint(Color32::WHITE, 0x14);
/// エディタの今の行と、差分・コードブロックの見出しの行（tanacode の --bg-current-line）。
pub(crate) const BG_CURRENT_LINE: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1a);
/// ダイアログの後ろの暗幕（黒の 50%）。
pub(crate) const SCRIM: Color32 = Color32::from_black_alpha(0x80);
/// キーボードのフォーカスの輪（部品の外側に 2px 離して 2px で描く）。
pub(crate) const FOCUS_RING: Color32 = theme::IDE;
/// フォーカスの輪の太さと、部品からの離れ。
pub(crate) const FOCUS_RING_WIDTH: f32 = 2.0;
pub(crate) const FOCUS_RING_OFFSET: f32 = 2.0;
/// Finder からファイルを落とせる所（エディタ）を、ドラッグの間だけ囲む紫の線の太さ（tanacode の .editor.dropping）。
pub(crate) const DROP_TARGET_WIDTH: f32 = 2.0;

// ---- 接続（プロファイル）の色（tanacode の PROFILE_COLORS と同じ 6 色） ----

/// 接続の色の点（`settings::ProfileColor`）。いつも接続の名前と並べ、背景は染めない。
pub(crate) const PROFILE_BLUE: Color32 = Color32::from_rgb(0x6d, 0x9c, 0xcf);
pub(crate) const PROFILE_ORANGE: Color32 = Color32::from_rgb(0xd4, 0x83, 0x5c);
pub(crate) const PROFILE_GREEN: Color32 = Color32::from_rgb(0x5f, 0xb9, 0x8a);
pub(crate) const PROFILE_PURPLE: Color32 = Color32::from_rgb(0x90, 0x83, 0xcf);
pub(crate) const PROFILE_OCHRE: Color32 = Color32::from_rgb(0xd3, 0xae, 0x5e);
pub(crate) const PROFILE_PINK: Color32 = Color32::from_rgb(0xd9, 0x8a, 0x82);

/// 接続の色の値。
pub(crate) fn profile_color(color: crate::settings::ProfileColor) -> Color32 {
    use crate::settings::ProfileColor;
    match color {
        ProfileColor::Blue => PROFILE_BLUE,
        ProfileColor::Orange => PROFILE_ORANGE,
        ProfileColor::Green => PROFILE_GREEN,
        ProfileColor::Purple => PROFILE_PURPLE,
        ProfileColor::Ochre => PROFILE_OCHRE,
        ProfileColor::Pink => PROFILE_PINK,
    }
}
/// 接続の色の点の直径（一覧・選択・ステータスバー。tanacode の .profile-dot と同じ 8）。
pub(crate) const PROFILE_DOT: f32 = 8.0;
/// 接続の編集で色を選ぶ丸の直径（tanacode の ColorPicker と同じ 14）と、丸の間。
pub(crate) const PROFILE_SWATCH: f32 = 14.0;
pub(crate) const PROFILE_SWATCH_GAP: f32 = 4.0;
/// 選んでいる色の丸に沿う紫の輪の太さ（外側に離して描くフォーカスの輪より細く、丸にくっつける）。
pub(crate) const PROFILE_SWATCH_RING: f32 = 1.5;

// ---- 届いたファイルのカード ----

/// エージェントが渡した画像の絵の大きさの上限（tanacode の .chat-image と同じ 240×160。縦横の比は保ち、拡大はしない）。
pub(crate) const SENT_IMAGE_MAX_W: f32 = 240.0;
pub(crate) const SENT_IMAGE_MAX_H: f32 = 160.0;
/// 届いた画像をデコードしたあと縮める一辺の上限（画素。絵の幅の上限の 2 倍で、Retina でもぼやけない大きさ）。
pub(crate) const SENT_IMAGE_DECODE_SIDE: usize = 480;

// ---- 余白 ----

/// アイコンと数の印の重なりなどを除いた、最小の隙間。
pub(crate) const SP_2: f32 = 2.0;
/// 小さなアイコン（14）と文字の間・タグの内側の左右・チップの間・行の右の端の余白。
pub(crate) const SP_4: f32 = 4.0;
/// アイコンと文字の間・ボタンの並びの間・投稿の上下の内側・ボタンと一覧の行の内側の左右・字下げの基本。
/// 余白は 2 のほかは 4 の倍数だけにする（6 や 10 や 14 の段は作らない）。
pub(crate) const SP_8: f32 = 8.0;
/// カードの内側・入力欄の内側の左右・ポップオーバーの内側・メニューの行の左右。
pub(crate) const SP_12: f32 = 12.0;
/// ダイアログとパネルの内側の左右・会話の列の左右・投稿と投稿の間。
pub(crate) const SP_16: f32 = 16.0;
/// フォームの項目と項目の間。
pub(crate) const SP_20: f32 = 20.0;
/// ダイアログの区切りの間・設定の窓の本文の内側・空の状態の部品の間。
pub(crate) const SP_24: f32 = 24.0;
/// 空の状態の上下・会話の始めの画面の上。
pub(crate) const SP_32: f32 = 32.0;
/// 初めての起動の画面の上。
pub(crate) const SP_48: f32 = 48.0;

/// 余白の段から作る、枠の内側（左右 `x`・上下 `y`）。egui の余白は整数なので、ここで直す。
pub(crate) const fn pad(x: f32, y: f32) -> Margin {
    Margin::symmetric(x as i8, y as i8)
}

// ---- 角丸 ----

/// 小さな面: 小のアイコンボタン・タグ・本文の中の code。
pub(crate) const R_XS: u8 = 4;
/// 部品: ボタン・1 行の入力欄・セレクト・セグメント・メニューの行・一覧の行の乗せた面。
pub(crate) const R_SM: u8 = 6;
/// 面: 会話のカード・メニュー・ポップオーバー・補完・トースト・右下の知らせ・コードブロック・ダイアログ・
/// チャットの入力欄。
pub(crate) const R_MD: u8 = 8;
/// 丸: 人のアバター・点・数の印・スタンプのチップ・ゲージの棒。
pub(crate) const R_FULL: u8 = u8::MAX;

pub(crate) const fn radius(r: u8) -> CornerRadius {
    CornerRadius::same(r)
}

// ---- 高さと幅 ----

/// 部品の高さ 小（行の中の操作・欄の中に置くトグル）。
pub(crate) const CTL_SM: f32 = 24.0;
/// 部品の高さ 中（既定）。ボタン・入力欄・セレクト・セグメント・見出しのアイコンボタン。
pub(crate) const CTL_MD: f32 = 32.0;
/// 部品の高さ 大。初めての画面の主なボタンと、最新へ戻る丸いボタン。
pub(crate) const CTL_LG: f32 = 36.0;
/// 下に付く一覧で「一番下にいる」とみなす、一番下からのずれの許し（`--scroll-end-slack`）。
/// この内側なら下に付いた扱いにし、最新へ戻るボタンを出さない（`jump_latest`）。
pub(crate) const SCROLL_END_SLACK: f32 = 2.0;
/// 1 段の行（チャンネル・テンプレ・メニュー・ツリー・設定のナビ・メンバー）。
pub(crate) const ROW_SM: f32 = 28.0;
/// ツリーの行（エクスプローラー）。
pub(crate) const ROW_TREE: f32 = 28.0;
/// 数の印とタグの高さ。
pub(crate) const COUNT_H: f32 = 18.0;
/// まだのものの印（小のアイコン 14 の箱の中の、線 1px の空の丸）の半径。やることのトレイのまだのカードに使う。
pub(crate) const PENDING_RING_RADIUS: f32 = 4.0;
/// ワークフローの図の箱（エージェント）の幅と高さ、箱と箱の間、列と列の間（線を通す所）。
pub(crate) const FLOW_NODE_W: f32 = 148.0;
pub(crate) const FLOW_NODE_H: f32 = ROW_SM;
pub(crate) const FLOW_NODE_GAP: f32 = SP_8;
pub(crate) const FLOW_COL_GAP: f32 = SP_24;
/// ワークフローの図の右に続きがあるとき、右の端を地の色へ薄くする幅。
pub(crate) const FLOW_FADE_W: f32 = SP_24;
/// ワークフローの図の横のスクロールバーの太さと、乗せていないときの濃さ（浮くバーの既定は乗せていないと見えないため、
/// この図だけは乗せていなくても見える濃さにする。色はテーマの字の色から引く）。
pub(crate) const FLOW_SCROLL_BAR_W: f32 = SP_4;
pub(crate) const FLOW_SCROLL_HANDLE_OPACITY: f32 = 0.6;
/// エディタの行番号の左に出す、基点から変わった行の印（幅 2 の線）と、行番号との間。
/// 消した所の印は、行の境に置く短い線（高さ `GIT_LINE_REMOVED_H`）です。
pub(crate) const GIT_LINE_MARK_W: f32 = SP_2;
pub(crate) const GIT_LINE_MARK_GAP: f32 = SP_4;
pub(crate) const GIT_LINE_REMOVED_H: f32 = SP_4;
/// 1 段の行・ゆったり（補完・コンテキスト・⌘P・ソース管理のファイル）。
pub(crate) const ROW_MD: f32 = 36.0;
/// 2 段の行（エージェント・自分）。
pub(crate) const ROW_LG: f32 = 48.0;
/// 3 段の行（スレッドの一覧）。
pub(crate) const ROW_XL: f32 = 68.0;
pub(crate) const BAR_TITLE: f32 = 44.0;
/// 列の見出しの帯。パネルの見出しも同じ高さにして、横の列と線をつなげる。
pub(crate) const BAR_HEADER: f32 = 48.0;
pub(crate) const BAR_STATUS: f32 = 28.0;
/// タブの帯（エディタ・ターミナル・ブラウザで同じ）。
pub(crate) const BAR_TAB: f32 = 40.0;

/// 左の列の既定の幅（つまんで 200〜400）。
pub(crate) const COL_LEFT: f32 = 248.0;
pub(crate) const COL_LEFT_MIN: f32 = 200.0;
pub(crate) const COL_LEFT_MAX: f32 = 400.0;
/// 会話の列の最小の幅。
pub(crate) const COL_CHAT_MIN: f32 = 480.0;
/// スレッドの既定の幅（つまんで 320〜520）。
pub(crate) const COL_THREAD: f32 = 360.0;
pub(crate) const COL_THREAD_MIN: f32 = 320.0;
pub(crate) const COL_THREAD_MAX: f32 = 520.0;
/// 縦のアイコンバーの幅（ボタンは 44×40）。
pub(crate) const COL_ACTIVITY: f32 = 44.0;
pub(crate) const ACTIVITY_BUTTON_HEIGHT: f32 = 40.0;
/// 右のサイドパネルの既定の幅（つまんで 240〜520）。
pub(crate) const COL_SIDE: f32 = 280.0;
pub(crate) const COL_SIDE_MIN: f32 = 240.0;
pub(crate) const COL_SIDE_MAX: f32 = 520.0;
/// 右のパネルと並べて出すときの、中央の広い所の最小の幅。これより狭くなるなら、後から選んだ方だけを出す（`columns`）。
pub(crate) const COL_CENTER_MIN: f32 = 100.0;
/// エディタの Markdown のプレビューの本文の、読みやすい幅の上限（列がこれより狭ければ、列の幅に合わせる）。
pub(crate) const PREVIEW_TEXT_MAX: f32 = 760.0;
/// 内蔵ブラウザのアドレス欄の最小の幅（「http://localhost:3000/」が読める幅）。右の操作を並べるとこれより
/// 狭くなるときは、右の操作を「…」のメニュー 1 つに畳む。
pub(crate) const BROWSER_ADDRESS_MIN: f32 = 200.0;

/// ダイアログの幅。小は確認、中はフォーム、大は段のあるフォーム・一覧・⌘P、特大は設定の窓。
pub(crate) const DLG_SM: f32 = 360.0;
pub(crate) const DLG_MD: f32 = 440.0;
pub(crate) const DLG_LG: f32 = 560.0;
pub(crate) const DLG_XL: f32 = 760.0;
/// 設定の窓の高さと、左のナビの幅。
pub(crate) const DLG_XL_HEIGHT: f32 = 560.0;
pub(crate) const SETTINGS_NAV: f32 = 184.0;

/// アバターの大きさ。16 はタブと本文の中、20 は 1 段の行と束、24 は 2 段の行と補完、
/// 36 は投稿、48 はダイアログとパネルの頭、64 はプロフィールと空の状態。
pub(crate) const AV_16: f32 = 16.0;
pub(crate) const AV_20: f32 = 20.0;
pub(crate) const AV_24: f32 = 24.0;
pub(crate) const AV_36: f32 = 36.0;
pub(crate) const AV_48: f32 = 48.0;
pub(crate) const AV_64: f32 = 64.0;

/// 入力欄の中のチップ。添付の画像のサムネイルは一辺 56、貼り付けのチップは幅 200（高さはサムネイルと同じ 56）。
pub(crate) const CHIP_THUMB: f32 = 56.0;
pub(crate) const CHIP_PASTE_W: f32 = 200.0;
/// 投稿と会話の、添えたファイルのカードの幅の上限（高さは入力欄のチップと同じ 56。右に保存のボタンが付く分、広い）。
pub(crate) const FILE_CARD_W: f32 = 320.0;

// ---- 文字 ----

/// 文字の役割。大きさと太さは役割から決め、場所ごとに数字を書きません（`tokens::tests` が見つけます）。
/// 大きさは 22・18・15・13・12 の 5 段だけで、隣の段と見分けられる差を付けます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextRole {
    /// 22/700。空の状態・初めての起動・会話の始めの画面の見出しだけ。
    Display,
    /// 18/700。列の見出しの題と、設定の窓のページの題。
    Heading,
    /// 15/700。ダイアログ・パネル・カード・区切りの見出し。
    Title,
    /// 15/400。会話の本文と Markdown の段落。
    Chat,
    /// 15/700。投稿の名前・会話の中の太字。
    ChatStrong,
    /// 15/400。UI の本文（一覧の行の題・入力した文字・メニューの行・カードとダイアログの本文）。
    Body,
    /// 15/700。カードの中の小見出し。
    BodyStrong,
    /// 13/400。ボタン・タブ・セグメント・チップ・入力欄のラベル・ツールチップ。
    Label,
    /// 12/400。時刻・行の 2 段目・補足・エラーの文・ショートカット。
    Caption,
    /// 12/700。数の印の数字・タグ。
    CaptionStrong,
    /// 13/400 等幅。コード・差分・ターミナル・ツールの要約・パス・URL。
    Mono,
    /// 12/400 等幅。版の番号・ゲージとステータスバーの数字・差分の「−n +n」。
    MonoSmall,
}

impl TextRole {
    pub(crate) const fn size(self) -> f32 {
        match self {
            Self::Display => 22.0,
            Self::Heading => 18.0,
            Self::Chat | Self::ChatStrong | Self::Title | Self::Body | Self::BodyStrong => 15.0,
            Self::Label | Self::Mono => 13.0,
            Self::Caption | Self::CaptionStrong | Self::MonoSmall => 12.0,
        }
    }

    /// 行の高さ（px）。折り返す文には `prose` が当てます。
    pub(crate) const fn line_height(self) -> f32 {
        match self {
            Self::Display => 30.0,
            Self::Heading => 24.0,
            Self::Chat | Self::ChatStrong | Self::Title | Self::Body | Self::BodyStrong => 22.0,
            Self::Mono => 20.0,
            Self::Label => 18.0,
            Self::Caption | Self::CaptionStrong | Self::MonoSmall => 16.0,
        }
    }

    /// 書体と大きさから引いた行の高さ。段に無い大きさなら `None`。
    pub(crate) fn line_height_of(font: &FontId) -> Option<f32> {
        let mono = font.family == FontFamily::Monospace;
        Self::ALL
            .into_iter()
            .find(|role| {
                role.size() == font.size && (role.font().family == FontFamily::Monospace) == mono
            })
            .map(Self::line_height)
    }

    const ALL: [Self; 12] = [
        Self::Display,
        Self::Heading,
        Self::Title,
        Self::Chat,
        Self::ChatStrong,
        Self::Body,
        Self::BodyStrong,
        Self::Label,
        Self::Caption,
        Self::CaptionStrong,
        Self::Mono,
        Self::MonoSmall,
    ];

    fn bold(self) -> bool {
        matches!(
            self,
            Self::Display
                | Self::Heading
                | Self::Title
                | Self::ChatStrong
                | Self::BodyStrong
                | Self::CaptionStrong
        )
    }

    pub(crate) fn font(self) -> FontId {
        let family = match self {
            Self::Mono | Self::MonoSmall => FontFamily::Monospace,
            _ if self.bold() => crate::fonts::bold(),
            _ => FontFamily::Proportional,
        };
        FontId::new(self.size(), family)
    }
}

// ---- 影 ----

/// 浮いた面（メニュー・ポップオーバー・補完・ツールチップ・トースト・右下の知らせ）。
pub(crate) const SHADOW_FLOAT: Shadow = Shadow {
    offset: [0, 8],
    blur: 24,
    spread: 0,
    color: Color32::from_black_alpha(0x66),
};
/// ダイアログだけ。後ろに `SCRIM` を敷く。
pub(crate) const SHADOW_DIALOG: Shadow = Shadow {
    offset: [0, 16],
    blur: 48,
    spread: 0,
    color: Color32::from_black_alpha(0x80),
};

// ---- 動き（秒） ----

/// 押したときの地の変化。
pub(crate) const DUR_INSTANT: f32 = 0.08;
/// 乗せたときの色の変化・ツールチップが出る。
pub(crate) const DUR_FAST: f32 = 0.12;
/// メニュー・ポップオーバー・補完の出入り（4px 下から＋透明度）・開閉の矢印の回転。
pub(crate) const DUR_BASE: f32 = 0.18;
/// ダイアログ・トースト・右下の知らせの出入り・rise（下から 8px）。
pub(crate) const DUR_SLOW: f32 = 0.26;
/// 消えるときは、出るときより 2 割短くする。
pub(crate) const fn leaving(duration: f32) -> f32 {
    duration * 0.8
}
/// ツールチップが出るまでの待ち。
pub(crate) const TOOLTIP_DELAY: f32 = 0.5;
/// 脈打つ点（確認待ち）1 回。
pub(crate) const LOOP_PULSE: f32 = 1.6;
/// 取り消しのトーストを出しておく秒数。
pub(crate) const UNDO_TOAST: f32 = 6.0;

// ---- 透明度 ----

/// 無効の部品は、文字・アイコン・枠をまとめてこの透明度にする（地は変えない）。
pub(crate) const OP_DISABLED: f32 = 0.4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 透明度をかけた色はデザインの値と同じ() {
        // egui は透明度をかけた後の値（premultiplied）を持つ。かける前の色に戻すと、透明度が低いほど
        // 丸めが大きくなる（0x14 なら 1 段が約 13）ので、かけた後の値どうしを 1 の差まで比べる。
        let near = |color: Color32, want: [u8; 4]| {
            let got = color.to_array();
            assert_eq!(got[3], want[3]);
            for i in 0..3 {
                let expected = (want[i] as f32 * want[3] as f32 / 255.0).round() as u8;
                assert!(got[i].abs_diff(expected) <= 1, "{got:?} と {want:?}");
            }
        };
        near(IDE_A16, [0x90, 0x83, 0xcf, 0x29]);
        near(WARN_A12, [0xd3, 0xae, 0x5e, 0x1f]);
        near(MENTION_A05, [0xf2, 0xe2, 0x6b, 0x0d]);
        near(MENTION_A20, [0xf2, 0xe2, 0x6b, 0x33]);
        near(BLUE_A14, [0x6d, 0x9c, 0xcf, 0x24]);
        near(BLUE_A10, [0x6d, 0x9c, 0xcf, 0x1a]);
    }

    /// WCAG の明るさの比。
    fn contrast(a: Color32, b: Color32) -> f32 {
        let light = |color: Color32| {
            let rgba = eframe::egui::Rgba::from(color);
            0.2126 * rgba.r() + 0.7152 * rgba.g() + 0.0722 * rgba.b() + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn 会話の中の色の字は_どの行の地でも_4_5_以上の差がある() {
        // 投稿と返事の地: ふつう・あなたへのメンションを含む行・乗せた行。
        let row = theme::BG_PANEL.blend(MENTION_A05);
        // `BG_SURFACE` は、ウォークスルーの吹き出しと、答えた計画のカード（`markdown::Options::on_surface`）。
        let usual = (BLUE_A14, theme::CODE_INLINE_BG);
        for (ground, (other, code)) in [
            (theme::BG_PANEL, usual),
            (row, usual),
            (theme::BG_HOVER, usual),
            (theme::BG_SURFACE, (BLUE_A10, WHITE_A08)),
        ] {
            for (name, text, under) in [
                ("自分宛て", theme::MENTION, MENTION_A20),
                ("ほかの人宛て", theme::BLUE, other),
                ("URL", theme::BLUE, Color32::TRANSPARENT),
                ("パス", theme::IDE, Color32::TRANSPARENT),
                ("コード", theme::CODE_INLINE_FG, code),
                ("本文", theme::TEXT_PRIMARY, Color32::TRANSPARENT),
                ("補足", theme::TEXT_SECONDARY, Color32::TRANSPARENT),
            ] {
                let ratio = contrast(text, ground.blend(under));
                assert!(ratio >= 4.5, "{name} {ground:?}: {ratio}");
                // 敷いた地が、まわりの地に溶けて消えない。
                if under != Color32::TRANSPARENT {
                    let edge = contrast(ground.blend(under), ground);
                    assert!(edge >= 1.08, "{name} の地 {ground:?}: {edge}");
                }
            }
        }
        // 自分宛ての行の中の確認のカードは、枠が行の地からはっきり分かれる（図形の目安 3:1）。
        assert!(contrast(theme::WARN, row) >= 3.0);
    }

    /// 画面のコードに直に書いた大きさ（字・余白・角丸・余白を引いた幅）を見つける式。行をまたいでも当たります。
    /// 0 は「無し」なので数えません。段の名前の中の数字（`SP_8`・`R_MD`）は、前に字が付くので当たりません。
    /// 見つからない形（変数に入れた数・`Vec2::new` の部品の大きさなど）は、`docs/architecture.md` の
    /// 「画面の決まりごと」に書いてあります。
    fn raw_sizes() -> regex::Regex {
        regex::Regex::new(concat!(
            r"\.size\(\s*\d",
            r"|FontId::(new|proportional|monospace)\(\s*\d",
            r"|add_space\(\s*(0*[1-9]|0\.0*[1-9])",
            r"|item_spacing(\.[xy])?\s*=\s*(0*[1-9]|(egui::)?(Vec2::(new|splat)|vec2)\([^)]*\b[1-9][0-9.]*\s*[,)])",
            r"|Margin::(same|symmetric)\([^)]*\b[1-9]\d*\s*[,)]",
            r"|Margin\s*\{[^}]*?\b(left|right|top|bottom):\s*[1-9]",
            r"|markdown::show(_with)?\([^)]*,\s*\d",
            // 角丸: 部品の `corner_radius(6)` と、`rect_filled(枠, 6.0, 色)` の 2 つ目。
            r"|CornerRadius::same\(\s*[1-9]",
            r"|corner_radius\(\s*[1-9]",
            r"|\.rect(_filled|_stroke)?\(\s*([^,()]|\(([^()]|\([^()]*\))*\))*,\s*[1-9]",
            // 幅と高さから引く（足す）余白。枠の線 1px の 2 本ぶん（2.0）までと、段に掛ける数
            // （`3.0 * tokens::SP_8`。数のすぐあとが `*`）は数えない。
            r"|\b(set_(min_|max_)?(width|height)|width)\(([^()]|\(([^()]|\([^()]*\))*\))*?[-+]\s*([3-9]|[1-9]\d+)(\.\d*)?\s*[-+/,)]",
        ))
        .unwrap()
    }

    #[test]
    fn 直に書いた大きさを見つける() {
        let raw = raw_sizes();
        for code in [
            "Margin { left: 14, ..Default::default() }",
            "Margin {\n    left: tokens::SP_8 as i8,\n    right: 6,\n}",
            "ui.set_width(width - 20.0);",
            "ui.set_width(\n    ui.available_width()\n        - 20.0,\n);",
            ".width(width - 4.0 * tokens::SP_4 - 14.0)",
            "painter.rect_filled(rect.shrink(1.0), 6.0, fill)",
            "Frame::new().corner_radius(6)",
            "ui.add_space(\n    10.0,\n)",
            "RichText::new(name).size(11.0)",
        ] {
            assert!(raw.is_match(code), "見つからない: {code}");
        }
        for code in [
            "Margin { left: tokens::SP_12 as i8, right: 0, top: 0, bottom: 0 }",
            "ui.set_width(width - 2.0 * tokens::SP_12);",
            "ui.set_width(icon + 3.0 * tokens::SP_8)",
            ".width(width - 4.0 * tokens::SP_4)",
            ".width(width - 12.0 * tokens::SP_2)",
            "ui.set_width(anchor.width() - tokens::SP_4 * 2.0 - 2.0);",
            "painter.rect_filled(rect, tokens::R_FULL, color)",
            "painter.rect(rect, tokens::radius(tokens::R_SM), fill, stroke, kind)",
            "ui.add_space(0.0)",
        ] {
            assert!(!raw.is_match(code), "当たらないはず: {code}");
        }
    }

    /// 見つけた行をまとめて出すので、`TextRole`・`SP_*`・`pad`・`R_*` に直してください。
    #[test]
    fn 段を通さない大きさを画面に直に書かない() {
        let raw = raw_sizes();
        // 写しの見本とテストの中は見ない。
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "tokens.rs" || name == "app_screenshots.rs" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            // ファイルの終わりの `mod tests` から下は、画面ではない。
            let screen = text.split("\nmod tests {").next().unwrap();
            let code: Vec<&str> = screen
                .lines()
                .map(|line| line.split("//").next().unwrap())
                .collect();
            let code = code.join("\n");
            for hit in raw.find_iter(&code) {
                let line = code[..hit.end()].matches('\n').count();
                let text = code.lines().nth(line).unwrap_or_default();
                found.push(format!("{name}:{}: {}", line + 1, text.trim()));
            }
        }
        assert!(
            found.is_empty(),
            "段を通さない大きさ:\n{}",
            found.join("\n")
        );
    }

    #[test]
    fn 行の高さは書体と大きさから1つに決まる() {
        for role in TextRole::ALL {
            assert_eq!(
                TextRole::line_height_of(&role.font()),
                Some(role.line_height()),
                "{role:?}"
            );
        }
        assert_eq!(TextRole::line_height_of(&FontId::proportional(14.0)), None);
    }

    /// `egui::Label::wrap` で折り返すと、行の高さの段が当たりません。`prose` に直してください。
    ///
    /// 見つけるのは `.wrap()` の直書きだけです。`ui.label` と `.wrap()` を付けない `egui::Label` も、縦に並べる所では
    /// 幅で折り返しますが、1 行だけのラベルと文字の並びからは見分けられないため、ここでは止めません。説明・エラー・
    /// 名前や URL のように長さの決まらない文を縦の並びに置くときは、点検で見て `ui.prose` にします。
    #[test]
    fn 折り返す文は_prose_で描く() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || name == "tokens.rs" || name == "prose.rs" {
                continue;
            }
            for (at, line) in std::fs::read_to_string(&path).unwrap().lines().enumerate() {
                let code = line.split("//").next().unwrap();
                assert!(!code.contains(".wrap()"), "{name}:{}: {line}", at + 1);
            }
        }
    }

    /// 流れるグラデーションは、1 つの場所に 1 つだけにします。文字は会話の「作業中…」の行と、内蔵ブラウザの操作中のバナー、
    /// 枠は入力欄だけです（ツールのカード・ステータスバー・一覧に足すと、同じ「作業中」が何重にも動く）。
    #[test]
    fn 流れるグラデーションは決めた場所だけに使う() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".rs")
                || ["tokens.rs", "fx.rs", "app_screenshots.rs"].contains(&name.as_str())
            {
                continue;
            }
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                let code = line.split("//").next().unwrap();
                for part in ["flow_text(", "flow_job(", "Border::Flowing("] {
                    if code.contains(part) {
                        found.push(format!("{name}: {part}"));
                    }
                }
            }
        }
        found.sort();
        assert_eq!(
            found,
            [
                "composer.rs: Border::Flowing(",
                "conversation.rs: flow_text(",
                "status_ui.rs: flow_text(",
            ]
        );
    }

    #[test]
    fn 余白は2のほかは4の倍数だけ() {
        for sp in [SP_4, SP_8, SP_12, SP_16, SP_20, SP_24, SP_32, SP_48] {
            assert_eq!(sp % 4.0, 0.0, "{sp}");
        }
        assert_eq!(SP_2, 2.0);
    }

    #[test]
    fn 文字の大きさはデザインの5段だけ() {
        let mut sizes: Vec<u32> = TextRole::ALL
            .iter()
            .map(|role| role.size() as u32)
            .collect();
        sizes.sort_unstable();
        sizes.dedup();
        assert_eq!(sizes, [12, 13, 15, 18, 22]);
    }
}
