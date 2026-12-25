//! アイコン。同じ作者の別のアプリ tanacode（<https://github.com/sny-tanaka/tanacode>、MIT ライセンス）の自作の線画
//! （そのリポジトリの `src/renderer/src/icons/icons.tsx`）を、そのまま写したものです。
//!
//! 24×24 の方眼に、線の端と角を丸めて描いてあります。大きさは 14・18・20 と、縦のバーの 24 の 4 段階だけで、
//! 小さいほど線を太くして、画面の上の太さをそろえます。色は描くときに付けます。
//! 絵の中身（`body`）は tanacode から機械的に写しているので、手で書き換えません。

use eframe::egui::{self, Color32, Response, Sense, Ui, Vec2, load::Bytes};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

/// アイコンの大きさ（px）。この 4 段階だけを使います。
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum IconSize {
    /// 14。小さい字（12・13）の横、行の中の操作、タグとチップの中。
    Small,
    /// 18。本文の字（15）の横、一覧の行、中のボタン。
    Medium,
    /// 20。列の見出しの題の横、大のボタン。
    Large,
    /// 24。縦のアイコンのバー。
    Bar,
}

impl IconSize {
    pub(crate) const fn px(self) -> f32 {
        match self {
            Self::Small => 14.0,
            Self::Medium => 18.0,
            Self::Large => 20.0,
            Self::Bar => 24.0,
        }
    }

    /// 24 の方眼での線の太さ。小さいほど太くして、画面の上の線を 1.3〜1.6px にそろえる。
    pub(crate) fn stroke(self) -> &'static str {
        match self {
            Self::Small => "2.2",
            Self::Medium => "1.9",
            Self::Large => "1.8",
            Self::Bar => "1.6",
        }
    }
}

/// tanacode のアイコン一式。まだ使っていないものも、同じ絵を後から描き直さずに済むよう写してあります。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Icon {
    // ---- パネル（アクティビティバー） ----
    Files,
    Search,
    /// ソース管理・今のブランチ
    Branch,
    /// タスク: 重なったカードと、動いていることを示す点
    Tasks,
    /// コンテキスト: 枠（コンテキスト）の中に、大きさの違う中身が並ぶ
    Context,
    /// MCP: 2 本の刃のあるプラグと、そこから下へ延びるコード（Claude Code につなぐ外の道具）
    Mcp,
    /// チェックリスト: 板の上に、チェックの付いた行と付いていない行が並ぶ
    Checklist,
    // ---- Git ----
    /// worktree: 1 つの幹から 2 つに分かれる（ブランチの印とは別の形）
    Worktree,
    /// 最新のデフォルトブランチへ切り替える: 家（帰る場所）に下向きの矢印
    DefaultBranch,
    /// フェッチ: リモートの最新の情報を取ってくる（雲から下へ）
    Fetch,
    /// プル: 矢印が線（手元のブランチ）へ下りる
    Pull,
    /// プッシュ: 矢印が線（リモート）へ上がる
    Push,
    /// コミット: 履歴の線（左右）の上の、コミットの丸
    Commit,
    /// 変更を破棄: 元に戻す矢印
    Undo,
    /// 差分: 枠の中の + と −
    Diff,
    /// 差分の見せ方: 左右に並べる（枠を縦に割る）と、1 列にそろえる（枠を横に割る）
    Columns,
    Rows,
    /// ソース管理の見せ方: ファイルの一覧（同じ幅の行が並ぶ）と、フォルダごとのツリー（下の行ほど右に下がる）。
    /// ツリーの形（TreeView）は、タスクの一覧のワークフローの種類の印にも使う（委任の Flow と見分ける）。
    ListView,
    TreeView,
    // ---- 操作 ----
    Close,
    Add,
    /// 別の場所へ写す（チェックリストのカードを、別のセッションへコピーする）: 重なった 2 枚の紙
    Copy,
    Minus,
    More,
    Trash,
    Archive,
    /// アーカイブから戻す: 箱から上へ
    Unarchive,
    /// 更新・再読み込み・もう一度・再起動: 時計回りの矢印
    Reload,
    /// 止める: 角の丸い四角（塗りつぶし）
    Stop,
    /// 実行: 右向きの三角（塗りつぶし）
    Play,
    /// 電源（オンライン・オフライン）: 上が切れた円と、その切れ目から下りる縦の線
    Power,
    /// 送る: 紙飛行機
    Send,
    /// 予約: 時計（時刻を指定して送る）
    Schedule,
    /// 編集: 鉛筆（書いたものを書き直す）
    Edit,
    /// 圧縮: 上下から中心へ
    Compress,
    /// 最適化圧縮（会話を消して、チェックリストから再開する）: 圧縮の絵を左に寄せ、右上にきらめき（4 つの角の星）を足す
    OptimizedCompress,
    /// ここまで戻す: 反時計回りの矢印と時計
    Rewind,
    /// 別の場所で開く: 枠から右上へ
    ExternalLink,
    /// 作業を書き出す: 紙から右へ出る矢印
    Export,
    /// プレビュー（見え方を確かめる）: 目
    Eye,
    /// 開発者ツール: < / >
    Code,
    /// チャット: 左下に尾の付いた吹き出し（スマホの画面の下のタブ）
    Chat,
    /// 翻訳: 左上に「文」、右下に「A」
    Translate,
    /// ウォークスルー: コードを説明する吹き出し（吹き出しの中に < >）
    Walkthrough,
    /// 要素を選ぶ: 点線の枠とカーソル
    Pointer,
    // ---- 向き ----
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    /// 展開・「開く」: 右向き。開いたら 90 度回す（DisclosureIcon が回す）
    ChevronRight,
    /// プルダウン（選ぶと一覧が開く）
    ChevronDown,
    /// 新しいバージョンをダウンロードする: 受け皿へ下向き
    Download,
    // ---- 状態 ----
    Check,
    CheckCircle,
    ErrorCircle,
    InfoCircle,
    AlertCircle,
    ArrowUpCircle,
    ArrowDownCircle,
    /// 警告
    Warning,
    // ---- もの ----
    Folder,
    File,
    Globe,
    /// ターミナル（下のパネル）
    Terminal,
    /// Claude の画面（Claude Code が描いている画面そのもの）
    Monitor,
    /// タスク（エージェントが動かしている裏のコマンド・ワークフロー・委任。右のパネルと入力欄の上のトレイ）:
    /// 上の箱から、下の 2 つの箱へ線が分かれる（組織図。フロー図とは向きが違う）
    Parent,
    /// ワークフローの概要（フロー図）: 左の箱から右の 2 つの箱へ線が分かれる
    Flow,
    /// Remote Control: スマホと、そこへ届く電波
    Remote,
    /// 離席モード: だれも座っていない椅子（横から見た形。背もたれ・座面・脚）
    Away,
    /// 通知: ベル
    Bell,
    /// 後で見る: しおり（上が平らで、下が V に切れた細長い札）
    Bookmark,
    /// ログアウト: 開いた枠から右へ出る矢印
    Logout,
    /// ピン: 留めてある（チェックで消えない、決定事項のリストとカード）
    Pin,
    /// 錠: 閉じた錠（ロック中）と、開いた錠
    Lock,
    Unlock,
    /// スタンプを付ける: 角の丸い四角のスタンプ（笑顔）と、右上の欠けた角に +
    AddStamp,
    /// 設定: 3 本の線と、それぞれのつまみ（調整のつまみ）
    Settings,
    /// 人: 頭と肩（プロフィール）
    User,
    /// 人たち: 前と後ろに 2 人（メンバー）
    Users,
    /// 鍵: ログイン
    Key,
    // ---- デザインシステムで足したもの（docs/design/system/guide/2-icons.md。tanacode の線画の決まりで描いた） ----
    /// 添付する: クリップ
    Paperclip,
    /// エージェントを追加する: 人と、右下の +
    UserAdd,
    /// 名前を変える（その場で）: 枠の中の文字と、文字のカーソル
    Rename,
    /// チャンネル: #
    Hash,
    /// スレッド・スレッドで返信: 重なった 2 つの吹き出し
    Thread,
    /// 引用して返信: 引用符
    Quote,
    /// エージェントからの質問: 丸の中の ?
    Question,
    /// メンション: @
    At,
    /// アプリの設定: 歯車（エージェントの設定のつまみと分ける）
    Gear,
    /// 接続: 刃のあるプラグと、曲がって延びるコード
    Plug,
    /// プラグイン: 上と右に出っ張りのあるパズルのピース
    Puzzle,
    /// チャンネルマスター: 王冠
    Crown,
    /// Finder で開く: フォルダと、左下から出る矢印
    Reveal,
    /// 大文字と小文字を区別: Aa
    Case,
    /// 正規表現: .*（星と点）
    Regex,
    /// 並べ替え（大きい順）: 短くなる線と、下向きの矢印
    Sort,
    /// 絞り込み: じょうご
    Filter,
    /// 画像: 額の中の山と日
    Image,
    /// 取り込み中（在席）: 丸の中の横線（通り抜けられない）
    Busy,
    /// 接続の種類 CLI のエージェント（Claude Code・Codex）: 端末の枠と、ひらめきの星
    CliAgent,
    /// 接続の種類 雲の API（OpenAI・Gemini）: 雲
    CloudApi,
    /// 接続の種類 この Mac のモデル（Ollama）: 足のあるチップ
    LocalModel,
    /// 接続の種類 互換の URL: 鎖のつなぎ
    CustomEndpoint,
    /// 画像を枠に合わせる: 四隅のかぎ
    Fit,
    /// 画像を実寸（100%）で: 1:1
    ActualSize,
    /// ページの幅 スマホ: 縦長の板と、下のホームの線
    Phone,
    /// ページの幅 タブレット: 少し横に広い縦長の板と、下のホームの線
    Tablet,
}

