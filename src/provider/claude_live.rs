//! 立ち上げたままの Claude Code の入出力（裏の書き手・読み手）と、Remote Control のつなぎ方。
//!
//! 立ち上げたままの CLI は、依頼の外でも出力を出します（Remote Control の答え・つながりの知らせ・スマホや claude.ai から
//! 来た依頼のターン）。依頼の間だけ読むと、それが次の依頼の出力に混ざり、次の依頼がほかのターンの答えを自分の答えと
//! 取り違えます。そこで、CLI を起こしたら読み手を 1 つ立て、次のように行を分けます。
//! - Remote Control の答えとつながりの知らせは、読み手が受けて会話の補足の行にする（依頼には渡さない）。
//! - スマホ・claude.ai から来た依頼のターン（依頼の外で始まったターン）は、行を取っておき、画面に引き取りを頼む
//!   （`UiEvent::RemoteRequest`）。画面が引き取ると（`Shared::adopt`）、取っておいた行から依頼に渡す。人の依頼を書く前に
//!   CLI がそのターンを始めていたら、人の依頼がそのターンを先に読む（`REMOTE_TURN_MARK` で分ける）。引き取らないと
//!   決めたとき（アーカイブした・人が止めた・CLI が閉じた・量の上限）だけ、来たことと答えを補足の行に出す。
//! - それ以外の行は、依頼の間（`Shared::begin` から、その札を手放すまで）だけ依頼に渡す。依頼の外の行は捨てる。
//! - 作業の途中で書いた依頼（`Steers`）は uuid で追い、写しが出たら届いた印（[`Steered`]）を依頼に渡す。届く前にターンが
//!   終わると、CLI はその依頼から次のターンを始めるので、その行も同じ依頼に渡す。
//! - 手元の MCP サーバーへのツールの呼び出しは、依頼のターンの間だけ通す（`ToolAdmit`）。依頼の答えが来たら、札を
//!   手放す前でも待たせる（すぐあとに来たスマホのターンの呼び出しを、閉じかけの依頼に渡さない）。
//!
//! 依頼は、引き取らないと決めたスマホのターンの途中なら、その終わりを待ってから書きます（待つ間に人が止めたら、待ちをやめる）。
//! 標準入力も書き手のタスク 1 つが持ち、依頼・止める要求・Remote Control の入れ切りを、来た順に書きます
//! （手が空いている CLI にも、入れ切りをすぐ伝えられるように）。

use super::{
    Refusal, RemoteState, ToolAdmit,
    claude_code::{LIFECYCLE, LIFECYCLE_CANCELLED, LIFECYCLE_COMPLETED, LIFECYCLE_DISCARDED},
};
use crate::{
    aside::{Aside, AsideKind},
    runtime::UiEvent,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Remote Control をつなぐ・外す制御の頼みの番号（答えは同じ番号の `control_response` で届く）。
pub(super) const REMOTE_REQUEST_ID: &str = "tanacode-remote-control";
/// 補足の行の中身に出す、答えの文の字数の上限。
const NOTE_CHARS: usize = 2_000;
/// `bridge_state` の、つながっている値（tanacode と同じく `ready`・`connected`）。
const BRIDGE_READY: &str = "ready";
const BRIDGE_CONNECTED: &str = "connected";
/// 発言の出どころ（`origin.kind`）の、アプリの外の人（スマホ・claude.ai）。
const ORIGIN_HUMAN: &str = "human";
/// 制御の答えの、うまくいった印（`response.subtype`）。
const RESPONSE_SUCCESS: &str = "success";
/// `bridge_state` の、アーカイブされたと分かる値（公開の文書に無い。届いたらアーカイブにそろえる）。
const BRIDGE_ARCHIVED: &str = "archived";
/// ほかの端末・アプリで終えられたときの理由の文（アーカイブか終えただけかは分からない）。公式の文書の文で、
/// <https://code.claude.com/docs/en/remote-control> の「Check connection status」にある（2026-12-23 に確かめた）。
/// つながりの知らせにこの文が無ければ、終えられたとは決めない。
const ENDED_ELSEWHERE_TEXT: &str = "ended or archived from another device or app";
/// 写しより前に取っておく行の上限。超えたら、それまでの行はほかから来た依頼のターンとして受ける（捨てない）。
const HELD_LIMIT: usize = 500;
/// 引き取りを待つターンの行を取っておく上限（全部のターンで）。画面が作業中の間に来たターンは、作業が終わるまで
/// 取っておくので、写しの前の上限（`HELD_LIMIT`）より大きくする（文の続きの行が多い）。超えたら引き取りをあきらめる。
const ADOPTION_LIMIT: usize = 50_000;
/// 人の依頼より先に CLI が始めていた、スマホ・claude.ai からのターンの始まりの印（読み手が依頼に渡す行。CLI は出さない）。
pub(super) const REMOTE_TURN_MARK: &str = "tanacode_remote_turn";

/// 依頼に渡した行が、スマホ・claude.ai からのターンの始まりの印なら、その依頼の文（届いていなければ空）。
pub(super) fn remote_turn(event: &Value) -> Option<String> {
    (event["type"] == REMOTE_TURN_MARK)
        .then(|| event["prompt"].as_str().unwrap_or_default().to_owned())
}

/// 作業の途中で書いた依頼の行方の印（読み手が依頼に渡す行。CLI は出さない）。
const STEER_MARK: &str = "tanacode_steer";

/// 作業の途中で書いた依頼の行方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Steered {
    /// モデルに渡った。
    Arrived,
    /// CLI がモデルに渡さずに終えた（ユーザーの `UserPromptSubmit` のフックが拒否したときなど）。
    Dropped,
}

/// 依頼に渡した行が、途中で書いた依頼の行方の印なら、その中身。
pub(super) fn steered(event: &Value) -> Option<Steered> {
    (event["type"] == STEER_MARK).then(|| {
        if event["arrived"] == true {
            Steered::Arrived
        } else {
            Steered::Dropped
        }
    })
}

fn steer_line(steered: Steered) -> String {
    json!({"type": STEER_MARK, "arrived": steered == Steered::Arrived}).to_string()
}

fn remote_turn_line(prompt: &str) -> String {
    json!({"type": REMOTE_TURN_MARK, "prompt": prompt}).to_string()
}

/// Remote Control をつなぐ（`on`）・外す制御の頼み（tanacode の `enableRemoteControl`・`disableRemoteControl` と
/// 同じ形）。つなぐときは、前につないでいたセッションがあれば、そこへ付け直す。
pub(super) fn remote_request(state: &RemoteState, on: bool) -> String {
    let mut request = json!({"subtype": "remote_control", "enabled": on});
    let mut reattach = false;
    if on {
        request["name"] = json!(state.name());
        if let Some(id) = state.session() {
            request["reattach_session_id"] = json!(id);
            reattach = true;
        }
    }
    // 断られたら、付け直しのせい（古い ID）かを見分けて頼み直す。
    state.set_reattaching(reattach);
    let line = json!({
        "type": "control_request",
        "request_id": REMOTE_REQUEST_ID,
        "request": request,
    });
    format!("{line}\n")
}

/// 立ち上げたままの CLI の標準入力の書き手を立てます。返す送り口をすべて手放すと、書き手は標準入力を閉じて終わる
/// （CLI に終わりを知らせる）。終わったら `ended` が閉じる。
pub(super) fn spawn_input(
    mut stdin: tokio::process::ChildStdin,
) -> (
    tokio::sync::mpsc::UnboundedSender<String>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (sender, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (done, ended) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
        let _ = stdin.shutdown().await;
        drop(done);
    });
    (sender, ended)
}

/// Remote Control の入れ切りを見張り、変わったら、立ち上げたままの CLI に つなぐ・外す頼みを書きます（CLI は閉じない）。
/// CLI の書き手が終わったら、見張りも終わる。
/// 起こしたときの最初の頼みも、見張りの受け口を先に取ってから、その値で決める（取るまでに変わった分を取りこぼさない）。
pub(super) fn watch_remote(
    state: Arc<RemoteState>,
    input: tokio::sync::mpsc::WeakUnboundedSender<String>,
    mut ended: tokio::sync::oneshot::Receiver<()>,
) {
    let mut wish = state.watch_wish();
    if *wish.borrow_and_update()
        && let Some(input) = input.upgrade()
    {
        let _ = input.send(remote_request(&state, true));
    }
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = wish.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = &mut ended => return,
            }
            let on = *wish.borrow_and_update();
            let Some(input) = input.upgrade() else {
                return;
            };
            let _ = input.send(remote_request(&state, on));
        }
    });
}

/// CLI の出力の読み口。依頼ごとに起こす CLI は、そのまま読む。立ち上げたままの CLI は、裏の読み手から受ける。
pub(super) enum Output {
    Direct(tokio::io::Lines<BufReader<tokio::process::ChildStdout>>),
    Shared(Shared),
}

impl Output {
    pub(super) async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        match self {
            Self::Direct(lines) => lines.next_line().await,
            Self::Shared(shared) => match shared.pending.pop_front() {
                Some(line) => Ok(Some(line)),
                None => Ok(shared.lines.recv().await),
            },
        }
    }
}

