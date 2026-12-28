//! セッション（1 人のエージェントの作業場）の保存する形。
//!
//! 書き込みと読み込みは `db`（SQLite）が受け持ちます。ここには保存する型と、会話を JSON にする
//! 変換を置きます（会話とモデルに渡す履歴は、データベースの列に JSON で入れます）。
//! 画面の部品にも Provider にも依存しない形で持ち、画面とはここの型を通して受け渡します。

use crate::{
    ProviderKind,
    aside::{Aside, AsideKind},
    permission::PermissionDetail,
    runtime::{Message, ProviderSession, ToolCall},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

/// 会話の行に付ける印（引用返信。`entry_quote`）。行と同じ JSON に書くので、前の版は読み飛ばすだけで済みます。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EntryMark {
    /// 行の ID。引用されたときに初めて振り、引用した側はこれで指します。
    pub id: Option<String>,
    /// この発言が引用した行の ID。
    pub quote: Option<String>,
    /// 一部だけの引用なら、`quote` の行の中の引用した所（字は持たない）。
    pub part: Option<crate::part::Part>,
    /// まだ引用されていない行の、ID の候補（保存しない）。スマホの画面が行を指すのに使い、引用されたらそのまま `id` になる
    /// （`entry_quote` の `offer_rows`）。
    pub candidate: Option<String>,
}

/// 印のある行だけを、行の位置で引く並び。
pub(crate) type EntryMarks = BTreeMap<usize, EntryMark>;

/// 行の ID と、引用した行の ID の鍵（ツールの行の中の `id` とは別の段）。
const ENTRY_ID_KEY: &str = "entry_id";
const ENTRY_QUOTE_KEY: &str = "quote";
/// 引用した所の鍵（一部だけの引用だけに付く。前の版は読み飛ばし、全体の引用として出す）。
const ENTRY_PART_KEY: &str = "quote_part";

/// 行の JSON に、印を足します。
pub(crate) fn add_mark(value: &mut Value, mark: Option<&EntryMark>) {
    let Some(mark) = mark else {
        return;
    };
    for (key, id) in [(ENTRY_ID_KEY, &mark.id), (ENTRY_QUOTE_KEY, &mark.quote)] {
        if let Some(id) = id {
            value[key] = json!(id);
        }
    }
    if let Some(part) = mark.part {
        value[ENTRY_PART_KEY] = part.to_value();
    }
}

/// `add_mark` で足した印（前の版の行には無い）。
pub(crate) fn mark_from_value(value: &Value) -> Option<EntryMark> {
    let id = |key: &str| {
        value[key]
            .as_str()
            .filter(|id| valid_id(id))
            .map(str::to_owned)
    };
    let quote = id(ENTRY_QUOTE_KEY);
    let mark = EntryMark {
        id: id(ENTRY_ID_KEY),
        part: quote
            .as_ref()
            .and_then(|_| crate::part::Part::from_value(&value[ENTRY_PART_KEY])),
        quote,
        candidate: None,
    };
    (mark != EntryMark::default()).then_some(mark)
}

/// 画面に並べた会話の 1 件。モデルに渡す会話（`Message`）とは別に、見たままを残します。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    User(String),
    Assistant {
        label: String,
        text: String,
    },
    Tools(Vec<ToolEntry>),
    /// システムの知らせ（中断・エラー・圧縮など）。会話の中では出来事の行（EventRow）で出します。
    Notice {
        text: String,
        kind: NoticeKind,
    },
    /// チャンネルかスレッドでメンションされて届いた依頼（どこで誰から、と本文）。
    Mention {
        header: String,
        text: String,
        /// 依頼した投稿（チャンネルの ID と投稿の ID）。カードの見出しから元のスレッドを開くのに使う。
        /// 投稿から始まっていない依頼と、この項目が無いバージョンで保存した依頼では `None`。
        post: Option<(String, String)>,
    },
    /// エージェントの考え（thinking）。会話の中では畳んだ行で出し、押すと開きます。
    Thinking(String),
    /// Provider からの補足（警告・hooks の結果・知らない出来事など）。畳んだ補足の行で出します。
    Aside(Aside),
    /// エージェントが `send_file` で利用者に渡したファイル（ファイルのカード）。
    SentFiles(SentFiles),
    /// 利用者が 1 対 1 の依頼に添えたファイル（置き場 `post_file` の名前）。依頼の行のすぐ後ろに置き、カードで出します。
    AttachedFiles(Vec<String>),
}

/// 利用者が添えたファイルの行の種類（保存の `type`。消すときに、この種類の行からファイルの名前を集める）。
pub(crate) const ATTACHED_FILES_KIND: &str = "attached_files";

/// エージェントが利用者に渡したファイル（tanacode の SendUserFile のカード）。パスだけを持ち、ファイルは写しません。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SentFiles {
    /// 絶対パス（相対パスは作業フォルダにつないだもの）。
    pub paths: Vec<PathBuf>,
    /// 添え書き（無ければ `None`）。
    pub caption: Option<String>,
    /// ツールが断ったわけ（断らなければ `None`）。カードに「送れませんでした」と、わけを出します。
    pub refusal: Option<SendRefusal>,
}

/// `send_file` が断ったわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SendRefusal {
    /// 無いファイルを指した。
    Missing,
    /// フォルダを指した（フォルダは送れない）。
    Folder,
}

impl SendRefusal {
    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Folder => "folder",
        }
    }

    /// 保存した ID から読みます。知らない ID（あとの版で足したわけ）も、断ったことは残す（無いファイルとして読む）。
    pub(crate) fn from_id(id: &str) -> Self {
        match id {
            "folder" => Self::Folder,
            _ => Self::Missing,
        }
    }

    /// カードに出すわけの言葉のロケールのキー（「送れませんでした」と、わけ）。
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Missing => "sent_files_failed",
            Self::Folder => "sent_files_failed_folder",
        }
    }

    /// 1 行の知らせ（スマホの画面）に括弧で添える、短いわけのロケールのキー。
    pub(crate) fn reason_key(self) -> &'static str {
        match self {
            Self::Missing => "sent_files_failed",
            Self::Folder => "sent_files_folder",
        }
    }
}

/// システムの知らせの種類。出来事の行の印と色は、文ではなくこの種類で決めます。
/// 保存するときは `id` の文字で持ち、種類を持たない前の版の記録は「エラーか」から読み戻します。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    /// 種類の分からない知らせ（前の版の記録）。
    Info,
    /// 動かせなかった・失敗した。
    Error,
    /// 人が中断した。
    Cancelled,
    /// 会話を圧縮した（始めた・頼んだ・終えた）。
    Compacted,
    /// 計画を承認した（前の版のプランモードの記録。読み戻して描くだけで、新しくは作らない）。
    PlanApproved,
    /// 予約の時刻を逃した。
    ScheduleMissed,
    /// 前回は作業の途中でアプリが閉じた。
    Interrupted,
    /// 質問を取り下げた。
    QuestionDismissed,
    /// 利用枠の上限で止まった（自動で再開するなら、その時刻も）。
    UsageLimit,
    /// アップデートのため、ツールの区切りで止めた（起動し直したら続ける）。
    UpdatePaused,
    /// 失敗のうち、2 行目から後に Mac の中の情報（パスや CLI の出力）が入りうるもの。
    LocalDetail,
    /// 再読み込みで読み込めなかった設定があった知らせ。3 行目から後にパスが入る。
    ReloadSkipped,
}

impl NoticeKind {
    const ALL: [Self; 12] = [
        Self::Info,
        Self::Error,
        Self::Cancelled,
        Self::Compacted,
        Self::PlanApproved,
        Self::ScheduleMissed,
        Self::Interrupted,
        Self::QuestionDismissed,
        Self::UsageLimit,
        Self::UpdatePaused,
        Self::LocalDetail,
        Self::ReloadSkipped,
    ];

    /// 保存に使う ID。
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
            Self::Compacted => "compacted",
            Self::PlanApproved => "plan_approved",
            Self::ScheduleMissed => "schedule_missed",
            Self::Interrupted => "interrupted",
            Self::QuestionDismissed => "question_dismissed",
            Self::UsageLimit => "usage_limit",
            Self::UpdatePaused => "update_paused",
            Self::LocalDetail => "local_detail",
            Self::ReloadSkipped => "reload_skipped",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// スマホに送ってよい先頭の行数（全部を送ってよければ `None`）。
    pub(crate) fn phone_lines(self) -> Option<usize> {
        match self {
            Self::LocalDetail => Some(1),
            Self::ReloadSkipped => Some(2),
            _ => None,
        }
    }