impl Icon {
    /// すべてのアイコン（確かめるときに使います）。
    #[cfg(test)]
    pub(crate) const ALL: [Self; 107] = [
        Self::Files,
        Self::Search,
        Self::Branch,
        Self::Tasks,
        Self::Context,
        Self::Mcp,
        Self::Checklist,
        Self::Worktree,
        Self::DefaultBranch,
        Self::Fetch,
        Self::Pull,
        Self::Push,
        Self::Commit,
        Self::Undo,
        Self::Diff,
        Self::Columns,
        Self::Rows,
        Self::ListView,
        Self::TreeView,
        Self::Close,
        Self::Add,
        Self::Copy,
        Self::Minus,
        Self::More,
        Self::Trash,
        Self::Archive,
        Self::Unarchive,
        Self::Reload,
        Self::Stop,
        Self::Play,
        Self::Power,
        Self::Send,
        Self::Schedule,
        Self::Edit,
        Self::Compress,
        Self::OptimizedCompress,
        Self::Rewind,
        Self::ExternalLink,
        Self::Export,
        Self::Eye,
        Self::Code,
        Self::Chat,
        Self::Translate,
        Self::Walkthrough,
        Self::Pointer,
        Self::ArrowUp,
        Self::ArrowDown,
        Self::ArrowLeft,
        Self::ArrowRight,
        Self::ChevronRight,
        Self::ChevronDown,
        Self::Download,
        Self::Check,
        Self::CheckCircle,
        Self::ErrorCircle,
        Self::InfoCircle,
        Self::AlertCircle,
        Self::ArrowUpCircle,
        Self::ArrowDownCircle,
        Self::Warning,
        Self::Folder,
        Self::File,
        Self::Globe,
        Self::Terminal,
        Self::Monitor,
        Self::Parent,
        Self::Flow,
        Self::Remote,
        Self::Away,
        Self::Bell,
        Self::Bookmark,
        Self::Logout,
        Self::Pin,
        Self::Lock,
        Self::Unlock,
        Self::AddStamp,
        Self::Settings,
        Self::User,
        Self::Users,
        Self::Key,
        Self::Paperclip,
        Self::UserAdd,
        Self::Rename,
        Self::Hash,
        Self::Thread,
        Self::Quote,
        Self::Question,
        Self::At,
        Self::Gear,
        Self::Plug,
        Self::Puzzle,
        Self::Crown,
        Self::Reveal,
        Self::Case,
        Self::Regex,
        Self::Sort,
        Self::Filter,
        Self::Image,
        Self::Busy,
        Self::CliAgent,
        Self::CloudApi,
        Self::LocalModel,
        Self::CustomEndpoint,
        Self::Fit,
        Self::ActualSize,
        Self::Phone,
        Self::Tablet,
    ];