/// 立ち上げたままの CLI の出力を、裏の読み手から受ける口。
pub(super) struct Shared {
    lines: tokio::sync::mpsc::UnboundedReceiver<String>,
    /// 引き取った依頼の外のターンの、取っておいた行（`lines` より先に読む）。
    pending: std::collections::VecDeque<String>,
    gate: Arc<Gate>,
}

/// 引き取れる依頼の外のターンが無い（もう依頼が始まった・引き取りをあきらめた）。
#[derive(Debug)]
pub(super) struct NoTurn;

/// 依頼を始める前の待ちを、人が止めた。
#[derive(Debug)]
pub(super) struct Stopped;

impl Shared {
    /// 読み手を立てます。Remote Control の答えとつながりの知らせ・依頼の外のターンは `remote`（置き場の様子）に書く。
    /// `input` は標準入力の書き手（古い ID で付け直せなかったとき、ID なしで頼み直す）。`admit` はこの CLI のツールの
    /// 呼び出しの扱い（この CLI の手元の MCP サーバーと分け合う。CLI ごとに作る）。
    pub(super) fn spawn(
        stdout: tokio::process::ChildStdout,
        remote: Arc<RemoteState>,
        notices: Option<crate::runtime::UiSender>,
        input: Option<tokio::sync::mpsc::WeakUnboundedSender<String>>,
        admit: super::Admit,
    ) -> Self {
        let gate = Arc::new(Gate {
            state: Mutex::new(GateState {
                notices,
                input,
                admit,
                ..GateState::default()
            }),
            changed: tokio::sync::Notify::new(),
            remote: remote.clone(),
        });
        // 画面が、引き取りを待つターンを尋ね・断る口。
        remote.set_gate(Box::new(GateHandle(Arc::downgrade(&gate))));
        let (sender, lines) = tokio::sync::mpsc::unbounded_channel();
        let reader = gate.clone();
        tokio::spawn(async move {
            let mut source = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = source.next_line().await {
                reader.route(line, &sender);
            }
            // 終わったら（CLI が止まった）、待っている依頼を起こす（受け口が閉じて、依頼は終わりを読む）。
            reader.finish();
        });
        Self {
            lines,
            pending: std::collections::VecDeque::new(),
            gate,
        }
    }

    /// 依頼を始めます（書く前に呼ぶ）。引き取らないと決めたスマホのターンの途中なら、その終わりを待つ（そのターンの
    /// ツールは断られるので、ターンは進む）。待つ間に人が止めたら（`interrupts` が変わったら）、待ちをやめて `Stopped`
    /// を返す（CLI もスマホのターンも止めない）。
    /// 引き取りを待っているスマホのターンがあれば、CLI はそれを先に進めるので、この依頼が先に読む（取っておいた行の
    /// 前に `REMOTE_TURN_MARK` の印を置く。ツールもこの依頼の受け口に通す）。
    /// 始めたら、そのあとの行を依頼に渡し、前の依頼が読み残した行は捨てる。札を手放すと、依頼の外に戻る。
    /// 補足の行は、この依頼の会話（`notices`）へ出す。
    /// `echo` は依頼に付けた印（uuid）。写しを返す CLI なら、その写しより前に来たターンの行は依頼に渡さない。
    pub(super) async fn begin(
        &mut self,
        notices: &crate::runtime::UiSender,
        mut interrupts: Option<tokio::sync::watch::Receiver<u64>>,
        echo: Option<String>,
    ) -> Result<Active, Stopped> {
        let ahead = loop {
            let changed = self.gate.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = lock(&self.gate.state);
                state.notices = Some(notices.clone());
                if !state.adoptions.is_empty() || !state.foreign || state.ended {
                    let ahead = std::mem::take(&mut state.adoptions);
                    // 引き取ったターンがまだ途中なら、そのあとの行もこの依頼に渡す（依頼の外のターンではなくなる）。
                    state.inline = ahead.back().is_some_and(|adoption| !adoption.done);
                    if state.foreign {
                        state.foreign = false;
                        self.gate.remote.set_foreign_turn(false);
                    }
                    state.active = true;
                    state.answered = false;
                    state.silent = false;
                    state.steered = None;
                    state.awaiting = echo;
                    state.held.clear();
                    state.admit.set(ToolAdmit::Open);
                    break ahead;
                }
            }
            tokio::select! {
                () = &mut changed => {}
                stopped = async {
                    match interrupts.as_mut() {
                        Some(receiver) => receiver.changed().await.is_ok(),
                        None => std::future::pending().await,
                    }
                } => {
                    if stopped {
                        return Err(Stopped);
                    }
                    // 見張りが無くなった（置き場が無い）。止められることはないので、待ち続ける。
                    interrupts = None;
                }
            }
        };
        while self.lines.try_recv().is_ok() {}
        self.pending.clear();
        for adoption in ahead {
            self.pending.push_back(remote_turn_line(&adoption.prompt));
            self.pending.extend(adoption.lines);
        }
        Ok(Active(self.gate.clone()))
    }

    /// 依頼の外のターン（スマホ・claude.ai から来た依頼）のいちばん前を、この依頼として引き取ります（依頼は書かない）。
    /// そのターンの取っておいた行から読み、まだ途中なら、そのあとの行も依頼に渡す。引き取れるターンが無ければ `NoTurn`。
    pub(super) fn adopt(&mut self, notices: &crate::runtime::UiSender) -> Result<Active, NoTurn> {
        let mut state = lock(&self.gate.state);
        let adoption = state.adoptions.pop_front().ok_or(NoTurn)?;
        state.notices = Some(notices.clone());
        // ターンの途中なら（うしろに待つターンが無い）、ここからの行は依頼の行（依頼の外のターンではなくなる）。
        // ツールの呼び出しも、そのターンが途中のときだけ通す（終わっていれば、うしろのターンのものなので待たせる）。
        if !adoption.done {
            state.foreign = false;
            self.gate.remote.set_foreign_turn(false);
            state.admit.set(ToolAdmit::Open);
        }
        state.active = true;
        // 引き取ったターンには、途中の依頼を書かない。
        state.answered = true;
        state.steered = None;
        state.awaiting = None;
        state.held.clear();
        while self.lines.try_recv().is_ok() {}
        self.pending = adoption.lines.into();
        Ok(Active(self.gate.clone()))
    }

    /// 作業の途中の依頼を書くための口。
    pub(super) fn steers(&self) -> Steers {
        Steers(self.gate.clone())
    }

    /// 読み手が知った CLI の会話の ID（無ければ `None`）。
    pub(super) fn session_id(&self) -> Option<String> {
        lock(&self.gate.state).session_id.clone()
    }
}

/// 作業の途中の依頼を、読み手に知らせる口。
pub(super) struct Steers(Arc<Gate>);

/// 途中の依頼を今は書けないわけ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closed {
    /// ターンが終わった・スマホから来たターンの途中。
    NotNow,
    /// 依頼の写しを返さない CLI。届いたかを確かめられない。
    NoEcho,
}

impl Steers {
    /// これから書く途中の依頼の uuid を知らせます（書く前に呼ぶ）。
    pub(super) fn expect(&self, uuid: &str) -> Result<(), Closed> {
        let mut state = lock(&self.0.state);
        if !state.active || state.answered || state.inline || state.steered.is_some() {
            return Err(Closed::NotNow);
        }
        if state.awaiting.is_some() {
            return Err(if state.silent {
                Closed::NoEcho
            } else {
                Closed::NotNow
            });
        }
        state.steered = Some(uuid.to_owned());
        Ok(())
    }
}

/// 依頼の間の札。手放すと、依頼の外に戻る（そのあとの行は依頼に渡さない）。
pub(super) struct Active(Arc<Gate>);

impl Drop for Active {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.active = false;
        state.inline = false;
        state.steered = None;
        state.awaiting = None;
        state.held.clear();
        // 依頼の外に戻る。次に来るほかのターンのツールの呼び出しは、引き取りを待つ（読み手がそのターンを見る前に
        // 呼び出しが届いても、断らず、この依頼にも渡さない）。
        state.admit.hold_if_open();
    }
}

/// 画面が、引き取りを待つターンを尋ね・断る口（`RemoteGate`）。読み手が終われば何もしない。
struct GateHandle(std::sync::Weak<Gate>);

impl super::RemoteGate for GateHandle {
    fn waiting_prompt(&self) -> Option<String> {
        let gate = self.0.upgrade()?;
        let state = lock(&gate.state);
        state
            .adoptions
            .front()
            .map(|adoption| adoption.prompt.clone())
    }

    fn decline(&self, reason: Refusal) {
        if let Some(gate) = self.0.upgrade() {
            let mut state = lock(&gate.state);
            abandon_adoptions(&mut state, reason);
        }
    }
}

struct Gate {
    state: Mutex<GateState>,
    /// スマホから来たターンが終わった・CLI が止まった、の知らせ（`Shared::begin` が待つ）。
    changed: tokio::sync::Notify,
    remote: Arc<RemoteState>,
}