    /// エラーとして出すか（書き出しの色と、前の版の `isError`）。予約を逃したのは前の版からエラーの扱い。
    pub(crate) fn is_error(self) -> bool {
        matches!(
            self,
            Self::Error | Self::ScheduleMissed | Self::LocalDetail | Self::ReloadSkipped
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// 終わっていれば成否。保存の時点で動いていたものは `None`。
    pub ok: Option<bool>,
    pub output: String,
    /// ファイルを書いたときの差分。
    pub patch: Option<crate::diff::Patch>,
    /// 読んだ・書いたファイル（`tools::file_of`）。前の版で保存した行には無い。
    pub file: Option<String>,
    /// もとの引数（`tools::KeptArguments`。上限で切った字と、切った字の数。鍵 `arguments`・`arguments_omitted`）。
    /// 入力の正本で、会話を縮めて履歴から消えても、開き直して入力を出せる（tanacode が会話ログの tool_use の入力から
    /// 作るのと同じ）。前の版の行は空。読んだ字は、画面の行にするときに今の決めに直す（`KeptArguments::restored`）。
    pub arguments: crate::tools::KeptArguments,
    /// 人の代わりにこの呼び出しの確認や質問へ答えたのがだれかと、その理由（答えた順。行に添える。鍵 `judged`）。
    /// 1 回の呼び出しで確認がいくつも出ることがある。判定に回らなかった行は空。
    pub judged: Vec<Judged>,
}

/// 人の代わりに答えた相手。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum JudgedBy {
    /// 判定役が確認を許した。
    Judge,
    /// チャンネルマスターが確認を許した。
    Master,
    /// チャンネルマスターが質問に回答した（回答の中身はツールの結果に入っている）。
    MasterAnswer,
}

impl JudgedBy {
    pub(crate) const ALL: [Self; 3] = [Self::Judge, Self::Master, Self::MasterAnswer];

    /// 保存に使う ID。
    fn id(self) -> &'static str {
        match self {
            Self::Judge => "judge",
            Self::Master => "master",
            Self::MasterAnswer => "master_answer",
        }
    }
}

/// 人の代わりに答えた記録（ツールの行に添える）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Judged {
    pub by: JudgedBy,
    pub reason: String,
}

impl Judged {
    /// ツールの行 `row` に書きます。判定役の理由は、以前のバージョンが読む鍵 `judge_allowed`（最後の 1 つ）にも書きます。
    fn write(judged: &[Self], row: &mut Value) {
        if judged.is_empty() {
            return;
        }
        row["judged"] = judged
            .iter()
            .map(|judged| json!({"by": judged.by.id(), "reason": judged.reason}))
            .collect();
        if let Some(last) = judged.iter().rfind(|judged| judged.by == JudgedBy::Judge) {
            row["judge_allowed"] = json!(last.reason);
        }
    }

    /// ツールの行から読みます。以前のバージョンの行には `judge_allowed` だけがあります。
    fn read(row: &Value) -> Vec<Self> {
        if row["judged"].is_array() {
            return list(&row["judged"], |judged| {
                let id = judged["by"].as_str()?;
                Some(Self {
                    by: JudgedBy::ALL.into_iter().find(|by| by.id() == id)?,
                    reason: judged["reason"].as_str()?.to_owned(),
                })
            });
        }
        row["judge_allowed"]
            .as_str()
            .map(|reason| Self {
                by: JudgedBy::Judge,
                reason: reason.to_owned(),
            })
            .into_iter()
            .collect()
    }
}

/// 保存したエージェントの会話の中身（見た目の行とモデルに渡す履歴）を、読んだか（`StoredAgent::conversation`）。
/// 起動時は見出しだけを読み、会話を開いたとき・依頼を始めるときに読みます。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// 会話の中身も持っている。保存すると、会話の行も今の中身に合わせます。
    Full,
    /// 見出し（名前・設定・届いたメンション）だけ。会話の中身は DB にだけあります。このときの `entries` と
    /// `history` は、保存した行の後ろに足す行です（読み込んだときは空。保存しても、保存した行は書き換えません）。
    Header,
}

/// 保存する 1 つの会話。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StoredAgent {
    /// ID（UUID）。
    pub id: String,
    /// エージェントの名前（@メンションに使います）。同じチャンネルの中で重なりません。
    pub name: String,
    /// 属するチャンネルの ID。エージェントはチャンネルの中で作り、ほかのチャンネルには入りません。
    pub channel: String,
    pub title: Option<String>,
    pub workspace: Option<PathBuf>,
    /// エージェント専用の worktree のブランチ。`workspace` がその worktree です。
    pub branch: Option<String>,
    /// チャンネルの 2 つ目以降の作業フォルダと、そこで働く場所。
    pub work_folders: Vec<crate::work_folder::WorkFolder>,
    /// ワークスペースのほかに、ファイルのツールで読み書きしてよいフォルダ。
    pub added_folders: Vec<PathBuf>,
    /// 作るときに使った人格の名前と、そのときの指示。
    pub persona: Option<String>,
    pub persona_prompt: String,
    /// アイコン（`avatar::Avatar::id` の形）。無ければ既定のテンプレート。
    pub icon: Option<String>,
    /// 作った時刻と、最後に変わった時刻（UNIX 時刻の秒）。
    pub created_at: u64,
    pub updated_at: u64,
    /// 完了して閉じた。一覧には出しません（消しはしません）。
    pub archived: bool,
    /// 保存したとき、まだエージェントが動いていた（アプリを途中で閉じた）。
    pub interrupted: bool,
    /// `entries` と `history` を読んだか。見出しだけ（`Held::Header`）なら、両方とも保存した行の後ろに足す行です
    /// （読んでいない会話を空で上書きしないため）。
    pub conversation: Held,
    pub entries: Vec<Entry>,
    /// `entries` の行の印。
    pub marks: EntryMarks,
    /// モデルに渡す会話。次の依頼はこの続きから始めます。
    pub history: Vec<Message>,
    pub provider_session: Option<ProviderSession>,
    /// 動いている間に届き、まだ始めていないメンション（届いた順）。次に起動したときも順に始めます。
    pub inbox: Vec<Delivery>,
    /// 作業の途中で CLI に渡したが、届いたか分からない依頼。人が選ぶまで始めません。
    pub unsure: Vec<Delivery>,
    /// このエージェントの接続（`settings::ConnectionProfile::id`）とモデル。無ければ既定の接続とモデルを使います。
    pub connection_id: Option<String>,
    pub model: Option<String>,
    /// 切った、各社の側で動くツールの名前（`provider::Builtins`）。空ならどれも使います。
    pub builtins_off: Vec<String>,
    /// 手で決めたコンテキストの大きさ（トークン）。無ければモデルから読み、アプリの上限で抑えます。
    pub context_size: Option<usize>,
    /// このエージェントのエフォート（`provider::efforts` の値）。無ければ接続のエフォートを使います。
    pub effort: Option<String>,
    /// 作業フォルダと追加フォルダの外を読み書きしようとしたファイル（`outside_reads`）。読み込むときだけ使い、
    /// 書くのは `Db::save_outside_files`（`save_agent` では書かない）。
    pub outside_files: Vec<crate::outside_reads::Entry>,
}