    /// `<svg>` の中身（遠隔操作のスマホの画面にも、同じ線画として渡します）。
    pub(crate) fn body(self) -> &'static str {
        match self {
            Self::User => {
                r##"<circle cx="12" cy="8" r="4"/><path d="M4.5 20.5a7.5 7.5 0 0 1 15 0"/>"##
            }
            Self::Users => {
                r##"<circle cx="9" cy="8.5" r="3.5"/><path d="M2.5 20a6.5 6.5 0 0 1 13 0"/><path d="M15.5 5.2a3.5 3.5 0 0 1 0 6.6"/><path d="M18 14.2a6.5 6.5 0 0 1 3.5 5.8"/>"##
            }
            Self::Key => {
                r##"<circle cx="8" cy="15" r="4.5"/><path d="M11.2 11.8 20 3"/><path d="M16.5 6.5l2.5 2.5M14 9l2 2"/>"##
            }
            Self::Settings => {
                r##"<path d="M4 6.5h8M16 6.5h4M4 12h3M11 12h9M4 17.5h10M18 17.5h2"/><circle cx="14" cy="6.5" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="16" cy="17.5" r="2"/>"##
            }
            Self::Files => {
                r##"<path d="M14 3H7a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2V7z"/><path d="M14 3v4h4"/><path d="M9 21h8a2 2 0 0 0 2-2V9" opacity="0.5"/>"##
            }
            Self::Search => r##"<circle cx="10.5" cy="10.5" r="6"/><path d="M15 15l5 5"/>"##,
            Self::Branch => {
                r##"<circle cx="7" cy="5.5" r="2"/><circle cx="7" cy="18.5" r="2"/><circle cx="17" cy="8.5" r="2"/><path d="M7 7.5v9"/><path d="M17 10.5c0 3-2.5 4-6 4.5-2 .3-4 1-4 1.5"/>"##
            }
            Self::Tasks => {
                r##"<rect x="4" y="8" width="16" height="12" rx="2"/><path d="M7 5h10"/><path d="M8 12.5h5M8 16h8"/><circle cx="16.5" cy="12.5" r="1" fill="#fff" stroke="none"/>"##
            }
            Self::Context => {
                r##"<rect x="3.5" y="3.5" width="17" height="17" rx="2.5"/><path d="M7.75 7.75h8.5M7.75 12h5.5M7.75 16.25h2.5"/>"##
            }
            Self::Mcp => {
                r##"<path d="M9.5 3.5v4M14.5 3.5v4"/><path d="M8.5 7.5h7a1.5 1.5 0 0 1 1.5 1.5v2a5 5 0 0 1-10 0V9a1.5 1.5 0 0 1 1.5-1.5z"/><path d="M12 16v5"/>"##
            }
            Self::Checklist => {
                r##"<rect x="4" y="3.5" width="16" height="17" rx="2.5"/><path d="m7.5 9 1.5 1.5L11.5 8"/><path d="M14 9.5h2.5"/><rect x="7.5" y="13.5" width="3" height="3" rx="1.2"/><path d="M14 15h2.5"/>"##
            }
            Self::Worktree => {
                r##"<circle cx="6" cy="5" r="2"/><circle cx="18" cy="5" r="2"/><circle cx="12" cy="19" r="2"/><path d="M6 7v1.5A2.5 2.5 0 0 0 8.5 11h7A2.5 2.5 0 0 0 18 8.5V7"/><path d="M12 11v6"/>"##
            }
            Self::DefaultBranch => {
                r##"<path d="M3 11 12 3l9 8"/><path d="M5 9.5V20h14V9.5"/><path d="M12 10.5v6"/><path d="M9.5 14 12 16.5 14.5 14"/>"##
            }
            Self::Fetch => {
                r##"<path d="M7 17.5a4.5 4.5 0 0 1-.5-8.97A6 6 0 0 1 18 9.5a4 4 0 0 1-1 8"/><path d="M12 12v8.5"/><path d="M9 17.5l3 3 3-3"/>"##
            }
            Self::Pull => {
                r##"<path d="M12 3.5v11"/><path d="M7.5 10.5 12 15l4.5-4.5"/><path d="M5 20h14"/>"##
            }
            Self::Push => {
                r##"<path d="M5 4h14"/><path d="M12 20.5v-11"/><path d="M7.5 13.5 12 9l4.5 4.5"/>"##
            }
            Self::Commit => r##"<circle cx="12" cy="12" r="3"/><path d="M3 12h6M15 12h6"/>"##,
            Self::Undo => {
                r##"<path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11"/>"##
            }
            Self::Diff => {
                r##"<rect x="3.5" y="3.5" width="17" height="17" rx="2.5"/><path d="M12 7.5v5M9.5 10h5"/><path d="M9.5 16h5"/>"##
            }
            Self::Columns => {
                r##"<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M12 4v16"/>"##
            }
            Self::Rows => {
                r##"<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M3 12h18"/>"##
            }
            Self::ListView => r##"<path d="M4 6h16M4 12h16M4 18h16"/>"##,
            Self::TreeView => r##"<path d="M4 6h16"/><path d="M8 6v12M8 12h12M8 18h12"/>"##,
            Self::Close => r##"<path d="M6 6l12 12M18 6 6 18"/>"##,
            Self::Add => r##"<path d="M12 5v14M5 12h14"/>"##,
            Self::Copy => {
                r##"<rect x="9" y="9" width="11.5" height="11.5" rx="2"/><path d="M15 5.5V5a1.5 1.5 0 0 0-1.5-1.5h-8A2 2 0 0 0 3.5 5.5v8A1.5 1.5 0 0 0 5 15h.5"/>"##
            }
            Self::Minus => r##"<path d="M5 12h14"/>"##,
            Self::More => {
                r##"<circle cx="5.5" cy="12" r="1" fill="#fff"/><circle cx="12" cy="12" r="1" fill="#fff"/><circle cx="18.5" cy="12" r="1" fill="#fff"/>"##
            }
            Self::Trash => {
                r##"<path d="M4 7h16"/><path d="M9.5 7V4.5h5V7"/><path d="M6.5 7l.8 12.2a1 1 0 0 0 1 .8h7.4a1 1 0 0 0 1-.8L17.5 7"/><path d="M10 11v5M14 11v5"/>"##
            }
            Self::Archive => {
                r##"<rect x="3" y="4" width="18" height="4.5" rx="1.2"/><path d="M5 8.5V18a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8.5"/><path d="M10 12.5h4"/>"##
            }
            Self::Unarchive => {
                r##"<rect x="3" y="4" width="18" height="4.5" rx="1.2"/><path d="M5 8.5V18a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8.5"/><path d="M12 17v-6M9 13.5l3-3 3 3"/>"##
            }
            Self::Reload => {
                r##"<path d="M20 12a8 8 0 1 1-2.34-5.66L20 8.5"/><path d="M20 3.5v5h-5"/>"##
            }
            Self::Stop => {
                r##"<rect x="6" y="6" width="12" height="12" rx="2.5" fill="#fff" stroke="none"/>"##
            }
            Self::Play => r##"<path d="M8 5.5v13l11-6.5z" fill="#fff"/>"##,
            Self::Power => r##"<path d="M12 3v8"/><path d="M7.05 6.3a8 8 0 1 0 9.9 0"/>"##,
            Self::Send => {
                r##"<path d="M21 3 10.5 13.5"/><path d="M21 3l-6.8 18-3.7-7.5L3 9.8z"/>"##
            }
            Self::Schedule => r##"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3.5 2"/>"##,
            Self::Edit => {
                r##"<path d="M4.5 19.5l.9-4.2L15.3 5.4a2.1 2.1 0 0 1 3 0l.3.3a2.1 2.1 0 0 1 0 3L8.7 18.6z"/><path d="M13.3 7.4l3.3 3.3"/>"##
            }
            Self::Compress => {
                r##"<path d="M12 3v5M9.5 5.5 12 8l2.5-2.5"/><path d="M12 21v-5M9.5 18.5 12 16l2.5 2.5"/><path d="M4 12h16"/>"##
            }
            Self::OptimizedCompress => {
                r##"<path d="M8 3v5M5.5 5.5 8 8l2.5-2.5"/><path d="M8 21v-5M5.5 18.5 8 16l2.5 2.5"/><path d="M3 12h10"/><path d="M17.5 2.5Q18.6 5.4 21.5 6.5 18.6 7.6 17.5 10.5 16.4 7.6 13.5 6.5 16.4 5.4 17.5 2.5z"/>"##
            }
            Self::Rewind => {
                r##"<path d="M3.5 12a8.5 8.5 0 1 0 2.6-6.1L3.5 8.5"/><path d="M3.5 3.5v5h5"/><path d="M12 7.5V12l3 2"/>"##
            }
            Self::ExternalLink => {
                r##"<path d="M13 4h7v7"/><path d="M20 4l-9 9"/><path d="M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/>"##
            }
            Self::Export => {
                r##"<path d="M15 8V5a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h7a2 2 0 0 0 2-2v-3"/><path d="M9 12h12"/><path d="M18 9l3 3-3 3"/>"##
            }
            Self::Eye => {
                r##"<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>"##
            }
            Self::Code => r##"<path d="M8.5 8 4.5 12l4 4M15.5 8l4 4-4 4M13.5 5.5l-3 13"/>"##,
            Self::Chat => {
                r##"<path d="M5.5 4.5h13a2.5 2.5 0 0 1 2.5 2.5v8a2.5 2.5 0 0 1-2.5 2.5H10l-4.5 3.5v-3.5a2.5 2.5 0 0 1-2.5-2.5V7a2.5 2.5 0 0 1 2.5-2.5"/>"##
            }
            Self::Translate => {
                r##"<path d="M3.5 6h9M8 3.5V6"/><path d="M10.5 6c-.6 3.2-2.6 5.6-6 7.5M5.5 6c.6 3.2 2.6 5.6 6 7.5"/><path d="M12.5 21l4-10 4 10M14 17.5h5"/>"##
            }
            Self::Walkthrough => {
                r##"<path d="M5 4h14a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-8l-5 4v-4H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z"/><path d="m10 8.5-2.5 2 2.5 2"/><path d="m14 8.5 2.5 2-2.5 2"/>"##
            }
            Self::Pointer => {
                r##"<rect x="3" y="3" width="14" height="14" rx="2" stroke-dasharray="2.6 2.6"/><path d="M11.5 11.5 21 15l-4 1.8L15 21z"/>"##
            }
            Self::ArrowUp => r##"<path d="M12 19V5M6 11l6-6 6 6"/>"##,
            Self::ArrowDown => r##"<path d="M12 5v14M6 13l6 6 6-6"/>"##,
            Self::ArrowLeft => r##"<path d="M19 12H5M11 6l-6 6 6 6"/>"##,
            Self::ArrowRight => r##"<path d="M5 12h14M13 6l6 6-6 6"/>"##,
            Self::ChevronRight => r##"<path d="M9 6l6 6-6 6"/>"##,
            Self::ChevronDown => r##"<path d="M6 9l6 6 6-6"/>"##,
            Self::Download => {
                r##"<path d="M12 4v10.5M7.5 10.5 12 15l4.5-4.5"/><path d="M5 15v3a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-3"/>"##
            }
            Self::Check => r##"<path d="M5 12.5l4.8 4.8L19 7.5"/>"##,
            Self::CheckCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="m8 12.3 2.8 2.8L16 9.6"/>"##
            }
            Self::ErrorCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M9.2 9.2l5.6 5.6M14.8 9.2l-5.6 5.6"/>"##
            }
            Self::InfoCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M12 11v5.2"/><circle cx="12" cy="7.9" r="1" fill="#fff" stroke="none"/>"##
            }
            Self::AlertCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.2"/><circle cx="12" cy="16.3" r="1" fill="#fff" stroke="none"/>"##
            }
            Self::ArrowUpCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M12 16V8.5M8.5 11.8 12 8.3l3.5 3.5"/>"##
            }
            Self::ArrowDownCircle => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M12 8v7.5M8.5 12.2l3.5 3.5 3.5-3.5"/>"##
            }
            Self::Warning => {
                r##"<path d="M10.3 4.3 2.9 17.2A2 2 0 0 0 4.6 20h14.8a2 2 0 0 0 1.7-2.8L13.7 4.3a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4.5"/><circle cx="12" cy="17" r="0.9" fill="#fff" stroke="none"/>"##
            }
            Self::Folder => {
                r##"<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"##
            }
            Self::File => {
                r##"<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>"##
            }
            Self::Globe => {
                r##"<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.5 3.8 5.5 3.8 9s-1.3 6.5-3.8 9c-2.5-2.5-3.8-5.5-3.8-9S9.5 5.5 12 3z"/>"##
            }
            Self::Terminal => {
                r##"<rect x="3" y="4" width="18" height="16" rx="2.5"/><path d="M7 10l3 2.5L7 15"/><path d="M12.5 15.5H17"/>"##
            }
            Self::Monitor => {
                r##"<rect x="3" y="4" width="18" height="12" rx="2.5"/><path d="M9 20h6M12 16v4"/>"##
            }
            Self::Parent => {
                r##"<rect x="8" y="3" width="8" height="6" rx="1.2"/><rect x="3" y="15" width="6" height="5.5" rx="1.2"/><rect x="15" y="15" width="6" height="5.5" rx="1.2"/><path d="M12 9v3M6 15v-1.5A1.5 1.5 0 0 1 7.5 12h9a1.5 1.5 0 0 1 1.5 1.5V15"/>"##
            }
            Self::Flow => {
                r##"<rect x="3" y="9.5" width="6" height="5" rx="1.2"/><rect x="15" y="4" width="6" height="5" rx="1.2"/><rect x="15" y="15" width="6" height="5" rx="1.2"/><path d="M9 12h2.5a1.5 1.5 0 0 0 1.5-1.5V8a1.5 1.5 0 0 1 1.5-1.5H15M13 12v3.5a1.5 1.5 0 0 0 1.5 1.5H15"/>"##
            }
            Self::Remote => {
                r##"<rect x="4" y="5" width="10" height="16" rx="2"/><path d="M8 18h2"/><path d="M17 8.5a3.5 3.5 0 0 1 0 5"/><path d="M19.6 6a7 7 0 0 1 0 10"/>"##
            }
            Self::Away => {
                r##"<path d="M6 3.5v9"/><rect x="6" y="12.5" width="13" height="3" rx="1.3"/><path d="M7.5 15.5v5M17.5 15.5v5"/>"##
            }
            Self::Bell => {
                r##"<path d="M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9"/><path d="M10.3 21a1.94 1.94 0 0 0 3.4 0"/>"##
            }
            Self::Logout => {
                r##"<path d="M10 3.5H5.5a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2H10"/><path d="M9.5 12h11"/><path d="M17.5 9l3 3-3 3"/>"##
            }
            Self::Bookmark => r##"<path d="M6.5 3.5h11v17l-5.5-4-5.5 4z"/>"##,
            Self::Pin => {
                r##"<path d="M9 3.5h6l-1 6.5 3.5 3.5v1.5h-11v-1.5L10 10z"/><path d="M12 15v5.5"/>"##
            }
            Self::Lock => {
                r##"<rect x="4.5" y="10.5" width="15" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>"##
            }
            Self::Unlock => {
                r##"<rect x="4.5" y="10.5" width="15" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 7.6-1.7"/>"##
            }
            Self::AddStamp => {
                r##"<path d="M13 4.5H6.5a3 3 0 0 0-3 3v10a3 3 0 0 0 3 3h10a3 3 0 0 0 3-3V11"/><circle cx="9" cy="11.2" r="1" fill="#fff" stroke="none"/><circle cx="14" cy="11.2" r="1" fill="#fff" stroke="none"/><path d="M8.3 15a3.7 3.7 0 0 0 6.4 0"/><path d="M19 2.5v6M16 5.5h6"/>"##
            }
            Self::Paperclip => {
                r##"<path d="M19.5 11.2 12 18.7a4.6 4.6 0 0 1-6.5-6.5l7.8-7.8a3.1 3.1 0 0 1 4.4 4.4l-7.7 7.7a1.6 1.6 0 0 1-2.2-2.2l7-7"/>"##
            }
            Self::UserAdd => {
                r##"<circle cx="10" cy="8" r="4"/><path d="M3 20.5a7 7 0 0 1 11.6-5.3"/><path d="M18.5 14v6.5M15.25 17.25h6.5"/>"##
            }
            Self::Rename => {
                r##"<path d="M13 6.5H5.5a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2H13"/><path d="M7 12h3"/><path d="M18 4v16M16 4h4M16 20h4"/>"##
            }
            Self::Hash => r##"<path d="M10 3.5 8 20.5M16 3.5l-2 17M4.5 8.5h16M3.5 15.5h16"/>"##,
            Self::Thread => {
                r##"<path d="M8.5 8V5.5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2V11a2 2 0 0 1-2 2H18v2.5l-2.5-2.2"/><path d="M3.5 10a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H9.5l-3.5 3v-3h-.5a2 2 0 0 1-2-2z"/>"##
            }
            Self::Quote => {
                r##"<path d="M10 7H5.5A1.5 1.5 0 0 0 4 8.5v3A1.5 1.5 0 0 0 5.5 13H10z"/><path d="M10 13c0 2.6-1.4 4.2-4 5"/><path d="M20 7h-4.5A1.5 1.5 0 0 0 14 8.5v3a1.5 1.5 0 0 0 1.5 1.5H20z"/><path d="M20 13c0 2.6-1.4 4.2-4 5"/>"##
            }
            Self::Question => {
                r##"<circle cx="12" cy="12" r="8.5"/><path d="M9.6 9.6a2.5 2.5 0 0 1 4.9.6c0 1.7-2.5 2.2-2.5 3.8"/><circle cx="12" cy="17" r="1" fill="#fff" stroke="none"/>"##
            }
            Self::At => {
                r##"<circle cx="12" cy="12" r="3.5"/><path d="M15.5 8.5v4.75a2.25 2.25 0 0 0 4.5 0V12a8 8 0 1 0-3.2 6.4"/>"##
            }
            Self::Gear => {
                r##"<circle cx="12" cy="12" r="2.8"/><path d="M10.2 3.5h3.6l.6 2.4 1.8 1 2.4-.7 1.8 3.1-1.8 1.7v2l1.8 1.7-1.8 3.1-2.4-.7-1.8 1-.6 2.4h-3.6l-.6-2.4-1.8-1-2.4.7-1.8-3.1L5.2 13v-2L3.4 9.3l1.8-3.1 2.4.7 1.8-1z"/>"##
            }
            Self::Plug => {
                r##"<path d="M8 3v4M13 3v4"/><path d="M5.5 7h10v3a5 5 0 0 1-10 0z"/><path d="M10.5 15v1.5a3 3 0 0 0 3 3h2a3 3 0 0 1 3 3"/>"##
            }
            Self::Puzzle => {
                r##"<path d="M4 8.5h4a2.25 2.25 0 1 1 4.5 0h4v4a2.25 2.25 0 1 1 0 4.5v3.5H4z"/>"##
            }
            Self::Crown => {
                r##"<path d="M4 17.5 3 7.5l5 4 4-6.5 4 6.5 5-4-1 10z"/><path d="M5 20.5h14"/>"##
            }
            Self::Reveal => {
                r##"<path d="M3.5 11V6.5a2 2 0 0 1 2-2h3.8l2 2.5h7.2a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H13"/><path d="M4 20l6-6"/><path d="M5.5 14H10v4.5"/>"##
            }
            Self::Case => {
                r##"<path d="M2.5 18 7 6l4.5 12M4.2 13.5h5.6"/><circle cx="17.25" cy="15" r="3"/><path d="M20.25 11.5V18"/>"##
            }
            Self::Regex => {
                r##"<path d="M17 3.5v9M13.1 5.75l7.8 4.5M13.1 10.25l7.8-4.5"/><rect x="4" y="15" width="4.5" height="4.5" rx="1"/>"##
            }
            Self::Sort => {
                r##"<path d="M3.5 6h10M3.5 12h7M3.5 18h4"/><path d="M18 5v14M15 16l3 3 3-3"/>"##
            }
            Self::Filter => r##"<path d="M3.5 5h17l-6.5 8v6l-4-2v-4z"/>"##,
            Self::Image => {
                r##"<rect x="3.5" y="4.5" width="17" height="15" rx="2.5"/><circle cx="9" cy="10" r="1.8"/><path d="M20.5 15.5l-5-5-9 9"/>"##
            }
            Self::Busy => r##"<circle cx="12" cy="12" r="8.5"/><path d="M8 12h8"/>"##,
            Self::CliAgent => {
                r##"<rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M6.5 10l2.5 2-2.5 2"/><path d="M15.5 8.5c.3 1.8.9 2.4 2.7 2.7-1.8.3-2.4.9-2.7 2.7-.3-1.8-.9-2.4-2.7-2.7 1.8-.3 2.4-.9 2.7-2.7z"/>"##
            }
            Self::CloudApi => {
                r##"<path d="M7 18.5h10.5a4 4 0 0 0 .6-7.95A6 6 0 0 0 6.6 9.1 4.75 4.75 0 0 0 7 18.5z"/>"##
            }
            Self::LocalModel => {
                r##"<rect x="6.5" y="6.5" width="11" height="11" rx="2"/><rect x="10" y="10" width="4" height="4" rx="0.8"/><path d="M9.5 3v3.5M14.5 3v3.5M9.5 17.5V21M14.5 17.5V21M3 9.5h3.5M3 14.5h3.5M17.5 9.5H21M17.5 14.5H21"/>"##
            }
            Self::CustomEndpoint => {
                r##"<path d="M10 14a4 4 0 0 0 5.66 0l3-3a4 4 0 0 0-5.66-5.66l-1 1"/><path d="M14 10a4 4 0 0 0-5.66 0l-3 3a4 4 0 0 0 5.66 5.66l1-1"/>"##
            }
            Self::Fit => {
                r##"<path d="M4 9V5.5A1.5 1.5 0 0 1 5.5 4H9M15 4h3.5A1.5 1.5 0 0 1 20 5.5V9M20 15v3.5a1.5 1.5 0 0 1-1.5 1.5H15M9 20H5.5A1.5 1.5 0 0 1 4 18.5V15"/>"##
            }
            Self::ActualSize => {
                r##"<path d="M5 9.5l2.5-2V17M16.5 9.5l2.5-2V17"/><circle cx="12" cy="10.5" r="1" fill="#fff"/><circle cx="12" cy="15" r="1" fill="#fff"/>"##
            }
            Self::Phone => {
                r##"<rect x="7" y="3" width="10" height="18" rx="2"/><path d="M11 18h2"/>"##
            }
            Self::Tablet => {
                r##"<rect x="4.5" y="3" width="15" height="18" rx="2"/><path d="M10.5 18h3"/>"##
            }
        }
    }
}

