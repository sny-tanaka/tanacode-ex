//! エージェントの会話と作業の状態、会話に出す行、答えを待つカード。

use crate::{
    ProviderKind,
    avatar_id::Avatar,
    channel::{self, Channel, Member},
    compact, elicitation,
    judge::UserText,
    l10n::L10n,
    mcp::McpHub,
    permission::{
        PermissionAnswer, PermissionDetail, PermissionEngine, PermissionRequest, SharedPermissions,
    },
    question,
    remote_push::Waiting,
    runtime::{self, CancelHandle, Message, ProviderSession, UiEvent},
    shared::Kept,
    store::{self, Delivery, DeliveryReason, Entry, NoticeKind, StoredAgent, ToolEntry},
    tools::{self, ToolKind, ToolResult},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc::Receiver},
};

mod items;

pub(crate) use items::ChatItems;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ToolState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolRow {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: ToolKind,
    pub(crate) summary: String,
    pub(crate) state: ToolState,
    /// 出力（スマホの画面へ渡すときに中身を写さないよう、共有で持つ）。
    pub(crate) output: Arc<str>,
    /// ファイルを書いたときの差分（スマホの画面へ渡すときに中身を写さないよう、共有で持つ）。
    pub(crate) patch: Option<std::sync::Arc<crate::diff::Patch>>,
    /// 読んだ・書いたファイル（`tools::file_of`。スマホの画面で、行からそのファイルを開く）。
    pub(crate) file: Option<String>,
    /// もとの引数（字下げしない JSON の字。入力の正本で、保存にも入れる。見せ方はスマホが開いたときにだけ作る。共有で持つ）。
    pub(crate) arguments: Arc<tools::KeptArguments>,
    /// 始めた時刻（画面の時刻）。実行中の「実行中 0:12」に使います。読み込んだものは `None`（保存しません）。
    pub(crate) started_at: Option<f64>,
    /// 終わった時刻（画面の時刻）。完了の印と枠の動きに使います。
    pub(crate) finished_at: Option<f64>,
    /// 人の代わりにこの呼び出しの確認や質問へ答えたのがだれかと、その理由（答えた順。見出しの下に添える。保存する）。
    pub(crate) judged: Vec<store::Judged>,
}

/// 会話に出すワークフローの進み具合（`run_workflow` の呼び出しごと）。
pub(crate) struct WorkflowView {
    pub(crate) name: String,
    /// running・completed・failed・stopped。
    pub(crate) status: String,
    pub(crate) progress: crate::workflow::Progress,
}

/// チャットに並ぶ 1 件。
#[derive(Clone, Debug)]
pub(crate) enum ChatItem {
    User(String),
    Assistant {
        label: String,
        text: String,
    },
    /// 本文と本文の間のツールの呼び出し。畳んだ 1 行にまとめて出します。
    Tools(Vec<ToolRow>),
    /// システムの知らせ。出来事の行（EventRow）で出し、印と色は `kind` で決めます。
    Notice {
        text: String,
        kind: NoticeKind,
    },
    /// チャンネルかスレッドでメンションされて届いた依頼。`header` はどこで誰から届いたか。
    Mention {
        header: String,
        text: String,
        /// 依頼した投稿（`Entry::Mention` の `post`）。
        post: Option<(String, String)>,
    },
    /// エージェントの考え（thinking）。既定で畳んだ行で出し、押すと開きます（開いた行は `open_groups` に覚える）。
    Thinking(String),
    /// Provider からの補足（警告・hooks の結果・知らない出来事など）。畳んだ補足の行で出します。
    Aside(crate::aside::Aside),
    /// エージェントが `send_file` で渡したファイル。ツールのまとまりに畳まず、ファイルのカードで出します。
    SentFiles(crate::store::SentFiles),
    /// 人が 1 対 1 の依頼に添えたファイル（置き場の名前）。依頼のすぐ下に、ファイルのカードで出します。
    AttachedFiles(Vec<String>),
}

/// Remote Control の補足の行（見出しは文言の鍵。出すときに今の言葉で引く）。
pub(crate) fn remote_note(key: &'static str) -> ChatItem {
    ChatItem::Aside(crate::aside::Aside::keyed(
        crate::aside::AsideKind::Remote,
        key,
        "",
    ))
}

/// 読み込んだツールの「終わった時刻」。ずっと前に終わったものとして描きます。
pub(crate) const LOADED_AT: f64 = -1.0e6;

/// 保存した 1 件を、画面の 1 件に直します。
pub(crate) fn chat_item(entry: Entry) -> ChatItem {
    match entry {
        Entry::User(text) => ChatItem::User(text),
        Entry::Assistant { label, text } => ChatItem::Assistant { label, text },
        Entry::Tools(rows) => ChatItem::Tools(
            rows.into_iter()
                .map(|row| ToolRow {
                    kind: tools::kind_of(&row.name),
                    state: match row.ok {
                        None => ToolState::Running,
                        Some(true) => ToolState::Done,
                        Some(false) => ToolState::Failed,
                    },
                    started_at: None,
                    finished_at: row.ok.map(|_| LOADED_AT),
                    // 以前のバージョンの行（切らずに持つ・書くツールの引数を持つ）も、ここで今の決めに直す
                    arguments: Arc::new(tools::KeptArguments::restored(
                        &row.name,
                        &row.arguments.text,
                        row.arguments.omitted,
                    )),
                    id: row.id,
                    name: row.name,
                    summary: row.summary,
                    output: row.output.into(),
                    patch: row.patch.map(std::sync::Arc::new),
                    file: row.file,
                    judged: row.judged,
                })
                .collect(),
        ),
        Entry::Mention { header, text, post } => ChatItem::Mention { header, text, post },
        Entry::Notice { text, kind } => ChatItem::Notice { text, kind },
        Entry::Thinking(text) => ChatItem::Thinking(text),
        Entry::Aside(aside) => ChatItem::Aside(aside),
        Entry::SentFiles(sent) => ChatItem::SentFiles(sent),
        Entry::AttachedFiles(names) => ChatItem::AttachedFiles(names),
    }
}

/// 画面の 1 件を、保存する形に直します。
pub(crate) fn entry(item: &ChatItem) -> Entry {
    match item {
        ChatItem::User(text) => Entry::User(text.clone()),
        ChatItem::Assistant { label, text } => Entry::Assistant {
            label: label.clone(),
            text: text.clone(),
        },
        ChatItem::Tools(rows) => Entry::Tools(
            rows.iter()
                .map(|row| ToolEntry {
                    id: row.id.clone(),
                    name: row.name.clone(),
                    summary: row.summary.clone(),
                    ok: match row.state {
                        ToolState::Running => None,
                        ToolState::Done => Some(true),
                        ToolState::Failed => Some(false),
                    },
                    output: row.output.to_string(),
                    patch: row.patch.as_deref().cloned(),
                    file: row.file.clone(),
                    arguments: (*row.arguments).clone(),
                    judged: row.judged.clone(),
                })
                .collect(),
        ),
        ChatItem::Mention { header, text, post } => Entry::Mention {
            header: header.clone(),
            text: text.clone(),
            post: post.clone(),
        },
        ChatItem::Notice { text, kind } => Entry::Notice {
            text: text.clone(),
            kind: *kind,
        },
        ChatItem::Thinking(text) => Entry::Thinking(text.clone()),
        ChatItem::Aside(aside) => Entry::Aside(aside.clone()),
        ChatItem::SentFiles(sent) => Entry::SentFiles(sent.clone()),
        ChatItem::AttachedFiles(names) => Entry::AttachedFiles(names.clone()),
    }
}

/// 1 つのセッション: 1 人のエージェントの作業場で、それぞれ別のコンテキストを持ち、別々に動かせます。
/// 直接頼むこともでき、チャンネルやスレッドでメンションして頼むこともできます。
/// 中身は `store` に保存し、次に起動したときに読み戻します。
/// 答えを待っている質問。エージェントは答えを待たずにターンを終えるので、
/// カードは作業が終わっても残り、答えは新しい依頼として受け箱の先頭に届けます。
pub(crate) struct PendingQuestion {
    /// このエージェントのカードの通し番号（`Agent::card_number`）。
    pub(crate) number: u64,
    pub(crate) request: question::Asked,
    /// チャンネルマスターに聞いたが人に回ったわけ（カードに 1 行添える）。
    pub(crate) note: Option<String>,
    /// 質問を出したときに応えていた投稿（チャンネルの ID と投稿の ID）。答えを届けるとき、返す場所に使います。
    pub(crate) origin: Option<(String, String)>,
    /// 答えたカードの投稿（投稿から答えたとき）。
    pub(crate) card: Option<CardRef>,
}

/// カード（実行許可・質問）を付けた投稿。答えたら、その投稿に答えを記録します。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CardRef {
    /// チャンネルの ID。
    pub(crate) channel: String,
    /// 投稿の ID。
    pub(crate) post: String,
}

/// 人に頼むカードのうち、その場で動いている頼み（MCP の入力・ブラウザの操作）を投稿したスレッド。カードはそのスレッドの入力欄の上に出し、
/// 答えると、その答えを人の投稿としてスレッドに残します。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CardPost {
    /// チャンネルの ID。
    pub(crate) channel: String,
    /// スレッドの根の投稿の ID。
    pub(crate) root: String,
}