#[derive(Default)]
struct GateState {
    /// 依頼の間か（行を依頼に渡す）。
    active: bool,
    /// 依頼の外で始まったターン（スマホ・claude.ai から来た依頼）の途中か。
    foreign: bool,
    /// CLI の出力が終わった。
    ended: bool,
    /// Remote Control がつながっているか（つながり・切れたの移り目だけを補足の行に出す）。
    connected: bool,
    /// 依頼に付けた印（uuid）。その写しがまだ来ていない間は `Some`。
    awaiting: Option<String>,
    /// 作業の途中で書いた依頼の uuid。行方が分かるまで `Some`。
    steered: Option<String>,
    /// 依頼のターンの答えが出た（このあとに書いた依頼は、別のターンになる）。
    answered: bool,
    /// 依頼の写しが出ないまま、そのターンの中身が出た（写しを返さない CLI）。
    silent: bool,
    /// この CLI が、依頼の写しを返すと分かった（写しを返さない版では、写しを待たずに依頼の行を渡す）。
    echoes: bool,
    /// 依頼の写しより前に来て、どちらのターンのものか分かるまで取っておく行。
    held: Vec<String>,
    /// 読み手が知った CLI の会話の ID（依頼を書く前に止めたときに残す）。
    session_id: Option<String>,
    /// 標準入力の書き手（古い ID で付け直せなかったとき、ID なしで頼み直す）。
    input: Option<tokio::sync::mpsc::WeakUnboundedSender<String>>,
    /// 画面に引き取ってもらうのを待っている、依頼の外のターン（スマホ・claude.ai から来た依頼。来た順。うしろの 1 つ
    /// だけが途中のことがある）。
    adoptions: std::collections::VecDeque<Adoption>,
    /// 依頼が、自分の依頼より先に CLI が始めたスマホのターンを読んでいる（そのターンの答えまで、行を依頼に渡す）。
    inline: bool,
    /// 今の依頼の外のターンを引き取らないと決めた理由（補足の行に出す。そのターンが終わったら消す）。
    refusal: Option<Refusal>,
    /// この CLI のツールの呼び出しの扱い（手元の MCP サーバーが読む）。
    admit: super::Admit,
    /// 補足の行と知らせを出す先（最後に始めた依頼の会話。起こしたときは、その会話）。
    notices: Option<crate::runtime::UiSender>,
    /// テストで、補足の行を出した時点のツールの扱いを覚える（決めと補足の行の順を、直に確かめるため）。
    #[cfg(test)]
    noted: Mutex<Vec<(&'static str, super::ToolAdmit)>>,
}

/// 引き取ってもらうのを待っている、依頼の外のターン。
#[derive(Default)]
struct Adoption {
    /// 依頼の文（発言の写しが届かなければ空）。
    prompt: String,
    /// そのターンの行（引き取った依頼が、ここから読む）。
    lines: Vec<String>,
    /// 答え（`result`）まで来た。
    done: bool,
    /// 答えの文（引き取られなかったときに知らせる）。
    answer: String,
}

/// 1 行の行き先。
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// 依頼に渡す。
    Request,
    /// 読み手が受けた（依頼には渡さない）。
    Kept,
    /// どちらのターンのものか分かるまで取っておく。
    Held,
    /// 取っておいた行と、この行を、依頼に渡す。
    Release,
    /// 引き取ってもらうのを待っている依頼の外のターンの行として取っておく。
    Adopt,
    /// 依頼より先に CLI が始めたスマホのターン（依頼の文）。その始まりの印を依頼に渡す。
    Ahead(String),
    /// 作業の途中で書いた依頼の行方が分かった。その印を依頼に渡す。
    Steer(Steered),
}

impl Gate {
    fn route(&self, line: String, sender: &tokio::sync::mpsc::UnboundedSender<String>) {
        let mut state = lock(&self.state);
        for line in route_line(line, &mut state, &self.remote) {
            let _ = sender.send(line);
        }
        let quiet = !state.foreign;
        drop(state);
        if quiet {
            self.changed.notify_waiters();
        }
    }

    fn finish(&self) {
        let mut state = lock(&self.state);
        state.ended = true;
        if state.foreign {
            state.foreign = false;
            self.remote.set_foreign_turn(false);
        }
        // CLI が止まったので、引き取りを待っていたターンは引き取れない。取っておいた行は捨てず、来たことと答えを
        // 補足の行に出し、待っているツールの呼び出しも起こして断る。断る決めは、補足の行を出す前に入れる（補足の行を
        // 見た側が、断る決めもいつも見られるように。補足の行が、決めが入った合図になる）。
        state.admit.set(ToolAdmit::Refuse(Refusal::Closed));
        abandon_adoptions(&mut state, Refusal::Closed);
        state.connected = false;
        self.remote.set_connected(false);
        drop(state);
        self.changed.notify_waiters();
    }
}

/// 1 行を分け、依頼に渡す行（取っておいた行を含む）を返します。
fn route_line(line: String, state: &mut GateState, remote: &RemoteState) -> Vec<String> {
    let event = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
    match classify(&event, state, remote) {
        Route::Request => vec![line],
        Route::Kept => Vec::new(),
        Route::Held => {
            state.held.push(line);
            Vec::new()
        }
        Route::Release => {
            let mut lines = std::mem::take(&mut state.held);
            lines.push(line);
            lines
        }
        Route::Adopt => {
            if let Some(adoption) = state.adoptions.back_mut() {
                adoption.lines.push(line);
            }
            Vec::new()
        }
        Route::Ahead(prompt) => vec![remote_turn_line(&prompt)],
        Route::Steer(steered) => vec![steer_line(steered)],
    }
}

