//! チャンネルとスレッドからの操作。

use super::{InputEffect, InputPlace, Returned, ReturnedFiles, ReturnedInput};
use crate::{
    attachment::MAX_IMAGES,
    channel::{Member, Post},
    core::{
        CardReply, Core, Effect, Failure, Followers, NewPost, Placed, PostImages, SCHEDULED_HEAD,
        Shown, StampDraft, Written, post_clock, scheduled_root, with_pastes,
    },
    judge::UserText,
    store::{self, Delivery, DeliveryReason},
};

#[derive(Debug)]
pub(crate) enum ChannelsCommand {
    /// 入力欄に書いた物を投稿する。結果は [`InputEffect::Sent`] で届く。
    Publish {
        place: InputPlace,
        written: Box<Written>,
    },
    /// 入力欄に書いた物を、`at`（UNIX 秒）に投稿するよう予約する。結果は [`InputEffect::Sent`] で届く。
    SchedulePost {
        place: InputPlace,
        written: Box<Written>,
        at: u64,
    },
    /// 予約した投稿を、時刻を待たずに投稿する。
    SendScheduledPost {
        id: String,
    },
    MoveScheduledPost {
        id: String,
        at: u64,
    },
    /// 予約した投稿を取り消し、入力欄に戻す。`attached` は、戻す欄（チャンネル直下かスレッドの根）に今ある添付の数。
    CancelScheduledPost {
        id: String,
        root: Option<String>,
        attached: usize,
    },
    EditPost {
        channel: String,
        post: String,
        text: String,
    },
    DeletePost {
        channel: String,
        post: String,
    },
    React {
        channel: String,
        post: String,
        stamp: String,
        on: bool,
    },
    /// エラーで停止した作業を、同じ投稿からもう一度依頼する。
    AskAgain {
        channel: String,
        post: String,
        agent: String,
    },
    /// スレッドの依頼で始めた作業を停止する。`run` は、押したときの作業の番号。
    StopWork {
        agent: String,
        run: String,
    },
    /// 投稿を「後で見る」に入れる（外すのは `ListsCommand::RemoveSaved`）。
    SavePost {
        channel: String,
        post: String,
    },
    /// 投稿をあとで知らせる時刻を決める（`None` なら取り消す）。
    RemindPost {
        channel: String,
        post: String,
        at: Option<u64>,
    },
    /// 投稿のカードに答える。もう待っていないカードなら何もしない。
    AnswerCard {
        channel: String,
        post: String,
        reply: CardReply,
    },
    /// スレッドに名前を付ける（空なら名前を消す）。
    NameThread {
        channel: String,
        root: String,
        name: String,
    },
    /// 中央にチャンネルを出した。
    ChannelShown {
        channel: String,
    },
    /// 人が場所（スレッドの根。チャンネル直下なら `None`）を開いたので、その知らせを外す。
    PlaceOpened {
        channel: String,
        root: Option<String>,
    },
    /// 投稿を、メモリに持つ範囲に入れる。
    WantPost {
        channel: String,
        post: String,
    },
    /// 範囲より前の空いた場所が見えたので、範囲を広げる。
    WidenAbove {
        channel: String,
    },
    /// 右下の知らせを 1 つ外す。
    DropNotice {
        id: u64,
    },
    AddStamp(StampDraft),
    RemoveStamp {
        name: String,
    },
}