/// 受け箱を止めたわけ（知らせの文言の鍵と、その中に入れるわけ）。
pub(crate) type Stall = (&'static str, String);

/// 入力欄の `/名前` で呼んだスキルの依頼（確認の答えを待つ間、持っておく。許しが届いたら同じ依頼を始め直す）。
#[derive(Clone, Debug)]
pub(crate) struct WaitingSkill {
    pub(crate) invoked: crate::skills::Invoked,
    /// 会話に出した文。
    pub(crate) shown: String,
    /// `shown` を、書いた人ごとに分けた物。
    pub(crate) parts: UserText,
    /// モデルに渡す、本文の後ろに足す文（レビューのコメントなど。スキルの本文は Runtime が依頼の始めに作る）。
    pub(crate) prompt: String,
    /// `prompt` に入れる引用（ID だけの形。始め直すときに、今の中身を入れる）。
    pub(crate) quotes: Vec<crate::handover::Quoted>,
    /// 添えた画像（この依頼の間だけ見せる）。
    pub(crate) images: Vec<crate::attachment::Image>,
    /// 人が入力欄で書いた `@サーバー:URI`（画面が拾った物）。許しのあとに始め直すときに渡す。
    pub(crate) resources: Vec<crate::mcp::ResourceMention>,
    /// ほかの確認のカードの答えを待っていて、このスキルの確認はまだ出していない（その答えが届いたら、同じ依頼を
    /// もう一度始めてカードを出す）。
    pub(crate) behind: bool,
    /// 待っている確認の中身（スキルの確認か、本文の中のコマンドの確認）。この中身への答えで始め直す。
    pub(crate) awaiting: Option<PermissionDetail>,
}

/// 答えを待っている実行許可のカード（`PendingQuestion` と同じく、作業が終わっても残ります）。
pub(crate) struct PendingPermission {
    /// このエージェントのカードの通し番号（`Agent::card_number`）。
    pub(crate) number: u64,
    /// どのエージェントからの確認か（Provider とモデル。子エージェントのこともある）。
    pub(crate) agent: String,
    pub(crate) description: Option<String>,
    pub(crate) detail: PermissionDetail,
    pub(crate) origin: Option<(String, String)>,
    /// 答えたカードの投稿（投稿から答えたとき）。
    pub(crate) card: Option<CardRef>,
    /// このカードを出したスキルの呼び出し（スキルの本文の中のコマンドの確認）。許されたら、その呼び出しに結ぶ。
    pub(crate) skill_call: Option<crate::permission::SkillCall>,
    /// チャンネルマスターが答える確認か（人の対応待ちに数えない）。
    pub(crate) to_master: bool,
}

/// カードで出た人の答え。画面がまとめて、エージェントへ新しい依頼として届けます。
pub(crate) enum Answered {
    Permission(Arc<PendingPermission>, PermissionAnswer),
    Question {
        origin: Option<(String, String)>,
        card: Option<CardRef>,
        answers: Vec<question::Answer>,
    },
}

/// 答えを待っている MCP サーバーの質問。
pub(crate) struct PendingElicitation {
    /// このエージェントのカードの通し番号（`Agent::card_number`）。
    pub(crate) number: u64,
    pub(crate) request: elicitation::Held,
}

/// 「キーを入れてください」のカード（MCP サーバーの設定の `${secret:…}` のキー）。
/// 入れた値は、キーチェーンに置いたら消します（会話・設定ファイル・Debug の表示には出しません）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SecretCard {
    /// このエージェントのカードの通し番号（`Agent::card_number`）。
    pub(crate) number: u64,
    pub(crate) server: String,
    /// キーの名前（設定の `${secret:名前}`）。
    pub(crate) names: Vec<String>,
}

/// ターンの種類（終わったことを人に知らせるかを分ける）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnKind {
    /// 依頼された作業。
    Work,
    /// チャンネルマスターが、メンバーの確認や質問に答える。
    Answering,
    /// 会話の圧縮。
    Compact,
}