/// 1 行を分け、読み手が受ける行なら補足の行を出し、置き場の様子を書きます（`state` も書き換える）。
fn classify(event: &Value, state: &mut GateState, remote: &RemoteState) -> Route {
    let kind = event["type"].as_str().unwrap_or_default();
    let subtype = event["subtype"].as_str().unwrap_or_default();
    // 読み手が知った CLI の会話の ID（依頼を書く前に止めたときも、これを残す）。
    if let Some(id) = event["session_id"].as_str().filter(|id| !id.is_empty()) {
        state.session_id = Some(id.to_owned());
    }
    // Remote Control の答え（つなぐ・外す）。
    if kind == "control_response" && event["response"]["request_id"] == REMOTE_REQUEST_ID {
        let response = &event["response"];
        let reattached = remote.take_reattaching();
        if response["subtype"] == RESPONSE_SUCCESS {
            let body = &response["response"];
            // つないだ答えにはセッションの URL と ID がある。外した答えには無い。
            if let Some(id) = body["bridge_session_id"].as_str() {
                remote.set_session(Some(id.to_owned()));
                send(state, UiEvent::RemoteSession(Some(id.to_owned())));
            }
            let connected =
                body["session_url"].is_string() || body["bridge_session_id"].is_string();
            if connected {
                let url = body["session_url"].as_str().unwrap_or_default();
                note(state, "remote_connected", url);
            } else if state.connected {
                note(state, "remote_disconnected", "");
            }
            state.connected = connected;
            remote.set_connected(connected);
        } else {
            let reason = response["error"].as_str().unwrap_or_default();
            if reattached {
                // 保存した前のセッションに付け直せなかった（古い・消えた ID）。ID を消して、ID なしでつなぎ直す（1 回だけ）。
                remote.set_session(None);
                send(state, UiEvent::RemoteSession(None));
                note(state, "remote_reattach_failed", reason);
                if let Some(input) = state.input.as_ref().and_then(|input| input.upgrade()) {
                    let _ = input.send(remote_request(remote, true));
                }
            } else {
                note(state, "remote_failed", reason);
            }
        }
        return Route::Kept;
    }
    // Remote Control のつながり。
    if kind == "system" && subtype == "bridge_state" {
        let state_name = event["state"].as_str().unwrap_or_default();
        let connected = matches!(state_name, BRIDGE_READY | BRIDGE_CONNECTED);
        if state.connected && !connected {
            let detail = [&event["error"], &event["reason"], &event["detail"]]
                .into_iter()
                .find_map(Value::as_str)
                .unwrap_or(state_name);
            note(state, "remote_disconnected", detail);
        }
        // ほかから終えられた（アーカイブ・ほかの端末で終えた）なら、保存した ID は使えない。画面がアーカイブか
        // オフラインにする。
        if let Some(end) = remote_end(event) {
            remote.set_session(None);
            send(state, UiEvent::RemoteEnded(end));
        }
        state.connected = connected;
        remote.set_connected(connected);
        return Route::Kept;
    }
    // 作業の途中で書いた依頼の写し。モデルに渡すときに出る。前のターンが先に終わっていれば、ここから次のターンが始まる。
    if kind == "user"
        && event["isReplay"] == true
        && state.steered.is_some()
        && event["uuid"].as_str() == state.steered.as_deref()
    {
        if state.awaiting == state.steered {
            let held = std::mem::take(&mut state.held);
            settle_held_as_foreign(&held, state, remote);
        }
        settle_steer(state);
        state.answered = false;
        state.admit.set(ToolAdmit::Open);
        return Route::Steer(Steered::Arrived);
    }
    // 途中の依頼の写しが出ないまま、CLI がその依頼を終えた。
    if kind == LIFECYCLE
        && state.steered.is_some()
        && event["command_uuid"].as_str() == state.steered.as_deref()
        && matches!(
            event["state"].as_str(),
            Some(LIFECYCLE_COMPLETED | LIFECYCLE_CANCELLED | LIFECYCLE_DISCARDED)
        )
    {
        // 止めて取り消した物は、止める要求の答えで分かるので、そのまま渡す。
        let cancelled = event["state"] == LIFECYCLE_CANCELLED;
        settle_steer(state);
        return if cancelled {
            Route::Request
        } else {
            Route::Steer(Steered::Dropped)
        };
    }
    // この依頼の写し（`--replay-user-messages`）。印（uuid）で見分ける（写しに `origin.kind = human` が付いていても、
    // スマホの発言と取り違えない）。ここから、この依頼のターン。それより前に取っておいた行は、直前に来たほかの依頼の
    // ターンのもの。
    if kind == "user"
        && state.awaiting.is_some()
        && event["uuid"].as_str() == state.awaiting.as_deref()
    {
        state.awaiting = None;
        state.echoes = true;
        let held = std::mem::take(&mut state.held);
        settle_held_as_foreign(&held, state, remote);
        return Route::Kept;
    }
    // スマホ・claude.ai から来た依頼（Remote Control）。その発言でターンが始まる（tanacode の session-manager と同じ見分け方）。
    if kind == "user"
        && event["isReplay"] == true
        && event["origin"]["kind"] == ORIGIN_HUMAN
        && event["parent_tool_use_id"].is_null()
    {
        let prompt = message_text(&event["message"]);
        // 人の依頼を書いたが、その写しより前に始まった。CLI は人の依頼より先にこのターンを進めるので、依頼が先に読む
        // （始まりの印を渡し、答えまでの行も渡す。ツールも依頼の受け口に通す）。
        if state.active && state.awaiting.is_some() && !state.inline {
            let held = std::mem::take(&mut state.held);
            settle_held_as_foreign(&held, state, remote);
            if state.foreign {
                state.foreign = false;
                remote.set_foreign_turn(false);
            }
            state.inline = true;
            state.admit.set(ToolAdmit::Open);
            return Route::Ahead(prompt);
        }
        start_foreign(state, remote);
        request_adoption(state, prompt);
        return Route::Kept;
    }
    // ほかの写し（前の依頼のものなど）も、依頼には渡さない（発言の写しで、ターンの中身ではない）。
    if kind == "user" && event["isReplay"] == true {
        return Route::Kept;
    }
    // 依頼より先に CLI が始めたスマホのターンの行は、その答えまで依頼に渡す。
    if state.active && state.inline && is_turn_line(kind) {
        if kind == "result" {
            state.inline = false;
        }
        return Route::Request;
    }
    if state.active && !state.echoes && state.awaiting.is_some() && is_turn_line(kind) {
        state.silent = true;
    }
    // 写しを返す CLI で、この依頼の写しより前に来たターンの行は、まだどちらのものか分からないので取っておく
    // （写しが来たら、ほかの依頼のターン。写しが来ないまま答えが来たら、この依頼の答えとして渡し、待ち続けない）。
    if state.active
        && state.echoes
        && state.awaiting.is_some()
        && !state.foreign
        && is_turn_line(kind)
    {
        if kind == "result" && state.steered.is_some() {
            // 途中の依頼から始まったターンが、写しの無いまま終わった。前のターンの答えはもう渡してある。
            settle_steer(state);
            state.held.clear();
            return Route::Steer(Steered::Dropped);
        }
        if kind == "result" {
            state.awaiting = None;
            // この CLI は写しを返さなくなった。次の依頼からは写しを待たない。
            state.echoes = false;
            // 依頼の答え。札を手放す前でも、このあとのツールの呼び出しは待たせる（閉じかけの依頼に渡さない）。
            state.admit.hold_if_open();
            return Route::Release;
        }
        if state.held.len() < HELD_LIMIT {
            return Route::Held;
        }
        // 取っておく量の上限を超えた（長いターン）。それまでの行はほかから来た依頼のターンとして受け、この行も
        // そのターンのものとして下で受ける（捨てない）。
        let held = std::mem::take(&mut state.held);
        settle_held_as_foreign(&held, state, remote);
    }
    // 依頼の外で始まったターンの行（発言の写しが届かない版でも、依頼の外のターンの中身で見分ける。文は分からない）。
    if !state.active && !state.foreign && is_turn_line(kind) {
        start_foreign(state, remote);
        request_adoption(state, String::new());
    }
    let adopting = state
        .adoptions
        .back()
        .is_some_and(|adoption| !adoption.done);
    if state.foreign && adopting {
        // 画面に引き取ってもらうのを待っている。行は取っておき、引き取った依頼がここから読む（量の上限を超えたら、
        // 引き取りをあきらめて、下の引き取らないターンとして受ける）。
        let kept: usize = state
            .adoptions
            .iter()
            .map(|adoption| adoption.lines.len())
            .sum();
        if kept >= ADOPTION_LIMIT {
            abandon_adoptions(state, Refusal::Overflow);
        } else {
            if kind == "result" {
                state.foreign = false;
                remote.set_foreign_turn(false);
                if let Some(adoption) = state.adoptions.back_mut() {
                    adoption.done = true;
                    adoption.answer = event["result"].as_str().unwrap_or_default().to_owned();
                }
                send(state, UiEvent::RemoteTurnEnded);
            }
            return Route::Adopt;
        }
    }
    if state.foreign {
        // 引き取らないと決めた（引き取れない）依頼の外のターンでは、ツールは断られる。呼んだツールごとに、断られる
        // 理由を補足の行に出す。
        if kind == "assistant" {
            let reason = refusal_text(state.refusal);
            for name in tanacode_tools(&event["message"]) {
                note(state, "remote_tool_refused", &format!("{name}\n{reason}"));
            }
        }
        if kind == "result" {
            state.foreign = false;
            remote.set_foreign_turn(false);
            let answer = event["result"].as_str().unwrap_or_default();
            note(state, "remote_answered", answer);
            // スマホから使ったことも「使った」に数える（使わない時間で閉じるまでを数え直す）。
            send(state, UiEvent::RemoteTurnEnded);
            // 断ったターンが終わった。次に来るターンのツールの呼び出しは、また引き取りを待つ。
            state.refusal = None;
            if !state.active {
                state.admit.set(ToolAdmit::Hold);
            }
        }
        return Route::Kept;
    }
    if state.active {
        // 依頼（引き取ったターン）の答え。札を手放す前でも、このあとのツールの呼び出しは待たせる（すぐあとに来た
        // スマホのターンの呼び出しを、閉じかけの依頼に渡さない）。
        if kind == "result" {
            state.admit.hold_if_open();
            // 依頼のターンは終わった。このあとに来たスマホのターンは、依頼より先のターンではない（写しを返さない CLI
            // でも、写しを待ったままにしない）。まだ届いていない途中の依頼があれば、CLI はそこから次のターンを始めるので、
            // その写しを待つ。
            state.answered = true;
            state.awaiting = state.steered.clone();
        }
        Route::Request
    } else {
        Route::Kept
    }
}

/// 途中で書いた依頼を追うのを終えます。その写しからターンが始まるのを待っていたなら、それもやめる。
fn settle_steer(state: &mut GateState) {
    let steered = state.steered.take();
    if state.awaiting == steered {
        state.awaiting = None;
    }
}

/// 依頼の写しより前に取っておいた行を、ほかの依頼のターンとして受けます（答えまで来ていれば、来たことと答えを出す。
/// まだ途中なら、そのターンの終わりまで受ける）。
fn settle_held_as_foreign(held: &[String], state: &mut GateState, remote: &RemoteState) {
    if held.is_empty() {
        return;
    }
    let events: Vec<Value> = held
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    for event in events.iter().filter(|event| event["type"] == "assistant") {
        for name in tanacode_tools(&event["message"]) {
            let reason = crate::locale::text("remote_tool_refused_reason");
            note(state, "remote_tool_refused", &format!("{name}\n{reason}"));
        }
    }
    match events.iter().find(|event| event["type"] == "result") {
        Some(result) => {
            let answer = result["result"].as_str().unwrap_or_default();
            note(state, "remote_answered", answer);
            send(state, UiEvent::RemoteTurnEnded);
        }
        None => start_foreign(state, remote),
    }
}