/// 画面だけができることの依頼。`src/screen_effects/channels.rs` が行う。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChannelsEffect {
    /// 投稿を削除したので、その投稿の編集をやめ、入力欄の引用から引用した所を落とす。
    PostDeleted(String),
    /// 投稿の編集を保存したので、編集の欄を閉じる。
    PostEdited(String),
    /// スレッド（根の ID）の名前を保存できたか。できなければ、打った名前を残す。
    ThreadNamed { root: String, saved: bool },
    /// 自作のスタンプ（名前）を追加したので、追加する欄を空にする。
    StampAdded(String),
    /// チャンネル（ID）の、メモリに持つ範囲が変わったので、見ている投稿に合わせ直す。
    RangeChanged {
        channel: String,
        /// 広げたか（偽なら縮めた）。
        widened: bool,
        /// 開いているスレッドの根と、その最初の未読の投稿（広げて根が範囲に入ったとき）。
        thread: Option<(String, Option<String>)>,
    },
    /// チャンネル（ID）の、前の投稿を読み足せなかった。
    WidenFailed { channel: String, reason: String },
}

/// 入力欄に書いた物から作った、投稿できる物。
struct ReadyPost {
    /// チャンネルの位置。
    index: usize,
    /// 投稿する文（貼り付けのチップの中身も入れた物）と、それを書いた人ごとに分けた物。
    text: String,
    parts: UserText,
    placed: Placed,
    /// 断ったときに、そのまま入力欄に戻す物。
    written: Written,
}

/// 断った物を、入力欄の前に戻す形にします（待つ間に書いた文は、後ろに残る）。
fn refused(place: &InputPlace, written: Written) -> ReturnedInput {
    ReturnedInput {
        place: place.clone(),
        at: Returned::Front,
        text: written.body,
        inserted: written.inserted,
        pastes: written.pastes,
        files: ReturnedFiles::Held(written.items),
        quote: written.quote,
    }
}

/// 操作の相手のチャンネルが、開いていなかった理由。
enum Closed {
    /// アーカイブした（戻せる）。
    Archived,
    Deleted,
}

impl Core {
    pub(super) fn run_channels(
        &mut self,
        command: ChannelsCommand,
        shown: &mut Shown,
    ) -> Result<(), Failure> {
        match command {
            ChannelsCommand::Publish { place, written } => {
                self.publish_written(&place, *written, shown);
                self.tell_sent(place);
            }
            ChannelsCommand::SchedulePost { place, written, at } => {
                self.schedule_post(&place, *written, at);
                self.tell_sent(place);
            }
            ChannelsCommand::SendScheduledPost { id } => self.send_scheduled_post(&id),
            ChannelsCommand::MoveScheduledPost { id, at } => {
                let now = store::now_secs();
                if self.scheduled.reschedule_post(&id, at, now).is_err() {
                    self.refuse(self.l.t("schedule_past"));
                }
            }
            ChannelsCommand::CancelScheduledPost { id, root, attached } => {
                self.cancel_scheduled_post(&id, root.as_deref(), attached);
            }
            ChannelsCommand::EditPost {
                channel,
                post,
                text,
            } => self.save_edit(&channel, &post, text),
            ChannelsCommand::DeletePost { channel, post } => {
                if let Some(index) = self.channel_or_refuse(&channel)
                    // 読めない・書けないときは、`change_post` がもう知らせている。
                    && let Ok(Err(error)) = self.delete_post(index, &post, &Member::User)
                {
                    self.refuse_post(&post, error);
                }
            }
            ChannelsCommand::React {
                channel,
                post,
                stamp,
                on,
            } => {
                if let Some(index) = self.channel_or_refuse(&channel)
                    && let Err(error) = self.react(index, &post, &stamp, Member::User, on, shown)
                {
                    self.refuse_post(&post, error);
                }
            }
            ChannelsCommand::AskAgain {
                channel,
                post,
                agent,
            } => {
                if let Some(index) = self.channel_or_refuse(&channel) {
                    self.ask_again(index, &post, &agent, shown);
                }
            }
            ChannelsCommand::StopWork { agent, run } => self.stop_work(&agent, &run),
            ChannelsCommand::SavePost { channel, post } => self.save_post(&channel, &post),
            ChannelsCommand::RemindPost { channel, post, at } => {
                self.remind_post(&channel, &post, at);
            }
            ChannelsCommand::AnswerCard {
                channel,
                post,
                reply,
            } => {
                if let Some(index) = self.channel_index(&channel) {
                    self.answer_card(index, &post, reply);
                }
            }
            ChannelsCommand::NameThread {
                channel,
                root,
                name,
            } => {
                let saved = self
                    .channel_or_refuse(&channel)
                    .is_some_and(|index| self.name_thread(index, &root, &name));
                self.tell_channels(ChannelsEffect::ThreadNamed { root, saved });
            }
            ChannelsCommand::ChannelShown { channel } => {
                // 見ていないチャンネルの広げる待ちを外す（すぐに戻っても、外した待ちの答えは使わない）。
                self.forget_unseen_wants(Some(&channel));
                let master = self
                    .channel_index(&channel)
                    .and_then(|index| self.agent_index(&self.channels[index].master));
                if let Some(master) = master {
                    // 作業台（文脈・エクスプローラー）はマスターの会話を見る。
                    self.read_conversation(master);
                }
            }
            ChannelsCommand::PlaceOpened { channel, root } => {
                self.drop_notices(&channel, root.as_deref());
            }
            ChannelsCommand::WantPost { channel, post } => {
                if let Some(index) = self.channel_index(&channel) {
                    self.bring_post(index, &post);
                }
            }
            ChannelsCommand::WidenAbove { channel } => {
                if let Some(index) = self.channel_index(&channel)
                    && !self.widen_for_spacer(index)
                {
                    self.widen_failed(index);
                }
            }
            ChannelsCommand::DropNotice { id } => {
                if self.notices.iter().any(|notice| notice.id == id) {
                    self.notices.retain(|notice| notice.id != id);
                }
            }
            ChannelsCommand::AddStamp(draft) => {
                if self.add_stamp(&draft).is_ok() {
                    let name = draft.name.trim().to_owned();
                    self.succeed(self.l.t("stamp_added").replace("{name}", &name));
                    self.tell_channels(ChannelsEffect::StampAdded(name));
                }
            }
            ChannelsCommand::RemoveStamp { name } => {
                if !self.removing_stamps.contains(&name) {
                    self.remove_stamp(&name);
                }
            }
        }
        Ok(())
    }