impl Icon {
    /// 描くための SVG。線の太さが大きさごとに違うので、大きさごとに 1 つ作って使い回します。
    fn source(self, size: IconSize) -> (String, Bytes) {
        type Cache = Mutex<HashMap<(Icon, IconSize), (String, Arc<[u8]>)>>;
        static CACHE: OnceLock<Cache> = OnceLock::new();
        let mut cache = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (uri, bytes) = cache.entry((self, size)).or_insert_with(|| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="#fff" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round">{}</svg>"##,
                size.stroke(),
                self.body()
            );
            (
                format!("bytes://icon/{self:?}-{}.svg", size.px()),
                Arc::from(svg.into_bytes()),
            )
        });
        (uri.clone(), Bytes::Shared(bytes.clone()))
    }

    /// 色を付けた絵。
    pub(crate) fn image(self, size: IconSize, color: Color32) -> egui::Image<'static> {
        let (uri, bytes) = self.source(size);
        egui::Image::from_bytes(uri, bytes)
            .fit_to_exact_size(Vec2::splat(size.px()))
            .tint(color)
    }

    /// 場所を取らずに、決めた位置へ描きます。
    pub(crate) fn paint(self, ui: &Ui, center: egui::Pos2, size: IconSize, color: Color32) {
        let rect = egui::Rect::from_center_size(center, Vec2::splat(size.px()));
        self.image(size, color).paint_at(ui, rect);
    }

    /// 文字の並びの中に置きます。
    pub(crate) fn show(self, ui: &mut Ui, size: IconSize, color: Color32) -> Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(size.px()), Sense::hover());
        if ui.is_rect_visible(rect) {
            self.paint(ui, rect.center(), size, color);
        }
        response
    }
}

