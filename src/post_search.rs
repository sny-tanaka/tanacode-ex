//! 人が投稿を探す画面の状態と決まり。右ペインの「検索」のタブで
//! 「ファイル／投稿」を切り替え、投稿のときに使います。
//!
//! 探すのはエージェントの `search_posts` ツールと同じ `Db::search`（全文検索の索引と、短い語の照らし合わせ）で、
//! 正本を 1 か所にします。絞り込みは、チャンネル・書いた人・アーカイブしたチャンネルも含めるか。打つのが止まって
//! から（`search_view::DEBOUNCE`。ファイルの検索と同じ）探し、結果は次に変えるまで覚えます（描くたびには探さない）。
//! 探すのは裏の糸で、データベースのファイルを読むだけの別のつながりで開きます。探すたびに世代（`generation`）を
//! 進め、届いた結果のうち今の世代の物だけを受けます（打ち直したら、前の語の結果が後から届いても捨てる）。
//! 1 対 1 のエージェントの会話は投稿ではないので、対象にしません。

use crate::channel::{Channel, Member};
use crate::db::Hit;
use crate::search_view::DEBOUNCE;
use std::borrow::Borrow;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// 裏の糸が探した結果を置く所（世代と結果）。
pub(crate) type Slot = Arc<Mutex<Option<(u64, Vec<Hit>)>>>;
/// 一度に出す結果の上限。
pub(crate) const MAX_HITS: usize = 200;

/// 「検索」のタブで探す物。保存しない表示の切り替えです。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchMode {
    #[default]
    Files,
    Posts,
}

/// チャンネルの絞り込み。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ChannelFilter {
    /// アーカイブしていないチャンネルすべて（「アーカイブも含める」なら、アーカイブしたものも）。
    #[default]
    All,
    /// このチャンネル（ID）だけ。
    One(String),
}

/// 書いた人の絞り込み。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum AuthorFilter {
    #[default]
    Anyone,
    /// 人（あなた）。
    User,
    /// エージェント（保存用 ID）。
    Agent(String),
}

impl AuthorFilter {
    /// `Db::search` に渡す書いた人。
    pub(crate) fn member(&self) -> Option<Member> {
        match self {
            Self::Anyone => None,
            Self::User => Some(Member::User),
            Self::Agent(key) => Some(Member::Agent(key.clone())),
        }
    }
}

/// 検索の結果の投稿を、検索の後に削除したか。DB は読みません。読み込んだ範囲の中の投稿は手元で、それより前の投稿は、
/// 検索の後に削除した物（`deleted_far`）で見ます。
pub(crate) fn hit_deleted<C: Borrow<Channel>>(
    channels: &[C],
    deleted_far: &HashSet<String>,
    hit: &Hit,
) -> bool {
    let mut channels = channels.iter().map(Borrow::borrow);
    deleted_far.contains(&hit.post.id)
        || channels
            .find(|channel: &&Channel| channel.id == hit.channel)
            .and_then(|channel| channel.find(&hit.post.id))
            .is_some_and(|post| post.deleted())
}

/// 投稿の検索の状態。
#[derive(Default)]
pub(crate) struct PostSearch {
    pub(crate) query: String,
    pub(crate) channel: ChannelFilter,
    pub(crate) author: AuthorFilter,
    pub(crate) include_archived: bool,
    /// 最後に変えた時刻と、まだ探していないこと。
    changed_at: Option<f64>,
    /// 探した結果（まだ探していなければ `None`）。
    pub(crate) hits: Option<Vec<Hit>>,
    /// 検索の欄に字を入れる位置を移す（投稿に切り替えたとき）。
    pub(crate) focus: bool,
    /// 探した回の番号。探すたびに進め、届いた結果のうちこの番号の物だけを受ける。
    generation: u64,
    /// 裏の糸が探している最中か。
    pub(crate) searching: bool,
    /// 裏の糸が結果を置く所。
    slot: Slot,
    /// アーカイブしたチャンネル（ID と名前）。アーカイブ・戻すときに捨て（`forget_archived`）、要るときに読み直す。
    archived: Option<Vec<(String, String)>>,
}

impl PostSearch {
    /// 新しく探し始めます。番号を進めて返し、前に頼んだ物の結果は受けなくなります。
    pub(crate) fn begin(&mut self) -> (u64, Slot) {
        self.generation += 1;
        self.searching = true;
        (self.generation, self.slot.clone())
    }

    /// 結果を入れます（`generation` が今の番号でなければ捨てる）。受けたら真。
    pub(crate) fn finish(&mut self, generation: u64, hits: Option<Vec<Hit>>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.hits = hits;
        self.searching = false;
        true
    }

    /// 裏の糸が置いた結果を受け取ります（今の番号の物だけ）。受けたら真。
    pub(crate) fn receive(&mut self) -> bool {
        let taken = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        match taken {
            Some((generation, hits)) => self.finish(generation, Some(hits)),
            None => false,
        }
    }

    /// アーカイブしたチャンネルの覚え（無ければ `load` で読んで覚える）。
    pub(crate) fn archived(
        &mut self,
        load: impl FnOnce() -> Vec<(String, String)>,
    ) -> &[(String, String)] {
        self.archived.get_or_insert_with(load)
    }