    /// 投稿か予約を処理し終えたことを知らせます。画面はこれが届くまで次の投稿を受けないので、断ったときも必ず送ります。
    fn tell_sent(&mut self, place: InputPlace) {
        self.effects.push(Effect::Input(InputEffect::Sent(place)));
    }

    pub(in crate::core) fn tell_channels(&mut self, effect: ChannelsEffect) {
        self.effects.push(Effect::Channels(effect));
    }

    /// 開いているチャンネル（ID）の位置。開いていなければ、その理由。
    fn open_channel(&self, id: &str) -> Result<usize, Closed> {
        let index = self.channel_index(id);
        index
            .filter(|&index| !self.channels[index].archived)
            .ok_or_else(|| {
                if self.deleted_channels.contains(id) {
                    Closed::Deleted
                } else {
                    Closed::Archived
                }
            })
    }

    /// 開いているチャンネル（ID）の位置。開いていなければ、知らせて `None`。
    fn channel_or_refuse(&mut self, id: &str) -> Option<usize> {
        let index = self.open_channel(id).ok();
        if index.is_none() {
            self.refuse(self.l.t("channel_gone"));
        }
        index
    }

    /// 投稿できない物を入力欄に戻します。削除したチャンネルの物は、戻す場所が無いので捨てます（チャンネルを削除した
    /// ときに、その中の下書きを捨てるのと同じ）。
    ///
    /// 引用の元の投稿が、取り出した後に削除されていれば、引用した所を落とします。
    fn return_post(&mut self, mut input: ReturnedInput, closed: Option<Closed>) {
        if matches!(closed, Some(Closed::Deleted)) {
            return;
        }
        if let Some(quote) = &mut input.quote {
            crate::part::drop_gone(&quote.post, &mut quote.part, |post| self.post_gone(post));
        }
        let returned = InputEffect::Return(Box::new(input));
        self.effects.push(Effect::Input(returned));
    }