// ---- ボタン ----
// 正本は `docs/design/system/components/` の Button・IconButton・ToggleButton。
// 主は「塗らない紫」（`SEND_*`）の 1 種類だけで、紫で塗るボタンは作らない。

/// 地・枠・中身の色。`None` は描かない。
struct ButtonLook {
    fill: Option<Color32>,
    border: Option<Color32>,
    /// 押している間に地へ重ねる色。
    pressed: Option<Color32>,
    icon: Color32,
    text: Color32,
}

impl ButtonLook {
    /// 地と枠を描きます。
    fn paint(&self, ui: &Ui, rect: egui::Rect, radius: u8, enabled: bool) {
        let painter = ui.painter();
        if let Some(fill) = self.fill {
            painter.rect_filled(rect, radius, fill);
        }
        if let Some(pressed) = self.pressed {
            painter.rect_filled(rect, radius, pressed);
        }
        if let Some(border) = self.border {
            let border = if enabled {
                border
            } else {
                crate::fx::disabled(border)
            };
            painter.rect_stroke(
                rect,
                radius,
                egui::Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
        }
    }
}

/// 乗せた・押したの様子（無効のときはどちらも無し）。
#[derive(Clone, Copy)]
struct Pointer {
    hovered: bool,
    pressed: bool,
}

impl Pointer {
    fn of(response: &Response, enabled: bool) -> Self {
        Self {
            hovered: enabled && response.hovered(),
            pressed: enabled && response.is_pointer_button_down_on(),
        }
    }
}

/// 押せるボタンの後始末（指の形のカーソル）。
fn pointing(response: Response, enabled: bool) -> Response {
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// アイコンだけのボタン（IconButton）の大きさと色合い。大きさは 24・32・36 の 3 つだけです。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonStyle {
    /// 小・控えめ（24×24・アイコン 14・角丸 `R_XS`）。行の中の操作と、欄の中の ×。
    Small,
    /// 小・控えめ・危ない（ゴミ箱・外す）。乗せると `DANGER_TINT` の地と `DANGER` のアイコンになります。
    SmallDanger,
    /// 小の箱に中のアイコン（24×24・アイコン 18・角丸 `R_XS`）。投稿に乗せて出る帯だけ（帯を名前の行の高さに収めながら、
    /// アイコンは小さくしない）。
    Bar,
    /// 中・控えめ（32×32・アイコン 18）。見出しの帯・パネルの見出し・入力欄の下の段（送信も）・ダイアログの ×。
    Ghost,
    /// 中・枠付き（32×32）。入力欄の横に並ぶときだけ（欄と高さをそろえる）。同じ帯に控えめと混ぜません。
    Boxed,
    /// 中・中断（32×32）。ふだんから `DANGER_TINT` の地・`DANGER_A40` の枠・`DANGER` のアイコン。
    Stop,
    /// 大・浮かぶ（36×36・丸・アイコン 20）。一覧の上に重ねて出すボタン（最新へ戻る ↓）だけ。
    /// 下の中身の上で触りやすいよう、大 36 にする。
    /// 浮いた面と同じ `BG_SURFACE` の地・`BORDER_STRONG` の枠・`SHADOW_FLOAT` の影。
    Floating,
}

impl ButtonStyle {
    /// 箱の一辺・角丸・アイコンの大きさ。
    fn metrics(self) -> (f32, u8, IconSize) {
        use crate::tokens::{CTL_LG, CTL_MD, CTL_SM, R_FULL, R_SM, R_XS};
        match self {
            Self::Small | Self::SmallDanger => (CTL_SM, R_XS, IconSize::Small),
            Self::Bar => (CTL_SM, R_XS, IconSize::Medium),
            Self::Ghost | Self::Boxed | Self::Stop => (CTL_MD, R_SM, IconSize::Medium),
            Self::Floating => (CTL_LG, R_FULL, IconSize::Large),
        }
    }