pub(crate) struct Agent {
    /// 画面の部品の ID に使う番号（起動ごとに振り直します）。
    pub(crate) id: u64,
    /// 保存に使う ID。
    pub(crate) key: String,
    /// エージェントの名前（@メンションに使います）。
    pub(crate) name: String,
    pub(crate) created_at: u64,
    pub(crate) updated_at: u64,
    /// 完了して閉じた。一覧に出しません。
    pub(crate) archived: bool,
    /// 最初の依頼から付ける名前。
    pub(crate) title: Option<String>,
    pub(crate) workspace: Option<PathBuf>,
    /// エージェント専用の worktree のブランチ（`workspace` がその worktree）。
    pub(crate) branch: Option<String>,
    /// チャンネルの 2 つ目以降の作業フォルダと、そこで働く場所（`Core::sync_work_folders` が決める）。
    pub(crate) work_folders: Vec<crate::work_folder::WorkFolder>,
    /// チャンネルマスターとして、メンバーの確認への答えを受ける受付（マスター 1 人に 1 つ）。マスターでなければ使いません。
    pub(crate) desk: crate::master_ask::MasterDesk,
    /// ワークスペースのほかに、ファイルのツールで読み書きしてよいフォルダ。
    pub(crate) added_folders: Vec<PathBuf>,
    /// 入力欄の `/名前` で呼んで、まだ依頼に渡していないスキル（次に始める依頼の env に渡す）。
    pub(crate) invoked_skill: Option<crate::skills::Invoked>,
    /// 入力欄の `/mcp__サーバー__プロンプト` で呼んで、まだ依頼に渡していない MCP の prompt（次に始める依頼の env に渡す）。
    pub(crate) invoked_prompt: Option<crate::mcp::PromptCall>,
    /// 人が入力欄で書いた `@サーバー:URI`（画面が拾った物）。次に始める依頼の env に渡す（`start_run` の頭で取り出す）。
    pub(crate) mentioned_resources: Vec<crate::mcp::ResourceMention>,
    /// 次に始める依頼の文に入っている投稿（`start_run` の頭で取り出して env に渡す。モデルが答え始めたら Runtime が
    /// `UiEvent::PostsRead` で返し、既読のスタンプを付ける。例外は `handover` の頭の注）。
    pub(crate) reading: Option<runtime::PostsRead>,
    /// その投稿の画像の、置き場のファイルの名前（依頼に添えた画像と同じ並び。`reading` と一緒に取り出す）。
    pub(crate) reading_images: Vec<String>,
    /// 引用した投稿の中身を入れた文と、その引用（`reading` と一緒に取り出す）。
    pub(crate) reading_quotes: Option<(String, Vec<crate::handover::Quoted>)>,
    /// 次に始める依頼は、渡らなくても控えない（その時だけ意味のあるマスターへの確認と、アプリが入れた再開の文。
    /// `start_run` の頭で取り出す）。
    pub(crate) passing: bool,
    /// 次に始める依頼は、メンバーの確認・質問への答え（`deliver_master_ask`。`start_run` の頭で取り出す）。頭にチャンネルの
    /// メモの知らせを添えない。
    pub(crate) answering_member: bool,
    /// 人が書いた物だけを集めた物。人の文でない依頼（予約・ほかのエージェントの投稿など）で動くとき、判定に別に見せる。
    /// 保存しない。
    pub(crate) user_words: crate::judge::UserWords,
    /// 今の（終わっていれば最後の）作業の ID（`Core::works`）。答えと再開で続けた作業は同じ ID になる。
    pub(crate) work: String,
    /// 次に始める依頼の出どころ（`start_run` の頭で取り出す）。
    pub(crate) starting: crate::work_words::Starting,
    /// 会話の質問のカードを出した作業。
    pub(crate) question_work: String,
    /// 会話の確認のカードを出した作業。
    pub(crate) permission_work: String,
    /// 前回途中で止まった作業（`resume_offer` の間だけ使う）。
    pub(crate) stopped: Option<crate::scheduled::Origin>,
    /// 最後に始めた依頼で判定に渡した出どころと人の最後の依頼（テストで見る）。
    #[cfg(test)]
    pub(crate) started_with: (crate::judge::TaskSource, crate::judge::UserWords),
    /// いまの（終わっていれば最後の）ターンの種類。
    pub(crate) turn: TurnKind,
    /// 利用枠の上限で停止した時刻と、自動で再開する時刻（`usage_limit_hit` が入れ、ターンの終わりに投稿の下の行にする）。
    pub(crate) limit_resume: Option<channel::WorkEnd>,
    /// モデルに渡らないまま終わった依頼（`UiEvent::Undelivered`。DB にも書く）。次の依頼で渡す。
    pub(crate) undelivered: Vec<runtime::Undelivered>,
    /// 開いたときに MCP のサーバーをつないだ作業フォルダ（`connect_mcp_on_open`。作業フォルダが変わったら、またつなぐ）。
    pub(crate) mcp_opened: Option<PathBuf>,
    /// MCP のサーバーを裏でつないでいる間（`start_mcp_connect` から `UiEvent::McpConnected` まで）。
    pub(crate) mcp_connecting: bool,
    /// 手でも自動でも（しばらく使わない・Remote Control の終わり・アーカイブ）オフラインにされた。依頼・メンションで
    /// 始めたとき・手でオンラインにしたときに戻す。オフラインの間は、開いても MCP をつながない（`mcp_online`）。
    pub(crate) went_offline: bool,
    /// `/名前` で呼んで送った依頼（確認のカードを待つことになったら `waiting_skill` に移す）。
    pub(crate) sent_skill: Option<WaitingSkill>,
    /// `/名前` で呼んだスキルの確認の答えを待っている依頼（許しが届いたら同じ依頼を始め直し、断られたら始めない）。
    pub(crate) waiting_skill: Option<WaitingSkill>,
    /// この依頼は `/名前` を受け箱に積み直しただけで、何も始めていない（`UiEvent::SkillRequeue`）。区切りで止まっても、
    /// アップデートのあとの続きの予約を入れない（始めていない依頼の「続き」を頼まない。積み直した `/名前` を新しい
    /// 依頼として 1 回だけ始める）。
    pub(crate) requeued_skill: bool,
    /// 作業フォルダと追加フォルダの外を読み書きしようとしたファイル（エクスプローラーの下に出す。`outside_reads`）。
    pub(crate) outside_files: Vec<crate::outside_reads::Entry>,
    /// 属するチャンネルの ID。エージェントはチャンネルの中で作り、ほかのチャンネルには入りません。
    pub(crate) channel: String,
    /// 作るときに使った人格の名前と、そのときの指示（定義が見つからないときに使います）。
    pub(crate) persona: Option<String>,
    pub(crate) persona_prompt: String,
    /// 選んだアイコン。`None` なら ID から決めたテンプレート。
    pub(crate) icon: Option<Avatar>,
    /// このエージェントの接続（`settings::ConnectionProfile::id`）とモデル。`None` なら既定の接続とモデル
    /// （と、人格の `model:`）を使います。
    pub(crate) connection: Option<(String, String)>,
    /// 各社の側で動くツール（Web 検索・画像の生成）のうち、使うもの。設定タブで入れ切りします。
    pub(crate) builtins: crate::provider::Builtins,
    /// 手で決めたコンテキストの大きさ（トークン）。`None` ならモデルから読み、アプリの設定の上限で抑えます。
    pub(crate) context_size: Option<usize>,
    /// このエージェントのエフォート。`None` なら接続のエフォート。
    pub(crate) effort: Option<String>,
    pub(crate) tx: runtime::UiSender,
    pub(crate) rx: Receiver<UiEvent>,
    pub(crate) items: ChatItems,
    /// `items` の同じ位置の行を書いた時刻（`stamp_items`）。
    pub(crate) item_times: Kept<Vec<u64>>,
    /// `items` の行の印（引用された行の ID と、引用した行。`entry_quote`）。
    pub(crate) item_marks: Kept<store::EntryMarks>,
    /// モデルに渡す履歴と、入れ替えた回数。読むのは `&agent.history`（`Vec<Message>` として読める）で、変えるのは
    /// `set_history` だけです（中身は外から直に書けない。`history::History`）。
    pub(crate) history: history::History,
    /// コンテキストの量の見積もり（トークン）。動かしている間に Runtime から届きます。
    /// まだ届いていなければ、会話から見積もります。
    pub(crate) context_tokens: Option<usize>,
    /// 最後の依頼で使ったコンテキストの大きさ（トークン）。モデルの大きさを読めたときや、CLI が知らせたときに届きます。
    pub(crate) context_window: Option<usize>,
    /// 最後の依頼のプロンプトのキャッシュの読み書き。CLI が知らせたときだけ届きます（保存しません）。
    pub(crate) cache_usage: Option<crate::provider::CacheUsage>,
    pub(crate) busy: bool,
    /// 依頼を送った時刻（画面の時刻）。
    pub(crate) run_started: Option<f64>,
    /// 最適化圧縮の仕上げをしている間。作業中の行に「会話を圧縮しています」と出します。
    pub(crate) compacting: bool,
    /// いま文を書いているエージェント（Provider とモデル）。
    pub(crate) current_label: String,
    pub(crate) permissions: SharedPermissions,
    /// このエージェントが使う MCP サーバー（依頼をまたいで動かし続けます）。
    pub(crate) mcp: Arc<McpHub>,
    pub(crate) pending_permission: Option<Arc<PendingPermission>>,
    /// エージェントが選択肢で聞いている質問と、答えかけ。
    pub(crate) pending_question: Option<Arc<PendingQuestion>>,
    pub(crate) pending_elicitation: Option<PendingElicitation>,
    /// ツールの行より先に届いた、判定役が許した理由（ツールの呼び出しの ID ごと。Claude Code の接続では、確認が
    /// ツールの行より先に来る）。行を作るときに添え、依頼の終わりとアーカイブで捨てる（残し続けない）。
    pub(crate) early_judged: HashMap<String, Vec<store::Judged>>,
    /// 「ログインしてください」のカードを出している MCP サーバーの名前（届いた順）。
    /// ログインが済むか、つなぎ直すか、「あとで」を押すと外します。
    pub(crate) login_cards: Vec<String>,
    /// 言語サーバーのプラグインのおすすめを、このセッションで出したか（`plugins`。1 回だけ出す）。
    pub(crate) lsp_shown: bool,
    /// Runtime に、受け持つ言語サーバーの無いファイルを知らせてほしいか（おすすめを止めている・出し終えたら偽。
    /// `AgentEnv::lsp_unserved`）。
    pub(crate) lsp_unserved: Arc<std::sync::atomic::AtomicBool>,
    /// 言語サーバーのプラグインのおすすめ。
    pub(crate) lsp_recommendation: super::plugins::Recommendation,
    /// マーケットプレイスが決めたコマンドを動かして入れるかの確認（このエージェントで頼んだ物）。
    pub(crate) plugin_commands: Vec<super::plugins::PendingCommand>,
    /// 「キーを入れてください」のカード（MCP サーバーごと）。
    pub(crate) secret_cards: Vec<SecretCard>,
    /// 「あとで」を押したキーのカード（サーバーと、キーの名前の並び）。同じ物は次の依頼で出し直さない
    /// （設定の画面からは、いつでも入れられる）。
    pub(crate) secret_dismissed: Vec<(String, Vec<String>)>,
    /// MCP サーバーのログイン・キーを待っている印（済んだら、このエージェントを起こす。`sync_mcp_waits`）。
    /// 保存しない（アプリを開き直したら、次の依頼でカードと一緒に付け直す。`mcp_tools::McpWaits`）。
    pub(crate) mcp_waits: crate::mcp_tools::McpWaits,
    /// 内蔵ブラウザで人に頼んでいる操作（`browser_ask_user_to_act`）の番号。
    pub(crate) browser_ask: Option<u64>,
    pub(crate) cancel: Option<CancelHandle>,
    /// 閉じるときの更新で「更新せずに止めて閉じる」を選んだとき、もう区切りで止まっていた。保存するときに
    /// 「途中で止まった」の印を付ける（保存しない。読み戻したエージェントは偽）。
    pub(crate) stopped_by_quit: bool,
    /// 前回、作業の途中でアプリが閉じた（落ちた）。入力欄の上に「続ける」を出す。新しく作業を始めるか、人が答えたら消し、
    /// それまでは保存のたびに「途中で止まった」として残す（答えないまま閉じても、次も出す）。
    pub(crate) resume_offer: bool,
    /// ボタンで始めた最適化圧縮が、原因を見分けられない失敗で終わった。入力欄の上に「もう一度圧縮」と「会話を消去して再開」を
    /// 出す（保存しない。次の作業を始めたら消す）。
    pub(crate) reset_offer: bool,
    /// 自動の最適化圧縮が続けて失敗したときに空ける間。
    pub(crate) compact_retry: compact::AutoRetry,
    /// このターンで、ユーザーがボタンで始めた最適化圧縮が失敗した（終わりに知らせる）。
    pub(crate) compact_failed: bool,
    /// 今の（終わっていれば最後の）作業の印。始めるたびに替える（スマホからの中断が、押したときの作業だけに効くように）。
    pub(crate) run_id: String,
    /// 今の作業を、人が入力欄から中断した（`stop_from_composer`）。次の作業が始まったら `follows_stop` に移す。
    pub(crate) stop_pressed: bool,
    /// 今の作業は、人が中断した作業のあとに、ひとりでに始まった（始まった直後の中断を受けない）。
    pub(crate) follows_stop: bool,
    /// 人の依頼を受け箱に積んだ回数（スマホが、積んだ依頼の行が一覧に届いたかを見分ける。保存しない）。
    pub(crate) queue_seq: u64,
    /// 今の依頼を始めたときに足した発言の位置（`items` の位置）。人の依頼より先に CLI が始めたスマホ・claude.ai からの
    /// 依頼を読む間（`UiEvent::RemoteSection`）、その発言を下げるため。
    pub(crate) run_item: Option<usize>,
    /// 下げている、今の依頼の発言（先に読んだスマホの依頼の答えのあと、または依頼が終わったら戻す）。
    pub(crate) lowered_item: Option<(ChatItem, Option<store::EntryMark>)>,
    /// 見ていない間に終わった。
    pub(crate) unread: bool,
    /// `run_workflow` の呼び出し（id）ごとの進み具合と、DB から読もうとした呼び出し。
    pub(crate) workflows: Kept<HashMap<String, Arc<WorkflowView>>>,
    pub(crate) workflows_loaded: HashSet<String>,
    /// `workflows_loaded` を合わせたときの、会話の行の番号（`ChatItems::rev`）。
    pub(crate) workflows_seen: u64,
    /// Provider 側で続いている会話（Claude Code の会話の ID など）。次の依頼を続きから始めるのに使います。
    pub(crate) provider_session: Option<ProviderSession>,
    /// 立ち上げたままの CLI の置き場（CLI で動く接続のとき）。閉じるのは `provider::close_live` だけ（保存はしません）。
    pub(crate) live: crate::provider::LiveSlot,
    /// 最後に依頼を始めた・終えた時刻（UNIX 秒）。使わない時間で CLI を閉じる（オフラインにする）のに使います（保存しません）。
    pub(crate) last_active: u64,
    /// 動いている間に届いたメンション。今の作業が終わったら、届いた順に始めます（保存はしません）。
    pub(crate) inbox: VecDeque<Delivery>,
    /// 作業の切れ目で渡し、まだ届いたと分かっていない依頼（`steer`）。保存では順番待ちの先頭に入れます。
    pub(crate) handing: Option<crate::steer::Handing>,
    /// 作業の途中で CLI に渡したが、届いたか分からない依頼。人が「もう一度送信」か × を選ぶまで始めません。投稿の依頼は
    /// ここに残さず、投稿の下に出します（`Core::settle_unsure`）。
    pub(crate) unsure: Vec<Delivery>,
    /// いまの作業に途中で届けてよい依頼の場所。無ければ、どの依頼も作業の後に届けます。
    pub(crate) steer_place: Option<crate::steer::Place>,
    /// いまの作業を動かしている接続（ID と種類）とモデル。作業中に設定を変えても、動いている作業には効かない。
    pub(crate) steer_on: Option<(String, ProviderKind, String)>,
    /// いまの作業では途中で渡せなかった依頼（足すと収まらない・画像を読み込めない・モデルが画像を読めない）。会話が圧縮されるまで途中では届けない
    /// （切れ目ごとに渡しては戻さない）。
    pub(crate) steer_later: Option<Delivery>,
    /// 途中で届ける依頼が待っているか（動いている Runtime と分け合う）。
    pub(crate) steer_waiting: crate::steer::Waiting,
    /// メンションで始めた依頼で、まだ投稿していない場所（チャンネルの ID と、メンションした投稿の ID）。
    pub(crate) waiting_post: Option<(String, String)>,
    /// いまの依頼のモデルがツールを使えない（Gemini の画像のモデルなど）。
    /// 投稿のツールを使えないので、終わったら返事と作った画像をメンションした投稿のスレッドに出します。
    pub(crate) replies_as_post: bool,
    /// いまの依頼を始めた投稿（チャンネルの ID と投稿の ID）。投稿しても消さず、質問や確認の答えを返す場所に使います。
    pub(crate) origin_post: Option<(String, String)>,
    /// いまの依頼にまとめた、メンションの無い投稿の ID（`origin_post` と同じチャンネル。別のスレッドの物もある）。
    /// 1 件だけの依頼とメンションの依頼では空。
    pub(crate) origin_bundle: Vec<String>,
    /// カードで出た人の答え。`deliver_answers` が届けます。
    pub(crate) answered: Vec<Answered>,
    /// MCP の入力の頼みのカードを投稿したスレッド。
    pub(crate) elicitation_post: Option<CardPost>,
    /// 内蔵ブラウザで人に頼んでいる操作を投稿したスレッド（頼みの番号と）。
    pub(crate) browser_post: Option<(u64, CardPost)>,
    /// 人がアクティブでない間（取り込み中・離席）に動いた。アクティブに戻ったら報告させる。
    pub(crate) stepped_out: bool,
    /// 人がアクティブに戻った。手が空いたら、その間のことを報告させる。
    pub(crate) report_pending: bool,
    /// 進まないまま続けて利用枠の上限に当たった回数（戻る時刻が分からないときの待ち時間を延ばす）。保存しません。
    pub(crate) limit_retries: u32,
    /// 会話（`items`・`history`）を DB から読んであるか。`Held::Header` の間は、どちらも DB にだけあり、ここに足した
    /// 行は、読むとき（`Core::read_conversation`）に DB の行の後ろへつなぎます。
    pub(crate) held: store::Held,
    /// 見出しだけの間に最後に保存した（か、DB から読んだ）見出し。変わっていなければ書かない（`store_agent`）。
    pub(crate) saved_header: Option<StoredAgent>,
    /// 会話を読めなかったので、まだ当てていない出来事（届いた順）。読めたら `rx` より先に当てる。
    pub(crate) unapplied: VecDeque<UiEvent>,
    /// `unapplied` を当てる・受け箱の依頼を始めるのに会話を読めなかったときの、次に読み直す時刻と、読めなかった回数。
    pub(crate) read_retry: Option<(f64, u32)>,
    /// 確認・質問・入力の依頼のカードと、MCP の接続を待つ送信に付ける通し番号（最後に付けた番号）。画面が書きかけや回答を
    /// 別のカードに使わないために、番号で照合する。
    pub(crate) card_number: u64,
    /// MCP の接続を待っている、入力欄の文（つながったら `Core::resend_connected` が送り直す）。
    pub(crate) connect_wait: Option<Box<super::Written>>,
    /// 会話に見せる物が届くたびに進む番号。画面が前に見た番号と違えば、会話の一番下へ動かす。人が上を見ていれば動かさない。
    pub(crate) news: u64,
    /// 人がその場で送った・押したときに進む番号（入力欄・スマホ・`/名前`・圧縮など）。画面が前に見た番号と違えば、上を見て
    /// いても一番下へ動かす。
    pub(crate) latest: u64,
}