/// エージェントのテンプレ（チャンネルをまたぐひな形）。画面と文書では「エージェント定義」と呼ぶ。チャンネルでは、テンプレから作ったエージェントを足します。
/// 作ったエージェントは写しを持ち、テンプレをあとで変えても変わりません。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredTemplate {
    pub id: String,
    /// テンプレの名前。作るエージェントの名前のもとにします（重なれば番号を付けます）。
    pub name: String,
    pub persona: Option<String>,
    pub persona_prompt: String,
    /// アイコン（`avatar::Avatar::id` の形）。
    pub icon: Option<String>,
    pub connection_id: Option<String>,
    pub model: Option<String>,
    pub builtins_off: Vec<String>,
    /// 手で決めたコンテキストの大きさ（トークン）。作ったエージェントに写します。
    pub context_size: Option<usize>,
    /// エフォート（`provider::efforts` の値）。無ければ接続のエフォート。作ったエージェントに写します。
    pub effort: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// エージェントに届けるメンション（とスタンプ）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Delivery {
    pub header: String,
    pub text: String,
    /// 人が書いた依頼なら、`text` を書いた人ごとに分けた物（ほかの依頼と、以前のバージョンで積んだ依頼は `Unknown`）。
    pub parts: crate::judge::UserText,
    /// モデルに渡す依頼（見出しと、スレッドなら根の投稿を添えたもの）。
    pub prompt: String,
    /// メンションした投稿（チャンネルの ID と投稿の ID）。投稿せずに終えたら、その投稿に印を付けます。
    pub channel: String,
    pub post: String,
    /// 投稿に添えた画像（データ領域の `post_images/` のファイルの名前）。依頼の間だけモデルに見せます。
    pub images: Vec<String>,
    /// アップデートの区切りを待つ間に、人が入力欄から送った依頼（起動し直したあとに送る。入力欄の上に出し、取り消せる）。
    pub after_update: bool,
    /// 確認に「許可」（1 回だけ）で答えた知らせなら、その許可の中身。アップデートで許可を持ち越して戻したとき、
    /// 同じ許可の知らせを取り除く（遅れて届くと、モデルが同じ呼び出しをもう一度して確認が出るため）。
    pub grant: Option<PermissionDetail>,
    /// 入力欄の `/名前` で呼んだスキルを、確認の許しのあとに始め直す依頼なら、そのスキル（始めるときに Runtime へ渡し、
    /// もう一度確かめて許しを足す）。動いている間に許しが届いたら、ここに持って受け箱に積む。
    pub skill: Option<crate::skills::Invoked>,
    /// `skill` の依頼で、打った文（`text`）をもう会話に出してあるか（確認の許しのあとに始め直す依頼・区切りで積み直した
    /// 依頼）。出していなければ（アップデートや worktree の用意を待って積んだ依頼）、始めるときに出す。
    pub typed_shown: bool,
    /// 入力欄の `/mcp__サーバー__プロンプト` で呼んだ prompt を、待つ間（アップデートの区切り・worktree の用意）に積んだ
    /// 依頼なら、その prompt（始めるときに Runtime へ渡し、つないでから `prompts/get` で取る）。
    pub mcp_prompt: Option<crate::mcp::PromptCall>,
    /// 待つ間に積んだ、人が入力欄で書いた依頼の `@サーバー:URI`（画面が拾った物。始めるときに Runtime へ渡して添える）。
    /// ほかの道の依頼（投稿・wakeup など）では空（文の中の `@…` は字のまま）。
    pub mcp_resources: Vec<crate::mcp::ResourceMention>,
    /// `prompt` に本文を入れた投稿の ID（`channel` の投稿。メンション・束にまとめた投稿と、添えたスレッドの投稿）。
    /// モデルが答え始めたら（`handover`）、このうち人の投稿に既読のスタンプを付けます。確認への答えなど、投稿を渡さない依頼では空。
    pub read_posts: Vec<String>,
    /// `prompt` に入れる、引用した投稿（位置の順）。待つ間は中身を持たず、始める直前に入れます。
    pub quotes: Vec<crate::handover::Quoted>,
    /// 届けたわけ。メンションの無い投稿なら、投稿せずに終えても印を付けず（返さないのが普通）、
    /// 作業中にたまった分は 1 つにまとめて届けます。
    pub reason: DeliveryReason,
}

/// 依頼を届けたわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryReason {
    /// メンションされた（と、メンションと同じ扱いの依頼: 確認への答え・マスターへの確認など）。
    Mention,
    /// メンションの無い人の投稿（「メンション以外にも反応する」チャンネルのマスターか、何人もいるスレッドの参加者に届く）。
    /// 作業中にたまった分は 1 つの束にまとめます。
    Unmentioned {
        /// 束にまとめた投稿の ID（届いた順）。
        posts: Vec<String>,
        /// 束の本文にもう入っている投稿の ID（まとめた投稿と、添えたスレッドの履歴）。次に足す投稿の履歴から省きます。
        included: Vec<String>,
        /// スレッドで前にメンションされたので届いたか。偽なら、メンション以外にも反応するマスターとして届いた。
        thread: bool,
    },
    /// 確認のカードに人が許可で答えたか、チャンネルマスターが答えた。カードを出した作業（`work_words::Work` の ID）の
    /// 続きとして始めます。
    Allowed(String),
    /// エージェントの質問に人が答えた。中身は質問ごとの回答（`Delivery::text` には質問の文も混ざるので、別に持つ）。
    /// 2 つ目は、質問した作業の ID。
    Answered(Vec<crate::question::Answer>, String),
    /// 人が 1 対 1 の会話で送り、始まる順番を待っている依頼（Mac の入力欄とスマホの画面）。始めるときは、すぐ送ったときと
    /// 同じ人の発言として会話に出します。
    Typed(Typed),
}

/// 順番を待つ、人が 1 対 1 で送った依頼の印。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Typed {
    /// 依頼の ID。受け箱の中の位置は、待つ間に変わるので、取り消す依頼はこれで指します。
    pub id: String,
    /// 添えた画像の元の名前（`Delivery::images` のうち、`post_file` の物でない画像と同じ並び）。会話に出す一言と、
    /// 取り消して入力欄に戻すときに使います。
    pub image_names: Vec<String>,
    /// 前の作業が失敗したので、人が「始める」を押すか次の依頼を送るまで止めているか。受け箱の人の依頼の全部に付け、全部から
    /// 外します（止めている間に一部を取り消しても、残りは止まったまま）。
    pub held: bool,
    /// スマホが取り消し、文と添付を渡している途中なら、その頼みの印（`core/phone/queue.rs`）。始めず、スマホが受け取ったと返したら外します。
    pub leaving: Option<String>,
}

impl Typed {
    pub(crate) fn new(image_names: Vec<String>) -> Self {
        Self {
            id: new_id(),
            image_names,
            held: false,
            leaving: None,
        }
    }
}

impl DeliveryReason {
    /// 保存に使う ID。
    fn id(&self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Unmentioned { .. } => "unmentioned",
            Self::Allowed(_) => "allowed",
            Self::Answered(..) => "answered",
            Self::Typed(_) => "typed",
        }
    }

    /// 保存した値から戻します。前の版の受け箱（値が無い）と知らない値はメンションとして読みます。
    fn from_value(value: &Value) -> Self {
        let ids = |key: &str| list(&value[key], |id| id.as_str().map(str::to_owned));
        let work = || value[WORK_KEY].as_str().unwrap_or_default().to_owned();
        match value["reason"].as_str() {
            Some("unmentioned") => Self::Unmentioned {
                posts: ids("posts"),
                included: ids("included"),
                // 前の版の受け箱には無い（どれもマスターに届いた物）。
                thread: value[IN_THREAD_KEY].as_bool().unwrap_or(false),
            },
            Some("allowed") => Self::Allowed(work()),
            Some("answered") => Self::Answered(
                list(&value[ANSWERS_KEY], |item| {
                    let text = |key: &str| item[key].as_str().map(str::to_owned);
                    Some(crate::question::Answer {
                        question: text("question")?,
                        answer: text("answer")?,
                        notes: text("notes"),
                        preview: text("preview"),
                        typed: item["typed"].as_bool().unwrap_or(false),
                    })
                }),
                work(),
            ),
            Some("typed") => {
                let mut typed = Typed::new(ids(IMAGE_NAMES_KEY));
                if let Some(id) = value[TYPED_ID_KEY].as_str().filter(|id| valid_id(id)) {
                    typed.id = id.to_owned();
                }
                typed.held = value[TYPED_HELD_KEY].as_bool().unwrap_or(false);
                typed.leaving = value[TYPED_LEAVING_KEY].as_str().map(str::to_owned);
                Self::Typed(typed)
            }
            // 前の版で、アップデートの区切りを待つ間に人が送った依頼（印が無い。画像は積めなかった）。
            _ if value["after_update"].as_bool() == Some(true) => {
                Self::Typed(Typed::new(Vec::new()))
            }
            _ => Self::Mention,
        }
    }
}

/// メンションの無い投稿が、スレッドの参加者として届いたかの鍵。
const IN_THREAD_KEY: &str = "in_thread";
/// 答えた質問か確認を出した作業の ID の鍵。
const WORK_KEY: &str = "work";
/// 質問ごとの回答の鍵。
const ANSWERS_KEY: &str = "answers";
/// 人が送った依頼の ID・止めている印・スマホに渡している途中の印・添えた画像の元の名前の鍵。
const TYPED_LEAVING_KEY: &str = "typed_leaving";
/// 依頼の文を書いた人ごとに分けた物の鍵。
const TEXT_PARTS_KEY: &str = "text_parts";
const TYPED_ID_KEY: &str = "typed_id";
const TYPED_HELD_KEY: &str = "typed_held";
const IMAGE_NAMES_KEY: &str = "image_names";

impl Delivery {
    /// 人が 1 対 1 の会話で送った依頼なら、その印。
    pub(crate) fn typed(&self) -> Option<&Typed> {
        match &self.reason {
            DeliveryReason::Typed(typed) => Some(typed),
            _ => None,
        }
    }
}