    /// 入力欄に書いた物を、投稿できる形にします: チャンネルを確かめ、添付を保存先に置きます。できなければ、知らせて
    /// 入力欄に戻します。
    fn prepare_post(
        &mut self,
        head: &str,
        place: &InputPlace,
        written: Written,
    ) -> Option<ReadyPost> {
        let (InputPlace::Channel(channel) | InputPlace::Thread { channel, .. }) = place else {
            return None;
        };
        let index = match self.open_channel(channel) {
            Ok(index) => index,
            Err(closed) => {
                self.refuse(self.l.t("channel_gone"));
                self.return_post(refused(place, written), Some(closed));
                return None;
            }
        };
        // 置けなければ、`place_attachments` が知らせている。
        let Some(placed) = self.place_attachments(head, &written.items) else {
            self.return_post(refused(place, written), None);
            return None;
        };
        let text = with_pastes(written.body.trim(), &written.pastes);
        Some(ReadyPost {
            index,
            placed,
            parts: written.split(&text, &[]),
            text,
            written,
        })
    }

    fn publish_written(&mut self, place: &InputPlace, written: Written, shown: &Shown) {
        let Some(post) = self.prepare_post("post", place, written) else {
            return;
        };
        self.publish_with_images(
            post.index,
            Member::User,
            NewPost {
                text: post.text,
                parts: post.parts,
                parent: place.root().map(str::to_owned),
                images: PostImages::Saved(post.placed.names),
                files: Vec::new(),
                quote: post.written.quote,
            },
            shown,
        );
    }

    fn schedule_post(&mut self, place: &InputPlace, written: Written, at: u64) {
        let now = store::now_secs();
        let Some(ready) = self.prepare_post(SCHEDULED_HEAD, place, written) else {
            return;
        };
        let added = self.scheduled.add_post_quoting(
            &self.channels[ready.index].id,
            place.root(),
            (
                &ready.text,
                &ready.placed.names,
                ready.written.quote.clone(),
            ),
            at,
            now,
        );
        match added {
            Ok(post) => {
                self.scheduled.set_post_parts(&post.id, &ready.parts);
                let time = post_clock(at, now);
                self.succeed(self.l.t("schedule_post_added").replace("{time}", &time));
            }
            Err(_) => {
                self.take_back(&ready.placed);
                self.refuse(self.l.t("schedule_past"));
                self.return_post(refused(place, ready.written), None);
            }
        }
    }

    /// 予約した投稿を、次の見回りで投稿します。
    pub(in crate::core) fn send_scheduled_post(&mut self, id: &str) {
        self.scheduled.send_post_now(id);
        self.schedule_checked = 0;
    }

    /// 予約した投稿を取り消し、書き直して送れるよう入力欄に戻します。投稿した後なら何も戻しません。チャンネルが無いときと、
    /// 戻すと添付が多すぎるときは、何も失わないよう取り消さずに断ります。
    fn cancel_scheduled_post(&mut self, id: &str, root: Option<&str>, attached: usize) {
        let Some(post) = self.scheduled.get_post(id) else {
            return;
        };
        let Some(index) = self.channel_or_refuse(&post.channel) else {
            return;
        };
        let now_root = scheduled_root(&self.channels[index], &post);
        // 数えた欄と戻す欄が違えば（根が消えた直後）、数は当てはまらない。
        let attached = if now_root.as_deref() == root {
            attached
        } else {
            0
        };
        // 欄が空なら、数を超えていても全部を戻す（スマホからの物は数で断らないので、取り消せなくなる）。
        let count = post.images.len();
        if count > 0 && attached > 0 && attached + count > MAX_IMAGES {
            let text = self.l.t("attach_restore_too_many");
            self.warn(text.replace("{n}", &MAX_IMAGES.to_string()));
            return;
        }
        let parts = self.scheduled.post_parts(id);
        let Some(post) = self.scheduled.remove_post(id) else {
            return;
        };
        let channel = post.channel;
        self.return_post(
            ReturnedInput {
                place: match now_root {
                    Some(root) => InputPlace::Thread { channel, root },
                    None => InputPlace::Channel(channel),
                },
                at: Returned::Back,
                text: post.text,
                inserted: parts.inserted(),
                pastes: Vec::new(),
                files: ReturnedFiles::Stored {
                    names: post.images,
                    image_names: Vec::new(),
                },
                quote: post.quote,
            },
            None,
        );
    }