    fn look(self, pointer: Pointer, selected: bool) -> ButtonLook {
        use crate::{theme, tokens};
        let Pointer { hovered, pressed } = pointer;
        let quiet = |border: Option<Color32>| {
            let icon = if hovered {
                theme::TEXT_HEADING
            } else {
                theme::TEXT_SECONDARY
            };
            ButtonLook {
                fill: if pressed {
                    Some(tokens::WHITE_A08)
                } else {
                    hovered.then_some(tokens::WHITE_A04)
                },
                border,
                pressed: None,
                icon,
                text: icon,
            }
        };
        match self {
            // 選択中（押して開いたパネルのボタンなど）は、色合いによらず紫の面にする。
            Self::Small
            | Self::SmallDanger
            | Self::Bar
            | Self::Ghost
            | Self::Boxed
            | Self::Floating
                if selected =>
            {
                ButtonLook {
                    fill: Some(theme::BG_SELECTED_IDE),
                    border: Some(if hovered { theme::IDE } else { tokens::IDE_A40 }),
                    pressed: None,
                    icon: theme::IDE,
                    text: theme::IDE,
                }
            }
            Self::Small | Self::Bar | Self::Ghost => quiet(None),
            Self::SmallDanger if hovered || pressed => ButtonLook {
                fill: Some(theme::DANGER_TINT),
                border: None,
                pressed: None,
                icon: theme::DANGER,
                text: theme::DANGER,
            },
            Self::SmallDanger => quiet(None),
            Self::Boxed => quiet(Some(theme::BORDER_STRONG)),
            // 下の一覧が透けないよう、いつも浮いた面の地を敷き、乗せた・押したはその上に重ねる。
            Self::Floating => {
                let quiet = quiet(Some(theme::BORDER_STRONG));
                ButtonLook {
                    fill: Some(theme::BG_SURFACE),
                    pressed: quiet.fill,
                    ..quiet
                }
            }
            Self::Stop => ButtonLook {
                fill: Some(theme::DANGER_TINT),
                border: Some(if hovered {
                    theme::DANGER
                } else {
                    tokens::DANGER_A40
                }),
                pressed: None,
                icon: theme::DANGER,
                text: theme::DANGER,
            },
        }
    }

    /// 一辺の長さ（中身を自分で描くボタンが、箱を取るときに使う）。
    pub(crate) fn side(self) -> f32 {
        self.metrics().0
    }
}

/// アイコンボタンの箱（`rect`）に、地と枠とフォーカスの輪を描き、中身を描く色を返します。
/// 中身（アバター・スタンプなど）を自分で描くボタンに使います。ふつうは `icon_button` を使います。
pub(crate) fn paint_icon_button(
    ui: &Ui,
    rect: egui::Rect,
    response: &Response,
    style: ButtonStyle,
    enabled: bool,
    selected: bool,
) -> Color32 {
    let (_, radius, _) = style.metrics();
    let look = style.look(Pointer::of(response, enabled), selected);
    if ui.is_rect_visible(rect) {
        if style == ButtonStyle::Floating {
            ui.painter()
                .add(crate::tokens::SHADOW_FLOAT.as_shape(rect, radius));
        }
        look.paint(ui, rect, radius, enabled);
        crate::fx::focus_ring_if_focused(ui, response, f32::from(radius));
    }
    if enabled {
        look.icon
    } else {
        crate::fx::disabled(look.icon)
    }
}

/// アイコンだけのボタン（IconButton）。読み上げ用の名前とツールチップを必ず付けます。
pub(crate) fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    style: ButtonStyle,
    label: &str,
    enabled: bool,
) -> Response {
    use egui::{Role, WidgetInfo};
    let (side, _, icon_size) = style.metrics();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    let color = paint_icon_button(ui, rect, &response, style, enabled, false);
    if ui.is_rect_visible(rect) {
        icon.paint(ui, rect.center(), icon_size, color);
    }
    crate::overlay::Tip::tip(pointing(response, enabled), label)
}

/// 押すとメニューかポップオーバーを開くアイコンボタン。開いている間は選択中（紫）にします。
pub(crate) fn opener_button(
    ui: &mut Ui,
    icon: Icon,
    style: ButtonStyle,
    label: &str,
    enabled: bool,
) -> Response {
    use egui::{Role, WidgetInfo};
    let (side, _, icon_size) = style.metrics();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), sense);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    response.widget_info(|| WidgetInfo::selected(Role::Button, enabled, open, label));
    let color = paint_icon_button(ui, rect, &response, style, enabled, open);
    if ui.is_rect_visible(rect) {
        icon.paint(ui, rect.center(), icon_size, color);
    }
    crate::overlay::Tip::tip(pointing(response, enabled), label)
}

/// 押し続けて切り替えるボタン（ToggleButton）の置き場所。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToggleSize {
    /// 欄の中（24×24・角丸 `R_XS`）。検索の「大文字と小文字を区別」「正規表現」。
    Field,
    /// 見出しの帯（32×32・角丸 `R_SM`）。概要とメモの「閉じたものも見る」。
    Bar,
    /// 枠付きのアイコンボタン（`ButtonStyle::Boxed`）と並ぶ所（32×32・角丸 `R_SM`。切でも `BORDER_STRONG` の枠）。
    /// 内蔵ブラウザのツールバーの「要素を選ぶ」。
    Boxed,
}