/// 人への右下の知らせ（メンション・確認待ち・リマインダー・予約の遅れ）。押すと、その場所へ移ります。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MentionNotice {
    /// この起動の中で重ならない番号。画面は、位置ではなくこの番号で指す。
    pub(crate) id: u64,
    pub(crate) kind: crate::notice::NotificationKind,
    pub(crate) channel: String,
    /// スレッドの返信なら、その根の投稿の ID。
    pub(crate) root: Option<String>,
    pub(crate) place: String,
    /// 書き手と、文の 1 行目。
    pub(crate) from: Member,
    pub(crate) text: String,
    /// リマインダーなら、その投稿の ID（押すとその投稿まで移る）。
    pub(crate) post: Option<String>,
    /// 確認待ちなら、待っている物。
    pub(crate) waits: Option<Waiting>,
    /// 届いた時刻（UNIX 秒）。
    pub(crate) at: u64,
}

/// 人に頼む投稿（`post_card`）が、何の回答を待つか。
pub(crate) enum Asked {
    /// 投稿に付けるカード。
    Card(Box<crate::card::Card>),
    /// 会話で待っている物（投稿にはカードを付けない）。
    Open(Waiting),
}

/// フォルダの名前。名前が無ければ（`/` など）、パスのまま。
pub(crate) fn folder_name(path: &std::path::Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

impl Agent {
    /// 履歴を入れ替え、回数を進めます（履歴を変えるのはここだけ）。
    pub(crate) fn set_history(&mut self, history: Vec<Message>) {
        self.history.set(history);
    }

    pub(crate) fn new(id: u64, name: String, workspace: Option<PathBuf>) -> Self {
        let (tx, rx) = crate::wake::core_channel();
        let now = store::now_secs();
        Self {
            id,
            key: store::new_id(),
            name,
            created_at: now,
            updated_at: now,
            archived: false,
            title: None,
            workspace,
            branch: None,
            work_folders: Vec::new(),
            desk: crate::master_ask::MasterDesk::default(),
            added_folders: Vec::new(),
            invoked_skill: None,
            invoked_prompt: None,
            mentioned_resources: Vec::new(),
            reading: None,
            reading_images: Vec::new(),
            reading_quotes: None,
            passing: false,
            answering_member: false,
            user_words: Default::default(),
            work: String::new(),
            starting: Default::default(),
            question_work: String::new(),
            permission_work: String::new(),
            stopped: None,
            #[cfg(test)]
            started_with: Default::default(),
            turn: TurnKind::Work,
            limit_resume: None,
            undelivered: Vec::new(),
            mcp_opened: None,
            mcp_connecting: false,
            went_offline: false,
            sent_skill: None,
            waiting_skill: None,
            requeued_skill: false,
            outside_files: Vec::new(),
            connection: None,
            builtins: crate::provider::Builtins::default(),
            context_size: None,
            effort: None,
            channel: String::new(),
            persona: None,
            persona_prompt: String::new(),
            icon: None,
            tx,
            rx,
            items: ChatItems::new(),
            item_times: Kept::default(),
            item_marks: Kept::default(),
            history: history::History::default(),
            context_tokens: None,
            context_window: None,
            cache_usage: None,
            busy: false,
            run_started: None,
            compacting: false,
            current_label: String::new(),
            permissions: PermissionEngine::shared(),
            mcp: Arc::default(),
            pending_permission: None,
            pending_question: None,
            pending_elicitation: None,
            early_judged: HashMap::new(),
            login_cards: Vec::new(),
            lsp_shown: false,
            lsp_unserved: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            secret_cards: Vec::new(),
            secret_dismissed: Vec::new(),
            mcp_waits: crate::mcp_tools::McpWaits::default(),
            browser_ask: None,
            lsp_recommendation: Default::default(),
            plugin_commands: Vec::new(),
            cancel: None,
            stopped_by_quit: false,
            run_id: String::new(),
            stop_pressed: false,
            follows_stop: false,
            queue_seq: 0,
            resume_offer: false,
            reset_offer: false,
            compact_retry: Default::default(),
            compact_failed: false,
            run_item: None,
            lowered_item: None,
            card_number: 0,
            connect_wait: None,
            // 作ったばかりの会話は、一番下から見せる。
            news: 1,
            latest: 0,
            unread: false,
            workflows: Kept::default(),
            workflows_loaded: HashSet::new(),
            workflows_seen: 0,
            provider_session: None,
            live: crate::provider::LiveSlot::default(),
            last_active: 0,
            inbox: VecDeque::new(),
            handing: None,
            unsure: Vec::new(),
            steer_place: None,
            steer_on: None,
            steer_later: None,
            steer_waiting: Default::default(),
            waiting_post: None,
            replies_as_post: false,
            origin_post: None,
            origin_bundle: Vec::new(),
            answered: Vec::new(),
            elicitation_post: None,
            browser_post: None,
            stepped_out: false,
            report_pending: false,
            limit_retries: 0,
            held: store::Held::Full,
            saved_header: None,
            unapplied: VecDeque::new(),
            read_retry: None,
        }
    }

    /// 作業フォルダのほかに使えるフォルダ（チャンネルの 2 つ目以降の作業フォルダと、追加フォルダ）。
    pub(crate) fn other_folders(&self) -> Vec<PathBuf> {
        crate::work_folder::reachable(&self.work_folders, &self.added_folders)
    }

    /// 保存していた会話から作り直します。アプリを途中で閉じた会話は、止まったものとして描きます。
    pub(crate) fn from_stored(id: u64, stored: StoredAgent, l: &L10n) -> Self {
        let mut agent = Self::new(id, stored.name, stored.workspace);
        agent.key = stored.id;
        agent.title = stored.title;
        agent.branch = stored.branch;
        agent.work_folders = stored.work_folders;
        agent.added_folders = stored.added_folders;
        agent.outside_files = stored.outside_files;
        agent.channel = stored.channel;
        agent.persona = stored.persona;
        agent.persona_prompt = stored.persona_prompt;
        agent.icon = stored.icon.as_deref().and_then(Avatar::from_id);
        agent.connection = stored
            .connection_id
            .filter(|id| !id.is_empty())
            .zip(stored.model.filter(|model| !model.trim().is_empty()));
        agent.builtins = crate::provider::Builtins::from_off(&stored.builtins_off);
        agent.context_size = stored.context_size;
        agent.effort = stored.effort;
        agent.created_at = stored.created_at;
        agent.updated_at = stored.updated_at;
        agent.archived = stored.archived;
        agent.provider_session = stored.provider_session;
        agent.inbox = stored.inbox.into();
        agent.unsure = stored.unsure;
        agent.held = stored.conversation;
        agent.resume_offer = stored.interrupted;
        if agent.held == store::Held::Header {
            agent.saved_header = Some(agent.to_saved());
        }
        if agent.held == store::Held::Full {
            let last = stored.entries.last().cloned();
            // 時刻は、DB から戻す側が入れる（`restore_agent`）。
            agent.adopt_conversation(crate::db::Conversation {
                entries: stored.entries,
                marks: stored.marks,
                times: Vec::new(),
                history: stored.history,
            });
            agent.note_interrupted(last.as_ref(), l);
        }
        agent
    }

    /// 受け箱で待つ人の依頼を止めているか（前の作業が失敗した・途中で止まった作業の「続ける」の帯に、まだ答えていない）。
    pub(crate) fn holds_typed(&self) -> bool {
        self.resume_offer || self.inbox.iter().any(|d| d.typed().is_some_and(|t| t.held))
    }

    pub(crate) fn mark_typed_held(&mut self, held: bool) {
        for delivery in &mut self.inbox {
            if let DeliveryReason::Typed(typed) = &mut delivery.reason {
                typed.held = held;
            }
        }
    }

    /// アプリを途中で閉じた会話に、止まったことの知らせを足します（`last` は保存した会話の最後の行）。見出しだけの
    /// 会話にも、読まずに足せます（保存すると、保存した行の後ろに足す）。
    pub(crate) fn note_interrupted(&mut self, last: Option<&Entry>, l: &L10n) {
        // 答えないまま閉じて開き直したときに、同じ知らせを重ねない。
        let shown = matches!(
            last,
            Some(Entry::Notice {
                kind: NoticeKind::Interrupted,
                ..
            })
        );
        if self.resume_offer && !shown {
            self.items.push(ChatItem::Notice {
                text: l.t("restored_interrupted"),
                kind: NoticeKind::Interrupted,
            });
        }
    }

    /// まだ時刻の無い会話の行に、今の時刻を付けます。会話を描く・保存する前と、エージェントが加わる前に呼びます。
    /// 行を外して足し直した所には前の時刻が残り、本当より古くなることはあっても、新しくはなりません（メンションの相手を
    /// 決められないときは、押せない側に倒れる）。
    pub(crate) fn stamp_items(&mut self) {
        if self.item_times.len() != self.items.len() {
            self.item_times.resize(self.items.len(), store::now_secs());
        }
    }

    /// DB から読んだ会話を持ちます（`times` は `entries` と同じ並びの、行を書いた時刻。分からなければ空）。見出しだけの間に
    /// 足して、まだ保存していない行は、読んだ行の後ろへつなぎます。
    pub(crate) fn adopt_conversation(&mut self, read: crate::db::Conversation) {
        let crate::db::Conversation {
            entries,
            mut marks,
            mut times,
            history,
        } = read;
        self.stamp_items();
        let added = std::mem::take(&mut *self.item_marks);
        marks.extend(
            added
                .into_iter()
                .map(|(at, mark)| (entries.len() + at, mark)),
        );
        self.item_marks = Kept::new(marks);
        times.resize(entries.len(), 0);
        times.append(&mut self.item_times);
        self.item_times = Kept::new(times);
        self.items.prepend(entries.into_iter().map(chat_item));
        let mut merged = history;
        merged.extend(self.history.take());
        self.set_history(merged);
        self.held = store::Held::Full;
        self.read_retry = None;
        // 読み込んだツールは、終わってから時間がたったものとして描く（完了の動きを出さない）。
        self.settle_running_tools(LOADED_AT);
    }

    /// 会話をメモリから外します（DB には保存してある前提）。
    pub(crate) fn release_conversation(&mut self) {
        self.items.clear();
        self.item_times = Kept::default();
        self.item_marks = Kept::default();
        self.set_history(Vec::new());
        self.held = store::Held::Header;
        self.saved_header = None;
    }

    /// 保存する形の全部（外の一覧も写す。試しと写真で、開き直したときの形を作る）。
    #[cfg(test)]
    pub(crate) fn to_stored(&self) -> StoredAgent {
        StoredAgent {
            outside_files: self.outside_files.clone(),
            ..self.to_saved()
        }
    }

    /// 接続かモデルが替わったので、前のモデルの大きさと前の接続のキャッシュの数を忘れます。次の依頼で決め直します。
    pub(in crate::core) fn forget_model_sizes(&mut self) {
        self.context_window = None;
        self.cache_usage = None;
    }

    /// `save_agent` で書く形（外の一覧は `Db::save_outside_files` が別に書き、`save_agent` は書かないので写さない）。
    pub(crate) fn to_saved(&self) -> StoredAgent {
        StoredAgent {
            id: self.key.clone(),
            name: self.name.clone(),
            channel: self.channel.clone(),
            title: self.title.clone(),
            workspace: self.workspace.clone(),
            branch: self.branch.clone(),
            work_folders: self.work_folders.clone(),
            added_folders: self.added_folders.clone(),
            outside_files: Vec::new(),
            persona: self.persona.clone(),
            persona_prompt: self.persona_prompt.clone(),
            icon: self.icon.as_ref().map(Avatar::id),
            created_at: self.created_at,
            updated_at: self.updated_at,
            archived: self.archived,
            interrupted: self.busy || self.stopped_by_quit || self.resume_offer,
            conversation: self.held,
            // 先に読んでいるスマホの依頼の間、下げている人の発言も保存する（途中で落ちても、人の発言を残す。終わりに
            // 置くのは、戻すときの位置と同じ）。
            entries: self
                .items
                .iter()
                .chain(self.lowered_item.as_ref().map(|(item, _)| item))
                .map(entry)
                .collect(),
            marks: {
                let mut marks = (*self.item_marks).clone();
                if let Some((_, Some(mark))) = &self.lowered_item {
                    marks.insert(self.items.len(), mark.clone());
                }
                marks
            },
            history: self.history.clone(),
            provider_session: self.provider_session.clone(),
            inbox: self.waiting_to_save(),
            unsure: self.unsure_to_save(),
            connection_id: self.connection.as_ref().map(|(id, _)| id.clone()),
            model: self.connection.as_ref().map(|(_, model)| model.clone()),
            builtins_off: self.builtins.off(),
            context_size: self.context_size,
            effort: self.effort.clone(),
        }
    }

    /// 会話のツールの行（呼び出しの ID で探す）。
    pub(crate) fn tool_row(&self, id: &str) -> Option<&ToolRow> {
        self.items
            .iter()
            .filter_map(|item| match item {
                ChatItem::Tools(rows) => Some(rows),
                _ => None,
            })
            .flatten()
            .find(|row| row.id == id)
    }

    /// 会話のツールの行（最後に呼んだ物から、呼び出しの ID で探す）を変えるために取り出します。`wanted` に当たらなければ、
    /// 何も変えません。
    fn tool_row_mut(
        &mut self,
        id: &str,
        wanted: impl FnOnce(&ToolRow) -> bool,
    ) -> Option<&mut ToolRow> {
        let at = self.items.rposition(
            |item| matches!(item, ChatItem::Tools(rows) if rows.iter().any(|row| row.id == id)),
        )?;
        let ChatItem::Tools(rows) = &self.items[at] else {
            return None;
        };
        let place = rows.iter().rposition(|row| row.id == id)?;
        if !wanted(&rows[place]) {
            return None;
        }
        match &mut self.items[at] {
            ChatItem::Tools(rows) => rows.get_mut(place),
            _ => None,
        }
    }

    /// 動いたまま残ったツールの行を、止まったものとして描き直します。
    pub(crate) fn settle_running_tools(&mut self, now: f64) {
        let running = |row: &ToolRow| row.state == ToolState::Running;
        for at in 0..self.items.len() {
            // 動いているツールの無い行は、複製しないよう取り出さない。
            if !matches!(&self.items[at], ChatItem::Tools(rows) if rows.iter().any(running)) {
                continue;
            }
            if let ChatItem::Tools(rows) = &mut self.items[at] {
                for row in rows.iter_mut().filter(|row| running(row)) {
                    row.state = ToolState::Failed;
                    row.finished_at = Some(now);
                }
            }
        }
    }

    pub(crate) fn finish_run(&mut self, now: f64) {
        self.busy = false;
        self.last_active = store::now_secs();
        self.cancel = None;
        self.run_started = None;
        self.compacting = false;
        // 先に読んでいたスマホの依頼の途中で終わった。下げていた今の依頼の発言を戻す（落とさない）。
        self.raise_run_item();
        self.run_item = None;
        // 質問と確認のカードは残す（エージェントは答えを待たずに終わり、答えはあとで届ける）。
        self.pending_elicitation = None;
        // 行が来ないまま終わった判定役の理由は捨てる。
        self.early_judged.clear();
        self.settle_running_tools(now);
    }

    /// 人の依頼より先に CLI が始めていたスマホ・claude.ai からの依頼を、この依頼の中で先に読み始めた。今の依頼の発言を
    /// いったん下げ、来た依頼を先に出す（補足の行は「来ました」だけ。依頼の文は人の発言の吹き出しに 1 回だけ出す。
    /// 文が届いていなければ、文言の鍵の印だけ）。
    pub(crate) fn lower_run_item(&mut self, prompt: String) {
        if self.lowered_item.is_none()
            && let Some(at) = self.run_item.filter(|at| *at < self.items.len())
        {
            self.lowered_item = Some(self.remove_item(at));
            self.run_item = None;
        }
        if prompt.trim().is_empty() {
            self.items.push(remote_note("remote_request_unknown"));
        } else {
            self.items.push(remote_note("remote_prompt"));
            self.items.push(ChatItem::User(prompt));
        }
        self.news += 1;
    }

    /// 下げていた今の依頼の発言を、会話の終わりに戻します（先に読んだスマホの依頼の答えのあと）。
    pub(crate) fn raise_run_item(&mut self) {
        if let Some((item, mark)) = self.lowered_item.take() {
            let at = self.items.len();
            self.items.push(item);
            if let Some(mark) = mark {
                self.item_marks.insert(at, mark);
            }
            self.run_item = Some(at);
            self.news += 1;
        }
    }

    pub(crate) fn answer_permission(&mut self, card: u64, answer: PermissionAnswer) {
        // 止めている間は答えを受けない（許すと、止めている途中のツールが動き出す）。カードのボタンも押せなくしてある。
        if self.stopping() {
            return;
        }
        // 押すまでの間に次の確認へ替わっていれば、前のカードへの答えなので捨てる。
        if let Some(pending) = self.pending_permission.take_if(|held| held.number == card) {
            self.answered.push(Answered::Permission(pending, answer));
        }
    }

    /// 質問のカードの答えを受けます。
    pub(crate) fn answer_question(&mut self, card: u64, answers: Vec<question::Answer>) {
        // 止めている間は答えを受けない（`answer_permission` と同じ）。
        if self.stopping() {
            return;
        }
        if let Some(pending) = self.pending_question.take_if(|held| held.number == card) {
            self.answered.push(Answered::Question {
                origin: pending.origin.clone(),
                card: pending.card.clone(),
                answers,
            });
        }
    }

    /// 質問を、答えずに取り下げます（エージェントには何も届けない）。
    pub(crate) fn dismiss_question(&mut self, card: u64, l: &L10n) {
        // 止めている間と、前のカードへの操作は受けない（`answer_permission` と同じ）。
        if self.stopping() {
            return;
        }
        if self
            .pending_question
            .take_if(|held| held.number == card)
            .is_some()
        {
            self.items.push(ChatItem::Notice {
                text: l.t("question_dismissed"),
                kind: NoticeKind::QuestionDismissed,
            });
        }
    }

    /// エージェントからの確認をカードに出し、出したらすぐ返事をします（人の答えは待たない）。
    /// 同じ確認がもう出ていれば `Pending`、ほかの確認が出ていれば `Busy` を返し、新しくは出しません。
    /// 新しく出したら真。
    pub(crate) fn offer_permission(&mut self, request: PermissionRequest, l: &L10n) -> bool {
        // 判定（`route`）は、ここでは使わない。マスターが人に回した理由は、説明に 1 行添える。
        let PermissionRequest {
            agent,
            description,
            detail,
            answer,
            route: _,
            master_note,
            // 会話のカードをマスターに聞くのは `Core` が決める。
            late,
            skill_call,
        } = request;
        let to_master = late.is_some();
        let description = card_description(description, master_note.as_ref(), to_master, l);
        if let Some(pending) = &self.pending_permission {
            // 同じカード（中身も、出した呼び出しも同じ）なら待つ。中身が同じでも出した呼び出しが違えば、答えを入れる先が
            // 違うので別のカード（ほかのカードの答えを待つ）。
            let reply = if pending.detail == detail && pending.skill_call == skill_call {
                PermissionAnswer::Pending
            } else {
                PermissionAnswer::Busy
            };
            let _ = answer.send(reply);
            return false;
        }
        self.permission_work.clone_from(&self.work);
        self.pending_permission = Some(Arc::new(PendingPermission {
            number: self.next_card(),
            agent,
            description,
            detail,
            origin: self.origin_post.clone(),
            card: None,
            skill_call,
            to_master,
        }));
        self.news += 1;
        let _ = answer.send(PermissionAnswer::Pending);
        true
    }

    /// MCP サーバーの質問に答えます。もう待っていない（別のカードに替わった・止めている）なら `None`。
    pub(crate) fn answer_elicitation(
        &mut self,
        card: u64,
        reply: elicitation::Reply,
    ) -> Option<elicitation::Mode> {
        if self.stopping() {
            return None;
        }
        let pending = self
            .pending_elicitation
            .take_if(|held| held.number == card)?;
        let mode = pending.request.mode.clone();
        let _ = pending.request.answer.send(reply);
        Some(mode)
    }

    /// 次のカード（か、接続を待つ送信）の番号。
    pub(crate) fn next_card(&mut self) -> u64 {
        self.card_number += 1;
        self.card_number
    }

    /// 出しているカードに答えます（番号の照合を見ないテスト用）。
    #[cfg(test)]
    pub(crate) fn answer_shown_permission(&mut self, answer: PermissionAnswer) {
        if let Some(card) = self.pending_permission.as_ref().map(|held| held.number) {
            self.answer_permission(card, answer);
        }
    }

    #[cfg(test)]
    pub(crate) fn answer_shown_question(&mut self, answers: Vec<question::Answer>) {
        if let Some(card) = self.pending_question.as_ref().map(|held| held.number) {
            self.answer_question(card, answers);
        }
    }

    /// エージェントからの質問をカードに出し、出したらすぐ返事をします。新しく出したら真。
    pub(crate) fn offer_question(&mut self, request: question::QuestionRequest, l: &L10n) -> bool {
        let question::QuestionRequest {
            agent,
            questions,
            master_note,
            answer,
        } = request;
        if self.pending_question.is_some() {
            let _ = answer.send(question::Reply::Busy);
            return false;
        }
        self.question_work.clone_from(&self.work);
        self.pending_question = Some(Arc::new(PendingQuestion {
            note: master_note.as_ref().map(|note| master_note_text(note, l)),
            number: self.next_card(),
            request: question::Asked { agent, questions },
            origin: self.origin_post.clone(),
            card: None,
        }));
        self.news += 1;
        let _ = answer.send(question::Reply::Pending);
        true
    }

    /// Runtime の出来事を 1 つ反映します。ワークスペースのファイルが変わったかもしれないときは `true`。
    pub(crate) fn apply(&mut self, event: UiEvent, now: f64, l: &L10n) -> bool {
        let mut files_changed = false;
        match event {
            // `/名前` で呼んだスキルの確認を待つ。送った依頼を持っておき、答えが届いたら始め直す（`deliver_answers`）。
            // 区切りの合図がもう出ていて、Runtime が始めなかった `/名前` の依頼を、同じ依頼のまま受け箱の先頭に積み直す
            // （起動し直したあとに始める。打った文はもう会話に出してあるので、知らせの行だけを足す）。
            UiEvent::SkillRequeue {
                invoked,
                prompt,
                resources,
            } => {
                // 引用のある依頼は、中身を入れた文ではなく、送ったときの ID だけの形で積む。
                let sent = self
                    .sent_skill
                    .take()
                    .filter(|sent| sent.invoked == invoked);
                let parts = sent
                    .as_ref()
                    .map_or(UserText::Unknown, |sent| sent.parts.clone());
                let (prompt, quotes) = sent
                    .filter(|sent| !sent.quotes.is_empty())
                    .map_or((prompt, Vec::new()), |sent| (sent.prompt, sent.quotes));
                self.requeued_skill = true;
                let typed = match invoked.args.as_deref().map(str::trim) {
                    Some(args) if !args.is_empty() => format!("/{} {args}", invoked.name),
                    _ => format!("/{}", invoked.name),
                };
                self.inbox.push_front(Delivery {
                    parts,
                    header: l.t("skill_requeued").replace("{name}", &invoked.name),
                    text: typed,
                    prompt,
                    channel: String::new(),
                    post: String::new(),
                    images: Vec::new(),
                    after_update: false,
                    grant: None,
                    skill: Some(invoked),
                    typed_shown: true,
                    mcp_prompt: None,
                    // 人が `@` で添えた resources も持たせ、始め直すときに渡す。
                    mcp_resources: resources,
                    read_posts: Vec::new(),
                    quotes,
                    reason: DeliveryReason::Mention,
                });
            }
            UiEvent::SkillWaiting(invoked, wait, detail) => {
                let behind = wait == runtime::Waiting::OtherCard;
                if let Some(sent) = self
                    .sent_skill
                    .take()
                    .filter(|sent| sent.invoked == invoked)
                {
                    self.waiting_skill = Some(WaitingSkill {
                        behind,
                        awaiting: Some(detail),
                        ..sent
                    });
                }
                let key = if behind {
                    "skill_waiting_behind"
                } else {
                    "skill_waiting"
                };
                self.items.push(ChatItem::Notice {
                    text: l.t(key).replace("{name}", &invoked.name),
                    kind: NoticeKind::Info,
                });
                self.news += 1;
            }
            UiEvent::Delta(delta) => {
                match self.items.last() {
                    Some(ChatItem::Assistant { .. }) => {
                        // 空の続きでは、行を複製しないよう取り出さない。
                        if !delta.is_empty()
                            && let Some(ChatItem::Assistant { text, .. }) = self.items.last_mut()
                        {
                            text.push_str(&delta);
                        }
                    }
                    // 考えや補足の行のあとの、行を空けるだけの続きでは、新しい応答を始めない。
                    Some(ChatItem::Thinking(_) | ChatItem::Aside(_)) if delta.trim().is_empty() => {
                    }
                    _ => self.items.push(ChatItem::Assistant {
                        label: self.current_label.clone(),
                        text: delta,
                    }),
                }
                self.news += 1;
            }
            UiEvent::Thinking(delta) => {
                if let Some(ChatItem::Thinking(_)) = self.items.last() {
                    if !delta.is_empty()
                        && let Some(ChatItem::Thinking(text)) = self.items.last_mut()
                    {
                        text.push_str(&delta);
                    }
                } else {
                    self.items.push(ChatItem::Thinking(delta));
                }
                self.news += 1;
            }
            UiEvent::Aside(aside) => {
                // サーバーの起動の終わりは、待っていた行を置き換える（「起動しています」を残さない）。
                let waiting = (aside.kind == crate::aside::AsideKind::Server)
                    .then(|| {
                        self.items.rposition(|item| {
                            matches!(item, ChatItem::Aside(row)
                                if row.key == Some(crate::aside::SERVER_STARTING))
                        })
                    })
                    .flatten();
                match waiting {
                    Some(at) => self.items[at] = ChatItem::Aside(aside),
                    None => self.items.push(ChatItem::Aside(aside)),
                }
                self.news += 1;
            }
            UiEvent::SentFiles(sent) => {
                self.items.push(ChatItem::SentFiles(sent));
                self.news += 1;
            }
            // ファイルを渡すツールは、ツールのまとまりに行を作らず、カード（`UiEvent::SentFiles`）だけで出す
            // （tanacode も SendUserFile をツールのまとまりに畳まない）。終わりの知らせは行が無いので読み飛ばされる。
            UiEvent::ToolStarted { name, .. } if name == tools::SEND_FILE => {}
            UiEvent::ToolStarted {
                id,
                name,
                kind,
                summary,
                file,
                arguments,
            } => {
                // 行より先に届いていた判定役の理由があれば添える。
                let judged = self.early_judged.remove(&id).unwrap_or_default();
                let row = ToolRow {
                    id,
                    name,
                    kind,
                    summary,
                    state: ToolState::Running,
                    output: Arc::from(""),
                    patch: None,
                    file,
                    arguments: Arc::new(arguments),
                    started_at: Some(now),
                    finished_at: None,
                    judged,
                };
                // 起きた順を守る。考えや補足の行が間に入ったら、操作のまとまりを分ける。
                if let Some(ChatItem::Tools(_)) = self.items.last()
                    && let Some(ChatItem::Tools(rows)) = self.items.last_mut()
                {
                    rows.push(row);
                } else {
                    self.items.push(ChatItem::Tools(vec![row]));
                }
                self.news += 1;
            }
            UiEvent::ToolProgress { id, text } => {
                // 終わったあとに遅れて届いた進み具合で、結果を上書きしない。前と同じ進み具合では何も変えない。
                let news = |row: &ToolRow| row.state == ToolState::Running && *row.output != *text;
                if let Some(row) = self.tool_row_mut(&id, news) {
                    row.output = text.into();
                }
            }
            UiEvent::ToolJudged { id, judged } => {
                match self.tool_row_mut(&id, |_| true) {
                    Some(row) => row.judged.push(judged),
                    // まだ行が無い（Claude Code の接続では確認が行より先に来る）。行を作るときに添える。
                    None => {
                        self.early_judged.entry(id).or_default().push(judged);
                    }
                }
            }
            UiEvent::ToolFinished {
                id,
                output,
                is_error,
                patch,
            } => {
                if let Some(row) = self.tool_row_mut(&id, |_| true) {
                    row.state = if is_error {
                        ToolState::Failed
                    } else {
                        ToolState::Done
                    };
                    row.output = output.into();
                    row.patch = patch.map(std::sync::Arc::new);
                    row.finished_at = Some(now);
                    files_changed = matches!(
                        row.kind,
                        ToolKind::Edit | ToolKind::Execute | ToolKind::Delegate
                    );
                }
            }
            UiEvent::ChildStart(label) | UiEvent::Continue(label) => {
                self.current_label = label;
            }
            // 設定（Claude の設定フォルダ）と保存が必要なので、`Core::note_outside_file` で受ける。
            UiEvent::OutsideFile { .. } => {}
            // マーケットプレイスと PATH を見るので、画面の側（`TanacodeApp::consider_lsp_recommendation`）で受ける。
            UiEvent::UnservedFile { .. } => {}
            UiEvent::Workflow {
                tool_id,
                name,
                status,
                progress,
            } => {
                self.workflows_loaded.insert(tool_id.clone());
                self.workflows.insert(
                    tool_id,
                    Arc::new(WorkflowView {
                        name,
                        status: status.to_owned(),
                        progress,
                    }),
                );
            }
            // 投稿の依頼は画面（`TanacodeApp`）が先に受けるので、ここには届かない。
            UiEvent::Post(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("投稿できませんでした。"));
            }
            UiEvent::React(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("スタンプを付けられませんでした。"));
            }
            UiEvent::PostsRead(_) | UiEvent::Undelivered(..) | UiEvent::Steer(_) => {}
            UiEvent::Change(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("投稿を変更できませんでした。"));
            }
            UiEvent::NameThread(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("スレッドの名前を変更できませんでした。"));
            }
            UiEvent::Read(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("投稿を読み込めませんでした。"));
            }
            UiEvent::Manage(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("エージェントを変更できませんでした。"));
            }
            // アプリの中ではチャンネルのマスターに届ける（`App` が先に受ける）。ここに来たら届け先が無い。
            UiEvent::AskMaster(request) => {
                let _ = request
                    .answer
                    .send(Err(crate::master_ask::Unavailable::NoMaster));
            }
            UiEvent::Configure(request) => {
                let _ = request
                    .answer
                    .send(ToolResult::error("設定を読み込めませんでした。"));
            }
            UiEvent::Permission(request) => {
                self.offer_permission(request, l);
            }
            UiEvent::Question(request) => {
                self.offer_question(request, l);
            }
            UiEvent::Elicitation(request) => {
                self.pending_elicitation = Some(PendingElicitation {
                    number: self.next_card(),
                    request: request.into(),
                });
                self.news += 1;
            }
            UiEvent::McpLogin(server) => {
                self.mcp_waits
                    .wait(&server, crate::mcp_tools::WaitKind::Login);
                if !self.login_cards.contains(&server) {
                    self.login_cards.push(server);
                }
                self.news += 1;
            }
            UiEvent::McpSecret { server, names } => {
                self.mcp_waits
                    .wait(&server, crate::mcp_tools::WaitKind::Secret);
                let dismissed = self
                    .secret_dismissed
                    .iter()
                    .any(|(done, done_names)| done == &server && done_names == &names);
                let held = self
                    .secret_cards
                    .iter()
                    .position(|card| card.server == server);
                match held {
                    // 同じサーバーのカードは 1 つにまとめる（必要なキーが変わったら、番号を替えて入れ直してもらう）。
                    Some(at) if self.secret_cards[at].names != names => {
                        self.secret_cards[at].number = self.next_card();
                        self.secret_cards[at].names = names;
                    }
                    Some(_) => {}
                    None if dismissed => {}
                    None => {
                        let number = self.next_card();
                        self.secret_cards.push(SecretCard {
                            number,
                            server,
                            names,
                        });
                        self.news += 1;
                    }
                }
            }
            UiEvent::History(history) => self.set_history(history),
            UiEvent::Context(tokens) => self.context_tokens = Some(tokens),
            UiEvent::Cache(cache) => self.cache_usage = Some(cache),
            UiEvent::Window(window) => self.context_window = Some(window),
            UiEvent::Compact(event) => {
                self.compacting = matches!(event, compact::Event::Started(_));
                if matches!(event, compact::Event::Resumed { .. }) {
                    self.steer_later = None;
                }
                let (text, kind) = match event {
                    compact::Event::Started(compact::Trigger::Manual) => {
                        (l.t("compact_started"), NoticeKind::Compacted)
                    }
                    compact::Event::Started(compact::Trigger::Auto { percent, .. }) => (
                        l.t("compact_started_auto")
                            .replace("{n}", &percent.to_string()),
                        NoticeKind::Compacted,
                    ),
                    compact::Event::NotUsed => (l.t("compact_not_used"), NoticeKind::Error),
                    compact::Event::Failed { error, offer } => {
                        self.reset_offer = offer;
                        self.compact_failed = self.turn == TurnKind::Compact;
                        (
                            l.t("compact_failed").replace("{error}", &error),
                            NoticeKind::Error,
                        )
                    }
                    compact::Event::Resumed {
                        before,
                        after,
                        skipped,
                        overflow,
                    } => {
                        let mut text = l
                            .t(if overflow {
                                "compact_resumed_overflow"
                            } else {
                                "compact_resumed"
                            })
                            .replace("{before}", &short_tokens(before))
                            .replace("{after}", &short_tokens(after));
                        if skipped {
                            text.push(' ');
                            text.push_str(&l.t("compact_skipped"));
                        }
                        (text, NoticeKind::Compacted)
                    }
                };
                self.items.push(ChatItem::Notice { text, kind });
                self.news += 1;
            }
            UiEvent::ProviderSession(agent) => self.provider_session = agent,
            // 会話 ID の控えは、データベースを持つ `TanacodeApp` が受け取る（`record_provider_conversation`）。
            UiEvent::ProviderConversation { .. } => {}
            UiEvent::Finished => {
                self.finish_run(now);
                self.desk.turn_ended();
            }
            UiEvent::Cancelled => {
                self.finish_run(now);
                // マスターの作業を中止したら、答えを待っているメンバーの確認を人に出す。
                self.desk
                    .fail_all(crate::master_ask::Fallback::MasterCancelled);
                self.items.push(ChatItem::Notice {
                    text: l.t("cancelled"),
                    kind: NoticeKind::Cancelled,
                });
                self.news += 1;
            }
            // アップデートの前に区切りで止まった。続きの予約はアプリが入れる（`update_wait`）。
            UiEvent::Paused => {
                self.finish_run(now);
                self.desk
                    .fail_all(crate::master_ask::Fallback::MasterCancelled);
                self.items.push(ChatItem::Notice {
                    text: l.t("paused_for_update"),
                    kind: NoticeKind::UpdatePaused,
                });
                self.news += 1;
            }
            // 利用枠の上限はアプリの側で受けて、再開の予約を入れる（`usage_limit_hit`）。
            // 届いた物の反映（`Core::step`）が先に受けて知らせるので、ここには来ない。
            UiEvent::UsageLimit(_)
            | UiEvent::WarmUpFailed(_)
            | UiEvent::McpConnected
            | UiEvent::McpResourcesUnread(_)
            | UiEvent::McpResourcesDenied(_)
            | UiEvent::RemoteSession(_)
            | UiEvent::RemoteEnded(_)
            | UiEvent::RemoteRequest
            | UiEvent::RemoteTurnEnded => {}
            UiEvent::RemoteSection(prompt) => self.lower_run_item(prompt),
            UiEvent::RemoteSectionEnded => self.raise_run_item(),
            UiEvent::Failed(message) => {
                self.finish_run(now);
                // マスターの作業がエラーで終わったら、答えを待っているメンバーの確認を人に出す。
                self.desk.fail_all(crate::master_ask::Fallback::ToolError);
                self.items.push(ChatItem::Notice {
                    text: format!("{}: {message}", l.t("runtime_error")),
                    kind: NoticeKind::Error,
                });
                self.news += 1;
            }
            // モデルの一覧と CLI の状態は、アプリ全体の出来事として別に受けます。
            UiEvent::Models(..)
            | UiEvent::ModelsFailed(..)
            | UiEvent::ModelsAsleep(..)
            | UiEvent::CliStatus(..)
            | UiEvent::ClaudeVersion(..)
            | UiEvent::OpenUrl(..) => {}
        }
        files_changed
    }
}

