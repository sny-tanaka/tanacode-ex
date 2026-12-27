//! 入力欄から送る側（段階 5 の C2）が使う、公開する項目。

use crate::{
    channel::PostQuote,
    core::{Core, QuoteView, of_delivery},
    l10n::L10n,
    mcp::McpHub,
    scheduled::Message,
    store::{self, Delivery},
};
use std::{path::PathBuf, sync::Arc};

public_part! {
    InputPublic {
        /// エージェントへの予約（時刻の順。投稿の予約は入らない）。
        schedule: Arc<Vec<Message>> = with {
            make: |core: &Core| Arc::clone(&core.schedule_cache.1),
            same: |old: &Arc<Vec<Message>>, core: &Core| Arc::ptr_eq(old, &core.schedule_cache.1)
        },
        /// 人が 1 対 1 で送り、順番を待っている依頼（待つ物があるエージェントだけ）。
        queued: Queued = with {
            make: Queued::of,
            same: Queued::shows
        },
    }
}

agent_part! {
    InputAgent {
        copied {
            stop_pressed: bool,
            resume_offer: bool,
            mcp_connecting: bool,
            /// 画面の部品を見分ける番号。
            id: u64,
            /// 開いたときに、MCP のサーバーをつなぎに行った作業フォルダ。
            mcp_opened: Option<PathBuf>,
            /// オフラインにされている。
            went_offline: bool,
            /// 最後の作業の ID。
            run_id: String,
        }
        made {
            /// 順番待ちの依頼の数。
            queued: usize = |agent| agent.waiting().count(),
            /// つないだ MCP のサーバー。
            mcp: McpHandle = |agent| McpHandle(Arc::clone(&agent.mcp)),
        }
        live {
        }
    }
}

/// 順番待ちの一覧。
#[derive(Clone)]
pub(crate) struct Queued {
    /// エージェントの ID と、その行。
    rows: Arc<Vec<(String, Vec<QueuedRow>)>>,
    /// 行の文を作った、画面の言葉。
    l: L10n,
}

/// 順番待ちの依頼 1 件。文は、同じ依頼なら変わりません。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueuedRow {
    /// `store::Typed::id`。
    pub id: String,
    /// 添えた物の名前も入れた文。
    pub text: String,
    pub quote: Option<PostQuote>,
    /// 画像かファイルを添えている。
    pub attached: bool,
    /// スマホが取り消して、受け取るのを待っている。
    pub leaving: bool,
    /// 接続に渡している途中（もう取り消せない）。
    pub handing: bool,
    /// 届いたか分からない。
    pub unsure: bool,
}

impl QueuedRow {
    /// `delivery` の今の様子と同じか。変わらない物（文と添付）は比べない。
    fn shows(&self, delivery: &Delivery, unsure: bool, handing: bool) -> bool {
        delivery
            .typed()
            .is_some_and(|typed| typed.id == self.id && typed.leaving.is_some() == self.leaving)
            && self.unsure == unsure
            && self.handing == handing
            && self.quote == of_delivery(delivery)
    }
}

impl Queued {
    fn of(core: &Core) -> Self {
        let rows = waiting(core).map(|(agent, key)| {
            let rows = agent.queue_rows().filter_map(|(delivery, unsure)| {
                let typed = delivery.typed()?;
                Some(QueuedRow {
                    id: typed.id.clone(),
                    text: core.queued_text(delivery),
                    quote: of_delivery(delivery),
                    attached: !delivery.images.is_empty(),
                    leaving: typed.leaving.is_some(),
                    handing: agent.hands_over(&typed.id),
                    unsure,
                })
            });
            (key.clone(), rows.collect())
        });
        Self {
            rows: Arc::new(rows.collect()),
            l: core.l.clone(),
        }
    }

    fn shows(&self, core: &Core) -> bool {
        let mut old = self.rows.iter();
        let same = waiting(core).all(|(agent, key)| {
            let now = agent.queue_rows().filter_map(|(delivery, unsure)| {
                let handing = agent.hands_over(&delivery.typed()?.id);
                Some((delivery, unsure, handing))
            });
            old.next().is_some_and(|(old, rows)| {
                let mut rows = rows.iter();
                let mut now = now;
                old == key
                    && now.all(|(delivery, unsure, handing)| {
                        rows.next()
                            .is_some_and(|row| row.shows(delivery, unsure, handing))
                    })
                    && rows.next().is_none()
            })
        });
        same && old.next().is_none() && self.l.same(&core.l)
    }

    /// エージェント（ID）の順番待ちの行。
    pub(crate) fn rows(&self, agent: &str) -> &[QueuedRow] {
        let found = self.rows.iter().find(|(key, _)| key == agent);
        found.map_or(&[], |(_, rows)| rows)
    }
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows && self.l.same(&other.l)
    }
}

/// 人の依頼が待っているエージェントと、その ID。公開のたびに通るので、何も待っていなければすぐに外す。
fn waiting(core: &Core) -> impl Iterator<Item = (&crate::core::Agent, &String)> {
    core.agents
        .iter()
        .filter(|agent| {
            let idle = agent.inbox.is_empty() && agent.unsure.is_empty() && agent.handing.is_none();
            !idle && agent.queue_rows().any(|(row, _)| row.typed().is_some())
        })
        .map(|agent| (agent, &agent.key))
}

/// エージェントがつないだ MCP のサーバーのハンドル。中身ではなく、同じ物を指しているかを比べます。
#[derive(Clone)]
pub(crate) struct McpHandle(Arc<McpHub>);

impl McpHandle {
    pub(crate) fn hub(&self) -> Arc<McpHub> {
        Arc::clone(&self.0)
    }
}

impl PartialEq for McpHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for McpHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpHandle")
    }
}

impl std::ops::Deref for McpHandle {
    type Target = McpHub;

    fn deref(&self) -> &McpHub {
        &self.0
    }
}

impl super::Public {
    /// エージェント（ID）の会話の行の引用の、出す中身。会話を開いた直後で、まだ公開していなければ `None`。
    pub(crate) fn entry_quote_view(&self, agent: &str, quote: &PostQuote) -> Option<QuoteView> {
        let rows = self.conversation(agent)?;
        Some(rows.quote_rows().quote_view(
            &self.l,
            &self.people(agent)?,
            (&quote.post, quote.part),
            store::now_secs(),
        ))
    }
}