/// `system/bridge_state` から、ほかから終えられた形を見分けます。
/// - アーカイブと分かる値（`state` が `archived`）なら `Archived`。
/// - 公式の文書にある理由の文（[`ENDED_ELSEWHERE_TEXT`]）があれば `EndedElsewhere`（アーカイブか、ほかの端末で終えた
///   だけかを見分けられない）。
/// - どちらも無ければ `None`。切れたわけは分からないとして、保存した ID を残す（切れたことは呼ぶ側が知らせる）。
fn remote_end(event: &Value) -> Option<super::RemoteEnd> {
    if event["state"] == BRIDGE_ARCHIVED {
        return Some(super::RemoteEnd::Archived);
    }
    let said = [&event["error"], &event["reason"], &event["detail"]]
        .into_iter()
        .filter_map(Value::as_str)
        .any(|text| text.contains(ENDED_ELSEWHERE_TEXT));
    said.then_some(super::RemoteEnd::EndedElsewhere)
}

fn start_foreign(state: &mut GateState, remote: &RemoteState) {
    state.foreign = true;
    remote.set_foreign_turn(true);
}

/// 依頼の外のターンを、画面に依頼として引き取ってもらうよう知らせます（`prompt` はその依頼の文。分からなければ空）。
/// 作業中の画面は、その作業が終わってから引き取る（それまで、そのターンの行は取っておき、ツールの呼び出しは待たせる）。
/// 来たターンごとに分けて取っておく（2 本目のターンを 1 本目に混ぜない）。
fn request_adoption(state: &mut GateState, prompt: String) {
    state.adoptions.push_back(Adoption {
        prompt,
        ..Adoption::default()
    });
    state.refusal = None;
    state.admit.set(ToolAdmit::Hold);
    send(state, UiEvent::RemoteRequest);
}

/// 引き取りを待っているターンを、全部あきらめます（アーカイブした・人が止めた・CLI が閉じた・量の上限を超えた）。
/// 取っておいた行は捨てず、来たこと（依頼の文）・断ったツール・答え（来ていれば）を補足の行に出す（引き取らないので、
/// 依頼の文はここで 1 回だけ出す）。途中のターンは、終わりまで引き取らないターンとして受け、ツールは理由の結果で断る。
fn abandon_adoptions(state: &mut GateState, reason: Refusal) {
    if state.adoptions.is_empty() {
        return;
    }
    // 断る決めは、補足の行を出す前に入れる（補足の行を見た側が、断る決めもいつも見られるように）。
    if state.foreign {
        state.refusal = Some(reason);
        state.admit.set(ToolAdmit::Refuse(reason));
    }
    let text = refusal_text(Some(reason));
    for adoption in std::mem::take(&mut state.adoptions) {
        note(state, "remote_prompt", &adoption.prompt);
        for event in adoption
            .lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["type"] == "assistant")
        {
            for name in tanacode_tools(&event["message"]) {
                note(state, "remote_tool_refused", &format!("{name}\n{text}"));
            }
        }
        if adoption.done {
            note(state, "remote_answered", &adoption.answer);
        }
    }
}

/// ツールを断った理由の文（補足の行）。理由が分からないとき（写しの前のターン）は、引き取らなかったことだけを言う。
fn refusal_text(reason: Option<Refusal>) -> String {
    crate::locale::text(match reason {
        Some(Refusal::Archived) => "remote_refused_archived",
        Some(Refusal::Stopped) => "remote_refused_stopped",
        Some(Refusal::Closed) => "remote_refused_closed",
        Some(Refusal::Overflow) => "remote_refused_overflow",
        None => "remote_tool_refused_reason",
    })
}

/// ターンの中身の行か（依頼の外で出たら、ほかから来た依頼のターン）。
fn is_turn_line(kind: &str) -> bool {
    matches!(kind, "assistant" | "stream_event" | "user" | "result")
}

/// 発言の中で呼んだ tanacode-ex のツールの名前（`mcp__tanacode__` を外した名前）。
fn tanacode_tools(message: &Value) -> Vec<String> {
    let prefix = format!("mcp__{}__", super::mcp_server::SERVER_NAME);
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "tool_use")
        .filter_map(|part| part["name"].as_str()?.strip_prefix(prefix.as_str()))
        .map(str::to_owned)
        .collect()
}

/// 発言の中身の文（文の部分をつなぐ）。
fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 会話の補足の行を出します（見出しは文言の鍵 `key`）。
fn note(state: &GateState, key: &'static str, detail: &str) {
    #[cfg(test)]
    lock(&state.noted).push((key, state.admit.get()));
    let detail = crate::tools::truncate_chars(detail, NOTE_CHARS);
    send(
        state,
        UiEvent::Aside(Aside::keyed(AsideKind::Remote, key, &detail)),
    );
}