/// エージェントの履歴（モデルに渡す物）を、入れ替えた回数と組で持つ所。中身を変えるのは [`History::set`] だけにして、
/// 履歴から作って覚えた物（エクスプローラーの読んだ・直した印）が古いまま残らないようにします。別のモジュールに
/// 置くのは、`app` の中からも中身（`messages`・`rev`）を直に書けなくするためです。
pub(crate) mod history {
    use crate::runtime::Message;

    #[derive(Default)]
    pub(crate) struct History {
        messages: Vec<Message>,
        /// 入れ替えた回数。履歴から作って覚えた物の鍵にします。
        rev: u64,
    }

    impl History {
        /// 履歴を入れ替え、回数を進めます。
        pub(crate) fn set(&mut self, messages: Vec<Message>) {
            self.messages = messages;
            self.rev += 1;
        }

        /// 中身を取り出して空にし、回数を進めます（取り出した物は `set` で入れ直す）。
        pub(crate) fn take(&mut self) -> Vec<Message> {
            self.rev += 1;
            std::mem::take(&mut self.messages)
        }

        /// 今の回数。
        pub(crate) fn rev(&self) -> u64 {
            self.rev
        }
    }

    /// 読むときは `Vec<Message>` として読めます（書く口は出さない）。
    impl std::ops::Deref for History {
        type Target = Vec<Message>;