pub(crate) fn delivery_to_value(delivery: &Delivery) -> Value {
    let mut value = json!({
        "header": delivery.header,
        "text": delivery.text,
        "prompt": delivery.prompt,
        "channel": delivery.channel,
        "post": delivery.post,
        "images": delivery.images,
        "after_update": delivery.after_update,
        "grant": delivery.grant.as_ref().map(crate::card::detail_to_value),
        SKILL_KEY: delivery.skill.as_ref().map(|skill| &skill.name),
        SKILL_ARGS_KEY: delivery.skill.as_ref().and_then(|skill| skill.args.as_ref()),
        SKILL_CALL_KEY: delivery.skill.as_ref().map(|skill| skill.call),
        TYPED_SHOWN_KEY: delivery.typed_shown,
        MCP_PROMPT_KEY: delivery.mcp_prompt.as_ref().map(crate::mcp::PromptCall::to_value),
        MCP_RESOURCES_KEY: delivery
            .mcp_resources
            .iter()
            .map(crate::mcp::ResourceMention::to_value)
            .collect::<Vec<_>>(),
        READ_POSTS_KEY: delivery.read_posts,
        "reason": delivery.reason.id(),
        "posts": match &delivery.reason {
            DeliveryReason::Unmentioned { posts, .. } => Some(posts),
            _ => None,
        },
        "included": match &delivery.reason {
            DeliveryReason::Unmentioned { included, .. } => Some(included),
            _ => None,
        },
        IN_THREAD_KEY: match &delivery.reason {
            DeliveryReason::Unmentioned { thread, .. } => Some(thread),
            _ => None,
        },
        ANSWERS_KEY: match &delivery.reason {
            DeliveryReason::Answered(answers, _) => Some(
                answers
                    .iter()
                    .map(|answer| {
                        json!({
                            "question": answer.question,
                            "answer": answer.answer,
                            "notes": answer.notes,
                            "preview": answer.preview,
                            "typed": answer.typed,
                        })
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        },
        WORK_KEY: match &delivery.reason {
            DeliveryReason::Allowed(work) | DeliveryReason::Answered(_, work) => Some(work),
            _ => None,
        },
        TYPED_ID_KEY: delivery.typed().map(|typed| &typed.id),
        TYPED_HELD_KEY: delivery.typed().map(|typed| typed.held),
        TYPED_LEAVING_KEY: delivery.typed().and_then(|typed| typed.leaving.as_ref()),
        TEXT_PARTS_KEY: delivery.parts.to_value(),
        IMAGE_NAMES_KEY: delivery.typed().map(|typed| &typed.image_names),
    });
    crate::handover::add_quotes(&mut value, &delivery.quotes);
    value
}

/// 依頼の文に入れた投稿の ID の鍵。
const READ_POSTS_KEY: &str = "read_posts";

pub(crate) fn delivery_from_value(value: &Value) -> Option<Delivery> {
    let field = |key: &str| value.get(key)?.as_str().map(str::to_owned);
    let reason = DeliveryReason::from_value(value);
    // 前の版の受け箱には鍵が無いので、束の投稿か、届けた投稿とする（既読を付けるのは人の投稿だけなので、`post` が
    // エージェントの投稿を指す依頼に付くことはない）。
    let read_posts = match (value.get(READ_POSTS_KEY), &reason) {
        (Some(posts), _) => list(posts, |id| id.as_str().map(str::to_owned)),
        (None, DeliveryReason::Unmentioned { posts, .. }) => posts.clone(),
        (
            None,
            DeliveryReason::Mention
            | DeliveryReason::Allowed(_)
            | DeliveryReason::Answered(..)
            | DeliveryReason::Typed(_),
        ) => field("post")
            .filter(|id| !id.is_empty())
            .into_iter()
            .collect(),
    };
    Some(Delivery {
        header: field("header")?,
        text: field("text")?,
        parts: crate::judge::UserText::from_value(&value[TEXT_PARTS_KEY]),
        prompt: field("prompt")?,
        channel: field("channel")?,
        post: field("post")?,
        images: list(&value["images"], |name| {
            name.as_str()
                .filter(|name| crate::post_image::valid_name(name))
                .map(str::to_owned)
        }),
        // 前の版の受け箱には無い（どれも人の依頼ではない）。
        after_update: value["after_update"].as_bool().unwrap_or(false),
        grant: crate::card::detail_from_value(&value["grant"]),
        // 前の版の受け箱には無い（スキルを始め直す依頼ではない）。
        // 引数の鍵が無い前の版の受け箱は、前の扱いで読む（`prompt` に本文がもう入っている）。
        // 呼び出しの番号は前の版の受け箱には無い（新しい番号を振る）。
        skill: field(SKILL_KEY).map(|name| {
            let mut invoked = crate::skills::Invoked::new(name, field(SKILL_ARGS_KEY));
            if let Some(call) = value[SKILL_CALL_KEY].as_u64() {
                invoked.call = call;
            }
            invoked
        }),
        // 前の版の受け箱のスキルの依頼は、許しのあとに始め直す物だけ（打った文はもう出してある）。
        typed_shown: value[TYPED_SHOWN_KEY]
            .as_bool()
            .unwrap_or(value[SKILL_KEY].is_string()),
        // 前の版の受け箱には無い（prompt の依頼ではない）。
        mcp_prompt: crate::mcp::PromptCall::from_value(&value[MCP_PROMPT_KEY]),
        // 前の版の受け箱には無い（添える resource は無い）。
        mcp_resources: list(
            &value[MCP_RESOURCES_KEY],
            crate::mcp::ResourceMention::from_value,
        ),
        read_posts,
        quotes: crate::handover::quotes_from_value(value),
        reason,
    })
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
thread_local! {
    /// テストで止めた時計の時刻（このスレッドだけ。[`FixedClock`]）。
    static FIXED_NOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// 持っている間だけ、このスレッドの [`now_secs`] を決めた時刻に止めます（いつ撮っても同じ絵にするため）。
#[cfg(test)]
pub(crate) struct FixedClock;

#[cfg(test)]
impl FixedClock {
    pub(crate) fn at(secs: u64) -> Self {
        FIXED_NOW.set(Some(secs));
        Self
    }
}

#[cfg(test)]
impl Drop for FixedClock {
    fn drop(&mut self) {
        FIXED_NOW.set(None);
    }
}

pub(crate) fn now_secs() -> u64 {
    #[cfg(test)]
    if let Some(fixed) = FIXED_NOW.get() {
        return fixed;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// ID は英数字とハイフンだけを受け付けます（UUID の形）。
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '-')
}

// ---- JSON との変換 ----

/// Provider 側で続きから始められる会話を JSON にします。
pub(crate) fn provider_to_value(provider: &ProviderSession) -> Value {
    json!({
        "kind": provider.kind.id(),
        "id": provider.id,
        "workspace": provider.workspace.to_string_lossy(),
        "historyLen": provider.history_len,
        "wrapUpLeft": provider.wrap_up_left,
    })
}

pub(crate) fn provider_from_value(value: &Value) -> Option<ProviderSession> {
    Some(ProviderSession {
        kind: ProviderKind::from_id(value["kind"].as_str()?)?,
        id: value["id"].as_str()?.to_owned(),
        workspace: PathBuf::from(value["workspace"].as_str()?),
        history_len: value["historyLen"].as_u64()? as usize,
        // 以前のバージョンの記録には無い。
        wrap_up_left: value["wrapUpLeft"] == true,
    })
}

pub(crate) fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn count(value: &Value) -> usize {
    value.as_u64().unwrap_or_default() as usize
}

/// 配列を 1 件ずつ直します。直せない件は飛ばします。
pub(crate) fn list<T>(value: &Value, convert: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(convert).collect())
        .unwrap_or_default()
}

pub(crate) fn entry_to_value(entry: &Entry) -> Value {
    match entry {
        Entry::User(text) => json!({ "type": "user", "text": text }),
        Entry::Assistant { label, text } => {
            json!({ "type": "assistant", "label": label, "text": text })
        }
        Entry::Tools(rows) => json!({
            "type": "tools",
            "tools": rows.iter().map(|row| {
                let mut value = json!({
                    "id": row.id,
                    "name": row.name,
                    "summary": row.summary,
                    "ok": row.ok,
                    "output": row.output,
                });
                if let Some(patch) = &row.patch {
                    value["patch"] = json!({
                        "lines": patch.lines,
                        "added": patch.added,
                        "removed": patch.removed,
                        "omitted": patch.omitted,
                    });
                }
                // 前の版は知らない鍵を読み飛ばすので、足しても前の版で開ける。
                if let Some(file) = &row.file {
                    value["file"] = json!(file);
                }
                if !row.arguments.text.is_empty() {
                    value["arguments"] = json!(row.arguments.text);
                }
                if row.arguments.omitted > 0 {
                    value["arguments_omitted"] = json!(row.arguments.omitted);
                }
                Judged::write(&row.judged, &mut value);
                value
            }).collect::<Vec<_>>(),
        }),
        // `isError` は前の版でも読めるように残す。
        Entry::Notice { text, kind } => {
            json!({ "type": "notice", "text": text, "kind": kind.id(), "isError": kind.is_error() })
        }
        // 投稿の場所は後から足した項目。以前のバージョンは読み飛ばす。
        Entry::Mention { header, text, post } => {
            let mut value = json!({ "type": "mention", "header": header, "text": text });
            if let Some((channel, post)) = post {
                value["channel"] = json!(channel);
                value["post"] = json!(post);
            }
            value
        }
        // 前の版は知らない `type` の項目を読み飛ばすので、足しても前の版で開ける。
        Entry::Thinking(text) => json!({ "type": "thinking", "text": text }),
        Entry::Aside(aside) => json!({
            "type": "aside",
            "kind": aside.kind.id(),
            "name": aside.name,
            "detail": aside.detail,
            // tanacode-ex が出す行は、見出しの文言の鍵も書く（出すときに今の言葉で引く。前の版は鍵を読み飛ばし、
            // `name` の言葉で出す）。
            "key": aside.key,
        }),
        // 前の版は知らない `type` の項目を読み飛ばすので、足しても前の版で開ける（DB の版は上げない）。
        Entry::SentFiles(sent) => json!({
            "type": "sent_files",
            "paths": sent.paths.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>(),
            "caption": sent.caption,
            "refusal": sent.refusal.map(SendRefusal::id),
        }),
        Entry::AttachedFiles(names) => json!({ "type": ATTACHED_FILES_KIND, "files": names }),
    }
}

pub(crate) fn entry_from_value(value: &Value) -> Option<Entry> {
    Some(match value["type"].as_str()? {
        "user" => Entry::User(string(&value["text"])),
        "assistant" => Entry::Assistant {
            label: string(&value["label"]),
            text: string(&value["text"]),
        },
        "tools" => Entry::Tools(list(&value["tools"], |row| {
            Some(ToolEntry {
                id: row["id"].as_str()?.to_owned(),
                name: row["name"].as_str()?.to_owned(),
                summary: string(&row["summary"]),
                ok: row["ok"].as_bool(),
                output: string(&row["output"]),
                patch: row.get("patch").map(|patch| crate::diff::Patch {
                    lines: list(&patch["lines"], |line| line.as_str().map(str::to_owned)),
                    added: count(&patch["added"]),
                    removed: count(&patch["removed"]),
                    omitted: count(&patch["omitted"]),
                }),
                file: row["file"].as_str().map(str::to_owned),
                // 字でない・無い（前の版）は空として読む。前に見せ方を書いた `input` の鍵は読み飛ばす
                arguments: crate::tools::KeptArguments {
                    text: string(&row["arguments"]),
                    omitted: count(&row["arguments_omitted"]),
                },
                // 前の版の行には無い。
                judged: Judged::read(row),
            })
        })),
        "mention" => Entry::Mention {
            header: string(&value["header"]),
            text: string(&value["text"]),
            post: value["channel"]
                .as_str()
                .zip(value["post"].as_str())
                .map(|(channel, post)| (channel.to_owned(), post.to_owned())),
        },
        "notice" => Entry::Notice {
            text: string(&value["text"]),
            kind: value["kind"]
                .as_str()
                .and_then(NoticeKind::from_id)
                .unwrap_or(if value["isError"].as_bool().unwrap_or(false) {
                    NoticeKind::Error
                } else {
                    NoticeKind::Info
                }),
        },
        "thinking" => Entry::Thinking(string(&value["text"])),
        // 起動を待つ間に閉じたアプリの行。待つ物はもう無い。
        "aside" if value["key"] == crate::aside::SERVER_STARTING => {
            Entry::Aside(Aside::keyed(AsideKind::Server, "server_wait_stopped", ""))
        }
        // 種類を読めない補足（あとの版で足した種類）は、知らない出来事として出す。
        "aside" => Entry::Aside(Aside {
            kind: value["kind"]
                .as_str()
                .and_then(AsideKind::from_id)
                .unwrap_or(AsideKind::Unknown),
            name: string(&value["name"]),
            detail: string(&value["detail"]),
            // 鍵を書いていない前の版の行と、今の文言に無い鍵は、`name` の言葉で出す。
            key: value["key"].as_str().and_then(crate::locale::known_key),
        }),
        "sent_files" => Entry::SentFiles(SentFiles {
            paths: list(&value["paths"], |path| {
                path.as_str()
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
            }),
            caption: value["caption"]
                .as_str()
                .filter(|caption| !caption.is_empty())
                .map(str::to_owned),
            refusal: value["refusal"].as_str().map(SendRefusal::from_id),
        }),
        ATTACHED_FILES_KIND => Entry::AttachedFiles(list(&value["files"], |name| {
            name.as_str()
                .filter(|name| crate::post_image::valid_name(name))
                .map(str::to_owned)
        })),
        _ => return None,
    })
}

pub(crate) fn message_to_value(message: &Message) -> Value {
    match message {
        Message::User(text) => json!({ "role": "user", "content": text }),
        // `/名前` で呼んだスキルの依頼は、利用者の発言の形に、呼んだスキルの名前（鍵 `skill`）を足して書く。前の版の
        // アプリは鍵を読み飛ばし、ふつうの発言として読む。
        Message::Skill { name, prompt } => {
            json!({ "role": "user", "content": prompt, SKILL_KEY: name })
        }
        Message::Assistant { content, calls } => json!({
            "role": "assistant",
            "content": content,
            "calls": calls.iter().map(|call| json!({
                "id": call.id,
                "name": call.name,
                "arguments": call.arguments,
                "metadata": call.metadata,
            })).collect::<Vec<_>>(),
        }),
        Message::Tool {
            id,
            name,
            content,
            is_error,
            attachments,
        } => {
            let mut value = json!({
                "role": "tool",
                "id": id,
                "name": name,
                "content": content,
                "isError": is_error,
            });
            match attachments.as_slice() {
                [] => {}
                // 画像 1 つは、画像だけを添えていた前の版と同じ鍵 `image` で書く（前の版のアプリでも読める）。
                [single] if single.role == crate::attachment::Role::Image => {
                    value[IMAGE_KEY] = json!(single.path.to_string_lossy());
                }
                many => {
                    value[ATTACHMENTS_KEY] = many
                        .iter()
                        .map(|attached| {
                            let mut item = json!({
                                "path": attached.path.to_string_lossy(),
                                "role": attached.role.id(),
                            });
                            if attached.pages > 1 {
                                item[PAGES_KEY] = json!(attached.pages);
                            }
                            item
                        })
                        .collect();
                }
            }
            value
        }
    }
}

/// `/名前` で呼んだスキルの依頼の、呼んだスキルの名前の保存の鍵（無ければふつうの発言）。
const SKILL_KEY: &str = "skill";
/// 受け箱に積んだ `/名前` の依頼の、スキルに渡す引数の鍵。
const SKILL_ARGS_KEY: &str = "skill_args";
/// 受け箱に積んだ `/名前` の依頼の、呼び出しの番号の鍵（`skills::Invoked::call`）。
const SKILL_CALL_KEY: &str = "skill_call";
/// 受け箱に積んだ `/名前` の依頼で、打った文をもう会話に出したかの鍵。
const TYPED_SHOWN_KEY: &str = "typed_shown";
/// 受け箱に積んだ `/mcp__サーバー__プロンプト` の依頼の、呼んだ prompt（サーバー・名前・引数）の鍵。
const MCP_PROMPT_KEY: &str = "mcp_prompt";
/// 受け箱に積んだ依頼の、人が `@` で添えた resources（サーバーと URI）の鍵。
const MCP_RESOURCES_KEY: &str = "mcp_resources";

/// ツールの結果に添えた画像 1 つの、保存の鍵（画像だけを添えていた前の版と同じ）。
const IMAGE_KEY: &str = "image";
/// ツールの結果に添えたファイル（場所と役目）の並びの、保存の鍵。
const ATTACHMENTS_KEY: &str = "attachments";
/// 添えた PDF のページの数の、保存の鍵（1 のときは書かない。無ければ 1）。
const PAGES_KEY: &str = "pages";

/// 保存したツールの結果の、添えたファイル。前の版の `image`（画像 1 つ）も読みます。役目の分からない物は捨てます。
fn attachments_from_value(value: &Value) -> Vec<crate::attachment::Attached> {
    use crate::attachment::{Attached, Role};
    if let Some(path) = value[IMAGE_KEY].as_str() {
        return vec![Attached::new(PathBuf::from(path), Role::Image)];
    }
    list(&value[ATTACHMENTS_KEY], |item| {
        let path = PathBuf::from(item["path"].as_str()?);
        let role = Role::from_id(item["role"].as_str()?)?;
        Some(match role {
            Role::Pdf => Attached::pdf(
                path,
                item[PAGES_KEY]
                    .as_u64()
                    .and_then(|pages| usize::try_from(pages).ok())
                    .unwrap_or(1),
            ),
            _ => Attached::new(path, role),
        })
    })
}

pub(crate) fn message_from_value(value: &Value) -> Option<Message> {
    Some(match value["role"].as_str()? {
        "user" => match value[SKILL_KEY].as_str() {
            Some(name) => Message::Skill {
                name: name.to_owned(),
                prompt: string(&value["content"]),
            },
            None => Message::User(string(&value["content"])),
        },
        "assistant" => Message::Assistant {
            content: string(&value["content"]),
            calls: list(&value["calls"], |call| {
                Some(ToolCall {
                    id: call["id"].as_str()?.to_owned(),
                    name: call["name"].as_str()?.to_owned(),
                    arguments: call["arguments"].clone(),
                    metadata: Some(call["metadata"].clone()).filter(|value| !value.is_null()),
                })
            }),
        },
        "tool" => Message::Tool {
            id: value["id"].as_str()?.to_owned(),
            name: string(&value["name"]),
            content: string(&value["content"]),
            is_error: value["isError"].as_bool().unwrap_or(false),
            attachments: attachments_from_value(value),
        },
        _ => return None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn agent(id: &str, created_at: u64) -> StoredAgent {
        StoredAgent {
            id: id.to_owned(),
            name: "claude".to_owned(),
            channel: "c-1".to_owned(),
            title: Some("ログイン画面を作る".to_owned()),
            workspace: Some(PathBuf::from("/tmp/project")),
            branch: Some("tanacode/claude-2".to_owned()),
            work_folders: vec![crate::work_folder::WorkFolder {
                source: PathBuf::from("/tmp/front"),
                path: PathBuf::from("/tmp/front/.tanacode/worktrees/claude-2"),
                branch: Some("tanacode/claude-2".to_owned()),
                active: true,
            }],
            added_folders: vec![PathBuf::from("/tmp/shared")],
            outside_files: Vec::new(),
            persona: Some("react-engineer".to_owned()),
            persona_prompt: "React を書く".to_owned(),
            icon: Some("image:a.png".to_owned()),
            connection_id: Some("gemini".to_owned()),
            builtins_off: vec!["web_search".to_owned()],
            context_size: Some(300_000),
            effort: Some("low".to_owned()),
            model: Some("gemini-2.5-pro".to_owned()),
            created_at,
            updated_at: created_at + 5,
            archived: false,
            interrupted: false,
            conversation: Held::Full,
            unsure: Vec::new(),
            inbox: vec![Delivery {
                parts: Default::default(),
                header: "#general で @user が あなたにメンションしました".to_owned(),
                text: "@claude 見て".to_owned(),
                prompt: "見て".to_owned(),
                channel: "c-1".to_owned(),
                post: "p-1".to_owned(),
                images: vec!["p-1-1.png".to_owned()],
                after_update: false,
                grant: None,
                // 許しのあとに始め直す `/名前` の依頼も、保存して戻せる。
                skill: Some(crate::skills::Invoked::new(
                    "deploy",
                    Some("staging".to_owned()),
                )),
                typed_shown: true,
                mcp_prompt: None,
                mcp_resources: Vec::new(),
                read_posts: Vec::new(),
                quotes: Vec::new(),
                reason: DeliveryReason::Mention,
            }],
            marks: EntryMarks::new(),
            entries: vec![
                Entry::User("README を読んで".to_owned()),
                Entry::Assistant {
                    label: "Ollama · qwen3".to_owned(),
                    text: "読みます。".to_owned(),
                },
                Entry::Tools(vec![
                    ToolEntry {
                        id: "1".to_owned(),
                        name: "read_workspace_file".to_owned(),
                        summary: "README.md".to_owned(),
                        ok: Some(true),
                        output: "# tanacode-ex\n".to_owned(),
                        patch: None,
                        file: Some("README.md".to_owned()),
                        arguments: crate::tools::KeptArguments {
                            text: r#"{"path":"README.md"}"#.to_owned(),
                            omitted: 4,
                        },
                        judged: Vec::new(),
                    },
                    ToolEntry {
                        id: "2".to_owned(),
                        name: "run_command".to_owned(),
                        summary: "cargo test".to_owned(),
                        ok: None,
                        output: String::new(),
                        patch: Some(crate::diff::unified("a\n", "b\n")),
                        file: None,
                        arguments: Default::default(),
                        judged: vec![Judged {
                            by: JudgedBy::Judge,
                            reason: "作業に必要なテスト".to_owned(),
                        }],
                    },
                ]),
                Entry::Notice {
                    text: "中断しました。".to_owned(),
                    kind: NoticeKind::Cancelled,
                },
                Entry::Mention {
                    header: "#general で あなた から".to_owned(),
                    text: "@claude お願い".to_owned(),
                    post: None,
                },
                Entry::Mention {
                    header: "#general で あなた から".to_owned(),
                    text: "@claude お願い".to_owned(),
                    post: Some(("c-1".to_owned(), "p-1".to_owned())),
                },
                Entry::Thinking("README の構成を先に見る。".to_owned()),
                Entry::Aside(Aside::new(
                    AsideKind::HookFailed,
                    "PreToolUse:Bash",
                    "stderr:\nblocked",
                )),
            ],
            history: vec![
                Message::User("README を読んで".to_owned()),
                Message::Assistant {
                    content: "読みます。".to_owned(),
                    calls: vec![ToolCall {
                        id: "1".to_owned(),
                        name: "read_workspace_file".to_owned(),
                        arguments: json!({ "path": "README.md" }),
                        metadata: Some(json!({ "thoughtSignature": "abc" })),
                    }],
                },
                Message::Tool {
                    id: "1".to_owned(),
                    name: "read_workspace_file".to_owned(),
                    content: "# tanacode-ex\n".to_owned(),
                    is_error: false,
                    attachments: Vec::new(),
                },
            ],
            provider_session: Some(ProviderSession {
                kind: ProviderKind::Claude,
                id: "claude-session".to_owned(),
                workspace: PathBuf::from("/tmp/project"),
                history_len: 3,
                wrap_up_left: false,
            }),
        }
    }

    #[test]
    fn 受け箱の_名前_の依頼は引数ごと読み戻し_前の版の物は引数なしの前の扱いで読む() {
        let delivery = Delivery {
            parts: Default::default(),
            header: "許したので始めます".to_owned(),
            text: "/deploy staging".to_owned(),
            prompt: "レビューのコメント".to_owned(),
            channel: String::new(),
            post: String::new(),
            images: Vec::new(),
            after_update: false,
            grant: None,
            skill: Some(crate::skills::Invoked::new(
                "deploy",
                Some("staging".to_owned()),
            )),
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason: DeliveryReason::Mention,
        };
        let value = delivery_to_value(&delivery);
        // 引用の無い依頼には引用の欄を書かない（前の版と同じ形）。あれば、ID と位置だけを書いて読み戻す。
        assert!(value.get("quotes").is_none());
        let quoting = Delivery {
            quotes: vec![crate::handover::Quoted::new("p-1".to_owned(), true, 3)],
            ..delivery.clone()
        };
        let stored = delivery_to_value(&quoting);
        assert_eq!(
            stored["quotes"],
            json!([{ "post": "p-1", "in_thread": true, "at": 3 }])
        );
        assert_eq!(delivery_from_value(&stored), Some(quoting));
        assert_eq!(value[SKILL_ARGS_KEY], "staging");
        assert_eq!(delivery_from_value(&value), Some(delivery.clone()));
        // 前の版の受け箱（引数の鍵が無い。`prompt` に画面が埋めた本文が入っている）は、引数なしで読み、Runtime は
        // `prompt` をそのまま使う。
        let mut old = value.clone();
        old.as_object_mut().unwrap().remove(SKILL_ARGS_KEY);
        old.as_object_mut().unwrap().remove(TYPED_SHOWN_KEY);
        old["prompt"] = json!("Use the skill \"deploy\".\n\n出す: staging");
        let read = delivery_from_value(&old).unwrap();
        let skill = read.skill.as_ref().unwrap();
        assert_eq!(
            (skill.name.as_str(), skill.args.as_deref()),
            ("deploy", None)
        );
        assert_eq!(read.prompt, "Use the skill \"deploy\".\n\n出す: staging");
        // 前の版の受け箱のスキルの依頼は、許しのあとに始め直す物（打った文はもう出してある）。
        assert!(read.typed_shown);
    }

    #[test]
    fn 受け箱の_mcp_の_prompt_の依頼は呼んだ物ごと読み戻し_前の版の物は_prompt_なしで読む() {
        let delivery = |mcp_prompt| Delivery {
            parts: Default::default(),
            header: "アップデートのあとに送ります".to_owned(),
            text: "/mcp__github__pr_review 456".to_owned(),
            prompt: String::new(),
            channel: String::new(),
            post: String::new(),
            images: Vec::new(),
            after_update: true,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt,
            mcp_resources: vec![crate::mcp::ResourceMention {
                server: "github".to_owned(),
                uri: "issue://123".to_owned(),
            }],
            read_posts: Vec::new(),
            quotes: Vec::new(),
            reason: DeliveryReason::Typed(Typed::new(vec!["絵.png".to_owned()])),
        };
        let known = delivery(Some(crate::mcp::PromptCall::Known(
            crate::mcp::InvokedPrompt {
                server: "github".to_owned(),
                name: "pr_review".to_owned(),
                arguments: [("pr".to_owned(), json!("456"))].into_iter().collect(),
            },
        )));
        let typed = delivery(Some(crate::mcp::PromptCall::Typed {
            command: "mcp__github__pr_review".to_owned(),
            args: "456".to_owned(),
        }));
        for queued in [known, typed] {
            let value = delivery_to_value(&queued);
            assert!(value[MCP_PROMPT_KEY].is_object());
            assert_eq!(delivery_from_value(&value), Some(queued));
        }
        // 前の版の受け箱（鍵が無い）と、prompt の無い依頼（null）は、prompt なしで読む。
        let plain = delivery(None);
        let mut old = delivery_to_value(&plain);
        assert!(old[MCP_PROMPT_KEY].is_null());
        old.as_object_mut().unwrap().remove(MCP_PROMPT_KEY);
        assert_eq!(delivery_from_value(&old), Some(plain.clone()));
        // 人が `@` で添えた resources も読み戻せ、前の版の受け箱（鍵が無い）は、添える物なしで読む。
        assert_eq!(old[MCP_RESOURCES_KEY][0]["uri"], "issue://123");
        old.as_object_mut().unwrap().remove(MCP_RESOURCES_KEY);
        let read = delivery_from_value(&old).unwrap();
        assert!(read.mcp_resources.is_empty());
        // 前の版で人がアップデートを待つ間に送った依頼（印も ID も無い）は、人の依頼として読み、ID を振る。
        let old_value = old.as_object_mut().unwrap();
        old_value.remove(TYPED_ID_KEY);
        old_value.remove(IMAGE_NAMES_KEY);
        old_value.insert("reason".to_owned(), json!("mention"));
        let read = delivery_from_value(&old).unwrap();
        assert!(
            valid_id(&read.typed().unwrap().id) && read.typed().unwrap().image_names.is_empty()
        );
        // 印の壊れた行も、依頼を失わずに読む。
        old["reason"] = json!("typed");
        old[TYPED_ID_KEY] = json!("../x");
        assert!(valid_id(
            &delivery_from_value(&old).unwrap().typed().unwrap().id
        ));
        // ほかの依頼に、人の依頼の印は付かない。
        old["reason"] = json!("mention");
        old["after_update"] = json!(false);
        assert_eq!(delivery_from_value(&old).unwrap().typed(), None);
    }

    #[test]
    fn スラッシュで呼んだスキルの依頼は型ごと読み戻し_前の版にはふつうの発言として読める形で書く() {
        let skill = Message::Skill {
            name: "toolkit:deploy".to_owned(),
            prompt: "Use the skill \"toolkit:deploy\".\n\n出す".to_owned(),
        };
        let saved = message_to_value(&skill);
        // 前の版のアプリが読む鍵（role と content）は、ふつうの発言と同じ。
        assert_eq!(saved["role"], "user");
        assert_eq!(
            saved["content"],
            "Use the skill \"toolkit:deploy\".\n\n出す"
        );
        assert_eq!(saved["skill"], "toolkit:deploy");
        assert_eq!(message_from_value(&saved), Some(skill));
        // 前の版が書いた発言（`skill` の鍵が無い）は、同じ字でもふつうの発言として読む。
        let old = json!({"role": "user", "content": "Use the skill \"x\"."});
        assert_eq!(
            message_from_value(&old),
            Some(Message::User("Use the skill \"x\".".to_owned()))
        );
    }

    #[test]
    fn ツールの結果に添えたファイルは_画像_1_つなら前の版の鍵で書き_どれも読み戻せる() {
        use crate::attachment::{Attached, Role};
        let tool = |attachments: Vec<Attached>| Message::Tool {
            id: "1".to_owned(),
            name: "read_workspace_file".to_owned(),
            content: "読みました".to_owned(),
            is_error: false,
            attachments,
        };
        let image = tool(vec![Attached::new(
            PathBuf::from("/tmp/a.png"),
            Role::Image,
        )]);
        let saved = message_to_value(&image);
        assert_eq!(saved["image"], "/tmp/a.png");
        assert!(saved.get("attachments").is_none());
        assert_eq!(message_from_value(&saved), Some(image));

        let pdf = tool(vec![
            Attached::pdf(PathBuf::from("/tmp/pages.pdf"), 3),
            Attached::new(PathBuf::from("/tmp/p1.png"), Role::PdfPage),
        ]);
        let saved = message_to_value(&pdf);
        assert!(saved.get("image").is_none());
        assert_eq!(saved["attachments"][0]["pages"], 3);
        assert!(saved["attachments"][1].get("pages").is_none());
        assert_eq!(saved["attachments"][1]["role"], "pdf_page");
        assert_eq!(message_from_value(&saved), Some(pdf));
        // ページの数を書いていない PDF（前の版）は 1 ページとして読む。
        let old_pdf = json!({"role":"tool","id":"1","name":"read_workspace_file","content":"","isError":false,
            "attachments":[{"path":"/tmp/a.pdf","role":"pdf"}]});
        let Some(Message::Tool { attachments, .. }) = message_from_value(&old_pdf) else {
            panic!("読めません");
        };
        assert_eq!(attachments[0].pages, 1);

        // 前の版が書いた `image` と、何も添えていない結果。
        let old = json!({"role":"tool","id":"1","name":"browser_screenshot","content":"","isError":false,"image":"/tmp/s.png"});
        let Some(Message::Tool { attachments, .. }) = message_from_value(&old) else {
            panic!("読めません");
        };
        assert_eq!(
            attachments,
            vec![Attached::new(PathBuf::from("/tmp/s.png"), Role::Image)]
        );
        let none = tool(Vec::new());
        assert_eq!(message_from_value(&message_to_value(&none)), Some(none));
    }

    #[test]
    fn 考えと補足の行は読み戻せ_知らない種類の補足は知らない出来事にする() {
        let thinking = Entry::Thinking("考え".to_owned());
        assert_eq!(entry_from_value(&entry_to_value(&thinking)), Some(thinking));
        let aside = Entry::Aside(Aside::new(AsideKind::Retry, "overloaded (1/10)", ""));
        assert_eq!(entry_from_value(&entry_to_value(&aside)), Some(aside));
        // tanacode-ex が出す行は、文言の鍵も読み戻す（出すときに今の言葉で引く）。鍵の無い前の版の行も読める。
        let keyed = Entry::Aside(Aside::keyed(
            AsideKind::Remote,
            "remote_request_unknown",
            "",
        ));
        assert_eq!(entry_from_value(&entry_to_value(&keyed)), Some(keyed));
        // サーバーの起動を待つ間に閉じたら、待つのをやめた行として読む（ほかの行はそのまま）。
        let server = |key| Entry::Aside(Aside::keyed(AsideKind::Server, key, ""));
        for (saved, read) in [
            (crate::aside::SERVER_STARTING, "server_wait_stopped"),
            ("server_ready", "server_ready"),
        ] {
            let value = entry_to_value(&server(saved));
            assert_eq!(entry_from_value(&value), Some(server(read)));
        }
        let old = json!({ "type": "aside", "kind": "remote", "name": "来ました", "detail": "" });
        assert!(matches!(
            entry_from_value(&old),
            Some(Entry::Aside(Aside { key: None, .. }))
        ));
        let later =
            json!({ "type": "aside", "kind": "from_later_version", "name": "x", "detail": "y" });
        assert_eq!(
            entry_from_value(&later),
            Some(Entry::Aside(Aside {
                kind: AsideKind::Unknown,
                name: "x".to_owned(),
                detail: "y".to_owned(),
                key: None,
            }))
        );
    }

    #[test]
    fn 届いたファイルの行は読み戻せ_知らない種類の行と読めない値は読み飛ばす() {
        let sent = Entry::SentFiles(SentFiles {
            paths: vec![
                PathBuf::from("/w/report.md"),
                PathBuf::from("/tmp/shot.png"),
            ],
            caption: Some("結果です".to_owned()),
            refusal: None,
        });
        let value = entry_to_value(&sent);
        // 行の種類の鍵は `sent_files`（`agent_entries.kind` にもなる）
        assert_eq!(value["type"], "sent_files");
        assert_eq!(entry_from_value(&value), Some(sent));
        // 断ったカード（無いファイル・フォルダ）と、添え書きの無いカード
        for refusal in [SendRefusal::Missing, SendRefusal::Folder] {
            let refused = Entry::SentFiles(SentFiles {
                paths: vec![PathBuf::from("/w/x")],
                caption: None,
                refusal: Some(refusal),
            });
            assert_eq!(entry_from_value(&entry_to_value(&refused)), Some(refused));
        }
        // 知らない断ったわけ（あとの版で足したわけ）は、断ったことを残して無いファイルとして読む
        let later_reason = json!({ "type": "sent_files", "paths": ["/a"], "refusal": "too_big" });
        assert!(matches!(
            entry_from_value(&later_reason),
            Some(Entry::SentFiles(SentFiles {
                refusal: Some(SendRefusal::Missing),
                ..
            }))
        ));
        // この関数は知らない `type` の行を `None` にして読み飛ばす（前の版も同じ作りなので、前の版で開くと
        // `sent_files` の行は出ないだけで、ほかの行は読める）
        let mut later = value.clone();
        later["type"] = json!("from_later_version");
        assert_eq!(entry_from_value(&later), None);
        // 読めない値の混じった行（パスが字でない・空、添え書きが空）は、その値だけ飛ばす
        let odd = json!({ "type": "sent_files", "paths": ["/a", 1, ""], "caption": "" });
        assert_eq!(
            entry_from_value(&odd),
            Some(Entry::SentFiles(SentFiles {
                paths: vec![PathBuf::from("/a")],
                caption: None,
                refusal: None,
            }))
        );
    }

    #[test]
    fn ファイルを持たない前の版のツールの行も読める() {
        let old = json!({ "type": "tools", "tools": [
            { "id": "1", "name": "read_workspace_file", "summary": "a.txt", "ok": true, "output": "" },
        ] });
        let Some(Entry::Tools(rows)) = entry_from_value(&old) else {
            panic!("ツールの行として読めない");
        };
        assert_eq!(rows[0].file, None);
        assert_eq!(rows[0].summary, "a.txt");
        // ファイルの無い行は、鍵を書かない
        assert!(
            entry_to_value(&Entry::Tools(rows))["tools"][0]
                .get("file")
                .is_none()
        );
    }

    #[test]
    fn 引数を持たない前の版の行も壊れずに読み_引数はそのまま読み書きする() {
        // 前の版: 引数が無い・見せ方の `input` の鍵がある・引数が字でない。どれも引数は空として読み、`input` は書き直さない
        let saved = json!({ "type": "tools", "tools": [
            { "id": "1", "name": "run_command", "summary": "ls", "ok": true, "output": "a", "input": "ls" },
            { "id": "2", "name": "run_command", "summary": "ls", "ok": true, "output": "" },
            { "id": "3", "name": "run_command", "summary": "ls", "ok": true, "output": "", "arguments": { "command": "ls" } },
            { "id": "4", "name": "run_command", "summary": "ls", "ok": true, "output": "", "arguments": r#"{"command":"ls"}"# },
            { "id": "5", "name": "run_command", "summary": "ls", "ok": true, "output": "", "arguments": r#"{"command":"l"}"#, "arguments_omitted": 9 },
        ] });
        let Some(Entry::Tools(rows)) = entry_from_value(&saved) else {
            panic!("ツールの行として読めない");
        };
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].output, "a");
        let arguments: Vec<(&str, usize)> = rows
            .iter()
            .map(|row| (row.arguments.text.as_str(), row.arguments.omitted))
            .collect();
        assert_eq!(
            arguments,
            [
                ("", 0),
                ("", 0),
                ("", 0),
                (r#"{"command":"ls"}"#, 0),
                (r#"{"command":"l"}"#, 9)
            ]
        );
        let written = entry_to_value(&Entry::Tools(rows));
        assert!(written["tools"][0].get("input").is_none());
        // 空の引数と 0 の切った数は鍵を書かず、ある引数はそのままの字で書く
        assert!(written["tools"][1].get("arguments").is_none());
        assert!(written["tools"][3].get("arguments_omitted").is_none());
        assert_eq!(written["tools"][3]["arguments"], r#"{"command":"ls"}"#);
        assert_eq!(written["tools"][4]["arguments_omitted"], 9);
    }

    #[test]
    fn 種類を持たない前の版の知らせは_エラーかどうかから読み戻す() {
        let old =
            |is_error: bool| json!({ "type": "notice", "text": "前の版", "isError": is_error });
        assert_eq!(
            entry_from_value(&old(true)),
            Some(Entry::Notice {
                text: "前の版".to_owned(),
                kind: NoticeKind::Error,
            })
        );
        assert_eq!(
            entry_from_value(&old(false)),
            Some(Entry::Notice {
                text: "前の版".to_owned(),
                kind: NoticeKind::Info,
            })
        );
        // 新しい形は、前の版が読む `isError` も書く。
        let value = entry_to_value(&Entry::Notice {
            text: "逃しました".to_owned(),
            kind: NoticeKind::ScheduleMissed,
        });
        assert_eq!(value["isError"], json!(true));
        assert_eq!(value["kind"], json!("schedule_missed"));
    }

    #[test]
    fn 前の版のプランモードの計画の承認の知らせは_同じ種類と文で読み戻して書き戻す() {
        // プランモードを消す前の版が残した知らせ（新しくは作らないが、前の会話には残っている）。
        let saved = json!({
            "type": "notice",
            "text": "計画を承認しました。権限モードを「標準」にして進めます。",
            "kind": "plan_approved",
            "isError": false,
        });
        let entry = entry_from_value(&saved).expect("読み戻せる");
        assert_eq!(
            entry,
            Entry::Notice {
                text: "計画を承認しました。権限モードを「標準」にして進めます。".to_owned(),
                kind: NoticeKind::PlanApproved,
            }
        );
        assert_eq!(entry_to_value(&entry)["kind"], json!("plan_approved"));
        assert_eq!(
            NoticeKind::from_id("plan_approved"),
            Some(NoticeKind::PlanApproved)
        );
    }

    #[test]
    fn 会話と履歴は_json_にして読み戻せる() {
        let agent = agent("c-1", 10);
        let entries: Vec<Entry> = agent
            .entries
            .iter()
            .map(entry_to_value)
            .filter_map(|value| entry_from_value(&value))
            .collect();
        assert_eq!(entries, agent.entries);
        let history: Vec<Message> = agent
            .history
            .iter()
            .map(message_to_value)
            .filter_map(|value| message_from_value(&value))
            .collect();
        assert_eq!(history, agent.history);
        let provider = agent.provider_session.clone().unwrap();
        assert_eq!(
            provider_from_value(&provider_to_value(&provider)),
            Some(provider)
        );
        assert!(valid_id(&new_id()) && !valid_id("../escape") && !valid_id(""));
    }

    #[test]
    fn 人の代わりに答えた記録は全部を順に保存し_以前の形も読む() {
        let judged: Vec<Judged> = [
            (JudgedBy::Master, "一つ目"),
            (JudgedBy::Judge, "二つ目"),
            (JudgedBy::Master, "三つ目"),
            (JudgedBy::MasterAnswer, "四つ目"),
        ]
        .into_iter()
        .map(|(by, reason)| Judged {
            by,
            reason: reason.to_owned(),
        })
        .collect();
        let mut row = json!({});
        Judged::write(&judged, &mut row);
        assert_eq!(Judged::read(&row), judged);
        assert_eq!(row["judge_allowed"], "二つ目");
        assert_eq!(
            Judged::read(&json!({"judge_allowed": "前の理由"})),
            [Judged {
                by: JudgedBy::Judge,
                reason: "前の理由".to_owned(),
            }]
        );
        assert_eq!(Judged::read(&json!({})), []);
    }
}