/// 押すたびに入・切が替わるボタン（ToggleButton）。その場の表示を切り替えるだけのもの
/// （保存しない・すぐ戻せる）に使い、設定として残すものはチェックにします。
/// `tip` には入・切の両方の意味（「…（いまは隠しています）」）を書きます。押されたら入・切を替えます。
pub(crate) fn toggle_button(
    ui: &mut Ui,
    icon: Icon,
    size: ToggleSize,
    on: &mut bool,
    tip: &str,
) -> Response {
    use crate::{theme, tokens};
    use egui::{Role, WidgetInfo};
    let (side, radius) = match size {
        ToggleSize::Field => (tokens::CTL_SM, tokens::R_XS),
        ToggleSize::Bar | ToggleSize::Boxed => (tokens::CTL_MD, tokens::R_SM),
    };
    let enabled = ui.is_enabled();
    let (rect, mut response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let selected = *on;
    response.widget_info(|| WidgetInfo::selected(Role::Button, enabled, selected, tip));
    if ui.is_rect_visible(rect) {
        let Pointer { hovered, pressed } = Pointer::of(&response, enabled);
        let look = if selected {
            ButtonLook {
                fill: Some(theme::BG_SELECTED_IDE),
                border: Some(if hovered { theme::IDE } else { tokens::IDE_A40 }),
                pressed: None,
                icon: theme::IDE,
                text: theme::IDE,
            }
        } else {
            ButtonLook {
                fill: if pressed {
                    Some(tokens::WHITE_A08)
                } else {
                    hovered.then_some(tokens::WHITE_A04)
                },
                // 枠付きのボタンと並ぶ所では、切でも同じ枠（`ButtonStyle::Boxed` と同じ見た目）。
                border: (size == ToggleSize::Boxed).then_some(theme::BORDER_STRONG),
                pressed: None,
                icon: theme::TEXT_SECONDARY,
                text: theme::TEXT_SECONDARY,
            }
        };
        look.paint(ui, rect, radius, enabled);
        let color = if enabled {
            look.icon
        } else {
            crate::fx::disabled(look.icon)
        };
        icon.paint(ui, rect.center(), IconSize::Medium, color);
        crate::fx::focus_ring_if_focused(ui, &response, f32::from(radius));
    }
    crate::overlay::Tip::tip(pointing(response, enabled), tip)
}

/// アイコン＋文字のボタン（Button）の色合い。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonTone {
    /// ふつう。枠だけで地は無し。
    Normal,
    /// 主。1 つの面（ダイアログ・カード・ポップオーバー）に 1 つだけ。塗らない紫（`SEND_*`）。
    Primary,
    /// 控えめ。枠も地も無し。文の中の補助の操作と、カードの「断る」「取り下げる」。
    Quiet,
    /// 危ない（消す・外す・止めて閉じる）。ふだんから `DANGER_TINT` の地・`DANGER_A40` の枠・`DANGER` の文字。
    Danger,
}

impl ButtonTone {
    fn look(self, pointer: Pointer) -> ButtonLook {
        use crate::{theme, tokens};
        let Pointer { hovered, pressed } = pointer;
        let quiet_fill = if pressed {
            Some(tokens::WHITE_A08)
        } else {
            hovered.then_some(tokens::WHITE_A04)
        };
        match self {
            Self::Primary => ButtonLook {
                fill: Some(theme::SEND_BG),
                border: Some(if hovered {
                    theme::IDE
                } else {
                    theme::SEND_BORDER
                }),
                pressed: pressed.then_some(tokens::IDE_A16),
                icon: if hovered {
                    theme::TEXT_HEADING
                } else {
                    theme::SEND_FG
                },
                text: if hovered {
                    theme::TEXT_HEADING
                } else {
                    theme::SEND_FG
                },
            },
            Self::Normal => ButtonLook {
                fill: quiet_fill,
                border: Some(theme::BORDER_STRONG),
                pressed: None,
                icon: if hovered {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                },
                text: if hovered {
                    theme::TEXT_HEADING
                } else {
                    theme::TEXT_PRIMARY
                },
            },
            Self::Quiet => {
                let color = if hovered {
                    theme::TEXT_PRIMARY
                } else {
                    theme::TEXT_SECONDARY
                };
                ButtonLook {
                    fill: quiet_fill,
                    border: None,
                    pressed: None,
                    icon: color,
                    text: color,
                }
            }
            Self::Danger => ButtonLook {
                fill: Some(theme::DANGER_TINT),
                border: Some(if hovered {
                    theme::DANGER
                } else {
                    tokens::DANGER_A40
                }),
                pressed: pressed.then_some(tokens::WHITE_A04),
                icon: theme::DANGER,
                text: theme::DANGER,
            },
        }
    }
}

/// アイコン＋文字のボタン（Button）。文字だけのボタンは作りません。
/// 押せるかどうかは `ui` の有効・無効に従います（無効の理由はツールチップで出す）。
pub(crate) struct Button<'a> {
    icon: Icon,
    label: &'a str,
    tone: ButtonTone,
    large: bool,
    small: bool,
    min_width: f32,
    max_width: f32,
    wrap: bool,
}

impl<'a> Button<'a> {
    /// 中（高さ 32）。ダイアログ・カード・パネルはすべて中です。
    pub(crate) fn new(icon: Icon, label: &'a str, tone: ButtonTone) -> Self {
        Self {
            icon,
            label,
            tone,
            large: false,
            small: false,
            min_width: 0.0,
            max_width: f32::INFINITY,
            wrap: false,
        }
    }

    /// 幅の上限。文字が収まらなければ「…」で切ります（狭い列に置くブランチ名など）。
    pub(crate) fn max_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self
    }

    /// 幅の上限。文字が収まらなければボタンの中で折り返し、高さを広げます（切ると選べない、カードの操作）。
    pub(crate) fn wrap_width(mut self, width: f32) -> Self {
        self.max_width = width;
        self.wrap = true;
        self
    }

    /// 大（高さ 36）。空の状態と初めての起動の主な操作、左の列の頭の「新規チャンネル」だけ。
    pub(crate) fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// 小（高さ 24・アイコン 14）。行の中の控えめの操作（コードブロックの見出しの「ターミナルで実行」）だけ。
    pub(crate) fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// 幅の下限（幅いっぱいに置くときなど）。中身は左に寄せます。文字が長ければ広がります。
    pub(crate) fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub(crate) fn show(self, ui: &mut Ui) -> Response {
        use crate::tokens;
        use egui::{Pos2, Role, WidgetInfo};
        let enabled = ui.is_enabled();
        let (height, pad_left, pad_right, icon_size, gap, role) =
            button_metrics(self.small, self.large);
        // 色は描くときに決める（乗せたときに変えるため）。
        let fixed = pad_left + icon_size.px() + gap + pad_right;
        let room = (self.max_width - fixed).max(0.0);
        let mut job = egui::text::LayoutJob::simple_singleline(
            self.label.to_owned(),
            role.font(),
            Color32::PLACEHOLDER,
        );
        job.wrap = if self.wrap {
            egui::text::TextWrapping::wrap_at_width(room)
        } else {
            egui::text::TextWrapping::truncate_at_width(room)
        };
        let galley = ui.painter().layout_job(job);
        let width = fixed + galley.size().x;
        // 1 行なら段の高さのまま、折り返したら文字の上下に余白を付ける。
        let height = if galley.rows.len() > 1 {
            height.max(galley.size().y + tokens::SP_16)
        } else {
            height
        };
        let size = Vec2::new(width.max(self.min_width), height);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, self.label));
        if ui.is_rect_visible(rect) {
            let look = self.tone.look(Pointer::of(&response, enabled));
            let radius = if self.small {
                tokens::R_XS
            } else {
                tokens::R_SM
            };
            look.paint(ui, rect, radius, enabled);
            let (icon_color, text_color) = if enabled {
                (look.icon, look.text)
            } else {
                (
                    crate::fx::disabled(look.icon),
                    crate::fx::disabled(look.text),
                )
            };
            let icon_left = rect.left() + pad_left;
            self.icon.paint(
                ui,
                Pos2::new(icon_left + icon_size.px() / 2.0, rect.center().y),
                icon_size,
                icon_color,
            );
            ui.painter().galley(
                Pos2::new(
                    icon_left + icon_size.px() + gap,
                    rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                text_color,
            );
            crate::fx::focus_ring_if_focused(ui, &response, f32::from(radius));
        }
        pointing(response, enabled)
    }
}