        fn deref(&self) -> &Vec<Message> {
            &self.messages
        }
    }
}

/// アーカイブしたエージェントの名前と、属するチャンネルの ID。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ArchivedAgent {
    pub(crate) name: String,
    pub(crate) channel: String,
    /// アイコン（`Avatar::id` の形）。画面に読み込んでいない書き手の顔を出すのに使う。
    pub(crate) icon: Option<String>,
    /// 古いアーカイブとして消した（名簿の名前と顔だけが残る）。戻せず、名前も取っておかない。
    pub(crate) departed: bool,
    /// いなくなった時刻（アーカイブした・消した）。このあとに書かれた `@名前` は、このエージェントのことではない。
    pub(crate) left_at: u64,
    /// 作業フォルダと、追加したフォルダ（過去の投稿のファイルのパスを探す。消したエージェントは空）。
    pub(crate) folders: (Option<PathBuf>, Vec<PathBuf>),
}

/// OS の通知を押したときに移る先。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NoticeTarget {
    /// チャンネルの ID と、スレッドの根の ID。
    Place(String, Option<String>),
    /// 遠隔操作の設定（接続のタブ）。
    Remote,
}

/// マスターか判定役が人に回した（か、答えを使えなかった）ことを、画面の言語の 1 行にします。
pub(crate) fn master_note_text(note: &crate::master_ask::MasterNote, l: &L10n) -> String {
    use crate::judge::{JudgeFailure, JudgeNote};
    use crate::master_ask::{Fallback, MasterNote};
    match note {
        MasterNote::Judge(JudgeNote::Unreachable { error }) => {
            l.t("judge_note_connection").replace("{error}", error)
        }
        MasterNote::Judge(JudgeNote::Failed(failure)) => l
            .t(match failure {
                JudgeFailure::TimedOut => "judge_note_timed_out",
                JudgeFailure::Malformed => "judge_note_malformed",
                JudgeFailure::NoModel => "judge_note_no_model",
            })
            // 待つ長さの正本は `judge::JUDGE_TIMEOUT`。
            .replace(
                "{minutes}",
                &(crate::judge::JUDGE_TIMEOUT.as_secs() / 60).to_string(),
            ),
        MasterNote::Irreversible(kind) => l
            .t("irreversible_note")
            .replace("{kind}", &l.t(kind.label_key())),
        MasterNote::TooLong => l.t("judge_note_too_long"),
        MasterNote::AskedHuman { reason } => {
            l.t("master_note_asked_human").replace("{reason}", reason)
        }
        MasterNote::Fallback(fallback) => l
            .t(match fallback {
                Fallback::Malformed => "master_note_malformed",
                Fallback::TimedOut => "master_note_timed_out",
                Fallback::NoMaster => "master_note_no_master",
                Fallback::MasterStopped => "master_note_stopped",
                Fallback::MasterBusy => "master_note_busy",
                Fallback::ToolError => "master_note_error",
                Fallback::MasterCancelled => "master_note_cancelled",
                Fallback::MasterArchived => "master_note_archived",
                Fallback::OwnRequest => "master_note_own",
                Fallback::MasterReplaced => "master_note_replaced",
                Fallback::Unanswered => "master_note_unanswered",
            })
            // 待つ長さの正本は `master_ask::ASK_TIMEOUT`。
            .replace(
                "{minutes}",
                &(crate::master_ask::ASK_TIMEOUT.as_secs() / 60).to_string(),
            ),
    }
}