    /// 作業を停止します。押してから届くまでに作業が終わっていれば、次に始まった作業を止めないよう、何もしません。
    fn stop_work(&mut self, agent: &str, run: &str) {
        let Some(index) = self.agent_index(agent) else {
            return;
        };
        if !self.agents[index].busy || self.agents[index].run_id != run {
            return;
        }
        self.agents[index].stop_pressed = true;
        self.cancel_agent(index);
    }

    fn save_edit(&mut self, channel: &str, post: &str, text: String) {
        let Some(index) = self.channel_or_refuse(channel) else {
            return;
        };
        match self.edit_own_post(index, post, text) {
            Ok(Some(Ok(_))) => self.tell_channels(ChannelsEffect::PostEdited(post.to_owned())),
            Ok(Some(Err(error))) => self.refuse_post(post, error),
            Ok(None) => self.refuse(self.l.t("post_gone")),
            // 理由は `change_post` が知らせた。
            Err(_) => {}
        }
    }

    /// 投稿が残っているか。無ければ知らせます（削除した投稿に、見えない記録を付けない）。
    fn post_or_refuse(&mut self, post: &str) -> bool {
        let gone = self.post_gone(post);
        if gone {
            self.refuse(self.l.t("post_gone"));
        }
        !gone
    }

    /// 投稿を変えられなかった理由を知らせます。`error` はエージェントにも返す文で、投稿の ID が入ることがあるので、投稿が
    /// 無いときは画面の文に替えます。
    fn refuse_post(&mut self, post: &str, error: String) {
        let held = self.channels.iter().find_map(|channel| channel.find(post));
        let gone = match (held, &self.db) {
            (Some(held), _) => held.deleted(),
            // 読めなかっただけなら、無いことにしない。
            (None, Some(db)) => db.post_gone(post).unwrap_or(false),
            (None, None) => true,
        };
        self.refuse(if gone { self.l.t("post_gone") } else { error });
    }

    fn save_post(&mut self, channel: &str, post: &str) {
        if self.channel_or_refuse(channel).is_none() || !self.post_or_refuse(post) {
            return;
        }
        self.saved.save(post, channel, store::now_secs());
        self.save_saved();
        self.succeed(self.l.t("saved_added"));
    }

    fn remind_post(&mut self, channel: &str, post: &str, at: Option<u64>) {
        let now = store::now_secs();
        match at {
            Some(at) => {
                if self.channel_or_refuse(channel).is_none() || !self.post_or_refuse(post) {
                    return;
                }
                self.saved.remind(post, channel, at, now);
                let time = post_clock(at, now);
                self.succeed(self.l.t("saved_remind_set").replace("{time}", &time));
            }
            None => self.saved.cancel_remind(post),
        }
        self.save_saved();
    }

    /// 投稿の範囲を広げられなかったことを、画面に知らせます。
    pub(in crate::core) fn widen_failed(&mut self, index: usize) {
        let channel = self.channels[index].id.clone();
        self.forget_wants(&channel);
        let reason = self.l.t("posts_unreadable");
        self.tell_channels(ChannelsEffect::WidenFailed { channel, reason });
    }