fn send(state: &GateState, event: UiEvent) {
    if let Some(notices) = &state.notices {
        let _ = notices.send(event);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 出た補足の行の鍵と中身。
    fn asides(rx: &std::sync::mpsc::Receiver<UiEvent>) -> Vec<(&'static str, String)> {
        rx.try_iter()
            .filter_map(|event| match event {
                UiEvent::Aside(aside) => Some((aside.key.unwrap_or_default(), aside.detail)),
                _ => None,
            })
            .collect()
    }

    fn remote_state() -> RemoteState {
        RemoteState::default()
    }

    /// 引き取りを待つ、依頼の外のターン（tanacode のツールを 1 つ呼び、答えまで来た）。
    fn waiting_adoption() -> Adoption {
        Adoption {
            prompt: "見て".to_owned(),
            lines: vec![
                json!({"type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": "t", "name": "mcp__tanacode__write_workspace_file", "input": {}}]}})
                .to_string(),
            ],
            done: true,
            answer: "答え".to_owned(),
        }
    }

    #[test]
    fn 引き取りをあきらめるときは_断る決めを入れてから_補足の行を出す() {
        // 読み手の糸から呼ばれる、取っておく行があふれた道（`Refusal::Overflow`）。補足の行を出したどの時点でも、
        // 断る決めがもう入っている（決めのあとに補足の行を出す古い順なら、1 つ目の行で落ちる）。
        let (tx, _rx) = crate::wake::channel();
        let mut state = GateState {
            foreign: true,
            notices: Some(tx),
            ..GateState::default()
        };
        state.admit.set(ToolAdmit::Hold);
        state.adoptions.push_back(waiting_adoption());
        abandon_adoptions(&mut state, Refusal::Overflow);
        let noted = lock(&state.noted).clone();
        assert_eq!(
            noted.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            ["remote_prompt", "remote_tool_refused", "remote_answered"]
        );
        assert!(
            noted
                .iter()
                .all(|(_, admit)| *admit == ToolAdmit::Refuse(Refusal::Overflow)),
            "{noted:?}"
        );
    }

    #[test]
    fn cli_が閉じたときは_断る決めを入れてから_補足の行を出す() {
        let (tx, _rx) = crate::wake::channel();
        let gate = Gate {
            state: Mutex::new(GateState {
                foreign: true,
                notices: Some(tx),
                ..GateState::default()
            }),
            changed: tokio::sync::Notify::new(),
            remote: Arc::new(remote_state()),
        };
        {
            let mut state = lock(&gate.state);
            state.admit.set(ToolAdmit::Hold);
            state.adoptions.push_back(waiting_adoption());
        }
        gate.finish();
        let state = lock(&gate.state);
        let noted = lock(&state.noted).clone();
        assert_eq!(noted.len(), 3, "{noted:?}");
        assert!(
            noted
                .iter()
                .all(|(_, admit)| *admit == ToolAdmit::Refuse(Refusal::Closed)),
            "{noted:?}"
        );
    }

    #[test]
    fn remote_control_の答えは受けて_id_を置き場に書き_つないだことを出す() {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        *remote.name.lock().unwrap() = crate::provider::remote_control_name("@coder", "invoice");
        let mut state = GateState {
            active: true,
            notices: Some(tx),
            ..GateState::default()
        };
        // 名前にはエージェントと、チャンネルか作業フォルダの名前が入る。前のセッションが無ければ付け直さない。
        let first: Value = serde_json::from_str(remote_request(&remote, true).trim()).unwrap();
        assert_eq!(first["request"]["subtype"], "remote_control");
        assert_eq!(first["request"]["enabled"], true);
        assert_eq!(first["request"]["name"], "tanacode-ex @coder (invoice)");
        assert!(first["request"].get("reattach_session_id").is_none());
        let answer = json!({"type": "control_response", "response": {"subtype": "success",
            "request_id": REMOTE_REQUEST_ID,
            "response": {"session_url": "https://claude.ai/code/s1", "bridge_session_id": "b1"}}});
        assert_eq!(classify(&answer, &mut state, &remote), Route::Kept);
        assert_eq!(remote.session().as_deref(), Some("b1"));
        assert!(remote.connected.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            asides(&rx),
            [("remote_connected", "https://claude.ai/code/s1".to_owned())]
        );
        // 次につなぐときは、そのセッションへ付け直す。外す頼みには名前も ID も付けない。
        let again: Value = serde_json::from_str(remote_request(&remote, true).trim()).unwrap();
        assert_eq!(again["request"]["reattach_session_id"], "b1");
        let off: Value = serde_json::from_str(remote_request(&remote, false).trim()).unwrap();
        assert_eq!(
            off["request"],
            json!({"subtype": "remote_control", "enabled": false})
        );
        // 切れたら 1 回だけ知らせる（つながっている知らせは出さない）。
        let ready = json!({"type": "system", "subtype": "bridge_state", "state": "connected"});
        assert_eq!(classify(&ready, &mut state, &remote), Route::Kept);
        let failed = json!({"type": "system", "subtype": "bridge_state", "state": "failed",
            "error": "This session was ended or archived from another device or app"});
        assert_eq!(classify(&failed, &mut state, &remote), Route::Kept);
        assert_eq!(classify(&failed, &mut state, &remote), Route::Kept);
        let shown = asides(&rx);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0, "remote_disconnected");
        assert!(shown[0].1.contains("archived"));
        assert!(!remote.connected.load(std::sync::atomic::Ordering::Relaxed));
        // 断られたら理由を出す。
        let refused = json!({"type": "control_response", "response": {"subtype": "error",
            "request_id": REMOTE_REQUEST_ID, "error": "つなげない理由"}});
        classify(&refused, &mut state, &remote);
        assert_eq!(
            asides(&rx),
            [("remote_failed", "つなげない理由".to_owned())]
        );
    }

    #[test]
    fn 依頼の外で始まったターンは_引き取りを頼んで取っておき_断ると決めたら_来たことと答えをすぐ出す()
     {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        let mut state = GateState {
            notices: Some(tx),
            ..GateState::default()
        };
        // 発言の写しで始まるターン。依頼には渡さず、引き取りを頼んで行を取っておく（補足の行はまだ出さない。依頼の文は、
        // 引き取れば人の発言として 1 回だけ出る）。ツールの呼び出しは待たせる。
        let admit = state.admit.clone();
        admit.set(ToolAdmit::Open);
        let prompt = json!({"type": "user", "isReplay": true, "origin": {"kind": "human"},
            "parent_tool_use_id": null, "message": {"role": "user", "content": "請求書を見て"}});
        assert_eq!(classify(&prompt, &mut state, &remote), Route::Kept);
        assert!(
            remote
                .foreign_turn
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert_eq!(admit.get(), ToolAdmit::Hold);
        let text = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "見ました"}]}});
        assert_eq!(classify(&text, &mut state, &remote), Route::Adopt);
        let tool = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "mcp__tanacode__read_workspace_file", "input": {}},
            {"type": "tool_use", "id": "t2", "name": "WebSearch", "input": {}}]}});
        assert!(route_line(tool.to_string(), &mut state, &remote).is_empty());
        assert_eq!(state.adoptions[0].lines.len(), 1);
        assert!(matches!(rx.try_recv(), Ok(UiEvent::RemoteRequest)));
        assert!(rx.try_recv().is_err());
        // 断ると決めたら（アーカイブした）、取っておいた行から、来たこと（依頼の文）と断ったツールをすぐ出す（内蔵の
        // Web 検索には出さない）。ツールの呼び出しは理由の結果で断る。
        abandon_adoptions(&mut state, Refusal::Archived);
        assert!(state.adoptions.is_empty());
        assert_eq!(admit.get(), ToolAdmit::Refuse(Refusal::Archived));
        let shown = asides(&rx);
        assert_eq!(shown[0], ("remote_prompt", "請求書を見て".to_owned()));
        assert_eq!(shown[1].0, "remote_tool_refused");
        assert!(shown[1].1.starts_with("read_workspace_file\n"));
        assert_eq!(shown.len(), 2);
        // そのあとの行は、引き取らないターンとして受ける（ツールは断る知らせ、答えは補足の行）。
        assert_eq!(classify(&tool, &mut state, &remote), Route::Kept);
        let result = json!({"type": "result", "subtype": "success", "result": "見ました"});
        assert_eq!(classify(&result, &mut state, &remote), Route::Kept);
        assert!(!state.foreign);
        assert!(
            !remote
                .foreign_turn
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        // 断ったターンが終わったら、次のターンのツールの呼び出しは、また引き取りを待つ。
        assert_eq!(admit.get(), ToolAdmit::Hold);
        let keys: Vec<_> = rx
            .try_iter()
            .filter_map(|event| match event {
                UiEvent::Aside(aside) => aside.key,
                UiEvent::RemoteTurnEnded => Some("ended"),
                _ => None,
            })
            .collect();
        assert_eq!(keys, ["remote_tool_refused", "remote_answered", "ended"]);
        // 次のターンは、前のターンと分けて取っておく（2 本目を 1 本目に混ぜない）。
        for event in [&prompt, &result, &prompt, &text] {
            route_line(event.to_string(), &mut state, &remote);
        }
        assert_eq!(state.adoptions.len(), 2);
        assert!(state.adoptions[0].done && state.adoptions[0].lines.len() == 1);
        assert!(!state.adoptions[1].done && state.adoptions[1].lines.len() == 1);
        state.adoptions.clear();
        state.foreign = false;
        // 依頼の外で出たターンの中身は、発言の写しが無くても、引き取ってもらうターンとして取っておく（文は空）。
        state.notices = None;
        assert_eq!(classify(&text, &mut state, &remote), Route::Adopt);
        assert!(
            state.foreign && state.adoptions.len() == 1 && state.adoptions[0].prompt.is_empty()
        );
        assert_eq!(classify(&result, &mut state, &remote), Route::Adopt);
        assert!(!state.foreign && state.adoptions[0].done);
        state.adoptions.clear();
        // 依頼の行は渡す。依頼の答えが来たら、札を手放す前でも、ツールの呼び出しを待たせる。
        state.active = true;
        state.admit.set(ToolAdmit::Open);
        assert_eq!(classify(&text, &mut state, &remote), Route::Request);
        assert_eq!(admit.get(), ToolAdmit::Open);
        assert_eq!(classify(&result, &mut state, &remote), Route::Request);
        assert_eq!(admit.get(), ToolAdmit::Hold);
        // 依頼の外の、ターンでない行（知らせなど）は捨てる。
        state.active = false;
        let init = json!({"type": "system", "subtype": "init"});
        assert_eq!(classify(&init, &mut state, &remote), Route::Kept);
        assert!(!state.foreign);
    }

    #[test]
    fn 写しを返す_cli_では_依頼の写しより前に来たターンを_印の無いスマホのターンとして受ける() {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        let mut state = GateState {
            notices: Some(tx),
            ..GateState::default()
        };
        let text = |words: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": words}]}});
        let result = |words: &str| json!({"type": "result", "subtype": "success", "result": words});
        let echo = |uuid: &str| {
            json!({"type": "user", "isReplay": true, "uuid": uuid,
                "message": {"role": "user", "content": "依頼"}})
        };
        // 1 回目の依頼: まだ写しを返すか分からないので、写しの前の行も依頼に渡す（写しを返さない版を止めない）。
        state.active = true;
        state.awaiting = Some("u-1".to_owned());
        assert_eq!(
            classify(&text("1 回目"), &mut state, &remote),
            Route::Request
        );
        assert_eq!(classify(&echo("u-1"), &mut state, &remote), Route::Kept);
        assert!(state.echoes && state.awaiting.is_none());
        assert_eq!(
            classify(&result("1 回目"), &mut state, &remote),
            Route::Request
        );
        // 2 回目の依頼: 写しより前に出たターンの行（発言の写しに印が無いスマホのターン）は、分かるまで取っておく。
        let feed = |state: &mut GateState, event: Value| {
            route_line(event.to_string(), state, &remote)
                .iter()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        state.awaiting = Some("u-2".to_owned());
        assert!(feed(&mut state, text("スマホへ")).is_empty());
        // 依頼の写しが来たので、取っておいた行はほかの依頼のターン（まだ途中なので、終わりまで受ける）。写しの印が
        // `origin.kind = human` でも、自分の依頼の写しはスマホの発言と取り違えない。
        let mut own = echo("u-2");
        own["origin"] = json!({"kind": "human"});
        own["parent_tool_use_id"] = Value::Null;
        assert!(feed(&mut state, own).is_empty());
        assert!(feed(&mut state, result("スマホへ")).is_empty());
        // そのあとが、この依頼のターン。
        assert_eq!(feed(&mut state, text("2 回目")), [text("2 回目")]);
        assert_eq!(feed(&mut state, result("2 回目")), [result("2 回目")]);
        // 3 回目の依頼: 写しを返していた CLI が返さないまま答えが来たら、取っておいた行と答えを、この依頼のものとして
        // 渡す（写しを待ち続けない）。次からは写しを待たない。
        state.awaiting = Some("u-3".to_owned());
        assert!(feed(&mut state, text("3 回目")).is_empty());
        assert_eq!(
            feed(&mut state, result("3 回目")),
            [text("3 回目"), result("3 回目")]
        );
        assert!(!state.echoes && state.awaiting.is_none());
        let keys: Vec<_> = rx
            .try_iter()
            .filter_map(|event| match event {
                UiEvent::Aside(aside) => aside.key,
                _ => None,
            })
            .collect();
        // スマホの発言としては受けず（remote_prompt は出ない）、写しより前のターンの答えだけを出す。
        assert_eq!(keys, ["remote_answered"]);
    }

    #[test]
    fn 人の依頼の写しより前にスマホのターンが始まったら_依頼が印のあとに先に読み_答えのあとに人のターンを読む()
     {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        let mut state = GateState {
            notices: Some(tx),
            echoes: true,
            active: true,
            awaiting: Some("own".to_owned()),
            ..GateState::default()
        };
        let admit = state.admit.clone();
        admit.set(ToolAdmit::Open);
        let feed = |state: &mut GateState, event: Value| {
            route_line(event.to_string(), state, &remote)
                .iter()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let phone = json!({"type": "user", "isReplay": true, "uuid": "p", "origin": {"kind": "human"},
            "parent_tool_use_id": null, "message": {"role": "user", "content": "スマホから"}});
        let text = |words: &str| json!({"type": "assistant", "message": {"content": [{"type": "text", "text": words}]}});
        let result = |words: &str| json!({"type": "result", "subtype": "success", "result": words});
        // CLI は人の依頼より先にスマホのターンを進めるので、始まりの印と、答えまでの行を依頼に渡す（ツールも通す）。
        let mark = feed(&mut state, phone);
        assert_eq!(mark.len(), 1);
        assert_eq!(remote_turn(&mark[0]).as_deref(), Some("スマホから"));
        assert_eq!(feed(&mut state, text("スマホへ")), [text("スマホへ")]);
        assert_eq!(admit.get(), ToolAdmit::Open);
        assert_eq!(feed(&mut state, result("スマホへ")), [result("スマホへ")]);
        assert!(!state.inline && !state.foreign);
        // スマホのターンの答えでは、ツールの受け口を閉じない（人の依頼のターンがこのあとに来る）。
        assert_eq!(admit.get(), ToolAdmit::Open);
        // そのあとに人の依頼の写しが来て、人の依頼のターン。
        let own = json!({"type": "user", "isReplay": true, "uuid": "own", "message": {"role": "user", "content": "依頼"}});
        assert!(feed(&mut state, own).is_empty());
        assert_eq!(feed(&mut state, text("人へ")), [text("人へ")]);
        assert_eq!(feed(&mut state, result("人へ")), [result("人へ")]);
        assert_eq!(admit.get(), ToolAdmit::Hold);
        // 補足の行は出さない（依頼の中で読んだので、会話に入る）。
        assert!(asides(&rx).is_empty());
    }

    #[test]
    fn 古い_id_で付け直せなかったら_id_を消して_id_なしでつなぎ直す() {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        remote.set_session(Some("old".to_owned()));
        let (input, mut written) = tokio::sync::mpsc::unbounded_channel();
        let mut state = GateState {
            notices: Some(tx),
            input: Some(input.downgrade()),
            ..GateState::default()
        };
        let first: Value = serde_json::from_str(remote_request(&remote, true).trim()).unwrap();
        assert_eq!(first["request"]["reattach_session_id"], "old");
        let refused = json!({"type": "control_response", "response": {"subtype": "error",
            "request_id": REMOTE_REQUEST_ID, "error": "session not found"}});
        assert_eq!(classify(&refused, &mut state, &remote), Route::Kept);
        // 置き場の ID を消し、画面に DB からも消させ、ID なしで頼み直した。
        assert_eq!(remote.session(), None);
        let retry: Value = serde_json::from_str(written.try_recv().unwrap().trim()).unwrap();
        assert_eq!(retry["request"]["enabled"], true);
        assert!(retry["request"].get("reattach_session_id").is_none());
        let events: Vec<UiEvent> = rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, UiEvent::RemoteSession(None)))
        );
        assert!(events.iter().any(
            |event| matches!(event, UiEvent::Aside(aside) if aside.key == Some("remote_reattach_failed"))
        ));
        // ID なしの頼みも断られたら、もう頼み直さない（理由を出す）。
        assert_eq!(classify(&refused, &mut state, &remote), Route::Kept);
        assert!(written.try_recv().is_err());
    }

    /// つながっている所に `event` が届いたあとの、残った ID・画面へ知らせた終わり方・補足の行。
    fn after_bridge_state(
        event: Value,
    ) -> (
        Option<String>,
        Vec<crate::provider::RemoteEnd>,
        Vec<(&'static str, String)>,
    ) {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        remote.set_session(Some("b1".to_owned()));
        let mut state = GateState {
            notices: Some(tx),
            connected: true,
            ..GateState::default()
        };
        assert_eq!(classify(&event, &mut state, &remote), Route::Kept);
        assert!(!state.connected);
        let mut ends = Vec::new();
        let mut notes = Vec::new();
        for event in rx.try_iter() {
            match event {
                UiEvent::RemoteEnded(end) => ends.push(end),
                UiEvent::Aside(aside) => notes.push((aside.key.unwrap(), aside.detail)),
                _ => {}
            }
        }
        (remote.session(), ends, notes)
    }

    #[test]
    fn 公式の文があれば_ほかで終えられたとして_id_を消す() {
        let said = "This session was ended or archived from another device or app";
        for field in ["error", "reason", "detail"] {
            let mut event = json!({"type": "system", "subtype": "bridge_state", "state": "failed"});
            event[field] = json!(said);
            let (session, ends, notes) = after_bridge_state(event);
            assert_eq!(session, None, "{field}");
            assert_eq!(ends, [crate::provider::RemoteEnd::EndedElsewhere]);
            assert_eq!(notes, [("remote_disconnected", said.to_owned())]);
        }
    }

    #[test]
    fn 公式の文が無ければ_わけは分からないとして_id_を残し_切れたことだけを出す() {
        // 知らない理由の名前だけが届いても、終えられたとは決めない。
        let (session, ends, notes) = after_bridge_state(json!({"type": "system",
            "subtype": "bridge_state", "state": "failed", "code": "some_code",
            "reason": "some_reason"}));
        assert_eq!(session.as_deref(), Some("b1"));
        assert!(ends.is_empty());
        assert_eq!(notes, [("remote_disconnected", "some_reason".to_owned())]);
    }

    /// 理由の名前（下は作り物）は公開の文書に無いので、`remote_control_` で始まっていても判定に使わない。
    #[test]
    fn remote_control_で始まる名前だけでは_終えられたと決めない() {
        for field in ["code", "error_code", "reason"] {
            let mut event = json!({"type": "system", "subtype": "bridge_state", "state": "failed"});
            event[field] = json!("remote_control_made_up");
            assert_eq!(remote_end(&event), None, "{field}");
            let (session, ends, _) = after_bridge_state(event);
            assert_eq!(session.as_deref(), Some("b1"), "{field}");
            assert!(ends.is_empty(), "{field}");
        }
    }

    #[test]
    fn 名前と公式の文が一緒に届いたら_文のとおりほかで終えられたとする() {
        for field in ["code", "error_code", "reason"] {
            let mut event = json!({"type": "system", "subtype": "bridge_state", "state": "failed",
                "error": "This session was ended or archived from another device or app"});
            event[field] = json!("remote_control_made_up");
            assert_eq!(
                remote_end(&event),
                Some(crate::provider::RemoteEnd::EndedElsewhere),
                "{field}"
            );
            assert_eq!(after_bridge_state(event).0, None, "{field}");
        }
    }

    #[test]
    fn 切れただけなら_id_を残し_切れたことだけを出す() {
        let (session, ends, notes) = after_bridge_state(
            json!({"type": "system", "subtype": "bridge_state", "state": "failed"}),
        );
        assert_eq!(session.as_deref(), Some("b1"));
        assert!(ends.is_empty());
        assert_eq!(notes, [("remote_disconnected", "failed".to_owned())]);
    }

    #[test]
    fn アーカイブと分かる値なら_アーカイブされたとして_id_を消す() {
        let (session, ends, notes) = after_bridge_state(
            json!({"type": "system", "subtype": "bridge_state", "state": "archived"}),
        );
        assert_eq!(session, None);
        assert_eq!(ends, [crate::provider::RemoteEnd::Archived]);
        assert_eq!(notes, [("remote_disconnected", "archived".to_owned())]);
    }

    #[test]
    fn 写しより前に取っておく行が上限を超えたら_捨てずにほかの依頼のターンとして受ける() {
        let (tx, rx) = crate::wake::channel();
        let remote = remote_state();
        let mut state = GateState {
            notices: Some(tx),
            active: true,
            echoes: true,
            awaiting: Some("u-9".to_owned()),
            ..GateState::default()
        };
        let line = json!({"type": "stream_event", "event": {"type": "content_block_delta"}});
        for _ in 0..HELD_LIMIT {
            assert!(route_line(line.to_string(), &mut state, &remote).is_empty());
        }
        assert_eq!(state.held.len(), HELD_LIMIT);
        // 上限を超えた行で、取っておいた行はほかの依頼のターンとして受ける（依頼には渡さない）。
        assert!(route_line(line.to_string(), &mut state, &remote).is_empty());
        assert!(state.held.is_empty());
        assert!(state.foreign);
        // そのターンの答えで、来たことと答えを出し、そのあとの写しからが依頼のターン。
        let result = json!({"type": "result", "subtype": "success", "result": "長い答え"});
        assert!(route_line(result.to_string(), &mut state, &remote).is_empty());
        assert!(!state.foreign);
        assert!(rx.try_iter().any(|event| matches!(
            event,
            UiEvent::Aside(aside) if aside.key == Some("remote_answered") && aside.detail == "長い答え"
        )));
    }

    /// スマホからの発言で始まったターンを、印が置かれるまで終えない CLI のふり。終えたら、依頼（標準入力の 1 行）を
    /// 読んで、依頼のターンの行を出す。最後の `sleep` は、シェルを置き換えて動かす（子のままだと、シェルを止めても `sleep` が
    /// 標準出力を持ち続け、読み手が終わらない。bash は最後の命令を自分で置き換えるが、Linux の sh（dash）は置き換えない）。
    #[cfg(unix)]
    fn phone_cli(release: &std::path::Path) -> tokio::process::Child {
        let script = format!(
            r#"printf '%s\n' '{{"type":"user","isReplay":true,"origin":{{"kind":"human"}},"parent_tool_use_id":null,"message":{{"content":"見て"}}}}'
while [ ! -f '{}' ]; do sleep 0.02; done
printf '%s\n' '{{"type":"result","subtype":"success","result":"スマホへの答え"}}'
read request
printf '%s\n' '{{"type":"result","subtype":"success","result":"依頼の答え"}}'
exec sleep 30"#,
            release.display()
        );
        tokio::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// 待ちの上限（来なければテストを落とす。ふつうはすぐ来る）。
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 引き取りを待つスマホのターンの途中に依頼が来たら_待たずに先にそのターンを読み_そのあと依頼の行を渡す()
     {
        let marks = tempfile::tempdir().unwrap();
        let release = marks.path().join("release");
        let mut child = phone_cli(&release);
        let mut stdin = child.stdin.take().unwrap();
        let (tx, rx) = crate::wake::channel();
        let remote = Arc::new(remote_state());
        let admit = crate::provider::Admit::default();
        let shared = Shared::spawn(
            child.stdout.take().unwrap(),
            remote.clone(),
            Some(tx.clone()),
            None,
            admit.clone(),
        );
        // 読み手がスマホからの発言を受け、引き取りを頼んだ（補足の行は出さない）。
        assert!(matches!(
            rx.recv_timeout(LIMIT).unwrap(),
            UiEvent::RemoteRequest
        ));
        let mut output = Output::Shared(shared);
        let Output::Shared(shared) = &mut output else {
            unreachable!()
        };
        // CLI はそのターンを先に進めるので、依頼は待たずに始め、そのターンを先に読む（ツールもこの依頼に通す）。
        let active = tokio::time::timeout(LIMIT, shared.begin(&tx, None, Some("own".to_owned())))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(admit.get(), ToolAdmit::Open);
        assert!(remote.waiting_prompt().is_none());
        stdin.write_all(b"{}\n").await.unwrap();
        let mut next = async || {
            tokio::time::timeout(LIMIT, output.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        };
        let mark: Value = serde_json::from_str(&next().await).unwrap();
        assert_eq!(remote_turn(&mark).as_deref(), Some("見て"));
        std::fs::write(&release, "").unwrap();
        assert!(next().await.contains("スマホへの答え"));
        assert!(next().await.contains("依頼の答え"));
        drop(active);
        // CLI を止め、読み手が終わった合図（行の受け口が閉じる）を待ってから、補足の行が 1 つも出ていないことを見る
        // （あとから届く行を見落とさない。読み手は、補足の行を出し終えてから受け口を閉じる）。
        let _ = child.kill().await;
        let closed = tokio::time::timeout(LIMIT, async {
            while let Ok(Some(_)) = output.next_line().await {}
        })
        .await;
        assert!(closed.is_ok(), "読み手が終わりません");
        assert!(asides(&rx).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 断ったスマホのターンは_すぐ来たことを出し_依頼はその終わりを待つ_待つ間に人が止めたら待ちをやめる()
     {
        let marks = tempfile::tempdir().unwrap();
        let release = marks.path().join("release");
        let mut child = phone_cli(&release);
        let (tx, rx) = crate::wake::channel();
        let remote = Arc::new(remote_state());
        let admit = crate::provider::Admit::default();
        let mut shared = Shared::spawn(
            child.stdout.take().unwrap(),
            remote.clone(),
            Some(tx.clone()),
            None,
            admit.clone(),
        );
        assert!(matches!(
            rx.recv_timeout(LIMIT).unwrap(),
            UiEvent::RemoteRequest
        ));
        // 断る（アーカイブした）。読み手がすぐあきらめ、来たことを出す。ツールの呼び出しは理由の結果で断る。
        remote.decline(Refusal::Archived);
        assert_eq!(asides(&rx), [("remote_prompt", "見て".to_owned())]);
        assert_eq!(admit.get(), ToolAdmit::Refuse(Refusal::Archived));
        assert!(remote.waiting_prompt().is_none());
        let (stop, interrupts) = tokio::sync::watch::channel(0_u64);
        {
            let begin = shared.begin(&tx, Some(interrupts), None);
            tokio::pin!(begin);
            assert!(
                tokio::time::timeout(std::time::Duration::ZERO, &mut begin)
                    .await
                    .is_err()
            );
            stop.send_modify(|count| *count += 1);
            assert!(matches!(
                tokio::time::timeout(LIMIT, begin).await.unwrap(),
                Err(Stopped)
            ));
        }
        // スマホのターンは切らずに続き、終われば答えを出す。CLI も動いたまま。
        assert!(
            remote
                .foreign_turn
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        // 引き取らないターンとして、答えを知らせる。
        std::fs::write(&release, "").unwrap();
        loop {
            match rx.recv_timeout(LIMIT).unwrap() {
                UiEvent::Aside(aside) if aside.key == Some("remote_answered") => break,
                _ => {}
            }
        }
        assert!(matches!(child.try_wait(), Ok(None)));
        let _ = child.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 手が空いているときに来たスマホからの依頼は_引き取りを頼み_引き取った依頼が取っておいた行から読む()
     {
        let marks = tempfile::tempdir().unwrap();
        let release = marks.path().join("release");
        let mut child = phone_cli(&release);
        let (tx, rx) = crate::wake::channel();
        let remote = Arc::new(remote_state());
        let admit = crate::provider::Admit::default();
        let mut shared = Shared::spawn(
            child.stdout.take().unwrap(),
            remote.clone(),
            Some(tx.clone()),
            None,
            admit.clone(),
        );
        // 画面に引き取りを頼む。画面は待っている依頼の文を読み手に尋ねる。引き取りを待つ間は、ツールの呼び出しを待たせる。
        assert!(matches!(
            rx.recv_timeout(LIMIT).unwrap(),
            UiEvent::RemoteRequest
        ));
        assert_eq!(remote.waiting_prompt().as_deref(), Some("見て"));
        assert_eq!(admit.get(), ToolAdmit::Hold);
        // 引き取る。ターンの答えは依頼の行として渡る（補足の行の「答えました」は出さない）。ツールは通す。
        let active = shared.adopt(&tx).unwrap();
        assert_eq!(admit.get(), ToolAdmit::Open);
        assert!(remote.waiting_prompt().is_none());
        std::fs::write(&release, "").unwrap();
        let mut output = Output::Shared(shared);
        let line = tokio::time::timeout(LIMIT, output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(line.contains("スマホへの答え"), "{line}");
        assert!(!rx.try_iter().any(|event| matches!(
            event,
            UiEvent::Aside(aside) if aside.key == Some("remote_answered")
        )));
        drop(active);
        // もう引き取るターンは無い。
        let Output::Shared(mut shared) = output else {
            unreachable!()
        };
        assert!(matches!(shared.adopt(&tx), Err(NoTurn)));
        let _ = child.kill().await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn 引き取る前に_cli_が閉じたら_取っておいた行を捨てずに来たことと断ったツールを出し_ツールは閉じた理由で断る()
     {
        let script = r#"printf '%s\n' '{"type":"user","isReplay":true,"origin":{"kind":"human"},"parent_tool_use_id":null,"message":{"content":"見て"}}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"mcp__tanacode__write_workspace_file","input":{}}]}}'"#;
        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (tx, rx) = crate::wake::channel();
        let remote = Arc::new(remote_state());
        let admit = crate::provider::Admit::default();
        let _shared = Shared::spawn(
            child.stdout.take().unwrap(),
            remote.clone(),
            Some(tx),
            None,
            admit.clone(),
        );
        let mut keys = Vec::new();
        while keys.len() < 2 {
            if let UiEvent::Aside(aside) = rx.recv_timeout(LIMIT).unwrap() {
                keys.push((aside.key, aside.detail));
            }
        }
        assert_eq!(keys[0], (Some("remote_prompt"), "見て".to_owned()));
        assert_eq!(keys[1].0, Some("remote_tool_refused"));
        assert!(keys[1].1.starts_with("write_workspace_file\n"));
        assert_eq!(admit.get(), ToolAdmit::Refuse(Refusal::Closed));
        assert!(remote.waiting_prompt().is_none());
        let _ = child.wait().await;
    }
}