/// 確認のカードの説明。先頭に、だれが答えるかの 1 行を添えます。チャンネルマスターが答える確認（`to_master`）なら
/// そのこと、人が答えるなら人に聞くわけ `note`。
pub(crate) fn card_description(
    description: Option<String>,
    note: Option<&crate::master_ask::MasterNote>,
    to_master: bool,
    l: &L10n,
) -> Option<String> {
    let line = if to_master {
        Some(l.t("card_to_master"))
    } else {
        note.map(|note| master_note_text(note, l))
    };
    let lines: Vec<String> = line.into_iter().chain(description).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// トークンの数を短く（`68k`、`1.2M`）。
pub(crate) fn short_tokens(tokens: usize) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

/// 人の依頼が受け箱から無くなったわけ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueueEnd {
    /// 始まった。
    Started,
    /// Mac の入力欄に戻した。
    Cancelled,
    /// 取り消したスマホ（頼みの印）が受け取った。
    Taken(String),
}

impl Agent {
    /// MCP のサーバーを全部止めます（アーカイブ・オフラインのとき。CLI と同じ扱い）。開いたときのつなぎの印も戻し、
    /// オンラインに戻ったときに、画面に出していればまたつなぐ（`Core::connect_mcp_on_open`）。
    pub(crate) fn stop_mcp(&mut self) {
        self.mcp.stop_all();
        self.mcp_opened = None;
        self.went_offline = true;
        // つないでいる途中の物も止めたので、つながるのを待っていた `/mcp__…` も送り直さない（入力欄には残る）。
        self.mcp_connecting = false;
        self.connect_wait = None;
    }