/// Button の大きさの段: 高さ・左右の内側・アイコン・アイコンと文字の間・文字の役。
fn button_metrics(
    small: bool,
    large: bool,
) -> (f32, f32, f32, IconSize, f32, crate::tokens::TextRole) {
    use crate::tokens::{self, TextRole};
    if small {
        (
            tokens::CTL_SM,
            tokens::SP_8,
            tokens::SP_8,
            IconSize::Small,
            tokens::SP_4,
            TextRole::Label,
        )
    } else if large {
        (
            tokens::CTL_LG,
            tokens::SP_12,
            tokens::SP_16,
            IconSize::Large,
            tokens::SP_8,
            TextRole::Body,
        )
    } else {
        (
            tokens::CTL_MD,
            tokens::SP_8,
            tokens::SP_12,
            IconSize::Medium,
            tokens::SP_8,
            TextRole::Label,
        )
    }
}

/// 中の大きさの Button（[`text_button`]）を描いたときの幅（描く前に置き場所を見積もるとき）。
pub(crate) fn text_button_width(ctx: &egui::Context, label: &str) -> f32 {
    let (_, pad_left, pad_right, icon_size, gap, role) = button_metrics(false, false);
    let text = ctx.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(label.to_owned(), role.font(), Color32::PLACEHOLDER)
            .size()
            .x
    });
    pad_left + icon_size.px() + gap + pad_right + text
}

/// 中の大きさの Button（いちばんよく使う形）。
pub(crate) fn text_button(ui: &mut Ui, icon: Icon, label: &str, tone: ButtonTone) -> Response {
    Button::new(icon, label, tone).show(ui)
}

/// ダイアログの下のボタン 1 つ（アイコン・文字・色・押せるか）。
pub(crate) struct DialogButton<'a> {
    icon: Icon,
    label: &'a str,
    tone: ButtonTone,
    enabled: bool,
}

impl<'a> DialogButton<'a> {
    pub(crate) fn new(icon: Icon, label: &'a str, tone: ButtonTone) -> Self {
        Self {
            icon,
            label,
            tone,
            enabled: true,
        }
    }

    /// 押せるか（入力がそろうまで決定を押せなくするときなど）。
    pub(crate) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// 危ない決定か（確認ダイアログで、開いた直後のフォーカスを × に置くかを決める）。
    pub(crate) fn is_danger(&self) -> bool {
        self.tone == ButtonTone::Danger
    }

    fn show(&self, ui: &mut Ui) -> bool {
        ui.add_enabled_ui(self.enabled, |ui| {
            text_button(ui, self.icon, self.label, self.tone)
        })
        .inner
        .clicked()
    }
}

/// ダイアログの下のボタンのうち、押されたもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogChoice {
    /// 左下のボタン（`DialogFooter::leading` に渡した順の番号）。
    Leading(usize),
    /// 右下の、決定の左に並べたボタン（`DialogFooter::secondary` に渡した順の番号）。
    Secondary(usize),
    Cancel,
    Confirm,
}

/// ダイアログの下のボタンの並び（すべてのダイアログで共通）。決定（OK・作成・保存など）をいちばん右下に置きます。
/// ダイアログを閉じるだけのキャンセルは、ここには置かず、見出しの右上の ×（`dialog::Dialog`）にします。
/// 決定のほかの選び方（「保存しない」「戻る」など）は `leading` で左下に、
/// 「スキップ」のような決定の仲間は `secondary` で決定の左に置きます。
/// `cancel` は、窓の中の入力欄の編集をやめる（窓は閉じない）ときだけに使います。
#[derive(Default)]
pub(crate) struct DialogFooter<'a> {
    leading: Vec<DialogButton<'a>>,
    secondary: Vec<DialogButton<'a>>,
    cancel: Option<&'a str>,
    confirm: Option<DialogButton<'a>>,
}

impl<'a> DialogFooter<'a> {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn leading(mut self, button: DialogButton<'a>) -> Self {
        self.leading.push(button);
        self
    }

    pub(crate) fn secondary(mut self, button: DialogButton<'a>) -> Self {
        self.secondary.push(button);
        self
    }

    /// 窓の中の入力欄の編集をやめるボタン（決定の左）。ダイアログを閉じる意味では使いません（右上の × にする）。
    pub(crate) fn cancel(mut self, label: &'a str) -> Self {
        self.cancel = Some(label);
        self
    }

    /// 決定のボタン（いちばん右）。
    pub(crate) fn confirm(mut self, button: DialogButton<'a>) -> Self {
        self.confirm = Some(button);
        self
    }

    /// Enter で決定してよいか（決定があって押せる。危ない決定は、押し間違えないようクリックだけにする）。
    pub(crate) fn takes_enter(&self) -> bool {
        self.confirm
            .as_ref()
            .is_some_and(|confirm| confirm.enabled && !confirm.is_danger())
    }

    /// 上に少し間を空けて、ボタンを並べます（ダイアログの外の、パネルの中のフォーム）。押されたボタンを返します。
    pub(crate) fn show(self, ui: &mut Ui) -> Option<DialogChoice> {
        ui.add_space(crate::tokens::SP_12);
        self.show_bare(ui)
    }

    /// 間を空けずにボタンを並べます（ダイアログの下の帯の中）。
    pub(crate) fn show_bare(self, ui: &mut Ui) -> Option<DialogChoice> {
        use egui::{Align, Layout};
        let mut choice = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = crate::tokens::SP_8;
            for (index, button) in self.leading.iter().enumerate() {
                if button.show(ui) {
                    choice = Some(DialogChoice::Leading(index));
                }
            }
            if !self.leading.is_empty() {
                // 左の「戻る」なども同じ（ここまでに並べた所）。
                crate::toast::keep_out(ui.ctx(), ui.min_rect());
            }
            // 右から左へ置くので、決定・決定の仲間（後ろから）・編集をやめるの順に描く。
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(confirm) = &self.confirm
                    && confirm.show(ui)
                {
                    choice = Some(DialogChoice::Confirm);
                }
                for (index, button) in self.secondary.iter().enumerate().rev() {
                    if button.show(ui) {
                        choice = Some(DialogChoice::Secondary(index));
                    }
                }
                if let Some(label) = self.cancel
                    && text_button(ui, Icon::Close, label, ButtonTone::Normal).clicked()
                {
                    choice = Some(DialogChoice::Cancel);
                }
                // 決定のボタンの所にトーストを重ねない（窓が低く、トーストをダイアログに重ねて出すとき）。
                crate::toast::keep_out(ui.ctx(), ui.min_rect());
            });
        });
        choice
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn どのアイコンも_svg_として読める() {
        let options = resvg::usvg::Options::default();
        for icon in Icon::ALL {
            for size in [
                IconSize::Small,
                IconSize::Medium,
                IconSize::Large,
                IconSize::Bar,
            ] {
                let (uri, bytes) = icon.source(size);
                assert!(uri.ends_with(".svg"));
                let Bytes::Shared(bytes) = bytes else {
                    panic!("使い回す形になっていません");
                };
                let tree = resvg::usvg::Tree::from_data(&bytes, &options)
                    .unwrap_or_else(|error| panic!("{icon:?}: {error}"));
                assert!(tree.root().has_children(), "{icon:?} に絵がありません");
            }
        }
    }
}