    /// エラーで停止した作業を、同じ投稿からもう一度依頼します。届いたら投稿の下の「エラーで停止しました」を消し、
    /// 始められなければ残して理由を添えます。
    fn ask_again(&mut self, index: usize, post: &str, agent: &str, shown: &Shown) {
        let Some(target) = self.live_agent(agent) else {
            return;
        };
        let marked = self.change_post(index, post, |post| {
            let marked = post.quiet.iter().any(|mark| mark.agent == agent);
            ((marked && !post.deleted()).then(|| post.clone()), false)
        });
        let Ok(Some(Some(post))) = marked else {
            return;
        };
        let reason = self.reason_of(index, &post, target);
        let header = self
            .l
            .t(match &reason {
                DeliveryReason::Unmentioned { .. } => "unmentioned_header",
                _ => "mention_header",
            })
            .replace("{place}", &self.place_of(index, post.parent.as_deref()))
            .replace("{from}", &self.member_name(&post.author));
        let head = format!("[{header}]\n");
        let prompt = self.mention_prompt(
            index,
            &post.id,
            post.parent.as_deref(),
            &post.text,
            (&post.images, &post.files),
        );
        let quotes = post
            .quote
            .iter()
            .map(|quote| {
                crate::handover::Quoted::new(quote.post.clone(), post.parent.is_some(), head.len())
                    .of_part(quote.part)
            })
            .collect();
        // スレッドのここまでの投稿は、前に依頼したときに会話へ入っているので添えない。
        let delivery = Delivery {
            header,
            text: post.text.clone(),
            // 投稿は、人が打った文と引用の分け方を持たない。人の文としては判定に見せない。
            parts: UserText::Unknown,
            prompt: format!("{head}{prompt}"),
            channel: self.channels[index].id.clone(),
            post: post.id.clone(),
            images: post.images.clone(),
            after_update: false,
            grant: None,
            skill: None,
            typed_shown: false,
            mcp_prompt: None,
            mcp_resources: Vec::new(),
            read_posts: vec![post.id.clone()],
            quotes,
            reason,
        };
        let spot = (post.id.clone(), agent.to_owned());
        if let Some(refusal) = self.deliver(target, delivery, shown) {
            self.ask_refusals.insert(spot, refusal);
            return;
        }
        if self.ask_refusals.contains_key(&spot) {
            self.ask_refusals.remove(&spot);
        }
        let cleared = self.change_post(index, &post.id, |post| {
            let count = post.quiet.len();
            post.quiet.retain(|mark| mark.agent != agent);
            ((), post.quiet.len() != count)
        });
        if matches!(cleared, Ok(Some(()))) {
            self.save_channel(index);
        }
    }

    /// 投稿 `post` をエージェント `target` にもう一度届けるときの、元と同じ届ける理由。
    fn reason_of(&self, index: usize, post: &Post, target: usize) -> DeliveryReason {
        let unmentioned = |thread| DeliveryReason::Unmentioned {
            posts: vec![post.id.clone()],
            included: vec![post.id.clone()],
            thread,
        };
        let mut earlier = post
            .parent
            .as_deref()
            .map(|root| self.channels[index].thread_any(root))
            .unwrap_or_default();
        if let Some(at) = earlier.iter().position(|other| other.id == post.id) {
            earlier.truncate(at);
        }
        match self.thread_followers(index, &post.author, &post.mentions, &earlier) {
            Followers::Direct(agents) if agents.contains(&target) => DeliveryReason::Mention,
            Followers::Shared(agents) if agents.contains(&target) => unmentioned(true),
            _ if self.unmentioned_listener(index, &post.author, &post.mentions) == Some(target) => {
                unmentioned(false)
            }
            _ => DeliveryReason::Mention,
        }
    }
}

impl InputPlace {
    /// スレッドなら、根の投稿の ID。
    fn root(&self) -> Option<&str> {
        match self {
            Self::Thread { root, .. } => Some(root),
            Self::Agent(_) | Self::Channel(_) => None,
        }
    }
}