    /// 人が止めて、止まるのを待っているか（止めたあと、まだ終わりの知らせが来ていない）。
    pub(crate) fn stopping(&self) -> bool {
        self.busy
            && self
                .cancel
                .as_ref()
                .is_some_and(runtime::CancelHandle::is_cancelled)
    }

    // 人を待つものは 3 つ: 許可のカード（`pending_permission`）・質問（エージェントか MCP サーバーから。
    // `waits_for_question`）・ブラウザでの操作の頼み（`browser_ask`）。それぞれを見るのは下の関数の中で 1 回だけです。

    /// 終わったことを会話の未読で知らせるターンか（1 対 1 で頼まれた作業。チャンネルで始まった作業と、確認への
    /// 答え・圧縮は違う）。
    pub(crate) fn ends_for_user(&self) -> bool {
        self.turn == TurnKind::Work && self.origin_post.is_none()
    }

    /// 人を待っているもの（許可・質問・ブラウザの頼み）があるか。見出しの「確認待ち」・知らせなどに使います。
    pub(crate) fn waits_for_human(&self) -> bool {
        self.waits_for_reply() || self.browser_ask.is_some()
    }

    /// 許可か質問の答えを待っている（ブラウザでの操作待ちは除く。一覧の印では分けるため）。
    pub(crate) fn waits_for_reply(&self) -> bool {
        self.waits_for_permission() || self.waits_for_question()
    }

    /// 人の答えを待っている許可のカードがあるか（チャンネルマスターが答える確認は除く）。
    pub(crate) fn waits_for_permission(&self) -> bool {
        (self.pending_permission.as_ref()).is_some_and(|pending| !pending.to_master)
    }

    /// 人の答えを待っている質問か、ブラウザでの操作の頼みがあるか（許可のカードは除く）。
    pub(crate) fn waits_for_answer(&self) -> bool {
        self.waits_for_question() || self.browser_ask.is_some()
    }

    /// 人の答えを待っている質問（エージェントか MCP サーバーから）があるか。
    /// 人の答えを待っている物が、MCP のログインのカードだけか（質問・MCP の質問・許可は待っていない）。
    pub(crate) fn waits_only_for_login(&self) -> bool {
        !self.login_cards.is_empty()
            && self.secret_cards.is_empty()
            && self.pending_question.is_none()
            && self.pending_elicitation.is_none()
            && !self.waits_for_permission()
    }

    /// 人の答えを待っている物が、MCP のキーのカードだけか（ログイン・質問・許可は待っていない）。
    pub(crate) fn waits_only_for_secret(&self) -> bool {
        !self.secret_cards.is_empty()
            && self.login_cards.is_empty()
            && self.pending_question.is_none()
            && self.pending_elicitation.is_none()
            && !self.waits_for_permission()
    }

    pub(crate) fn waits_for_question(&self) -> bool {
        self.pending_question.is_some()
            || self.pending_elicitation.is_some()
            || !self.login_cards.is_empty()
            || !self.secret_cards.is_empty()
    }

    /// 渡している途中の依頼は、アプリが落ちても接続の側（CLI）に残っているかもしれないか。
    pub(crate) fn handed_to_cli(&self) -> bool {
        self.steer_on
            .as_ref()
            .is_some_and(|(_, kind, _)| crate::provider::runs_own_loop(*kind))
    }

    /// 順番待ちとして保存する依頼。
    pub(crate) fn waiting_to_save(&self) -> Vec<Delivery> {
        if self.handed_to_cli() {
            self.inbox.iter().cloned().collect()
        } else {
            self.waiting().cloned().collect()
        }
    }

    /// 届いたか分からない物として保存する依頼。CLI に渡している途中の物も、そのまま落ちたら届いたか分からない。
    pub(crate) fn unsure_to_save(&self) -> Vec<Delivery> {
        let handing = self.handing.iter().filter(|_| self.handed_to_cli());
        self.unsure
            .iter()
            .chain(handing.map(|handing| &handing.delivery))
            .cloned()
            .collect()
    }

    /// 順番待ちの一覧に出す依頼と、届いたか分からない物か。
    pub(crate) fn queue_rows(&self) -> impl Iterator<Item = (&Delivery, bool)> {
        self.unsure
            .iter()
            .map(|delivery| (delivery, true))
            .chain(self.waiting().map(|delivery| (delivery, false)))
    }

    /// 届いたか分からない依頼 `id` を、順番待ちの先頭に入れます。無ければ何もしません。
    pub(crate) fn requeue_unsure(&mut self, id: &str) -> bool {
        let found = self
            .unsure
            .iter()
            .position(|delivery| delivery.typed().is_some_and(|typed| typed.id == id));
        let Some(position) = found else {
            return false;
        };
        let delivery = self.unsure.remove(position);
        self.inbox.push_front(delivery);
        true
    }

    /// 順番を待っている依頼。渡している途中の物も、届くまではここに入ります。
    pub(crate) fn waiting(&self) -> impl Iterator<Item = &Delivery> {
        self.handing
            .iter()
            .map(|handing| &handing.delivery)
            .chain(&self.inbox)
    }

    /// 渡している途中の、人が 1 対 1 で送った依頼か。
    pub(crate) fn hands_over(&self, id: &str) -> bool {
        self.handing
            .as_ref()
            .and_then(|handing| handing.delivery.typed())
            .is_some_and(|typed| typed.id == id)
    }

    /// 渡している途中の依頼を、順番待ちの元の位置に戻します。
    pub(crate) fn take_back_handing(&mut self) {
        if let Some(crate::steer::Handing { delivery, position }) = self.handing.take() {
            let position = position.min(self.inbox.len());
            self.inbox.insert(position, delivery);
        }
    }

    /// このエージェントとの会話。
    pub(crate) fn chat_place(&self) -> crate::work_words::Place {
        crate::work_words::Place::Conversation(self.key.clone())
    }

    /// 行の ID。無ければ、ここで振ります（スマホに渡した候補があれば、それを使う）。
    pub(crate) fn item_id(&mut self, at: usize) -> String {
        // もう ID があれば、画面に渡した印と分かれないよう、書き換えない。
        if let Some(mark) = self.item_marks.get(&at)
            && let (Some(id), None) = (&mark.id, &mark.candidate)
        {
            return id.clone();
        }
        let mark = self.item_marks.entry(at).or_default();
        let candidate = mark.candidate.take();
        mark.id
            .get_or_insert_with(|| candidate.unwrap_or_else(store::new_id))
            .clone()
    }

    /// 番号 `serial`（`ChatItems::serials`）の行に、画面が決めた ID を付けます（もう ID があれば変えない）。続きが届いて
    /// 書き換わっていても同じ行に付けます。付いている ID を返し、行が会話から無くなっていれば `None` を返します。
    pub(crate) fn name_item(&mut self, serial: u64, id: &str) -> Option<&str> {
        let at = self.items.place_of(serial)?;
        let unnamed = |mark: &store::EntryMark| mark.id.is_none();
        if self.item_marks.get(&at).is_none_or(unnamed) {
            let mark = self.item_marks.entry(at).or_default();
            mark.candidate = None;
            mark.id = Some(id.to_owned());
        }
        self.item_marks.get(&at)?.id.as_deref()
    }

    /// 行を 1 つ外します（後ろの行の印の位置も詰める）。外した行と、その印を返します。
    pub(crate) fn remove_item(&mut self, at: usize) -> (ChatItem, Option<store::EntryMark>) {
        let item = self.items.remove(at);
        let mark = self.item_marks.remove(&at);
        *self.item_marks = std::mem::take(&mut *self.item_marks)
            .into_iter()
            .map(|(place, mark)| (if place > at { place - 1 } else { place }, mark))
            .collect();
        (item, mark)
    }

    /// いまの作業と、そのきっかけの投稿。
    pub(crate) fn work_origin(&self) -> crate::scheduled::Origin {
        crate::scheduled::Origin {
            work: self.work.clone(),
            post: self.origin_post.clone().unwrap_or_default(),
            bundle: self.origin_bundle.clone(),
        }
    }
}

/// エージェントのいまの依頼が、`channel` のスレッド `root` の投稿から始まったか。まとめた依頼では、まとめた投稿の
/// どれかがそのスレッドにあれば真です。
pub(crate) fn started_in_thread(agent: &Agent, channel: &Channel, root: &str) -> bool {
    agent.origin_post.as_ref().is_some_and(|(id, post)| {
        *id == channel.id
            && std::iter::once(post)
                .chain(&agent.origin_bundle)
                .any(|post| channel.root_of(post).as_deref() == Some(root))
    })
}