    /// アーカイブしたチャンネルの覚えを捨てます（チャンネルをアーカイブした・戻したとき）。
    pub(crate) fn forget_archived(&mut self) {
        self.archived = None;
    }

    /// 語か絞り込みを変えた。少し待ってから探し直します。
    pub(crate) fn changed(&mut self, now: f64) {
        self.changed_at = Some(now);
    }

    /// 今探すか（変えてから `DEBOUNCE` たった）。探すなら印を下ろして真。まだなら、待つ秒を返します。
    pub(crate) fn due(&mut self, now: f64) -> Result<bool, f64> {
        match self.changed_at {
            None => Ok(false),
            Some(at) if now - at >= DEBOUNCE => {
                self.changed_at = None;
                Ok(true)
            }
            Some(at) => Err(DEBOUNCE - (now - at)),
        }
    }

    /// 覚えているアーカイブしたチャンネル（まだ読んでいなければ空）。
    pub(crate) fn known_archived(&self) -> &[(String, String)] {
        self.archived.as_deref().unwrap_or_default()
    }

    /// 探す先のチャンネルの ID。`open` はアーカイブしていないチャンネル、`archived` はアーカイブしたチャンネル。
    /// 一つを選んでいればそれだけ（もう無いチャンネルなら空）。
    pub(crate) fn channel_ids(&self, open: &[String], archived: &[String]) -> Vec<String> {
        match &self.channel {
            ChannelFilter::One(id) => open
                .iter()
                .chain(archived)
                .filter(|known| *known == id)
                .take(1)
                .cloned()
                .collect(),
            ChannelFilter::All => {
                let mut ids = open.to_vec();
                if self.include_archived {
                    ids.extend(archived.iter().cloned());
                }
                ids
            }
        }
    }

    /// 語を入れて、次に描くときに探します（画面の写真とテスト）。
    #[cfg(test)]
    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.changed_at = Some(f64::MIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(id: &str) -> Hit {
        let mut channel = crate::channel::Channel::new("general".to_owned(), "s-m".to_owned());
        channel.post(Member::User, id.to_owned(), None, vec![]);
        let mut post = channel.posts.remove(0);
        post.id = id.to_owned();
        Hit {
            channel: channel.id,
            post,
        }
    }

    #[test]
    fn 打ち直したら_前の語の結果が後から届いても捨て_今の語の結果だけを出す() {
        let mut search = PostSearch::default();
        let (first, slot_first) = search.begin();
        let (second, slot_second) = search.begin();
        assert!(search.searching);
        // 後に頼んだ語の結果が先に届く
        *slot_second.lock().unwrap() = Some((second, vec![hit("new")]));
        assert!(search.receive());
        assert!(!search.searching);
        // 前に頼んだ語の結果が後から届いても受けない
        *slot_first.lock().unwrap() = Some((first, vec![hit("old")]));
        assert!(!search.receive());
        let ids: Vec<&str> = search
            .hits
            .iter()
            .flatten()
            .map(|hit| hit.post.id.as_str())
            .collect();
        assert_eq!(ids, ["new"]);
        // 何も届いていなければ何もしない
        assert!(!search.receive());
    }

    #[test]
    fn アーカイブしたチャンネルは一度読んだら覚え_捨てたら読み直す() {
        let mut search = PostSearch::default();
        let mut loads = 0;
        let mut load = |name: &str| {
            loads += 1;
            vec![("c-old".to_owned(), name.to_owned())]
        };
        assert_eq!(search.archived(|| load("old"))[0].1, "old");
        assert_eq!(search.archived(|| load("again"))[0].1, "old");
        search.forget_archived();
        assert_eq!(search.archived(|| load("again"))[0].1, "again");
        assert_eq!(loads, 2);
    }

    #[test]
    fn 打つのが止まってから探し_一度探したら次に変えるまで探さない() {
        let mut search = PostSearch::default();
        assert_eq!(search.due(0.0), Ok(false));
        search.changed(1.0);
        assert!(search.due(1.1).is_err());
        assert_eq!(search.due(1.0 + DEBOUNCE), Ok(true));
        assert_eq!(search.due(2.0), Ok(false));
    }

    #[test]
    fn 探す先はチャンネルの絞り込みとアーカイブを含めるかで決まる() {
        let open = vec!["c-1".to_owned(), "c-2".to_owned()];
        let archived = vec!["c-old".to_owned()];
        let mut search = PostSearch::default();
        assert_eq!(search.channel_ids(&open, &archived), ["c-1", "c-2"]);
        search.include_archived = true;
        assert_eq!(
            search.channel_ids(&open, &archived),
            ["c-1", "c-2", "c-old"]
        );
        search.channel = ChannelFilter::One("c-2".to_owned());
        assert_eq!(search.channel_ids(&open, &archived), ["c-2"]);
        search.channel = ChannelFilter::One("c-old".to_owned());
        assert_eq!(search.channel_ids(&open, &archived), ["c-old"]);
        // もう無いチャンネルを選んでいたら、どこも探さない
        search.channel = ChannelFilter::One("gone".to_owned());
        assert!(search.channel_ids(&open, &archived).is_empty());
        assert_eq!(AuthorFilter::Anyone.member(), None);
        assert_eq!(AuthorFilter::User.member(), Some(Member::User));
    }
}
